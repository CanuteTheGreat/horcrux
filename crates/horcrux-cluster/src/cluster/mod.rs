pub mod affinity;
pub mod arch;
pub mod balancer;
pub mod ceph_placement;
/// Clustering support module
/// Provides multi-node cluster management, HA, and VM migration using Corosync
pub mod corosync;
pub mod cpu_groups;
pub mod drain;
pub mod gaming_sessions;
pub mod gpu_pool;
pub mod membership;
pub mod migration;
pub mod nic;
pub mod node;
pub mod power;
pub mod quorum;
pub mod roles;
pub mod state_sync;
pub mod usage;

use crate::db::config_store::{self, kinds, ConfigStore};
use crate::db::Database;
use horcrux_common::Result;
pub use node::{Node, NodeStatus};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
pub use usage::NodeUsage;

/// Cluster configuration
#[allow(dead_code)]
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ClusterConfig {
    pub name: String,
    pub nodes: Vec<Node>,
    pub quorum_votes: u32,
}

/// Cluster manager
pub struct ClusterManager {
    _config: Arc<RwLock<Option<ClusterConfig>>>, // Reserved for runtime cluster config updates
    nodes: Arc<RwLock<HashMap<String, Node>>>,
    corosync: corosync::CorosyncManager,
    local_node_name: Arc<RwLock<Option<String>>>,
    /// This host's live usage sampler and its latest sample (served at
    /// `GET /api/cluster/local-usage` for the other nodes' usage monitors).
    usage_sampler: Arc<usage::LocalUsageSampler>,
    local_usage: Arc<RwLock<Option<NodeUsage>>>,
    /// Durable copy of the node list and cluster config; `None` = in-memory.
    store: Option<ConfigStore>,
    /// This Horcrux instance's persistent identity, sent with its usage
    /// reports so peers can tell it apart from whatever else answers at an
    /// address (see `usage::check_identity`).
    local_node_id: String,
}

/// The address other hosts would reach this one on: the source address of
/// the default route (a UDP `connect` sends nothing), else loopback.
fn primary_address() -> String {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("192.0.2.1:9").map(|_| s))
        .and_then(|s| s.local_addr())
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "127.0.0.1".to_string())
}

/// A new random node identity (the kernel's UUID generator).
fn new_node_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/uuid")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| {
            format!(
                "{:x}-{:x}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            )
        })
}

/// Stored form of `ClusterManager::local_node_id`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct NodeIdentity {
    id: String,
}

/// Id of the single persisted cluster config document.
const CLUSTER_CONFIG_ID: &str = "local";

#[allow(dead_code)]
impl Default for ClusterManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ClusterManager {
    pub fn new() -> Self {
        Self {
            _config: Arc::new(RwLock::new(None)),
            nodes: Arc::new(RwLock::new(HashMap::new())),
            corosync: corosync::CorosyncManager::new(),
            local_node_name: Arc::new(RwLock::new(None)),
            usage_sampler: Arc::new(usage::LocalUsageSampler::new()),
            local_usage: Arc::new(RwLock::new(None)),
            store: None,
            local_node_id: new_node_id(),
        }
    }

    /// Cluster manager backed by the database: loads the persisted node list
    /// (and cluster config, if a cluster was created/joined) and writes every
    /// change through. Live fields (status, CPU/memory usage) are reset to
    /// unknown on load; the usage monitor refills them from the nodes.
    pub async fn with_database(db: Arc<Database>) -> Result<Self> {
        let store = ConfigStore::new(&db);
        let mut mgr = Self::new();
        {
            let mut nodes = mgr.nodes.write().await;
            for mut node in store.load_values::<Node>(kinds::CLUSTER_NODE).await? {
                node.status = NodeStatus::Unknown;
                node.cpu_usage = None;
                node.memory_used = None;
                node.status_reason = None;
                nodes.insert(node.name.clone(), node);
            }
            if let Some(cfg) = store
                .load_values::<ClusterConfig>(kinds::CLUSTER_CONFIG)
                .await?
                .into_iter()
                .next()
            {
                *mgr._config.write().await = Some(cfg);
            }
            tracing::info!("Loaded {} cluster node(s) from database", nodes.len());
        }
        // The node identity survives restarts (it is what peers pin).
        match store
            .load_values::<NodeIdentity>(kinds::NODE_IDENTITY)
            .await?
            .into_iter()
            .next()
        {
            Some(ident) => mgr.local_node_id = ident.id,
            None => {
                let ident = NodeIdentity {
                    id: mgr.local_node_id.clone(),
                };
                store.put(kinds::NODE_IDENTITY, "local", &ident).await?;
            }
        }
        mgr.store = Some(store);
        Ok(mgr)
    }

    async fn persist_config(&self, config: &ClusterConfig) -> Result<()> {
        config_store::put_opt(
            &self.store,
            kinds::CLUSTER_CONFIG,
            CLUSTER_CONFIG_ID,
            config,
        )
        .await
    }

    /// This host's latest live usage sample, taking one now if the usage
    /// monitor hasn't produced one yet. `None` if procfs is unreadable.
    pub async fn local_usage(&self) -> Option<NodeUsage> {
        if let Some(sample) = self.local_usage.read().await.clone() {
            return Some(sample);
        }
        let sample = self.sample_local().await;
        if let Some(ref s) = sample {
            *self.local_usage.write().await = Some(s.clone());
        }
        sample
    }

    /// A fresh sample of this host, tagged with this node's identity.
    async fn sample_local(&self) -> Option<NodeUsage> {
        self.usage_sampler.sample().await.map(|mut s| {
            s.node_id = Some(self.local_node_id.clone());
            s
        })
    }

    /// This Horcrux instance's persistent identity.
    pub fn local_node_id(&self) -> &str {
        &self.local_node_id
    }

    /// Start the background usage monitor: every [`usage::POLL_INTERVAL`]
    /// it samples this host, then polls every registered node for its live
    /// CPU/memory usage (this host directly, the rest over HTTP on
    /// `api_port`) and records the result -- including online/offline
    /// status -- on the node. This is the cluster's node heartbeat.
    pub fn start_usage_monitor(self: &Arc<Self>, api_port: u16) {
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            // Peers serve HTTPS with their own node-local CA, which this node
            // doesn't hold, so the channel is encrypted but the peer isn't
            // authenticated by certificate; the request only carries a 30 s,
            // read-only, single-route service token (see middleware::auth).
            let client = match reqwest::Client::builder()
                .connect_timeout(usage::FETCH_TIMEOUT)
                .timeout(usage::FETCH_TIMEOUT)
                .danger_accept_invalid_certs(true)
                .build()
            {
                Ok(c) => c,
                Err(e) => {
                    tracing::error!("Node usage monitor disabled: HTTP client: {}", e);
                    return;
                }
            };
            let mut ticker = tokio::time::interval(usage::poll_interval());
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tracing::info!(
                "Starting cluster node usage monitor (interval: {}s)",
                usage::poll_interval().as_secs()
            );
            loop {
                ticker.tick().await;
                manager.poll_node_usage_once(&client, api_port).await;
            }
        });
    }

    /// One usage-monitor round (see [`Self::start_usage_monitor`]).
    pub async fn poll_node_usage_once(&self, client: &reqwest::Client, api_port: u16) {
        let local_sample = self.sample_local().await;
        *self.local_usage.write().await = local_sample.clone();

        let targets: Vec<Node> = self.nodes.read().await.values().cloned().collect();
        if targets.is_empty() {
            return;
        }

        let local_hostname = self.get_local_node_name().await.unwrap_or_default();
        // Short-lived service token for the other nodes' local-usage
        // endpoint. Nodes of one cluster share JWT_SECRET; a node that
        // doesn't will answer 401, which is reported as "up, usage unknown"
        // until the node's identity is pinned and as unverified (not online)
        // after that (see usage::check_identity).
        // The token is route-scoped (GET /api/cluster/local-usage only, see
        // middleware::auth) and expires in seconds, since it is sent to every
        // registered peer address.
        let token = crate::middleware::auth::generate_cluster_node_token(&local_hostname).ok();

        let polls = targets.iter().map(|node| {
            let local_sample = local_sample.clone();
            let token = token.clone();
            let local_hostname = local_hostname.clone();
            async move {
                let outcome = if usage::is_this_host(node, &local_hostname) {
                    match local_sample {
                        Some(sample) => {
                            usage::check_identity(node, usage::PollOutcome::Usage(sample))
                        }
                        // We're obviously up; we just can't read procfs.
                        None => usage::PollOutcome::ReachableNoUsage(
                            "this host's procfs can't be read".to_string(),
                        ),
                    }
                } else {
                    let reply = usage::fetch_remote_usage(
                        client,
                        &node.api_url(api_port),
                        token.as_deref(),
                    )
                    .await;
                    usage::check_identity(node, reply)
                };
                (node.name.clone(), outcome)
            }
        });
        let results = futures::future::join_all(polls).await;

        let now = chrono::Utc::now().timestamp();
        let mut changed_facts = Vec::new();
        {
            let mut nodes = self.nodes.write().await;
            for (name, outcome) in results {
                // The node may have been removed while we were polling.
                if let Some(node) = nodes.get_mut(&name) {
                    let was = node.status.clone();
                    let facts = |n: &Node| {
                        (
                            n.cpu_cores,
                            n.memory_total,
                            n.architecture.clone(),
                            n.node_id.clone(),
                        )
                    };
                    let before = facts(node);
                    usage::apply_poll(node, outcome, now);
                    if node.status != was {
                        tracing::info!("Cluster node {} is now {:?}", name, node.status);
                    }
                    // Learned hardware facts / identity outlive a restart
                    // (an offline node keeps its cores, RAM and arch).
                    if facts(node) != before {
                        changed_facts.push(node.name.clone());
                    }
                }
            }
        }
        for name in changed_facts {
            // the current record (a concurrent edit may have landed)
            let Some(node) = self.nodes.read().await.get(&name).cloned() else {
                continue;
            };
            if let Err(e) =
                config_store::put_opt(&self.store, kinds::CLUSTER_NODE, &node.name, &node).await
            {
                tracing::warn!("Could not save cluster node {}: {}", node.name, e);
            }
        }
    }

    /// Cluster-wide summary for `GET /api/cluster/status`. Works whether or
    /// not a Corosync cluster has been initialised: `name` is the Corosync
    /// cluster name when there is one, and `has_quorum` is `None` when
    /// quorum can't be determined (corosync-quorumtool not installed).
    pub async fn status_report(&self, total_vms: usize) -> ClusterStatusReport {
        let name = self._config.read().await.as_ref().map(|c| c.name.clone());
        let nodes = self.list_nodes().await;
        // Corosync's verdict when it is running; otherwise the heartbeat
        // majority (more than half of the registered nodes answering).
        let has_quorum = match self.corosync.check_quorum().await {
            Ok(q) => Some(q),
            Err(_) if !nodes.is_empty() => {
                let online = nodes
                    .iter()
                    .filter(|n| n.is_local || n.status == NodeStatus::Online)
                    .count();
                Some(online * 2 > nodes.len())
            }
            Err(_) => None,
        };
        ClusterStatusReport::from_nodes(name, &nodes, has_quorum, total_vms)
    }

    /// Get the local node name
    pub async fn get_local_node_name(&self) -> Result<String> {
        let local_name = self.local_node_name.read().await;
        if let Some(name) = local_name.as_ref() {
            return Ok(name.clone());
        }
        drop(local_name);

        // Try to get from hostname
        let hostname = hostname::get()
            .map_err(|e| horcrux_common::Error::System(format!("Failed to get hostname: {}", e)))?
            .to_string_lossy()
            .to_string();

        // Cache it
        let mut local_name = self.local_node_name.write().await;
        *local_name = Some(hostname.clone());

        Ok(hostname)
    }

    /// Name of the cluster this node created or joined, if any.
    pub async fn cluster_name(&self) -> Option<String> {
        self._config.read().await.as_ref().map(|c| c.name.clone())
    }

    /// Found a new cluster with this node as its first member. `address` is
    /// how the other nodes will reach this node's API. Membership and
    /// liveness are Horcrux's own (node registry + heartbeat); Corosync is
    /// not needed.
    pub async fn create_cluster(
        &self,
        cluster_name: String,
        node_name: String,
        address: String,
    ) -> Result<Node> {
        let mut config = self._config.write().await;
        if config.is_some() {
            return Err(horcrux_common::Error::Conflict(
                "This node is already part of a cluster".to_string(),
            ));
        }
        crate::validation::validate_hostname(&cluster_name)
            .map_err(|e| horcrux_common::Error::InvalidConfig(format!("cluster name: {e}")))?;
        let mut nodes_map = self.nodes.write().await;
        let next_id = nodes_map.values().map(|n| n.id).max().unwrap_or(0) + 1;
        let mut node = Node::new_local(next_id, node_name.clone(), address);
        node.node_id = Some(self.local_node_id.clone());
        // An already registered entry for this host is replaced by the
        // real one (it carries the address the peers must use).
        let new_config = ClusterConfig {
            name: cluster_name,
            nodes: vec![node.clone()],
            quorum_votes: 1,
        };
        self.persist_config(&new_config).await?;
        config_store::put_opt(&self.store, kinds::CLUSTER_NODE, &node.name, &node).await?;
        nodes_map.insert(node.name.clone(), node.clone());
        *config = Some(new_config);
        Ok(node)
    }

    /// Join the cluster `cluster_name` whose members (as the existing
    /// cluster listed them, this node included) are `members`.
    pub async fn join_cluster(
        &self,
        cluster_name: String,
        local_name: &str,
        members: Vec<Node>,
    ) -> Result<()> {
        let mut config = self._config.write().await;
        if config.is_some() {
            return Err(horcrux_common::Error::Conflict(
                "This node is already part of a cluster".to_string(),
            ));
        }
        if members.iter().all(|m| m.name != local_name) {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "the cluster did not list this node ({local_name}) as a member"
            )));
        }
        let mut nodes_map = self.nodes.write().await;
        for mut m in members {
            m.is_local = m.name == local_name;
            if m.is_local {
                m.node_id = Some(self.local_node_id.clone());
                m.status = NodeStatus::Online;
            } else {
                m.status = NodeStatus::Unknown;
                m.node_id = None; // pinned from the first heartbeat
                m.last_seen = None;
            }
            config_store::put_opt(&self.store, kinds::CLUSTER_NODE, &m.name, &m).await?;
            nodes_map.insert(m.name.clone(), m);
        }
        let new_config = ClusterConfig {
            name: cluster_name,
            nodes: nodes_map.values().cloned().collect(),
            quorum_votes: 1,
        };
        self.persist_config(&new_config).await?;
        *config = Some(new_config);
        Ok(())
    }

    /// Register a node that asked to join (or that a peer told us about);
    /// an existing entry with the same name and address is left alone.
    pub async fn accept_member(&self, name: &str, address: &str) -> Result<Node> {
        {
            let nodes = self.nodes.read().await;
            if let Some(n) = nodes.get(name) {
                if n.ip == address {
                    return Ok(n.clone());
                }
                return Err(horcrux_common::Error::Conflict(format!(
                    "a node named {name} is already in the cluster at {}",
                    n.ip
                )));
            }
        }
        let next_id = self
            .nodes
            .read()
            .await
            .values()
            .map(|n| n.id)
            .max()
            .unwrap_or(0)
            + 1;
        let node = Node {
            id: next_id,
            name: name.to_string(),
            ip: address.to_string(),
            status: NodeStatus::Unknown,
            priority: 100,
            is_local: false,
            architecture: node::Architecture::Unknown,
            cpu_cores: 0,
            memory_total: 0,
            cpu_usage: None,
            memory_used: None,
            last_seen: None,
            node_id: None,
            status_reason: None,
            cpu_vendor: String::new(),
            cpu_level: 0,
            uplink_mbps: 0,
            nvme_disks: 0,
            gpus: Vec::new(),
            caps: None,
        };
        self.add_node(node.clone()).await?;
        Ok(node)
    }

    /// A member told us that `name` (re-)joined the cluster at `address`
    /// (`POST /api/ha/peer/members`, sent by the member that accepted the
    /// join). A join is a fresh registration: if we already list that node
    /// with the same address, it is the node that was removed elsewhere and
    /// replaced (reinstalled, new identity), so forget the identity pinned
    /// from the old one. Without this the replaced node stayed "unverified:
    /// answered by a different Horcrux instance" on every member that did not
    /// itself get the `DELETE /api/cluster/nodes/:name` (lab HA suite
    /// 2026-11-06, node replacement: hogshead never saw madammalkins online).
    pub async fn accept_rejoined_member(&self, name: &str, address: &str) -> Result<Node> {
        {
            let mut nodes = self.nodes.write().await;
            if let Some(n) = nodes.get_mut(name) {
                if n.ip != address {
                    return Err(horcrux_common::Error::Conflict(format!(
                        "a node named {name} is already in the cluster at {}",
                        n.ip
                    )));
                }
                if !n.is_local && n.node_id.is_some() {
                    n.node_id = None;
                    n.status = NodeStatus::Unknown;
                    n.status_reason = Some("re-joined: identity will be pinned again".into());
                    n.last_seen = None;
                    let updated = n.clone();
                    config_store::put_opt(&self.store, kinds::CLUSTER_NODE, name, &updated).await?;
                    return Ok(updated);
                }
                return Ok(n.clone());
            }
        }
        self.accept_member(name, address).await
    }

    /// A member told us that `name` was removed from the cluster
    /// (`POST /api/ha/peer/members/:name/removed`, sent by the member the
    /// `DELETE /api/cluster/nodes/:name` hit). Forget it here too, otherwise
    /// the other members kept listing (and probing) a node that no longer
    /// exists, and a replacement could not be told apart from it. Idempotent:
    /// an unknown name is fine, and this node is never removed on a peer's
    /// say-so. Returns whether a node was removed.
    pub async fn accept_member_removed(&self, name: &str) -> Result<bool> {
        let is_remote = {
            let nodes = self.nodes.read().await;
            match nodes.get(name) {
                Some(n) => !n.is_local,
                None => false,
            }
        };
        if !is_remote || self.get_local_node_name().await.ok().as_deref() == Some(name) {
            return Ok(false);
        }
        self.remove_node(name).await?;
        Ok(true)
    }

    /// Add a node to the cluster
    pub async fn add_node(&self, node: Node) -> Result<()> {
        let mut nodes = self.nodes.write().await;

        if nodes.contains_key(&node.name) {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Node {} already exists in cluster",
                node.name
            )));
        }

        // Add to Corosync
        self.corosync.add_node(&node).await?;

        config_store::put_opt(&self.store, kinds::CLUSTER_NODE, &node.name, &node).await?;
        nodes.insert(node.name.clone(), node);

        Ok(())
    }

    /// Remove a node from the cluster
    pub async fn remove_node(&self, node_name: &str) -> Result<()> {
        let mut nodes = self.nodes.write().await;

        let Some(node) = nodes.get(node_name) else {
            // This host is listed (see `list_nodes_with_local`) even when
            // it was never registered: refuse like a registered local node.
            if self.get_local_node_name().await.ok().as_deref() == Some(node_name) {
                return Err(horcrux_common::Error::Conflict(
                    "Cannot remove local node from cluster".to_string(),
                ));
            }
            return Err(horcrux_common::Error::NotFound(format!(
                "Node {} not found",
                node_name
            )));
        };

        if node.is_local {
            return Err(horcrux_common::Error::Conflict(
                "Cannot remove local node from cluster".to_string(),
            ));
        }

        // Remove from Corosync
        self.corosync.remove_node(node).await?;

        config_store::delete_opt(&self.store, kinds::CLUSTER_NODE, node_name).await?;
        nodes.remove(node_name);

        Ok(())
    }

    /// List all nodes in the cluster
    pub async fn list_nodes(&self) -> Vec<Node> {
        let nodes = self.nodes.read().await;
        nodes.values().cloned().collect()
    }

    /// The node list as the API shows it: the registered nodes, plus this
    /// host when it is not registered yet (a fresh node that has neither
    /// created nor joined a cluster). The synthesized entry has id 0, is
    /// `is_local`, carries the same live CPU/memory figures as
    /// `GET /api/cluster/local-usage`, and is not stored anywhere, so
    /// create/join still register the real entry (which then replaces it).
    pub async fn list_nodes_with_local(&self) -> Vec<Node> {
        let mut nodes = self.list_nodes().await;
        let local_name = self.get_local_node_name().await.unwrap_or_default();
        if nodes.iter().any(|n| n.is_local || n.name == local_name) {
            return nodes;
        }
        let mut local = Node::new_local(0, local_name, primary_address());
        local.node_id = Some(self.local_node_id.clone());
        if let Some(u) = self.local_usage().await {
            local.cpu_usage = Some(u.cpu_usage.clamp(0.0, 100.0));
            local.memory_used = Some(u.memory_used);
            local.cpu_cores = u.cpu_cores;
            local.memory_total = u.memory_total;
            local.architecture = u.architecture;
            local.last_seen = Some(u.timestamp);
        }
        nodes.push(local);
        nodes
    }

    /// Get cluster status
    pub async fn get_cluster_status(&self) -> Result<ClusterStatus> {
        let config = self._config.read().await;

        let config = config
            .as_ref()
            .ok_or_else(|| horcrux_common::Error::System("Not part of a cluster".to_string()))?;

        let nodes = self.nodes.read().await;
        let online_nodes = nodes
            .values()
            .filter(|n| n.status == NodeStatus::Online)
            .count();

        let quorum = self.corosync.check_quorum().await?;

        Ok(ClusterStatus {
            name: config.name.clone(),
            total_nodes: nodes.len(),
            online_nodes,
            has_quorum: quorum,
            quorum_votes: config.quorum_votes,
        })
    }

    /// Check if cluster has quorum
    pub async fn has_quorum(&self) -> Result<bool> {
        self.corosync.check_quorum().await
    }

    /// Migrate VM to another node
    pub async fn migrate_vm(
        &self,
        vm_id: &str,
        target_node: &str,
        vm_arch: &node::Architecture,
        live: bool,
    ) -> Result<()> {
        let nodes = self.nodes.read().await;

        let target = nodes.get(target_node).ok_or_else(|| {
            horcrux_common::Error::InvalidConfig(format!("Target node {} not found", target_node))
        })?;

        if target.status != NodeStatus::Online {
            return Err(horcrux_common::Error::System(format!(
                "Target node {} is not online",
                target_node
            )));
        }

        // Check architecture compatibility
        if !target.can_run_architecture(vm_arch) {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Target node {} ({:?}) cannot run VMs with architecture {:?}",
                target_node, target.architecture, vm_arch
            )));
        }

        // Warn if migration will require emulation
        if !target.is_native_for(vm_arch) {
            tracing::warn!(
                "Migration of VM {} to node {} will require emulation (VM: {:?}, Node: {:?})",
                vm_id,
                target_node,
                vm_arch,
                target.architecture
            );
        }

        // In a real implementation:
        // 1. Acquire distributed lock for VM
        // 2. If live migration: use QEMU live migration
        // 3. If offline: stop VM, copy disk, start on target
        // 4. Update cluster configuration
        // 5. Release lock

        tracing::info!(
            "Migrating VM {} to node {} (live: {}, native: {})",
            vm_id,
            target_node,
            live,
            target.is_native_for(vm_arch)
        );

        // Placeholder - actual implementation would be more complex
        Ok(())
    }

    /// Find best node for a VM based on architecture and resources.
    ///
    /// `min_priority`, when set, is a hard filter: a node below this
    /// placement weight is never a candidate at all, regardless of how idle
    /// it is. This is what lets a VM be pinned to only the higher-priority
    /// (newer/faster) tier of a mixed-age cluster -- the reverse (preferring
    /// the lower tier) works the same way with a low cutoff plus simply not
    /// having any high-priority nodes with room, since priority is also a
    /// soft preference among the remaining candidates (see below).
    pub async fn find_best_node(
        &self,
        vm_arch: &node::Architecture,
        required_memory: u64,
        required_cores: u32,
        min_priority: Option<u32>,
    ) -> Result<String> {
        let nodes = self.nodes.read().await;

        let mut candidates: Vec<_> = nodes
            .values()
            .filter(|n| {
                n.is_online()
                    && n.can_run_architecture(vm_arch)
                    && n.memory_available() >= required_memory
                    && n.cpu_cores >= required_cores
                    && n.priority >= min_priority.unwrap_or(0)
            })
            .collect();

        if candidates.is_empty() {
            return Err(horcrux_common::Error::System(
                "No suitable node found for VM placement".to_string(),
            ));
        }

        // Prefer native architecture nodes, then higher placement weight
        // (priority), then more free resources as the final tiebreaker.
        candidates.sort_by(|a, b| {
            let a_native = a.is_native_for(vm_arch);
            let b_native = b.is_native_for(vm_arch);

            match (a_native, b_native) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => b.priority.cmp(&a.priority).then_with(|| {
                    // If both native or both emulated and equal priority,
                    // prefer more resources.
                    // Free RAM is the live figure when the node reports it.
                    let a_score = (a.memory_available() / required_memory.max(1))
                        + (a.cpu_cores as u64 / required_cores.max(1) as u64);
                    let b_score = (b.memory_available() / required_memory.max(1))
                        + (b.cpu_cores as u64 / required_cores.max(1) as u64);
                    b_score.cmp(&a_score)
                }),
            }
        });

        Ok(candidates[0].name.clone())
    }

    /// Set a node's placement/HA weight (0-1000 by convention, not enforced
    /// here). Higher means preferred for new VM placement and tried first
    /// for HA failover; lower means "only use this node when nothing
    /// better-weighted has room" -- the intended way to mark an older/
    /// slower host as lower priority in a mixed-age cluster.
    pub async fn set_node_priority(&self, node_name: &str, priority: u32) -> Result<()> {
        let mut nodes = self.nodes.write().await;
        let node = nodes.get_mut(node_name).ok_or_else(|| {
            horcrux_common::Error::NotFound(format!("Node {} not found", node_name))
        })?;
        let mut updated = node.clone();
        updated.priority = priority;
        config_store::put_opt(&self.store, kinds::CLUSTER_NODE, node_name, &updated).await?;
        node.priority = priority;
        Ok(())
    }

    /// Persist the operator-set role/labels/limits of a node (`None` clears
    /// them). Placement (HA, balancer) honours them on its next tick.
    pub async fn set_node_caps(
        &self,
        node_name: &str,
        caps: Option<roles::NodeCaps>,
    ) -> Result<()> {
        if let Some(c) = &caps {
            roles::validate_caps(c).map_err(horcrux_common::Error::Validation)?;
        }
        let votes = roles::quorum_votes(caps.as_ref());
        let mut nodes = self.nodes.write().await;
        let node = nodes.get_mut(node_name).ok_or_else(|| {
            horcrux_common::Error::NotFound(format!("Node {} not found", node_name))
        })?;
        let mut updated = node.clone();
        updated.caps = caps.clone();
        config_store::put_opt(&self.store, kinds::CLUSTER_NODE, node_name, &updated).await?;
        node.caps = caps;
        drop(nodes);
        // The vote weight is part of corosync.conf: apply it now.
        self.corosync.set_votes(node_name, votes).await?;
        Ok(())
    }

    /// Get nodes that support a specific architecture
    pub async fn get_nodes_for_architecture(&self, arch: &node::Architecture) -> Vec<Node> {
        let nodes = self.nodes.read().await;
        nodes
            .values()
            .filter(|n| n.is_online() && n.can_run_architecture(arch))
            .cloned()
            .collect()
    }

    /// Get cluster architecture summary
    pub async fn get_architecture_summary(&self) -> ArchitectureSummary {
        // Same node set as `GET /api/cluster/nodes` (this host included).
        let nodes = self.list_nodes_with_local().await;

        let mut x86_64_count = 0;
        let mut aarch64_count = 0;
        let mut other_count = 0;

        for node in nodes.iter() {
            match node.architecture {
                node::Architecture::X86_64 => x86_64_count += 1,
                node::Architecture::Aarch64 => aarch64_count += 1,
                _ => other_count += 1,
            }
        }

        ArchitectureSummary {
            x86_64_nodes: x86_64_count,
            aarch64_nodes: aarch64_count,
            other_nodes: other_count,
            is_mixed: (x86_64_count > 0 && aarch64_count > 0)
                || (x86_64_count > 0 && other_count > 0)
                || (aarch64_count > 0 && other_count > 0),
        }
    }

    /// Enable HA for a VM
    pub async fn enable_ha(&self, vm_id: &str, priority: u32) -> Result<()> {
        // Configure Pacemaker resource for VM
        // This would create a resource that monitors the VM and fails it over if the node dies

        tracing::info!("Enabling HA for VM {} with priority {}", vm_id, priority);

        // Placeholder - would integrate with Pacemaker
        Ok(())
    }

    /// Disable HA for a VM
    pub async fn disable_ha(&self, vm_id: &str) -> Result<()> {
        tracing::info!("Disabling HA for VM {}", vm_id);

        // Placeholder - would remove Pacemaker resource
        Ok(())
    }
}

/// Cluster status information
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct ClusterStatus {
    pub name: String,
    pub total_nodes: usize,
    pub online_nodes: usize,
    pub has_quorum: bool,
    pub quorum_votes: u32,
}

/// Body of `GET /api/cluster/status`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ClusterStatusReport {
    /// Corosync cluster name, `null` if no Corosync cluster is configured.
    pub name: Option<String>,
    pub total_nodes: usize,
    pub online_nodes: usize,
    /// Corosync quorum, `null` when it can't be determined.
    pub has_quorum: Option<bool>,
    /// VMs managed by the API server answering the request.
    pub total_vms: usize,
    /// Sum of `cpu_cores` over all nodes.
    pub total_cpus: u32,
    /// Sum of `memory_total` over all nodes, bytes.
    pub total_memory: u64,
    /// Sum of live `memory_used` over the nodes currently reporting usage,
    /// bytes; `null` if no node is reporting.
    pub memory_used: Option<u64>,
    /// How many nodes are currently reporting live usage.
    pub nodes_reporting_usage: usize,
}

impl ClusterStatusReport {
    pub fn from_nodes(
        name: Option<String>,
        nodes: &[Node],
        has_quorum: Option<bool>,
        total_vms: usize,
    ) -> Self {
        let reporting: Vec<u64> = nodes.iter().filter_map(|n| n.memory_used).collect();
        Self {
            name,
            total_nodes: nodes.len(),
            online_nodes: nodes.iter().filter(|n| n.is_online()).count(),
            has_quorum,
            total_vms,
            total_cpus: nodes.iter().map(|n| n.cpu_cores).sum(),
            total_memory: nodes.iter().map(|n| n.memory_total).sum(),
            memory_used: if reporting.is_empty() {
                None
            } else {
                Some(reporting.iter().sum())
            },
            nodes_reporting_usage: reporting.len(),
        }
    }
}

/// Architecture summary for the cluster
#[derive(Debug, Clone, serde::Serialize)]
pub struct ArchitectureSummary {
    pub x86_64_nodes: usize,
    pub aarch64_nodes: usize,
    pub other_nodes: usize,
    pub is_mixed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use node::{AddNodeRequest, Architecture};

    async fn db_manager(dir: &std::path::Path) -> ClusterManager {
        let url = format!("sqlite://{}", dir.join("t.db").display());
        let db = crate::db::Database::new(&url).await.unwrap();
        db.migrate().await.unwrap();
        ClusterManager::with_database(Arc::new(db)).await.unwrap()
    }

    /// Removing a node on one member is propagated to the others: the
    /// receiving side forgets the node, never removes itself, and an
    /// unknown name is not an error.
    #[tokio::test]
    async fn a_removal_announcement_forgets_the_node() {
        let dir = tempfile::tempdir().unwrap();
        let m = db_manager(dir.path()).await;
        let me = m.get_local_node_name().await.unwrap();
        let members = vec![
            node(&me, 4, 8 << 30, None, true),
            node("gone", 4, 8 << 30, None, false),
            node("stays", 4, 8 << 30, None, false),
        ];
        m.join_cluster("c".into(), &me, members).await.unwrap();
        assert!(m.accept_member_removed("gone").await.unwrap());
        let names: Vec<String> = m.list_nodes().await.into_iter().map(|n| n.name).collect();
        assert!(!names.contains(&"gone".to_string()));
        assert!(names.contains(&"stays".to_string()));
        // idempotent: a second announcement (or an unknown node) is fine
        assert!(!m.accept_member_removed("gone").await.unwrap());
        assert!(!m.accept_member_removed("never-existed").await.unwrap());
        // this node is never removed because a peer said so
        assert!(!m.accept_member_removed(&me).await.unwrap());
        assert!(m.list_nodes().await.iter().any(|n| n.is_local));
    }

    /// A node that was removed on one member and replaced (new identity) is
    /// announced to the other members by the member that accepted the join:
    /// they must forget the identity pinned from the old install, or they
    /// list the replacement "unverified: answered by a different Horcrux".
    #[tokio::test]
    async fn a_rejoin_announcement_resets_the_pinned_identity() {
        let dir = tempfile::tempdir().unwrap();
        let m = db_manager(dir.path()).await;
        let me = m.get_local_node_name().await.unwrap();
        let members = vec![
            node(&me, 4, 8 << 30, None, true),
            node("replaced", 4, 8 << 30, None, false),
        ];
        m.join_cluster("c".into(), &me, members).await.unwrap();
        {
            let mut nodes = m.nodes.write().await;
            let n = nodes.get_mut("replaced").unwrap();
            n.node_id = Some("old-identity".into());
            n.status = NodeStatus::Online;
        }
        // same name + address: the announcement means "re-joined"
        m.accept_rejoined_member("replaced", "10.0.0.1")
            .await
            .unwrap();
        let n = m
            .list_nodes()
            .await
            .into_iter()
            .find(|n| n.name == "replaced")
            .unwrap();
        assert_eq!(n.node_id, None, "pinned identity forgotten");
        assert_eq!(n.status, NodeStatus::Unknown);
        // a different address is still a conflict, a new name is simply added
        assert!(m
            .accept_rejoined_member("replaced", "10.0.0.9")
            .await
            .is_err());
        m.accept_rejoined_member("fresh", "10.0.0.7").await.unwrap();
        assert!(m.list_nodes().await.iter().any(|n| n.name == "fresh"));
        // the local node is never unpinned by an announcement
        let local = m
            .list_nodes()
            .await
            .into_iter()
            .find(|n| n.is_local)
            .unwrap();
        let before = local.node_id.clone();
        let _ = m.accept_rejoined_member(&local.name, &local.ip).await;
        let local = m
            .list_nodes()
            .await
            .into_iter()
            .find(|n| n.is_local)
            .unwrap();
        assert_eq!(local.node_id, before);
    }

    #[tokio::test]
    async fn learned_node_hardware_and_identities_survive_a_restart() {
        if !std::path::Path::new("/proc/stat").exists() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let m = db_manager(dir.path()).await;
        let own = m.local_node_id().to_string();
        assert!(!own.is_empty());
        // added by address only: hardware unknown until it reports
        let req: AddNodeRequest =
            serde_json::from_value(serde_json::json!({"address": "127.0.0.1"})).unwrap();
        m.add_node(req.into_node("self".into(), 1)).await.unwrap();
        let client = reqwest::Client::new();
        m.poll_node_usage_once(&client, 9).await;
        let polled = m
            .list_nodes()
            .await
            .into_iter()
            .find(|n| n.name == "self")
            .unwrap();
        assert!(
            polled.cpu_cores > 0 && polled.memory_total > 0,
            "{polled:?}"
        );
        assert_eq!(polled.node_id.as_deref(), Some(own.as_str()));
        drop(m);

        // a restart: the node is not polled yet, its facts are still known
        let m = db_manager(dir.path()).await;
        assert_eq!(m.local_node_id(), own, "node identity is persistent");
        let n = m
            .list_nodes()
            .await
            .into_iter()
            .find(|n| n.name == "self")
            .unwrap();
        assert_eq!(n.cpu_cores, polled.cpu_cores);
        assert_eq!(n.memory_total, polled.memory_total);
        assert_eq!(n.architecture, polled.architecture);
        assert_ne!(n.architecture, Architecture::Unknown);
        assert_eq!(n.node_id, polled.node_id);
        assert_eq!(n.status, NodeStatus::Unknown, "live state is not restored");
    }

    fn node(name: &str, cores: u32, mem_total: u64, mem_used: Option<u64>, online: bool) -> Node {
        let req: AddNodeRequest = serde_json::from_value(serde_json::json!({
            "address": "10.0.0.1",
            "architecture": "x86_64",
            "cpu_cores": cores,
            "memory_total": mem_total,
            "status": if online { "online" } else { "offline" },
        }))
        .unwrap();
        let mut n = req.into_node(name.to_string(), 1);
        n.memory_used = mem_used;
        n.cpu_usage = mem_used.map(|_| 10.0);
        n
    }

    #[test]
    fn status_report_wire_shape() {
        let nodes = vec![
            node("a", 8, 16 << 30, Some(4 << 30), true),
            node("b", 4, 8 << 30, None, false),
        ];
        let report = ClusterStatusReport::from_nodes(None, &nodes, None, 3);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "name": null,
                "total_nodes": 2,
                "online_nodes": 1,
                "has_quorum": null,
                "total_vms": 3,
                "total_cpus": 12,
                "total_memory": 25769803776u64,
                "memory_used": 4294967296u64,
                "nodes_reporting_usage": 1
            })
        );
    }

    #[test]
    fn status_report_memory_used_is_null_when_nobody_reports() {
        let nodes = vec![node("a", 8, 16 << 30, None, true)];
        let report = ClusterStatusReport::from_nodes(Some("c1".into()), &nodes, Some(true), 0);
        assert_eq!(
            report.memory_used, None,
            "unknown must not be reported as 0"
        );
        assert_eq!(report.nodes_reporting_usage, 0);
        assert_eq!(report.name.as_deref(), Some("c1"));
        assert_eq!(report.has_quorum, Some(true));
    }

    #[tokio::test]
    async fn list_with_local_includes_this_host_on_a_fresh_node() {
        let mgr = ClusterManager::new();
        assert!(mgr.list_nodes().await.is_empty());
        let nodes = mgr.list_nodes_with_local().await;
        assert_eq!(nodes.len(), 1);
        let me = &nodes[0];
        assert!(me.is_local);
        assert_eq!(me.status, NodeStatus::Online);
        assert_eq!(me.name, mgr.get_local_node_name().await.unwrap());
        assert_eq!(me.node_id.as_deref(), Some(mgr.local_node_id()));
        assert!(!me.ip.is_empty());
        if let Some(u) = mgr.local_usage().await {
            assert_eq!(me.memory_total, u.memory_total);
            assert!(me.memory_used.is_some() && me.cpu_usage.is_some());
        }
        // not stored: the registry stays empty
        assert!(mgr.list_nodes().await.is_empty());
        let arch = mgr.get_architecture_summary().await;
        assert_eq!(arch.x86_64_nodes + arch.aarch64_nodes + arch.other_nodes, 1);
    }

    #[tokio::test]
    async fn list_with_local_does_not_duplicate_a_registered_local_node() {
        let mgr = ClusterManager::new();
        let mut local = node("me", 2, 1 << 30, None, true);
        local.is_local = true;
        mgr.add_node(local).await.unwrap();
        mgr.add_node(node("peer", 2, 1 << 30, None, true))
            .await
            .unwrap();
        let nodes = mgr.list_nodes_with_local().await;
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes.iter().filter(|n| n.is_local).count(), 1);
    }

    #[tokio::test]
    async fn remove_node_removes_and_reports_not_found() {
        let mgr = ClusterManager::new();
        mgr.add_node(node("gone", 2, 1 << 30, None, true))
            .await
            .unwrap();
        mgr.remove_node("gone").await.unwrap();
        assert!(mgr.list_nodes().await.is_empty());
        match mgr.remove_node("gone").await {
            Err(horcrux_common::Error::NotFound(_)) => {}
            other => panic!("expected NotFound, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn remove_node_refuses_unregistered_local_host() {
        let mgr = ClusterManager::new();
        let me = mgr.get_local_node_name().await.unwrap();
        assert!(matches!(
            mgr.remove_node(&me).await,
            Err(horcrux_common::Error::Conflict(_))
        ));
        assert!(matches!(
            mgr.remove_node("someone-else").await,
            Err(horcrux_common::Error::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn remove_node_refuses_local_node() {
        let mgr = ClusterManager::new();
        let mut local = node("me", 2, 1 << 30, None, true);
        local.is_local = true;
        mgr.add_node(local).await.unwrap();
        assert!(matches!(
            mgr.remove_node("me").await,
            Err(horcrux_common::Error::Conflict(_))
        ));
        assert_eq!(mgr.list_nodes().await.len(), 1);
    }

    #[tokio::test]
    async fn find_best_node_uses_live_free_memory() {
        let mgr = ClusterManager::new();
        // "big" has more total RAM but almost all of it is in use.
        mgr.add_node(node("big", 8, 64 << 30, Some(62 << 30), true))
            .await
            .unwrap();
        mgr.add_node(node("small", 8, 16 << 30, Some(2 << 30), true))
            .await
            .unwrap();
        let picked = mgr
            .find_best_node(&Architecture::X86_64, 4 << 30, 2, None)
            .await
            .unwrap();
        assert_eq!(picked, "small");
    }

    #[tokio::test]
    async fn poll_round_samples_this_host_and_marks_dead_nodes_offline() {
        if !std::path::Path::new("/proc/stat").exists() {
            return;
        }
        let mgr = ClusterManager::new();
        let mut here = node("here", 0, 0, None, false);
        here.ip = "127.0.0.1".into();
        mgr.add_node(here).await.unwrap();
        // TEST-NET-1 (RFC 5737) is never routed: unreachable -> offline.
        let mut dead = node("dead", 2, 1 << 30, None, true);
        dead.ip = "192.0.2.1".into();
        mgr.add_node(dead).await.unwrap();

        let client = reqwest::Client::new();
        mgr.poll_node_usage_once(&client, 9).await;

        let nodes: HashMap<String, Node> = mgr
            .list_nodes()
            .await
            .into_iter()
            .map(|n| (n.name.clone(), n))
            .collect();
        let here = &nodes["here"];
        assert_eq!(here.status, NodeStatus::Online);
        assert!(here.cpu_usage.is_some());
        assert!(here.memory_used.is_some());
        assert!(here.memory_total > 0 && here.cpu_cores > 0);
        assert!(mgr.local_usage().await.is_some());

        let dead = &nodes["dead"];
        assert_eq!(dead.status, NodeStatus::Offline);
        assert_eq!(dead.cpu_usage, None);
        assert_eq!(dead.memory_used, None);
    }
}

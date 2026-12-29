//! registry-order: 290
//! NAS CLI commands
//!
//! Commands for managing NAS functionality including shares, users, groups,
//! storage pools, snapshots, services, and protocols.

use crate::api::ApiClient;
use crate::output;
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(clap::Subcommand)]
pub enum NasCommands {
    // Health
    /// Show NAS health status
    Health,

    // Shares
    /// List NAS shares
    ShareList,
    /// Create a NAS share
    ShareCreate {
        /// Share name
        #[arg(short, long)]
        name: String,
        /// Filesystem path
        #[arg(short, long)]
        path: String,
        /// Enable SMB protocol
        #[arg(long)]
        smb: bool,
        /// Enable NFS protocol
        #[arg(long)]
        nfs: bool,
    },
    /// Delete a NAS share
    ShareDelete {
        /// Share ID
        id: String,
    },
    /// Enable a NAS share
    ShareEnable {
        /// Share ID
        id: String,
    },
    /// Disable a NAS share
    ShareDisable {
        /// Share ID
        id: String,
    },

    // Users
    /// List NAS users
    UserList,
    /// Create a NAS user
    UserCreate {
        /// Username
        #[arg(short, long)]
        username: String,
        /// Password
        #[arg(short, long)]
        password: String,
        /// Full name
        #[arg(short, long)]
        full_name: Option<String>,
    },
    /// Delete a NAS user
    UserDelete {
        /// User ID
        id: String,
    },
    /// Set NAS user password
    UserPassword {
        /// User ID
        id: String,
        /// New password
        #[arg(short, long)]
        password: String,
    },

    // Groups
    /// List NAS groups
    GroupList,
    /// Create a NAS group
    GroupCreate {
        /// Group name
        #[arg(short, long)]
        name: String,
        /// Description
        #[arg(short, long)]
        description: Option<String>,
    },
    /// Delete a NAS group
    GroupDelete {
        /// Group ID
        id: String,
    },

    // Storage Pools
    /// List NAS storage pools
    PoolList,
    /// Show NAS pool details
    PoolShow {
        /// Pool ID
        id: String,
    },
    /// Start pool scrub
    PoolScrub {
        /// Pool ID
        id: String,
    },

    // Snapshots
    /// List dataset snapshots
    SnapshotList {
        /// Dataset ID
        dataset_id: String,
    },
    /// Create a snapshot
    SnapshotCreate {
        /// Dataset ID
        dataset_id: String,
        /// Snapshot name
        #[arg(short, long)]
        name: String,
    },
    /// Delete a snapshot
    SnapshotDelete {
        /// Snapshot ID
        id: String,
    },
    /// Rollback to a snapshot
    SnapshotRollback {
        /// Snapshot ID
        id: String,
    },

    // Services
    /// List NAS services
    ServiceList,
    /// Start a NAS service
    ServiceStart {
        /// Service name (smbd, nfsd, netatalk, etc.)
        name: String,
    },
    /// Stop a NAS service
    ServiceStop {
        /// Service name
        name: String,
    },
    /// Restart a NAS service
    ServiceRestart {
        /// Service name
        name: String,
    },

    // SMB
    /// Show SMB connections
    SmbStatus,

    // NFS
    /// List NFS clients
    NfsClients,

    // iSCSI
    /// List iSCSI targets
    IscsiList,
    /// Create an iSCSI target (the IQN is generated from the name)
    IscsiCreate {
        /// Short name, e.g. backups
        name: String,
    },
    /// Delete an iSCSI target
    IscsiDelete {
        /// Target IQN (see iscsi-list)
        target: String,
    },
    /// List the LUNs of an iSCSI target
    IscsiLuns {
        /// Target IQN
        target: String,
    },
    /// Add a LUN (a file or block device) to an iSCSI target
    IscsiLunAdd {
        /// Target IQN
        target: String,
        /// LUN number, 1 or higher
        lun_id: u32,
        /// Existing file or block device that stores the LUN
        path: String,
    },
    /// Remove a LUN from an iSCSI target (the backing file is kept)
    IscsiLunDelete {
        /// Target IQN
        target: String,
        /// LUN number
        lun_id: u32,
    },
    /// List the initiators allowed to connect to an iSCSI target
    IscsiAcls {
        /// Target IQN
        target: String,
    },
    /// Allow an initiator (IQN, address, or ALL) to connect to an iSCSI target
    IscsiAclAdd {
        /// Target IQN
        target: String,
        /// Initiator IQN, address or ALL
        initiator: String,
    },
    /// Stop allowing an initiator to connect to an iSCSI target
    IscsiAclDelete {
        /// Target IQN
        target: String,
        /// Initiator exactly as listed by iscsi-acls
        initiator: String,
    },

    // S3
    /// Show S3 gateway status
    S3Status,
    /// List S3 buckets
    S3Buckets,

    // Directory Services - LDAP
    /// Show LDAP directory status
    LdapStatus,
    /// Configure LDAP directory server
    LdapConfigure {
        /// LDAP server URI (e.g., ldap://ldap.example.com)
        #[arg(short, long)]
        uri: String,
        /// Base DN (e.g., dc=example,dc=com)
        #[arg(short, long)]
        base_dn: String,
        /// Bind DN for authentication
        #[arg(long)]
        bind_dn: Option<String>,
        /// Bind password
        #[arg(long)]
        bind_password: Option<String>,
    },
    /// Sync users from LDAP
    LdapSync,
    /// Search LDAP users
    LdapSearchUsers {
        /// Search filter
        #[arg(short, long)]
        filter: String,
    },
    /// Search LDAP groups
    LdapSearchGroups {
        /// Search filter
        #[arg(short, long)]
        filter: String,
    },
    /// Test the connection to an LDAP server (host name, `ldap://host:port` or an address)
    LdapTest {
        /// LDAP server to test
        host: String,
        /// Port (default 389)
        #[arg(long)]
        port: Option<u16>,
    },

    // Directory Services - Kerberos
    /// Show Kerberos status
    KerberosStatus,
    /// Configure Kerberos
    KerberosConfigure {
        /// Default realm
        #[arg(short, long)]
        realm: String,
        /// KDC server
        #[arg(short, long)]
        kdc: String,
        /// Admin server
        #[arg(long)]
        admin_server: Option<String>,
    },
    /// Obtain Kerberos ticket
    KerberosKinit {
        /// Principal name
        #[arg(short, long)]
        principal: String,
        /// Use keytab instead of password
        #[arg(long)]
        keytab: Option<String>,
    },
    /// List Kerberos tickets
    KerberosKlist,
    /// Destroy Kerberos tickets
    KerberosKdestroy,
    /// List keytab entries
    KerberosKeytabList {
        /// Keytab file path
        #[arg(short, long)]
        keytab: Option<String>,
    },
    /// Create keytab entry
    KerberosKeytabCreate {
        /// Principal name
        #[arg(short, long)]
        principal: String,
        /// Keytab file path
        #[arg(short, long)]
        keytab: Option<String>,
    },

    // Directory Services - Active Directory
    /// Show AD join status
    AdStatus,
    /// Join Active Directory domain
    AdJoin {
        /// AD domain (e.g., CORP.EXAMPLE.COM)
        #[arg(short, long)]
        domain: String,
        /// Admin username
        #[arg(short, long)]
        username: String,
        /// Computer OU path (optional)
        #[arg(long)]
        ou: Option<String>,
        /// Register DNS record
        #[arg(long)]
        register_dns: bool,
    },
    /// Leave Active Directory domain
    AdLeave {
        /// Admin username
        #[arg(short, long)]
        username: String,
    },
    /// List AD users
    AdUsers,
    /// List AD groups
    AdGroups,
    /// Show user's AD groups
    AdUserGroups {
        /// Username
        username: String,
    },
    /// Test AD trust relationship
    AdTestTrust,
    /// Ping domain controller
    AdPingDc,
    /// Verify AD join prerequisites
    AdVerifyPrereqs {
        /// AD domain
        #[arg(short, long)]
        domain: String,
    },

}

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// NAS (Network Attached Storage) management
    Nas {
        #[command(subcommand)]
        command: NasCommands,
    },
}

impl crate::commands::Area for Cmd {
    async fn run(self, ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        match self {
            Cmd::Nas { command } => handle_nas_command(command, ctx.api, ctx.output).await,
        }
    }
}


#[derive(Debug, Serialize, Deserialize)]
struct NasHealth {
    status: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct NasShare {
    id: String,
    name: String,
    path: String,
    enabled: bool,
    smb_enabled: bool,
    nfs_enabled: bool,
    afp_enabled: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct NasUser {
    id: String,
    username: String,
    full_name: Option<String>,
    uid: u32,
    enabled: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct NasGroup {
    id: String,
    name: String,
    gid: u32,
}

#[derive(Debug, Serialize, Deserialize)]
struct NasPool {
    id: String,
    name: String,
    pool_type: String,
    health: String,
    total_bytes: u64,
    used_bytes: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct NasSnapshot {
    id: String,
    name: String,
    full_name: String,
    created_at: i64,
}

#[derive(Debug, Serialize, Deserialize)]
struct NasService {
    name: String,
    running: bool,
    enabled: bool,
}

#[derive(Serialize)]
struct CreateShareRequest {
    name: String,
    path: String,
    smb_enabled: bool,
    nfs_enabled: bool,
}

#[derive(Serialize)]
struct CreateUserRequest {
    username: String,
    password: String,
    full_name: Option<String>,
}

#[derive(Serialize)]
struct CreateGroupRequest {
    name: String,
    description: Option<String>,
}

#[derive(Serialize)]
struct CreateSnapshotRequest {
    name: String,
}

pub async fn handle_nas_command(
    command: NasCommands,
    api: &ApiClient,
    output_format: &str,
) -> Result<()> {
    // Try directory commands first
    if handle_directory_command(&command, api, output_format).await? {
        return Ok(());
    }

    match command {
        // Health
        NasCommands::Health => {
            let health: NasHealth = api.get("/api/nas/health").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&health)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&health)?);
            } else {
                println!("NAS Health: {}", health.status);
            }
        }

        // Shares
        NasCommands::ShareList => {
            let shares: Vec<NasShare> = api.get("/api/nas/shares").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&shares)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&shares)?);
            } else {
                println!(
                    "{:<36} {:<20} {:<30} {:<6} {:<5} {:<5} {:<5}",
                    "ID", "NAME", "PATH", "ACTIVE", "SMB", "NFS", "AFP"
                );
                println!("{}", "-".repeat(120));
                for share in shares {
                    println!(
                        "{:<36} {:<20} {:<30} {:<6} {:<5} {:<5} {:<5}",
                        share.id,
                        share.name,
                        share.path,
                        if share.enabled { "yes" } else { "no" },
                        if share.smb_enabled { "yes" } else { "-" },
                        if share.nfs_enabled { "yes" } else { "-" },
                        if share.afp_enabled { "yes" } else { "-" }
                    );
                }
            }
        }

        NasCommands::ShareCreate {
            name,
            path,
            smb,
            nfs,
        } => {
            let request = CreateShareRequest {
                name: name.clone(),
                path,
                smb_enabled: smb,
                nfs_enabled: nfs,
            };
            let share: NasShare = api.post("/api/nas/shares", &request).await?;
            output::print_success(&format!("Share '{}' created (ID: {})", name, share.id));
        }

        NasCommands::ShareDelete { id } => {
            api.delete(&format!("/api/nas/shares/{}", id)).await?;
            output::print_success(&format!("Share {} deleted", id));
        }

        NasCommands::ShareEnable { id } => {
            api.post_empty(&format!("/api/nas/shares/{}/enable", id), &())
                .await?;
            output::print_success(&format!("Share {} enabled", id));
        }

        NasCommands::ShareDisable { id } => {
            api.post_empty(&format!("/api/nas/shares/{}/disable", id), &())
                .await?;
            output::print_success(&format!("Share {} disabled", id));
        }

        // Users
        NasCommands::UserList => {
            let users: Vec<NasUser> = api.get("/api/nas/users").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&users)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&users)?);
            } else {
                println!(
                    "{:<36} {:<20} {:<30} {:<8} {:<8}",
                    "ID", "USERNAME", "FULL NAME", "UID", "ENABLED"
                );
                println!("{}", "-".repeat(100));
                for user in users {
                    println!(
                        "{:<36} {:<20} {:<30} {:<8} {:<8}",
                        user.id,
                        user.username,
                        user.full_name.unwrap_or_default(),
                        user.uid,
                        if user.enabled { "yes" } else { "no" }
                    );
                }
            }
        }

        NasCommands::UserCreate {
            username,
            password,
            full_name,
        } => {
            let request = CreateUserRequest {
                username: username.clone(),
                password,
                full_name,
            };
            let user: NasUser = api.post("/api/nas/users", &request).await?;
            output::print_success(&format!("User '{}' created (ID: {})", username, user.id));
        }

        NasCommands::UserDelete { id } => {
            api.delete(&format!("/api/nas/users/{}", id)).await?;
            output::print_success(&format!("User {} deleted", id));
        }

        NasCommands::UserPassword { id, password } => {
            let body = serde_json::json!({ "password": password });
            api.post_empty(&format!("/api/nas/users/{}/password", id), &body)
                .await?;
            output::print_success("Password updated");
        }

        // Groups
        NasCommands::GroupList => {
            let groups: Vec<NasGroup> = api.get("/api/nas/groups").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&groups)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&groups)?);
            } else {
                println!("{:<36} {:<20} {:<8}", "ID", "NAME", "GID");
                println!("{}", "-".repeat(70));
                for group in groups {
                    println!("{:<36} {:<20} {:<8}", group.id, group.name, group.gid);
                }
            }
        }

        NasCommands::GroupCreate { name, description } => {
            let request = CreateGroupRequest {
                name: name.clone(),
                description,
            };
            let group: NasGroup = api.post("/api/nas/groups", &request).await?;
            output::print_success(&format!("Group '{}' created (ID: {})", name, group.id));
        }

        NasCommands::GroupDelete { id } => {
            api.delete(&format!("/api/nas/groups/{}", id)).await?;
            output::print_success(&format!("Group {} deleted", id));
        }

        // Storage Pools
        NasCommands::PoolList => {
            let pools: Vec<NasPool> = api.get("/api/nas/pools").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&pools)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&pools)?);
            } else {
                println!(
                    "{:<36} {:<15} {:<10} {:<10} {:<12} {:<12}",
                    "ID", "NAME", "TYPE", "HEALTH", "USED", "TOTAL"
                );
                println!("{}", "-".repeat(100));
                for pool in pools {
                    let used = format_size(pool.used_bytes);
                    let total = format_size(pool.total_bytes);
                    println!(
                        "{:<36} {:<15} {:<10} {:<10} {:<12} {:<12}",
                        pool.id, pool.name, pool.pool_type, pool.health, used, total
                    );
                }
            }
        }

        NasCommands::PoolShow { id } => {
            let pool: NasPool = api.get(&format!("/api/nas/pools/{}", id)).await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&pool)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&pool)?);
            } else {
                println!("Pool: {}", pool.name);
                println!("  ID:     {}", pool.id);
                println!("  Type:   {}", pool.pool_type);
                println!("  Health: {}", pool.health);
                println!("  Used:   {}", format_size(pool.used_bytes));
                println!("  Total:  {}", format_size(pool.total_bytes));
            }
        }

        NasCommands::PoolScrub { id } => {
            api.post_empty(&format!("/api/nas/pools/{}/scrub", id), &())
                .await?;
            output::print_success(&format!("Scrub started for pool {}", id));
        }

        // Snapshots
        NasCommands::SnapshotList { dataset_id } => {
            let snapshots: Vec<NasSnapshot> = api
                .get(&format!("/api/nas/datasets/{}/snapshots", dataset_id))
                .await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&snapshots)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&snapshots)?);
            } else {
                println!("{:<36} {:<30} {:<50}", "ID", "NAME", "FULL NAME");
                println!("{}", "-".repeat(120));
                for snap in snapshots {
                    println!("{:<36} {:<30} {:<50}", snap.id, snap.name, snap.full_name);
                }
            }
        }

        NasCommands::SnapshotCreate { dataset_id, name } => {
            let request = CreateSnapshotRequest { name: name.clone() };
            let snap: NasSnapshot = api
                .post(
                    &format!("/api/nas/datasets/{}/snapshots", dataset_id),
                    &request,
                )
                .await?;
            output::print_success(&format!("Snapshot '{}' created (ID: {})", name, snap.id));
        }

        NasCommands::SnapshotDelete { id } => {
            api.delete(&format!("/api/nas/snapshots/{}", id)).await?;
            output::print_success(&format!("Snapshot {} deleted", id));
        }

        NasCommands::SnapshotRollback { id } => {
            api.post_empty(&format!("/api/nas/snapshots/{}/rollback", id), &())
                .await?;
            output::print_success(&format!("Rolled back to snapshot {}", id));
        }

        // Services
        NasCommands::ServiceList => {
            let services: Vec<NasService> = api.get("/api/nas/services").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&services)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&services)?);
            } else {
                println!("{:<20} {:<10} {:<10}", "SERVICE", "RUNNING", "ENABLED");
                println!("{}", "-".repeat(45));
                for svc in services {
                    println!(
                        "{:<20} {:<10} {:<10}",
                        svc.name,
                        if svc.running { "yes" } else { "no" },
                        if svc.enabled { "yes" } else { "no" }
                    );
                }
            }
        }

        NasCommands::ServiceStart { name } => {
            api.post_empty(&format!("/api/nas/services/{}/start", name), &())
                .await?;
            output::print_success(&format!("Service {} started", name));
        }

        NasCommands::ServiceStop { name } => {
            api.post_empty(&format!("/api/nas/services/{}/stop", name), &())
                .await?;
            output::print_success(&format!("Service {} stopped", name));
        }

        NasCommands::ServiceRestart { name } => {
            api.post_empty(&format!("/api/nas/services/{}/restart", name), &())
                .await?;
            output::print_success(&format!("Service {} restarted", name));
        }

        // SMB
        NasCommands::SmbStatus => {
            let connections: Vec<serde_json::Value> = api.get("/api/nas/smb/connections").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&connections)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&connections)?);
            } else {
                println!("SMB Connections: {}", connections.len());
                for conn in connections {
                    if let Some(user) = conn.get("user") {
                        if let Some(share) = conn.get("share") {
                            println!("  {} -> {}", user, share);
                        }
                    }
                }
            }
        }

        // NFS
        NasCommands::NfsClients => {
            let clients: Vec<serde_json::Value> = api.get("/api/nas/nfs/clients").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&clients)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&clients)?);
            } else {
                println!("NFS Clients: {}", clients.len());
                for client in clients {
                    if let Some(ip) = client.get("ip") {
                        println!("  {}", ip);
                    }
                }
            }
        }

        // iSCSI
        NasCommands::IscsiList => {
            let targets: Vec<serde_json::Value> = api.get("/api/nas/iscsi/targets").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&targets)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&targets)?);
            } else {
                println!("{:<36} {:<30} {:<50}", "ID", "NAME", "IQN");
                println!("{}", "-".repeat(120));
                for target in targets {
                    let id = target.get("id").and_then(|v| v.as_str()).unwrap_or("-");
                    let name = target.get("name").and_then(|v| v.as_str()).unwrap_or("-");
                    let iqn = target.get("iqn").and_then(|v| v.as_str()).unwrap_or("-");
                    println!("{:<36} {:<30} {:<50}", id, name, iqn);
                }
            }
        }

        NasCommands::IscsiCreate { name } => {
            let t: serde_json::Value = api
                .post(
                    "/api/nas/iscsi/targets",
                    &serde_json::json!({ "name": name }),
                )
                .await?;
            println!(
                "Created iSCSI target {}",
                t.get("iqn").and_then(|v| v.as_str()).unwrap_or("-")
            );
        }
        NasCommands::IscsiDelete { target } => {
            api.delete(&format!("/api/nas/iscsi/targets/{}", iscsi_enc(&target)))
                .await?;
            println!("Deleted iSCSI target {}", target);
        }
        NasCommands::IscsiLuns { target } => {
            let luns: Vec<serde_json::Value> = api
                .get(&format!(
                    "/api/nas/iscsi/targets/{}/luns",
                    iscsi_enc(&target)
                ))
                .await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&luns)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&luns)?);
            } else {
                println!("{:<6} {:<14} PATH", "LUN", "SIZE (bytes)");
                for l in luns {
                    println!(
                        "{:<6} {:<14} {}",
                        l.get("lun_id").and_then(|v| v.as_u64()).unwrap_or(0),
                        l.get("size_bytes").and_then(|v| v.as_u64()).unwrap_or(0),
                        l.get("path").and_then(|v| v.as_str()).unwrap_or("-")
                    );
                }
            }
        }
        NasCommands::IscsiLunAdd {
            target,
            lun_id,
            path,
        } => {
            let _: serde_json::Value = api
                .post(
                    &format!("/api/nas/iscsi/targets/{}/luns", iscsi_enc(&target)),
                    &serde_json::json!({ "lun_id": lun_id, "path": path }),
                )
                .await?;
            println!("Added LUN {} to {}", lun_id, target);
        }
        NasCommands::IscsiLunDelete { target, lun_id } => {
            api.delete(&format!(
                "/api/nas/iscsi/targets/{}/luns/{}",
                iscsi_enc(&target),
                lun_id
            ))
            .await?;
            println!("Removed LUN {} from {}", lun_id, target);
        }
        NasCommands::IscsiAcls { target } => {
            let acls: Vec<serde_json::Value> = api
                .get(&format!(
                    "/api/nas/iscsi/targets/{}/acls",
                    iscsi_enc(&target)
                ))
                .await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&acls)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&acls)?);
            } else {
                for a in acls {
                    println!(
                        "{}",
                        a.get("initiator_pattern")
                            .and_then(|v| v.as_str())
                            .unwrap_or("-")
                    );
                }
            }
        }
        NasCommands::IscsiAclAdd { target, initiator } => {
            let _: serde_json::Value = api
                .post(
                    &format!("/api/nas/iscsi/targets/{}/acls", iscsi_enc(&target)),
                    &serde_json::json!({ "initiator_pattern": initiator }),
                )
                .await?;
            println!("{} may now connect to {}", initiator, target);
        }
        NasCommands::IscsiAclDelete { target, initiator } => {
            api.delete(&format!(
                "/api/nas/iscsi/targets/{}/acls/{}",
                iscsi_enc(&target),
                iscsi_enc(&initiator)
            ))
            .await?;
            println!("{} removed from the access list of {}", initiator, target);
        }

        // S3
        NasCommands::S3Status => {
            let status: serde_json::Value = api.get("/api/nas/s3/status").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&status)?);
            } else {
                let running = status
                    .get("running")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                println!(
                    "S3 Gateway: {}",
                    if running { "running" } else { "stopped" }
                );
            }
        }

        NasCommands::S3Buckets => {
            let buckets: Vec<serde_json::Value> = api.get("/api/nas/s3/buckets").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&buckets)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&buckets)?);
            } else {
                println!("{:<36} {:<30}", "ID", "NAME");
                println!("{}", "-".repeat(70));
                for bucket in buckets {
                    let id = bucket.get("id").and_then(|v| v.as_str()).unwrap_or("-");
                    let name = bucket.get("name").and_then(|v| v.as_str()).unwrap_or("-");
                    println!("{:<36} {:<30}", id, name);
                }
            }
        }

        // Directory commands are handled by handle_directory_command above
        _ => {
            // Already handled by handle_directory_command
        }
    }

    Ok(())
}

fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    const TB: u64 = GB * 1024;

    if bytes >= TB {
        format!("{:.1} TB", bytes as f64 / TB as f64)
    } else if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

// Directory Service Types

#[derive(Debug, Serialize, Deserialize)]
struct LdapStatusInfo {
    configured: bool,
    connected: bool,
    uri: Option<String>,
    base_dn: Option<String>,
    user_count: u32,
    group_count: u32,
}

#[derive(Debug, Serialize, Deserialize)]
struct LdapUser {
    dn: String,
    uid: String,
    cn: String,
    uid_number: Option<u32>,
    gid_number: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize)]
struct LdapGroup {
    dn: String,
    cn: String,
    gid_number: Option<u32>,
    member_count: u32,
}

#[derive(Debug, Serialize, Deserialize)]
struct KerberosStatusInfo {
    configured: bool,
    default_realm: String,
    keytab_exists: bool,
    active_tickets: u32,
    realms: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct AdStatusInfo {
    joined: bool,
    domain: Option<String>,
    domain_controller: Option<String>,
    winbind_running: bool,
    kerberos_realm: String,
    idmap_backend: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct AdUser {
    username: String,
    uid: u32,
    gid: u32,
    full_name: Option<String>,
    home_directory: String,
    shell: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct AdGroup {
    name: String,
    gid: u32,
    members: Vec<String>,
}

#[derive(Serialize)]
struct LdapConfigRequest {
    uri: String,
    base_dn: String,
    bind_dn: Option<String>,
    bind_password: Option<String>,
}

#[derive(Serialize)]
struct KerberosConfigRequest {
    realm: String,
    kdc: String,
    admin_server: Option<String>,
}

#[derive(Serialize)]
struct AdJoinRequest {
    domain: String,
    username: String,
    password: String,
    computer_ou: Option<String>,
    register_dns: bool,
}

#[derive(Serialize)]
struct AdLeaveRequest {
    username: String,
    password: String,
}

pub async fn handle_directory_command(
    command: &NasCommands,
    api: &ApiClient,
    output_format: &str,
) -> Result<bool> {
    use NasCommands::*;

    match command {
        // LDAP Commands
        LdapStatus => {
            let status: LdapStatusInfo = api.get("/api/nas/directory/ldap/status").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&status)?);
            } else {
                println!("LDAP Directory Status");
                println!(
                    "  Configured: {}",
                    if status.configured { "yes" } else { "no" }
                );
                println!(
                    "  Connected:  {}",
                    if status.connected { "yes" } else { "no" }
                );
                if let Some(uri) = &status.uri {
                    println!("  Server:     {}", uri);
                }
                if let Some(base_dn) = &status.base_dn {
                    println!("  Base DN:    {}", base_dn);
                }
                println!("  Users:      {}", status.user_count);
                println!("  Groups:     {}", status.group_count);
            }
            Ok(true)
        }

        LdapConfigure {
            uri,
            base_dn,
            bind_dn,
            bind_password,
        } => {
            let request = LdapConfigRequest {
                uri: uri.clone(),
                base_dn: base_dn.clone(),
                bind_dn: bind_dn.clone(),
                bind_password: bind_password.clone(),
            };
            api.post_empty("/api/nas/directory/ldap/configure", &request)
                .await?;
            output::print_success("LDAP configured successfully");
            Ok(true)
        }

        LdapSync => {
            let result: serde_json::Value = api
                .post("/api/nas/directory/ldap/sync", &serde_json::json!({}))
                .await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                let created = result.get("created").and_then(|v| v.as_u64()).unwrap_or(0);
                let updated = result.get("updated").and_then(|v| v.as_u64()).unwrap_or(0);
                let deleted = result.get("deleted").and_then(|v| v.as_u64()).unwrap_or(0);
                output::print_success(&format!(
                    "LDAP sync complete: {} created, {} updated, {} deleted",
                    created, updated, deleted
                ));
            }
            Ok(true)
        }

        LdapSearchUsers { filter } => {
            let users: Vec<LdapUser> = api
                .get(&format!(
                    "/api/nas/directory/ldap/users?filter={}",
                    urlencoding::encode(filter)
                ))
                .await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&users)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&users)?);
            } else {
                println!(
                    "{:<20} {:<30} {:<10} {:<10}",
                    "UID", "CN", "UIDNUM", "GIDNUM"
                );
                println!("{}", "-".repeat(75));
                for user in users {
                    println!(
                        "{:<20} {:<30} {:<10} {:<10}",
                        user.uid,
                        user.cn,
                        user.uid_number
                            .map(|n| n.to_string())
                            .unwrap_or("-".to_string()),
                        user.gid_number
                            .map(|n| n.to_string())
                            .unwrap_or("-".to_string())
                    );
                }
            }
            Ok(true)
        }

        LdapSearchGroups { filter } => {
            let groups: Vec<LdapGroup> = api
                .get(&format!(
                    "/api/nas/directory/ldap/groups?filter={}",
                    urlencoding::encode(filter)
                ))
                .await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&groups)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&groups)?);
            } else {
                println!("{:<30} {:<10} {:<10}", "CN", "GID", "MEMBERS");
                println!("{}", "-".repeat(55));
                for group in groups {
                    println!(
                        "{:<30} {:<10} {:<10}",
                        group.cn,
                        group
                            .gid_number
                            .map(|n| n.to_string())
                            .unwrap_or("-".to_string()),
                        group.member_count
                    );
                }
            }
            Ok(true)
        }

        LdapTest { host, port } => {
            let result: serde_json::Value = api
                .post(
                    "/api/nas/directory/ldap/test",
                    &serde_json::json!({ "server": host, "port": port }),
                )
                .await?;
            let success = result
                .get("success")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if success {
                output::print_success("LDAP connection test successful");
            } else {
                let error = result
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Unknown error");
                println!("LDAP connection test failed: {}", error);
            }
            Ok(true)
        }

        // Kerberos Commands
        KerberosStatus => {
            let status: KerberosStatusInfo = api.get("/api/nas/directory/kerberos/status").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&status)?);
            } else {
                println!("Kerberos Status");
                println!(
                    "  Configured:     {}",
                    if status.configured { "yes" } else { "no" }
                );
                println!("  Default Realm:  {}", status.default_realm);
                println!(
                    "  Keytab Exists:  {}",
                    if status.keytab_exists { "yes" } else { "no" }
                );
                println!("  Active Tickets: {}", status.active_tickets);
                if !status.realms.is_empty() {
                    println!("  Realms:         {}", status.realms.join(", "));
                }
            }
            Ok(true)
        }

        KerberosConfigure {
            realm,
            kdc,
            admin_server,
        } => {
            let request = KerberosConfigRequest {
                realm: realm.clone(),
                kdc: kdc.clone(),
                admin_server: admin_server.clone(),
            };
            api.post_empty("/api/nas/directory/kerberos/configure", &request)
                .await?;
            output::print_success(&format!("Kerberos configured for realm {}", realm));
            Ok(true)
        }

        KerberosKinit { principal, keytab } => {
            let body = serde_json::json!({
                "principal": principal,
                "keytab": keytab
            });

            if keytab.is_some() {
                api.post_empty("/api/nas/directory/kerberos/kinit", &body)
                    .await?;
                output::print_success(&format!("Obtained ticket for {} using keytab", principal));
            } else {
                // Need password - prompt user
                print!("Password for {}: ", principal);
                use std::io::Write;
                std::io::stdout().flush()?;
                let password = rpassword::read_password()?;
                let body = serde_json::json!({
                    "principal": principal,
                    "password": password
                });
                api.post_empty("/api/nas/directory/kerberos/kinit", &body)
                    .await?;
                output::print_success(&format!("Obtained ticket for {}", principal));
            }
            Ok(true)
        }

        KerberosKlist => {
            // The server answers `{has_tickets, output}` (the text of `klist`).
            let r: serde_json::Value = api.get("/api/nas/directory/kerberos/klist").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&r)?);
            } else if r["has_tickets"].as_bool() == Some(true) {
                println!("{}", r["output"].as_str().unwrap_or_default().trim_end());
            } else {
                println!("No active Kerberos tickets");
            }
            Ok(true)
        }

        KerberosKdestroy => {
            api.post_empty("/api/nas/directory/kerberos/kdestroy", &())
                .await?;
            output::print_success("Kerberos tickets destroyed");
            Ok(true)
        }

        KerberosKeytabList { keytab } => {
            let url = match keytab {
                Some(kt) => format!(
                    "/api/nas/directory/kerberos/keytab?path={}",
                    urlencoding::encode(kt)
                ),
                None => "/api/nas/directory/kerberos/keytab".to_string(),
            };
            let entries: Vec<String> = api.get(&url).await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&entries)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&entries)?);
            } else {
                println!("Keytab entries:");
                for entry in entries {
                    println!("  {}", entry);
                }
            }
            Ok(true)
        }

        KerberosKeytabCreate { principal, keytab } => {
            // Need password for keytab creation
            print!("Password for {}: ", principal);
            use std::io::Write;
            std::io::stdout().flush()?;
            let password = rpassword::read_password()?;

            let body = serde_json::json!({
                "principal": principal,
                "password": password,
                "keytab": keytab
            });
            api.post_empty("/api/nas/directory/kerberos/keytab", &body)
                .await?;
            output::print_success(&format!("Keytab entry created for {}", principal));
            Ok(true)
        }

        // Active Directory Commands
        AdStatus => {
            let status: AdStatusInfo = api.get("/api/nas/directory/ad/status").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&status)?);
            } else {
                println!("Active Directory Status");
                println!(
                    "  Joined:           {}",
                    if status.joined { "yes" } else { "no" }
                );
                if let Some(domain) = &status.domain {
                    println!("  Domain:           {}", domain);
                }
                if let Some(dc) = &status.domain_controller {
                    println!("  Domain Controller: {}", dc);
                }
                println!(
                    "  Winbind Running:  {}",
                    if status.winbind_running { "yes" } else { "no" }
                );
                println!("  Kerberos Realm:   {}", status.kerberos_realm);
                println!("  ID Map Backend:   {}", status.idmap_backend);
            }
            Ok(true)
        }

        AdJoin {
            domain,
            username,
            ou,
            register_dns,
        } => {
            // Need password for domain join
            print!("Password for {}: ", username);
            use std::io::Write;
            std::io::stdout().flush()?;
            let password = rpassword::read_password()?;

            let request = AdJoinRequest {
                domain: domain.clone(),
                username: username.clone(),
                password,
                computer_ou: ou.clone(),
                register_dns: *register_dns,
            };
            api.post_empty("/api/nas/directory/ad/join", &request)
                .await?;
            output::print_success(&format!("Successfully joined domain {}", domain));
            Ok(true)
        }

        AdLeave { username } => {
            // Need password for domain leave
            print!("Password for {}: ", username);
            use std::io::Write;
            std::io::stdout().flush()?;
            let password = rpassword::read_password()?;

            let request = AdLeaveRequest {
                username: username.clone(),
                password,
            };
            api.post_empty("/api/nas/directory/ad/leave", &request)
                .await?;
            output::print_success("Successfully left Active Directory domain");
            Ok(true)
        }

        AdUsers => {
            let users: Vec<AdUser> = api.get("/api/nas/directory/ad/users").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&users)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&users)?);
            } else {
                println!(
                    "{:<25} {:<8} {:<8} {:<30}",
                    "USERNAME", "UID", "GID", "FULL NAME"
                );
                println!("{}", "-".repeat(75));
                for user in users {
                    println!(
                        "{:<25} {:<8} {:<8} {:<30}",
                        user.username,
                        user.uid,
                        user.gid,
                        user.full_name.unwrap_or_default()
                    );
                }
            }
            Ok(true)
        }

        AdGroups => {
            let groups: Vec<AdGroup> = api.get("/api/nas/directory/ad/groups").await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&groups)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&groups)?);
            } else {
                println!("{:<30} {:<8} {:<10}", "NAME", "GID", "MEMBERS");
                println!("{}", "-".repeat(55));
                for group in groups {
                    println!(
                        "{:<30} {:<8} {:<10}",
                        group.name,
                        group.gid,
                        group.members.len()
                    );
                }
            }
            Ok(true)
        }

        AdUserGroups { username } => {
            let groups: Vec<serde_json::Value> = api
                .get(&format!(
                    "/api/nas/directory/ad/user/{}/groups",
                    urlencoding::encode(username)
                ))
                .await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&groups)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&groups)?);
            } else {
                println!("Groups for {}:", username);
                for group in groups {
                    println!("  {}", group["groups_info"].as_str().unwrap_or("?").trim());
                }
            }
            Ok(true)
        }

        AdTestTrust => {
            let status: serde_json::Value = api
                .post("/api/nas/directory/ad/test-trust", &serde_json::json!({}))
                .await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&status)?);
            } else if status["trust_valid"].as_bool() == Some(true) {
                output::print_success("Trust relationship is healthy");
            } else {
                println!("Warning: Trust relationship may have issues");
            }
            Ok(true)
        }

        AdPingDc => {
            let result: serde_json::Value = api
                .post("/api/nas/directory/ad/ping-dc", &serde_json::json!({}))
                .await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&result)?);
            } else if result["dc_reachable"].as_bool() == Some(true) {
                output::print_success(&format!(
                    "Domain controller answered: {}",
                    result["response"].as_str().unwrap_or("").trim()
                ));
            } else {
                println!("Failed to ping domain controller");
            }
            Ok(true)
        }

        AdVerifyPrereqs { domain } => {
            let prereqs: serde_json::Value = api
                .post(
                    "/api/nas/directory/ad/verify-prereqs",
                    &serde_json::json!({ "domain": domain }),
                )
                .await?;
            if output_format == "json" {
                println!("{}", serde_json::to_string_pretty(&prereqs)?);
            } else if output_format == "yaml" {
                println!("{}", serde_yaml::to_string(&prereqs)?);
            } else {
                println!("AD Join Prerequisites for {}", domain);
                println!();
                print_prereq_status(
                    "DNS Resolution",
                    prereqs["dns_resolution"].as_bool() == Some(true),
                );
                print_prereq_status(
                    "Samba Installed",
                    prereqs["samba_installed"].as_bool() == Some(true),
                );
                println!();
                if prereqs["ready"].as_bool() == Some(true) {
                    output::print_success("All prerequisites met - ready to join domain");
                } else {
                    println!("Warning: prerequisites missing - review before joining");
                }
            }
            Ok(true)
        }

        // Not a directory command
        _ => Ok(false),
    }
}

fn print_prereq_status(name: &str, status: bool) {
    let icon = if status { "✓" } else { "✗" };
    println!(
        "  {} {:<20} {}",
        icon,
        name,
        if status { "OK" } else { "FAILED" }
    );
}

/// Percent-encode one URL path segment (an IQN has `:`, an initiator may have `/`).
fn iscsi_enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

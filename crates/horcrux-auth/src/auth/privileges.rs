//! What each API route requires (privilege + ACL path), and the built-in roles.
//!
//! Every request that gets past authentication is checked against
//! [`requirement`] by `middleware::rbac::rbac_middleware`. The mapping is by
//! resource area (the first path segment after `/api/`), method and action,
//! so a new route inside a known area is covered automatically. A route in an
//! area this file doesn't know falls through to the deny-by-default rule
//! (`Sys.Audit` on `/` to read, `Sys.Modify` on `/` to change anything), which
//! only administrators hold. `tests::every_registered_route_is_mapped` fails CI
//! when a new top-level area appears without an explicit entry here.

use horcrux_common::auth::Privilege;
use horcrux_common::auth::Privilege as P;

/// What a request needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requirement {
    /// No authentication at all (login, health, OIDC callback, ...).
    Public,
    /// Any authenticated user; the handler itself restricts what they see
    /// or change (own sessions, own password, own second factors, tickets).
    Authenticated,
    /// `privilege` on ACL `path`.
    Privilege { privilege: Privilege, path: String },
    /// Collection read: allowed if the user holds `privilege` on `prefix` or
    /// anywhere below it. The response is then filtered item by item.
    AnyBelow {
        privilege: Privilege,
        prefix: String,
    },
    /// The caller acting on their own account (user id or username in the
    /// URL), or anyone holding `privilege` on `path`.
    SelfOr {
        user: String,
        privilege: Privilege,
        path: String,
    },
}

fn need(privilege: Privilege, path: impl Into<String>) -> Requirement {
    Requirement::Privilege {
        privilege,
        path: path.into(),
    }
}

fn read_write(
    method: &str,
    read: Privilege,
    write: Privilege,
    path: impl Into<String>,
) -> Requirement {
    if is_read(method) {
        need(read, path)
    } else {
        need(write, path)
    }
}

fn is_read(method: &str) -> bool {
    matches!(method, "GET" | "HEAD" | "OPTIONS")
}

const POWER_ACTIONS: &[&str] = &[
    "start",
    "stop",
    "shutdown",
    "reboot",
    "reset",
    "pause",
    "resume",
    "suspend",
    "save-state",
    "resume-state",
    // the guest hibernates itself (guest tools), like a save
    "hibernate",
];

/// Areas with an explicit rule below. Kept as a list so the route-coverage
/// test can tell "mapped" from "fell through to the default".
pub const KNOWN_AREAS: &[&str] = &[
    "auth",
    "users",
    "roles",
    "privileges",
    "groups",
    "acl",
    "permissions",
    "access",
    "vms",
    "containers",
    "images",
    "volumes",
    "container-networks",
    "stacks",
    "snapshot-schedules",
    "sandbox",
    "occlumency",
    "domains",
    "snapshot-quotas",
    "clone-jobs",
    "replication",
    "console",
    "migrate",
    "migration",
    "backups",
    "backup-jobs",
    "backup-targets",
    "backup-copies",
    "backup-pulls",
    "backup-peer",
    "backup-storages",
    "cloudinit",
    "templates",
    "audit",
    "access-log",
    "security",
    "storage",
    "ceph",
    "san",
    "pools",
    "tags",
    "search",
    "tree",
    "infra-map",
    "declarative",
    "gpu",
    "tls",
    "vault",
    "observability",
    "webhooks",
    "alerts",
    "notifications",
    "monitoring",
    "metrics",
    "cluster",
    "ha",
    "firewall",
    "cni",
    "network-policies",
    "sdn",
    "network",
    "k8s",
    "nas",
    "ws",
    "health",
    "version",
    "docs",
    "openapi.json",
    "system",
    "nodes",
    "host-agent",
    "tasks",
    "lxc",
    "import",
];

/// The requirement for `method` on `path` (the full request path, e.g.
/// `/api/vms/abc/start`).
pub fn requirement(method: &str, path: &str) -> Requirement {
    let method = method.to_ascii_uppercase();
    let m = method.as_str();
    if path == "/metrics" {
        return need(P::SysAudit, "/");
    }
    let rest = match path.strip_prefix("/api/") {
        Some(r) => r,
        None if path == "/api" => "",
        // Static UI files etc. never reach the protected router.
        None => return Requirement::Public,
    };
    let s: Vec<&str> = rest.split('/').filter(|x| !x.is_empty()).collect();
    let area = s.first().copied().unwrap_or("");
    let arg = |i: usize| s.get(i).copied().unwrap_or("");

    match area {
        "health" | "version" | "docs" | "openapi.json" => Requirement::Public,

        "auth" => match arg(1) {
            "login" | "register" | "tfa" | "oidc" | "realms" | "bootstrap" => Requirement::Public,
            "mfa" => match (arg(2), m) {
                ("policy", "GET") => Requirement::Authenticated,
                ("policy", _) => need(P::UserModify, "/access"),
                ("users", "GET") => need(P::SysAudit, "/access"),
                ("users", _) => need(P::UserModify, "/access/users"),
                _ => Requirement::Authenticated,
            },
            // logout, verify, sessions, password, me, permissions
            _ => Requirement::Authenticated,
        },

        "access" => match arg(1) {
            "realms" => read_write(m, P::SysAudit, P::SysModify, "/access/realms"),
            "acl" => acl_rule(m),
            "roles" => read_write(m, P::SysAudit, P::PermissionsModify, "/"),
            "groups" => read_write(m, P::SysAudit, P::UserModify, "/access/groups"),
            _ => read_write(m, P::SysAudit, P::UserModify, "/access"),
        },
        "roles" => read_write(m, P::SysAudit, P::PermissionsModify, "/"),
        "privileges" => Requirement::Authenticated,
        // Importers from other hypervisors read host paths and reach other
        // hosts over SSH as the service, and create guests: node admins only.
        "import" => need(P::SysModify, "/"),
        "acl" => acl_rule(m),
        "groups" => read_write(m, P::SysAudit, P::UserModify, "/access/groups"),

        "users" | "permissions" => {
            let id = arg(1);
            if id.is_empty() {
                return read_write(m, P::SysAudit, P::UserModify, "/access/users");
            }
            let sub = if area == "permissions" {
                "permissions"
            } else {
                arg(2)
            };
            let (privilege, p) = match (sub, is_read(m)) {
                ("permissions", true) => (P::SysAudit, "/access"),
                // checked by the handler against the ACL path being changed
                ("permissions", false) => return Requirement::Authenticated,
                // own password / API keys / sessions / profile read
                ("password" | "api-keys" | "sessions" | "tfa", _) | ("", true) => {
                    (P::UserModify, "/access/users")
                }
                // enable/disable, edit, delete, group membership: admins only
                _ => {
                    return need(P::UserModify, "/access/users");
                }
            };
            Requirement::SelfOr {
                user: id.to_string(),
                privilege,
                path: p.to_string(),
            }
        }

        "vms" => {
            let id = arg(1);
            if id.is_empty() {
                return if is_read(m) {
                    Requirement::AnyBelow {
                        privilege: P::VmAudit,
                        prefix: "/vms".into(),
                    }
                } else {
                    need(P::VmAllocate, "/vms")
                };
            }
            // OVF/OVA import creates a VM
            if id == "import" {
                return need(P::VmAllocate, "/vms");
            }
            // Raw Incus/LXD instances: listing needs VM.Audit anywhere,
            // adopting one creates a VM record.
            if id == "incus" {
                return if is_read(m) {
                    Requirement::AnyBelow {
                        privilege: P::VmAudit,
                        prefix: "/vms".into(),
                    }
                } else {
                    need(P::VmAllocate, "/vms")
                };
            }
            // What the VM create/edit forms can offer (bridges, ISOs).
            if id == "host-options" {
                return Requirement::AnyBelow {
                    privilege: P::VmAudit,
                    prefix: "/vms".into(),
                };
            }
            // Global VM defaults (default network): read by anyone who can
            // create VMs, changed with Sys.Modify.
            if id == "defaults" {
                return read_write(m, P::VmAudit, P::SysModify, "/nodes");
            }
            // Remote Play node settings (ports, Wake-on-LAN, relay): read by
            // VM auditors, changed with Sys.Modify.
            if id == "remote-play" {
                return if is_read(m) {
                    Requirement::AnyBelow {
                        privilege: P::VmAudit,
                        prefix: "/vms".into(),
                    }
                } else {
                    need(P::SysModify, "/nodes")
                };
            }
            // A VM's Remote Play settings, status, guest setup and LAN card:
            // configuration of that VM.
            if arg(2) == "remote-play" {
                return read_write(m, P::VmAudit, P::VmConfig, format!("/vms/{}", id));
            }
            // Installing the Horcrux guest tools changes software inside
            // the guest: a configuration change, not a console view.
            if arg(2) == "console" && arg(3) == "guest-tools" {
                return read_write(m, P::VmAudit, P::VmConfig, format!("/vms/{}", id));
            }
            // Gaming VM wizard: creating one is VM.Allocate; its game table
            // is readable by VM auditors; its node settings are Sys.Modify.
            if id == "gaming" {
                return match (arg(2), is_read(m)) {
                    ("settings", true) | ("compat", _) => Requirement::AnyBelow {
                        privilege: P::VmAudit,
                        prefix: "/vms".into(),
                    },
                    ("settings", false) => need(P::SysModify, "/nodes"),
                    _ => need(P::VmAllocate, "/vms"),
                };
            }
            guest_action(m, &format!("/vms/{}", id), arg(2))
        }

        "containers" => {
            let id = arg(1);
            match id {
                "" => {
                    if is_read(m) {
                        Requirement::AnyBelow {
                            privilege: P::VmAudit,
                            prefix: "/containers".into(),
                        }
                    } else {
                        need(P::VmAllocate, "/containers")
                    }
                }
                // websocket attach with a ticket minted under VM.Console/VM.Audit
                "ws" => Requirement::Authenticated,
                "events-ticket" => Requirement::AnyBelow {
                    privilege: P::VmAudit,
                    prefix: "/containers".into(),
                },
                // which runtimes work on this node (Create Container form)
                "runtimes" if m == "GET" && arg(2).is_empty() => Requirement::AnyBelow {
                    privilege: P::VmAudit,
                    prefix: "/containers".into(),
                },
                _ => guest_action(m, &format!("/containers/{}", id), arg(2)),
            }
        }
        "images" | "volumes" | "stacks" => read_write(m, P::VmAudit, P::VmAllocate, "/containers"),
        "container-networks" => read_write(m, P::SdnAudit, P::SdnAllocate, "/sdn"),

        "snapshot-schedules" => read_write(m, P::VmAudit, P::VmSnapshot, "/vms"),
        "snapshot-quotas" => read_write(m, P::DatastoreAudit, P::DatastoreAllocate, "/storage"),
        // host role features (policy between domains, net VM): read = Sys.Audit, change = Sys.Modify, on "/"
        "occlumency" => read_write(m, P::SysAudit, P::SysModify, "/"),
        // Occlumency domains: the list and create are VM-wide, templates and the
        // store settings are node administration, one domain is a VM (`/vms/<id>`).
        "domains" => match arg(1) {
            "" if is_read(m) => Requirement::AnyBelow {
                privilege: P::VmAudit,
                prefix: "/vms".into(),
            },
            "" => need(P::VmAllocate, "/vms"),
            "templates" | "settings" if is_read(m) => Requirement::AnyBelow {
                privilege: P::VmAudit,
                prefix: "/vms".into(),
            },
            "templates" | "settings" => need(P::SysModify, "/"),
            // home volume encryption: reading its state is a VM audit; switching it on or off and showing the key
            // are node administration
            id if arg(2) == "home-encryption" && arg(3).is_empty() && is_read(m) => {
                need(P::VmAudit, format!("/vms/{id}"))
            }
            _ if arg(2) == "home-encryption" => need(P::SysModify, "/"),
            id => guest_action(m, &format!("/vms/{id}"), arg(2)),
        },
        "sandbox" if arg(1) == "settings" => need(P::SysModify, "/"),
        "sandbox" => need(P::VmSandbox, "/vms"),
        "clone-jobs" => read_write(m, P::VmAudit, P::VmClone, "/vms"),
        "replication" => read_write(m, P::VmAudit, P::VmMigrate, "/vms"),
        // The peer API is node-to-node only: the handlers accept nothing but
        // a `cluster-migration` service token (403 for every user role).
        "migration" if arg(1) == "peer" => Requirement::Authenticated,
        "migration" => read_write(m, P::VmAudit, P::VmMigrate, "/vms"),
        "cloudinit" => {
            let id = arg(1);
            read_write(m, P::VmAudit, P::VmConfig, format!("/vms/{}", id))
        }
        "templates" => {
            if arg(2) == "clone" {
                need(P::VmAllocate, "/vms")
            } else {
                read_write(m, P::VmAudit, P::VmAllocate, "/vms")
            }
        }

        "console" => match arg(1) {
            // ticket redemption: the ticket was minted under VM.Console
            "ticket" | "ws" => Requirement::Authenticated,
            // resume after a failover/migration: served outside the
            // authenticated router, the signed resume grant is the credential
            "resume" => Requirement::Public,
            // session recordings (C5): screen content of other users'
            // sessions, so node-wide audit rights to read, modify to delete
            "recordings" => read_write(m, P::SysAudit, P::SysModify, "/"),
            // Horcrux Console node settings ([console] in config.toml)
            "settings" => read_write(m, P::SysAudit, P::SysModify, "/"),
            // the node's console relay (WAN access) status
            "relay" => read_write(m, P::SysAudit, P::SysModify, "/"),
            "" => need(P::SysAudit, "/"),
            // The answer to a question the node asked the person at the screen ("may this domain's clipboard/file leave, or
            // come in?"): what leaves is the DOMAIN's data, so only whoever may configure that domain (its owner) may let it:
            // never somebody who merely sees or operates its screen (VM.Console and its sub-rights).
            vm if arg(2) == "hxc" && arg(3) == "asks" => need(P::VmConfig, format!("/vms/{}", vm)),
            vm => need(P::VmConsole, format!("/vms/{}", vm)),
        },
        "migrate" => {
            let vm = arg(1);
            if arg(2) == "status" || is_read(m) {
                need(P::VmAudit, format!("/vms/{}", vm))
            } else {
                need(P::VmMigrate, format!("/vms/{}", vm))
            }
        }

        "backups" => match (arg(1), arg(2), m) {
            ("", _, "GET") => need(P::DatastoreAudit, "/storage"),
            ("", _, _) => need(P::VmBackup, "/vms"),
            ("retention", _, _) => need(P::DatastoreAllocateSpace, "/storage"),
            (_, "restore", _) => need(P::VmAllocate, "/vms"),
            (_, "verify", _) => need(P::DatastoreAudit, "/storage"),
            (_, _, "GET") => need(P::DatastoreAudit, "/storage"),
            _ => need(P::DatastoreAllocateSpace, "/storage"),
        },
        "backup-jobs" => read_write(m, P::SysAudit, P::SysModify, "/"),
        // Offsite targets hold storage credentials: administrators only.
        // Restoring from one creates guests, like a normal restore.
        "backup-targets" => match (arg(2), m) {
            ("restore", _) => need(P::VmAllocate, "/vms"),
            _ => read_write(m, P::SysAudit, P::SysModify, "/"),
        },
        "backup-copies" => read_write(m, P::SysAudit, P::SysModify, "/"),
        // Pull mode: the sources this node pulls backups from (administrators), and the
        // node-to-node read API other nodes pull from (handlers accept only the
        // `cluster-backup-pull` service token: 403 for every user role).
        "backup-pulls" => read_write(m, P::SysAudit, P::SysModify, "/"),
        "backup-peer" => Requirement::Authenticated,
        "backup-storages" => read_write(m, P::DatastoreAudit, P::DatastoreAllocate, "/storage"),

        "audit" | "access-log" => need(P::SysAudit, "/"),
        // Vulnerability scans and the host hardening baseline.
        "security" => read_write(m, P::SysAudit, P::SysModify, "/"),

        // installing / upgrading Ceph runs the package manager as root, and the
        // join material is the cluster's admin keyring: node administrators only
        "ceph" if matches!(arg(1), "install" | "upgrade" | "join-material") && !is_read(m) => {
            need(P::SysModify, "/nodes")
        }
        "ceph" => read_write(m, P::DatastoreAudit, P::DatastoreAllocate, "/storage"),
        // SAN targets, multipath settings, shared VGs, path views: storage
        // administration (discovery also writes iscsiadm node records).
        "san" => read_write(m, P::DatastoreAudit, P::DatastoreAllocate, "/storage"),
        // Inventory views: the handlers show only what the caller may see.
        "tags" | "search" | "tree" => Requirement::Authenticated,
        // Infrastructure map: the graph shows only what the caller may see (like the tree); sources
        // and share keys are node administration. The live view and stats check a share key.
        "infra-map" => match arg(1) {
            "shared" | "stats" => Requirement::Public,
            "sources" | "keys" => read_write(m, P::SysAudit, P::SysModify, "/"),
            _ => Requirement::Authenticated,
        },
        // Resource pools: seeing a pool takes Pool.Audit on it (or anywhere
        // below /pool); creating one Pool.Allocate on /pool; changing one
        // Pool.Allocate on that pool.
        "pools" => match (arg(1), m) {
            ("", "GET") => Requirement::AnyBelow {
                privilege: P::PoolAudit,
                prefix: "/pool".into(),
            },
            ("", _) => need(P::PoolAllocate, "/pool"),
            (id, "GET") => need(P::PoolAudit, format!("/pool/{id}")),
            (id, _) => need(P::PoolAllocate, format!("/pool/{id}")),
        },
        "storage" => match (arg(1), arg(2), arg(3)) {
            ("pools", "", _) => {
                if is_read(m) {
                    Requirement::AnyBelow {
                        privilege: P::DatastoreAudit,
                        prefix: "/storage".into(),
                    }
                } else {
                    need(P::DatastoreAllocate, "/storage")
                }
            }
            ("pools", id, "") => read_write(
                m,
                P::DatastoreAudit,
                P::DatastoreAllocate,
                format!("/storage/{}", id),
            ),
            ("pools", id, _) => read_write(
                m,
                P::DatastoreAudit,
                P::DatastoreAllocateSpace,
                format!("/storage/{}", id),
            ),
            _ => read_write(m, P::DatastoreAudit, P::DatastoreAllocate, "/storage"),
        },

        // LXC host capabilities, and the template store (Proxmox pveam):
        // downloaded templates take space on the node's storage.
        "lxc" => match arg(1) {
            "templates" => read_write(m, P::DatastoreAudit, P::DatastoreAllocateSpace, "/storage"),
            _ => read_write(m, P::SysAudit, P::SysModify, "/nodes"),
        },
        // The node shell is a root shell: always Sys.Modify, even for the
        // WebSocket GET that redeems the ticket.
        "nodes" if arg(1) == "shell" => need(P::SysModify, "/nodes"),
        // Live log stream: the ticket is a POST but only reads the log, so
        // it needs Sys.Audit like the log itself (the upgrade GET too).
        "system" if arg(1) == "logs" && arg(2) == "stream" => need(P::SysAudit, "/nodes"),
        // Maintenance of one cluster member (`/api/nodes/<node>/maintenance`
        // and its `/plan`): Sys.Audit / Sys.Modify on that node.
        "nodes"
            if arg(2) == "maintenance"
                && !matches!(arg(1), "" | "maintenance" | "guest-power" | "shell") =>
        {
            read_write(m, P::SysAudit, P::SysModify, format!("/nodes/{}", arg(1)))
        }
        "gpu" | "system" | "nodes" | "host-agent" => {
            read_write(m, P::SysAudit, P::SysModify, "/nodes")
        }
        "tls" => match arg(1) {
            // the node's CA certificate: public, needed before logging in
            "ca.pem" => Requirement::Public,
            // reads arbitrary certificate files: admin only
            "certificate" if arg(2) == "info" => need(P::SysModify, "/system"),
            _ => read_write(m, P::SysAudit, P::SysModify, "/system"),
        },
        "vault" => need(P::SysModify, "/system"),
        // metrics queries are POSTed but only read
        "metrics" => need(P::SysAudit, "/"),
        "observability" | "webhooks" | "alerts" | "notifications" => {
            read_write(m, P::SysAudit, P::SysModify, "/")
        }
        "monitoring" => match (arg(1), arg(2)) {
            ("vms", "") => Requirement::AnyBelow {
                privilege: P::VmAudit,
                prefix: "/vms".into(),
            },
            ("vms", id) => need(P::VmAudit, format!("/vms/{}", id)),
            ("containers", "") => Requirement::AnyBelow {
                privilege: P::VmAudit,
                prefix: "/containers".into(),
            },
            ("containers", id) => need(P::VmAudit, format!("/containers/{}", id)),
            ("storage", _) => Requirement::AnyBelow {
                privilege: P::DatastoreAudit,
                prefix: "/storage".into(),
            },
            // user-defined dashboards: shared, editing them changes what
            // every operator sees
            ("dashboards", _) => read_write(m, P::SysAudit, P::SysModify, "/"),
            _ => need(P::SysAudit, "/nodes"),
        },
        "cluster" => match arg(1) {
            "find-node" => need(P::SysAudit, "/cluster"),
            _ => read_write(m, P::SysAudit, P::SysModify, "/cluster"),
        },
        "ha" => read_write(m, P::SysAudit, P::SysModify, "/cluster"),
        // Whole-node desired state: plan/export only read, apply changes
        // pools, networks and VMs, so it needs node-wide rights.
        "declarative" => match (arg(1), m) {
            ("plan", "POST") => need(P::SysAudit, "/"),
            ("apply", "POST") => need(P::SysModify, "/"),
            _ => read_write(m, P::SysAudit, P::SysModify, "/"),
        },
        // The node's own management link (bond / VLAN carrying its address):
        // changing it can cut the node off, so it needs node-wide rights.
        "network" if arg(1) == "management" => read_write(m, P::SysAudit, P::SysModify, "/nodes"),
        "firewall" | "cni" | "network-policies" | "sdn" | "network" => {
            if arg(1) == "check" {
                need(P::SdnAudit, "/sdn")
            } else {
                read_write(m, P::SdnAudit, P::SdnAllocate, "/sdn")
            }
        }
        "k8s" => {
            // secrets and configmaps can hold credentials
            if s.contains(&"secrets") {
                need(P::SysModify, "/k8s")
            } else {
                read_write(m, P::SysAudit, P::SysModify, "/k8s")
            }
        }
        "nas" => {
            // reading object data out of the S3 gateway is not an audit
            if arg(1) == "s3" && s.contains(&"download") {
                need(P::SysModify, "/nas")
            } else {
                read_write(m, P::SysAudit, P::SysModify, "/nas")
            }
        }
        // The API WebSocket carries two things: broadcast event topics
        // (node/VM/cluster events, need Sys.Audit on "/": checked by the
        // handler when the client subscribes) and Horcrux Console signalling
        // (gated by console tickets minted under VM.Console). A console-only
        // user must be able to open it for the second.
        "ws" => Requirement::Authenticated,
        // task logs can carry package/service output
        "tasks" => read_write(m, P::SysAudit, P::SysModify, "/nodes"),

        // Unknown area: deny by default (administrators only).
        _ => read_write(m, P::SysAudit, P::SysModify, "/"),
    }
}

/// ACL edits need `Permissions.Modify` on the ACL's own path (as in PVE);
/// the handler checks that against the path in the request body.
fn acl_rule(m: &str) -> Requirement {
    if is_read(m) {
        need(P::SysAudit, "/access")
    } else {
        Requirement::Authenticated
    }
}

/// VM / container sub-resources.
fn guest_action(m: &str, base: &str, action: &str) -> Requirement {
    if action.is_empty() {
        return match m {
            "GET" | "HEAD" => need(P::VmAudit, base),
            "DELETE" => need(P::VmAllocate, base),
            _ => need(P::VmConfig, base),
        };
    }
    if POWER_ACTIONS.contains(&action) {
        return need(P::VmPowerMgmt, base);
    }
    match action {
        "snapshots" => read_write(m, P::VmAudit, P::VmSnapshot, base),
        "clone" | "clone-cross-node" => need(P::VmClone, base),
        "migrate" => read_write(m, P::VmAudit, P::VmMigrate, base),
        // console-ticket: a container's interactive system console;
        // guest-exec runs a program in the guest through its agent: as
        // powerful as the console, so it takes the same privilege.
        "console" | "vnc" | "spice" | "serial" | "exec" | "exec-ticket" | "console-ticket"
        | "terminal" | "guest-exec" => need(P::VmConsole, base),
        "logs" | "logs-ticket" | "status" | "stats" | "metrics" | "rrd" => need(P::VmAudit, base),
        "backup" | "backups" => read_write(m, P::VmAudit, P::VmBackup, base),
        _ => read_write(m, P::VmAudit, P::VmConfig, base),
    }
}

/// Built-in roles: (name, description, privileges). Recreated on every start
/// so a new release's privilege lists take effect; they can't be edited.
pub fn builtin_roles() -> Vec<(&'static str, &'static str, Vec<Privilege>)> {
    vec![
        (
            "Administrator",
            "Full access to everything",
            Privilege::ALL.to_vec(),
        ),
        (
            "NoAccess",
            "No privileges (use to revoke access below a grant)",
            vec![],
        ),
        (
            "Auditor",
            "Read-only access to everything",
            vec![
                P::VmAudit,
                P::DatastoreAudit,
                P::PoolAudit,
                P::SysAudit,
                P::SdnAudit,
            ],
        ),
        (
            "VMAdmin",
            "Full control of VMs and containers",
            vec![
                P::VmAudit,
                P::VmConsole,
                P::VmConsoleInput,
                P::VmConsoleClipboard,
                P::VmConsoleAudioMic,
                P::VmConsoleFiles,
                P::VmConsoleUsb,
                P::VmConfig,
                P::VmPowerMgmt,
                P::VmAllocate,
                P::VmMigrate,
                P::VmSnapshot,
                P::VmBackup,
                P::VmClone,
            ],
        ),
        (
            "VMUser",
            "View, console, power and back up VMs and containers",
            vec![
                P::VmAudit,
                P::VmConsole,
                P::VmConsoleInput,
                P::VmConsoleClipboard,
                P::VmConsoleAudioMic,
                P::VmConsoleFiles,
                P::VmConsoleUsb,
                P::VmPowerMgmt,
                P::VmBackup,
            ],
        ),
        (
            "DatastoreAdmin",
            "Manage storage pools and their contents",
            vec![
                P::DatastoreAudit,
                P::DatastoreAllocate,
                P::DatastoreAllocateSpace,
            ],
        ),
        (
            "DatastoreUser",
            "Allocate space on storage pools",
            vec![P::DatastoreAudit, P::DatastoreAllocateSpace],
        ),
        (
            "UserAdmin",
            "Manage user accounts and groups (not permissions)",
            vec![P::UserModify, P::SysAudit],
        ),
        (
            "SysAdmin",
            "Manage host and cluster settings",
            vec![P::SysAudit, P::SysModify, P::SysConsole],
        ),
        (
            "SDNAdmin",
            "Manage networks and firewall",
            vec![P::SdnAudit, P::SdnAllocate],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn priv_of(r: Requirement) -> (Privilege, String) {
        match r {
            Requirement::Privilege { privilege, path } => (privilege, path),
            other => panic!("expected a privilege requirement, got {:?}", other),
        }
    }

    #[test]
    fn guest_hibernate_is_a_power_action() {
        assert_eq!(
            priv_of(requirement("POST", "/api/vms/g1/hibernate")),
            (P::VmPowerMgmt, "/vms/g1".into())
        );
        assert_eq!(
            priv_of(requirement("GET", "/api/vms/g1/hibernate-status")),
            (P::VmAudit, "/vms/g1".into())
        );
    }

    /// The iSCSI target routes sit under the NAS area: reading needs Sys.Audit, every change Sys.Modify
    /// (the LUN and ACL deletes are nested under their target, so the area rule covers them).
    #[test]
    fn iscsi_target_routes_map_to_nas_privileges() {
        let iqn = "iqn.2026-12.com.horcrux%3Abackups";
        for p in [
            "/api/nas/iscsi/targets".to_string(),
            format!("/api/nas/iscsi/targets/{iqn}/luns"),
            format!("/api/nas/iscsi/targets/{iqn}/acls"),
        ] {
            assert_eq!(
                priv_of(requirement("GET", &p)),
                (P::SysAudit, "/nas".into()),
                "GET {p}"
            );
        }
        for (m, p) in [
            ("POST", "/api/nas/iscsi/targets".to_string()),
            ("DELETE", format!("/api/nas/iscsi/targets/{iqn}")),
            ("POST", format!("/api/nas/iscsi/targets/{iqn}/luns")),
            ("DELETE", format!("/api/nas/iscsi/targets/{iqn}/luns/1")),
            ("POST", format!("/api/nas/iscsi/targets/{iqn}/acls")),
            ("DELETE", format!("/api/nas/iscsi/targets/{iqn}/acls/ALL")),
        ] {
            assert_eq!(
                priv_of(requirement(m, &p)),
                (P::SysModify, "/nas".into()),
                "{m} {p}"
            );
        }
    }

    #[test]
    fn san_routes_map_to_storage_privileges() {
        for p in [
            "/api/san/settings",
            "/api/san/targets",
            "/api/san/targets/a1",
            "/api/san/status",
            "/api/san/paths",
            "/api/san/nodes/n2/paths",
            "/api/san/lvm",
        ] {
            assert_eq!(
                priv_of(requirement("GET", p)),
                (P::DatastoreAudit, "/storage".into()),
                "GET {p}"
            );
        }
        for (m, p) in [
            ("PUT", "/api/san/settings"),
            ("POST", "/api/san/targets"),
            ("PUT", "/api/san/targets/a1"),
            ("DELETE", "/api/san/targets/a1"),
            ("POST", "/api/san/discover"),
            ("POST", "/api/san/apply"),
            ("POST", "/api/san/lvm"),
            ("DELETE", "/api/san/lvm/x"),
        ] {
            assert_eq!(
                priv_of(requirement(m, p)),
                (P::DatastoreAllocate, "/storage".into()),
                "{m} {p}"
            );
        }
    }

    #[test]
    fn ceph_install_and_kernel_line_routes_map_to_privileges() {
        for (m, p) in [
            ("POST", "/api/ceph/install"),
            ("POST", "/api/ceph/upgrade"),
            ("POST", "/api/ceph/join-material"),
            ("PUT", "/api/system/kernel-line"),
            ("POST", "/api/system/kernel-line/apply"),
        ] {
            assert_eq!(
                priv_of(requirement(m, p)),
                (P::SysModify, "/nodes".into()),
                "{m} {p}"
            );
        }
        assert_eq!(
            priv_of(requirement("GET", "/api/ceph/releases")),
            (P::DatastoreAudit, "/storage".into())
        );
        assert_eq!(
            priv_of(requirement("GET", "/api/ceph/upgrade")),
            (P::DatastoreAudit, "/storage".into())
        );
        assert_eq!(
            priv_of(requirement("POST", "/api/ceph/pools")),
            (P::DatastoreAllocate, "/storage".into())
        );
        for p in [
            "/api/system/kernel-line",
            "/api/system/versions",
            "/api/system/version",
        ] {
            assert_eq!(
                priv_of(requirement("GET", p)),
                (P::SysAudit, "/nodes".into()),
                "{p}"
            );
        }
    }

    #[test]
    fn update_policy_routes_need_admin_to_change_and_audit_to_read() {
        assert_eq!(
            priv_of(requirement("PUT", "/api/system/updates/policy")),
            (P::SysModify, "/nodes".into())
        );
        for p in ["/api/system/updates/policy", "/api/system/updates/status"] {
            assert_eq!(
                priv_of(requirement("GET", p)),
                (P::SysAudit, "/nodes".into()),
                "{p}"
            );
        }
    }

    #[test]
    fn per_node_maintenance_routes_map_to_that_node() {
        for (m, p, want, path) in [
            ("GET", "/api/nodes/nb/maintenance", P::SysAudit, "/nodes/nb"),
            (
                "POST",
                "/api/nodes/nb/maintenance",
                P::SysModify,
                "/nodes/nb",
            ),
            (
                "GET",
                "/api/nodes/nb/maintenance/plan",
                P::SysAudit,
                "/nodes/nb",
            ),
            // the local node's own routes keep their node-wide rule
            ("POST", "/api/nodes/maintenance", P::SysModify, "/nodes"),
            ("GET", "/api/nodes/maintenance/plan", P::SysAudit, "/nodes"),
            ("GET", "/api/cluster/maintenance", P::SysAudit, "/cluster"),
            ("PUT", "/api/cluster/maintenance", P::SysModify, "/cluster"),
        ] {
            assert_eq!(priv_of(requirement(m, p)), (want, path.into()), "{m} {p}");
        }
    }

    #[test]
    fn remote_play_routes_map_to_privileges() {
        assert_eq!(
            priv_of(requirement("PUT", "/api/vms/remote-play/settings")),
            (P::SysModify, "/nodes".into())
        );
        assert!(matches!(
            requirement("GET", "/api/vms/remote-play/settings"),
            Requirement::AnyBelow {
                privilege: P::VmAudit,
                ..
            }
        ));
        for (m, p, want) in [
            ("GET", "/api/vms/g1/remote-play", P::VmAudit),
            ("GET", "/api/vms/g1/remote-play/status", P::VmAudit),
            ("PUT", "/api/vms/g1/remote-play", P::VmConfig),
            ("POST", "/api/vms/g1/remote-play/guest-setup", P::VmConfig),
            ("POST", "/api/vms/g1/remote-play/lan-nic", P::VmConfig),
        ] {
            assert_eq!(
                priv_of(requirement(m, p)),
                (want, "/vms/g1".into()),
                "{m} {p}"
            );
        }
    }

    #[test]
    fn system_role_is_a_read_only_audit_route() {
        assert_eq!(
            priv_of(requirement("GET", "/api/system/role")),
            (P::SysAudit, "/nodes".into())
        );
        assert_eq!(
            priv_of(requirement("PUT", "/api/system/role")),
            (P::SysModify, "/nodes".into())
        );
    }

    #[test]
    fn domain_home_encryption_state_is_audit_and_everything_else_is_node_administration() {
        assert_eq!(
            priv_of(requirement(
                "GET",
                "/api/domains/dom0123456789/home-encryption"
            )),
            (P::VmAudit, "/vms/dom0123456789".into())
        );
        for (m, p) in [
            ("POST", "/api/domains/dom0123456789/home-encryption"),
            ("POST", "/api/domains/dom0123456789/home-encryption/disable"),
            ("GET", "/api/domains/dom0123456789/home-encryption/key"),
        ] {
            assert_eq!(
                priv_of(requirement(m, p)),
                (P::SysModify, "/".into()),
                "{m} {p}"
            );
        }
    }

    #[test]
    fn role_migrate_reads_are_audit_and_starting_or_going_back_is_modify() {
        for p in [
            "/api/system/role/migrate",
            "/api/system/role/migrate/progress",
        ] {
            assert_eq!(
                priv_of(requirement("GET", p)),
                (P::SysAudit, "/nodes".into()),
                "{p}"
            );
        }
        for p in [
            "/api/system/role/migrate/start",
            "/api/system/role/migrate/back",
        ] {
            assert_eq!(
                priv_of(requirement("POST", p)),
                (P::SysModify, "/nodes".into()),
                "{p}"
            );
        }
    }

    #[test]
    fn system_log_routes_map_to_privileges() {
        for (m, p, want) in [
            ("GET", "/api/system/logs", P::SysAudit),
            ("GET", "/api/system/logs/boots", P::SysAudit),
            ("GET", "/api/system/logs/units", P::SysAudit),
            ("GET", "/api/system/logs/info", P::SysAudit),
            ("GET", "/api/system/logs/settings", P::SysAudit),
            ("GET", "/api/system/logs/export", P::SysAudit),
            // the ticket is minted with POST but only reads: Sys.Audit
            ("POST", "/api/system/logs/stream/ticket", P::SysAudit),
            ("GET", "/api/system/logs/stream/ws/abc", P::SysAudit),
            // changing or clearing needs Sys.Modify
            ("PUT", "/api/system/logs/settings", P::SysModify),
            ("DELETE", "/api/system/logs", P::SysModify),
        ] {
            assert_eq!(
                priv_of(requirement(m, p)),
                (want, "/nodes".into()),
                "{m} {p}"
            );
        }
    }

    #[test]
    fn management_link_needs_node_rights() {
        assert_eq!(
            priv_of(requirement("GET", "/api/network/management")),
            (P::SysAudit, "/nodes".into())
        );
        assert_eq!(
            priv_of(requirement("PUT", "/api/network/management")),
            (P::SysModify, "/nodes".into())
        );
        // host bridges keep their SDN rights
        assert_eq!(
            priv_of(requirement("POST", "/api/network/bridges")),
            (P::SdnAllocate, "/sdn".into())
        );
    }

    #[test]
    fn gaming_wizard_routes_map_to_privileges() {
        assert_eq!(
            priv_of(requirement("POST", "/api/vms/gaming")),
            (P::VmAllocate, "/vms".into())
        );
        assert_eq!(
            priv_of(requirement("PUT", "/api/vms/gaming/settings")),
            (P::SysModify, "/nodes".into())
        );
        for path in ["/api/vms/gaming/settings", "/api/vms/gaming/compat"] {
            assert!(matches!(
                requirement("GET", path),
                Requirement::AnyBelow {
                    privilege: P::VmAudit,
                    ..
                }
            ));
        }
    }

    #[test]
    fn vm_actions_map_to_pve_privileges() {
        // the API WebSocket: open to any authenticated user (console
        // signalling); its event topics are gated in the handler
        assert!(matches!(
            requirement("GET", "/api/ws"),
            Requirement::Authenticated
        ));
        assert_eq!(
            priv_of(requirement("POST", "/api/vms/abc/guest-exec")),
            (P::VmConsole, "/vms/abc".into()),
            "running a command in a guest is console-equivalent"
        );
        assert_eq!(
            priv_of(requirement("POST", "/api/vms/abc/reset")),
            (P::VmPowerMgmt, "/vms/abc".into())
        );
        assert_eq!(
            priv_of(requirement("POST", "/api/vms/abc/start")),
            (P::VmPowerMgmt, "/vms/abc".into())
        );
        assert_eq!(
            priv_of(requirement("DELETE", "/api/vms/abc")),
            (P::VmAllocate, "/vms/abc".into())
        );
        assert_eq!(
            priv_of(requirement("POST", "/api/vms/abc/snapshots")),
            (P::VmSnapshot, "/vms/abc".into())
        );
        assert_eq!(
            priv_of(requirement("GET", "/api/vms/abc/snapshots")),
            (P::VmAudit, "/vms/abc".into())
        );
        // TPM state: reading is audit, replacing/importing/resetting is VM config
        assert_eq!(
            priv_of(requirement("GET", "/api/vms/abc/tpm")),
            (P::VmAudit, "/vms/abc".into())
        );
        for p in ["/api/vms/abc/tpm/reset", "/api/vms/abc/tpm/import-state"] {
            assert_eq!(
                priv_of(requirement("POST", p)),
                (P::VmConfig, "/vms/abc".into()),
                "{p}"
            );
        }
        // importers from other hypervisors read host paths / reach other
        // hosts as the service: node administrators only
        for p in [
            "/api/import/proxmox/plan",
            "/api/import/proxmox",
            "/api/import/proxmox/status",
            "/api/import/proxmox/jobs",
        ] {
            assert_eq!(
                priv_of(requirement("POST", p)),
                (P::SysModify, "/".into()),
                "{p}"
            );
        }
        assert_eq!(
            priv_of(requirement("POST", "/api/console/abc/vnc")),
            (P::VmConsole, "/vms/abc".into())
        );
        assert_eq!(
            priv_of(requirement("POST", "/api/console/abc/spice")),
            (P::VmConsole, "/vms/abc".into())
        );
        // Installing the guest tools is a configuration change.
        assert_eq!(
            priv_of(requirement(
                "POST",
                "/api/vms/v1/console/guest-tools/install"
            )),
            (P::VmConfig, "/vms/v1".into())
        );
        assert_eq!(
            priv_of(requirement("GET", "/api/vms/v1/console/guest-tools")),
            (P::VmAudit, "/vms/v1".into())
        );
        // A container's system console is a console, not a config change.
        assert_eq!(
            priv_of(requirement("POST", "/api/containers/ct1/console-ticket")),
            (P::VmConsole, "/containers/ct1".into())
        );
        assert_eq!(
            priv_of(requirement("POST", "/api/vms")),
            (P::VmAllocate, "/vms".into())
        );
        assert!(matches!(
            requirement("GET", "/api/vms"),
            Requirement::AnyBelow {
                privilege: P::VmAudit,
                ..
            }
        ));
        // Anyone who may see some container may ask which runtimes work
        // (the Create Container form); a container named "runtimes" keeps
        // its own write rules.
        assert!(matches!(
            requirement("GET", "/api/containers/runtimes"),
            Requirement::AnyBelow {
                privilege: P::VmAudit,
                ..
            }
        ));
        assert_eq!(
            priv_of(requirement("DELETE", "/api/containers/runtimes")),
            (P::VmAllocate, "/containers/runtimes".into())
        );
        assert_eq!(
            priv_of(requirement("GET", "/api/console/relay")),
            (P::SysAudit, "/".into())
        );
    }

    #[test]
    fn self_service_routes() {
        assert_eq!(
            requirement("POST", "/api/auth/logout"),
            Requirement::Authenticated
        );
        assert_eq!(
            requirement("GET", "/api/auth/mfa/status"),
            Requirement::Authenticated
        );
        for m in ["GET", "PUT"] {
            assert_eq!(
                requirement(m, "/api/auth/me/prefs"),
                Requirement::Authenticated
            );
        }
        assert_eq!(requirement("POST", "/api/auth/login"), Requirement::Public);
        // the product version (shown in the footer and on the login page) is readable before signing in
        assert_eq!(requirement("GET", "/api/version"), Requirement::Public);
        assert!(matches!(
            requirement("POST", "/api/users/bob/api-keys"),
            Requirement::SelfOr { .. }
        ));
        assert!(matches!(
            requirement("POST", "/api/users/bob/password"),
            Requirement::SelfOr { .. }
        ));
        // toggling or deleting an account is never self-service
        assert_eq!(
            priv_of(requirement("POST", "/api/users/bob/toggle")),
            (P::UserModify, "/access/users".into())
        );
        assert_eq!(
            priv_of(requirement("DELETE", "/api/users/bob")),
            (P::UserModify, "/access/users".into())
        );
    }

    #[test]
    fn secrets_need_modify_even_to_read() {
        assert_eq!(
            priv_of(requirement("GET", "/api/vault/secret/x")).0,
            P::SysModify
        );
        assert_eq!(
            priv_of(requirement(
                "GET",
                "/api/k8s/clusters/c/namespaces/n/secrets"
            ))
            .0,
            P::SysModify
        );
        assert_eq!(
            priv_of(requirement("GET", "/api/tls/certificate/info/etc")).0,
            P::SysModify
        );
    }

    #[test]
    fn unknown_area_is_admin_only() {
        assert_eq!(
            priv_of(requirement("GET", "/api/brand-new")),
            (P::SysAudit, "/".into())
        );
        assert_eq!(
            priv_of(requirement("POST", "/api/brand-new/x")),
            (P::SysModify, "/".into())
        );
    }

    #[test]
    fn incus_instances_need_vm_audit_to_list_and_vm_allocate_to_adopt() {
        assert!(matches!(
            requirement("GET", "/api/vms/incus"),
            Requirement::AnyBelow {
                privilege: P::VmAudit,
                ..
            }
        ));
        assert_eq!(
            priv_of(requirement("POST", "/api/vms/incus/adopt")),
            (P::VmAllocate, "/vms".into())
        );
    }

    /// Every `.route("/api/<area>/...")` registered in the server sources must
    /// belong to an area with an explicit rule above. If this fails after you
    /// added routes: add the area to `KNOWN_AREAS` and give it a rule in
    /// `requirement()` (which privilege on which ACL path), instead of letting
    /// it fall through to the administrators-only default.
    /// Routes outside /api that the router serves without a session (docs/design/infra-map.md).
    const NON_API_PUBLIC: &[&str] = &[
        "/map/live",
        "/ui-map/map.js",
        "/ui-map/map.css",
        "/ui-kit/kit.css",
    ];

    #[test]
    fn every_registered_route_is_mapped() {
        // The router and handlers live in horcrux-api: src/app/ (formerly
        // main.rs) and the src/api/ route modules.
        let src_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../horcrux-api/src");
        let mut files = Vec::new();
        let mut dirs = vec![src_dir.join("app"), src_dir.join("api")];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    files.push(p);
                }
            }
        }
        let re = regex::Regex::new(r#"\.route\(\s*"(/[^"]*)""#).unwrap();
        let mut unmapped = Vec::new();
        let mut count = 0;
        for f in files {
            let Ok(text) = std::fs::read_to_string(&f) else {
                continue;
            };
            for cap in re.captures_iter(&text) {
                count += 1;
                let path = &cap[1];
                if path == "/metrics" {
                    continue;
                }
                // non-API pages served by the router itself (the read-only map live view and the
                // shared map component): public by design, the handlers check a share key
                if NON_API_PUBLIC.contains(&path) {
                    assert_eq!(requirement("GET", path), Requirement::Public, "{path}");
                    continue;
                }
                let area = path
                    .strip_prefix("/api/")
                    .and_then(|r| r.split('/').next())
                    .unwrap_or("");
                if !KNOWN_AREAS.contains(&area) {
                    unmapped.push(format!("{} ({})", path, f.display()));
                }
            }
        }
        assert!(
            count > 100,
            "found only {} routes - did the route layout change?",
            count
        );
        assert!(
            unmapped.is_empty(),
            "routes in areas with no RBAC rule (add them to auth/privileges.rs): {:#?}",
            unmapped
        );
    }

    #[test]
    fn builtin_roles_are_sane() {
        let roles = builtin_roles();
        let admin = roles.iter().find(|r| r.0 == "Administrator").unwrap();
        assert_eq!(admin.2.len(), Privilege::ALL.len());
        let user_admin = roles.iter().find(|r| r.0 == "UserAdmin").unwrap();
        // granting permissions is effectively root: not part of UserAdmin
        assert!(!user_admin.2.contains(&P::PermissionsModify));
    }
}

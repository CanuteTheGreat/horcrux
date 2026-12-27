//! `horcrux role migrate check`: read-only, changes nothing, answers in plain words
//! (1) can this machine do it, (2) what will be different, (3) what will not work afterwards (each PCI, USB, GPU passthrough,
//! bridge, container, storage, cluster membership), (4) how long guests are down, (5) how much space is needed.

use super::inventory::{GuestKind, Inventory};
use crate::plan::{verdict_of, Verdict};
use crate::preflight::{self, Check, Options, Status};
use crate::probe::Probe;
use crate::role::RoleConfig;
use serde::{Deserialize, Serialize};

pub const REPORT_SCHEMA: u32 = 2;

/// The host hardening step (strict kernel, the host's network card to the network VM) comes with the network VM lane. Until it
/// is in, `migrate start` adopts and labels the guests and leaves the host exactly as it is: the report says so, and keeps what
/// only the hardening step would break apart (`Item::later`) so that nothing is promised that this version does not do.
pub const HARDENING_AVAILABLE: bool = false;

pub fn hardening_only(id: &str) -> bool {
    id.starts_with("iommu")
        || id.starts_with("device")
        || id.starts_with("tpm")
        || matches!(
            id,
            "boot.secureboot"
                | "boot.uefi"
                | "kernel.config"
                | "net.self_cut"
                | "conflicts.host_ports"
                | "disk.encryption"
        )
}

/// Time constants behind the downtime estimate. They are estimates, not measurements of the machine; the report says so.
pub const STOP_SECS: u64 = 30;
pub const BOOT_SECS: u64 = 60;
pub const HOST_REBOOT_SECS: u64 = 240;
/// Packages of the role set, kernel and initramfs staged in a new boot environment (generous).
pub const STAGE_BYTES: u64 = 3 << 30;
/// The network VM image and its overlay.
pub const NETVM_BYTES: u64 = 1 << 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// pci | usb | gpu | bridge | container | storage | cluster | guest | host
    pub area: String,
    pub what: String,
    pub why: String,
    pub fix: String,
    /// true: the migration cannot go ahead on this machine until it is fixed.
    pub blocks: bool,
    /// Only the host hardening step (network card to the network VM, strict kernel) would break this; it does not happen in this version.
    #[serde(default)]
    pub later: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hardening {
    pub available: bool,
    /// What the machine would say to the hardening step (GO / GO-WITH-WARNINGS / NO-GO).
    pub verdict: Verdict,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestPlan {
    pub id: String,
    pub name: String,
    /// `domain` (label chosen by the owner, default untrusted) or `server-workload` (stays on a server node).
    pub becomes: String,
    pub default_label: String,
    pub down_secs_est: u64,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Space {
    pub need_bytes: u64,
    pub have_bytes: Option<u64>,
    pub parts: Vec<(String, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateReport {
    pub schema_version: u32,
    /// For what `migrate start` does in this version (adopt the guests).
    pub verdict: Verdict,
    pub hardening: Hardening,
    /// One sentence for the owner.
    pub headline: String,
    pub can_do: Vec<String>,
    pub will_change: Vec<String>,
    pub will_not_work: Vec<Item>,
    pub guests: Vec<GuestPlan>,
    pub downtime: Vec<String>,
    pub downtime_basis: String,
    pub space: Space,
    pub preflight: Vec<Check>,
    /// What stays exactly as it is.
    pub stays: Vec<String>,
}

fn is_gpu(class: u32) -> bool {
    class >> 16 == 0x03
}
fn is_net(class: u32) -> bool {
    class >> 16 == 0x02
}

pub fn run(p: &Probe, inv: &Inventory, cfg: &RoleConfig) -> MigrateReport {
    let opts: Options = cfg.options();
    let mut pre = preflight::run_all(p, &opts);
    pre.sort_by(|a, b| a.id.cmp(&b.id));
    let pci = p.pci_devices();
    let class_of = |addr: &str| {
        let a = norm_pci(addr);
        pci.iter().find(|d| d.addr == a).map(|d| d.class)
    };
    let claimed_nics: Vec<String> = preflight::claim_candidates(&pci, &opts)
        .into_iter()
        .filter(|d| is_net(d.class))
        .map(|d| d.addr)
        .collect();
    let in_cluster = inv.cluster.as_ref().is_some_and(|c| c.nodes > 1);
    let mut items: Vec<Item> = vec![];
    let mut guests = vec![];
    let mut will_change = vec![];

    // the bridges that carry a NIC the host would give to the network VM
    let moving_bridges: Vec<&str> = inv
        .bridges
        .iter()
        .filter(|b| {
            b.ports
                .iter()
                .any(|port| iface_pci(p, port).is_some_and(|a| claimed_nics.contains(&a)))
        })
        .map(|b| b.name.as_str())
        .collect();

    for g in &inv.guests {
        let mut notes = vec![];
        let mut becomes = "domain".to_string();
        let mut workload_reason: Option<String> = None;
        if g.kind == GuestKind::Container {
            workload_reason = Some(format!(
                "a {} container runs on the host itself; the strict mode has no workloads on the host and a domain is a virtual machine",
                g.runtime
            ));
        } else if g.runtime != "qemu" {
            workload_reason = Some(format!(
                "a {} machine is run by that runtime, not by the domain code",
                g.runtime
            ));
        } else if g.nics.len() > 1 {
            workload_reason = Some(format!(
                "it has {} network cards and a domain has exactly one",
                g.nics.len()
            ));
        }
        if let Some(why) = workload_reason {
            becomes = "server-workload".into();
            let what = format!("{} \"{}\"", kind_word(g.kind), g.name);
            let is_ct = g.kind == GuestKind::Container;
            items.push(Item {
                area: if is_ct { "container" } else { "guest" }.into(),
                what: if is_ct {
                    format!("{what} stays exactly as it is")
                } else {
                    format!("{what} cannot become a domain")
                },
                why,
                fix: if is_ct {
                    "nothing to do now: the migration does not touch it and it keeps running on the host. Whoever started it (you, another tool) keeps control. If you later want the strict mode with no workloads on the host, move it into a virtual machine first or keep the server role".into()
                } else if in_cluster {
                    "it stays a normal workload: move it to a node that keeps the server role before this node is migrated (guests move away first)".into()
                } else {
                    "this machine is your only node, so there is nowhere for it to stay: remove or merge it, or keep this machine as a server".into()
                },
                // a container is never a reason to refuse: the owner's own containers are left alone
                blocks: !is_ct && !in_cluster,
                later: false,
            });
        }
        for nic in &g.nics {
            if nic.macvtap {
                items.push(Item {
                    area: "bridge".into(),
                    what: format!("{} \"{}\": its macvtap network card on {}", kind_word(g.kind), g.name, nic.bridge),
                    why: "a macvtap device sits on a physical network card of the host; that card goes to the network VM".into(),
                    fix: "the guest card moves to its zone bridge behind the network VM (same MAC); it is no longer directly on your LAN".into(),
                    blocks: false,
                    later: false,
                });
            } else if HARDENING_AVAILABLE && moving_bridges.contains(&nic.bridge.as_str()) {
                notes.push(format!(
                    "its network card on {} moves behind the network VM: it keeps its MAC but is no longer directly on the LAN",
                    nic.bridge
                ));
            }
            if let Some(v) = nic.vlan {
                items.push(Item {
                    area: "bridge".into(),
                    what: format!("{} \"{}\": VLAN tag {v}", kind_word(g.kind), g.name),
                    why: "zone bridges carry no VLAN tags: the guest ends up in its zone, not in that VLAN".into(),
                    fix: "give the VLAN its own zone, or keep the guest on a server node".into(),
                    blocks: false,
                    later: false,
                });
            }
        }
        for a in &g.hostpci {
            let class = class_of(a);
            let gpu = class.is_some_and(is_gpu);
            items.push(Item {
                area: if gpu { "gpu" } else { "pci" }.into(),
                what: format!(
                    "{} \"{}\": {} passthrough {a}",
                    kind_word(g.kind),
                    g.name,
                    if gpu { "GPU" } else { "PCI" }
                ),
                why: if class.is_none() {
                    "the device is not visible on this machine right now, so its IOMMU group cannot be checked".into()
                } else {
                    "the device stays with the guest's domain; it keeps working only while its IOMMU group holds nothing the host needs, and such a guest cannot be live-migrated".into()
                },
                fix: "check the device section of the preflight; leave it assigned only if it says isolatable".into(),
                blocks: class.is_none(),
                later: false,
            });
        }
        for u in &g.usb {
            items.push(Item {
                area: "usb".into(),
                what: format!("{} \"{}\": USB device {u}", kind_word(g.kind), g.name),
                why: "when the USB controller is claimed for the USB service VM, a device on it is no longer visible to the host".into(),
                fix: "pass the device through the USB service VM (per-device prompt), or put the controller in host_owned".into(),
                blocks: false,
                later: false,
            });
        }
        for port in &g.host_ports {
            notes.push(format!(
                "publishes host port {port}: stops with the host's network"
            ));
        }
        let down = if g.running && HARDENING_AVAILABLE {
            STOP_SECS + HOST_REBOOT_SECS + BOOT_SECS
        } else {
            0
        };
        if becomes == "domain" {
            will_change.push(format!(
                "\"{}\" becomes a domain labelled UNTRUSTED (red) unless you pick another label; disks, MAC, snapshots, backups and rights stay",
                g.name
            ));
        }
        guests.push(GuestPlan {
            id: g.id.clone(),
            name: g.name.clone(),
            becomes,
            default_label: "untrusted".into(),
            down_secs_est: down,
            notes,
        });
    }

    for b in &inv.bridges {
        if moving_bridges.contains(&b.name.as_str()) && b.host_ip {
            items.push(Item {
                area: "bridge".into(),
                what: format!("bridge {} carries this host's own address", b.name),
                why: "its network card goes to the network VM, so the host address moves to the management domain: the cut-over is tested first and goes back by itself if you do not confirm".into(),
                fix: "keep a second way in (local console) until you have confirmed".into(),
                blocks: false,
                later: false,
            });
        }
    }
    for pool in &inv.pools {
        match pool.kind.as_str() {
            "zfs" | "dir" | "lvm" => {}
            "nfs" | "cifs" | "ceph" | "rbd" | "iscsi" => items.push(Item {
                area: "storage".into(),
                what: format!("storage \"{}\" ({}) is reached over the network", pool.id, pool.kind),
                why: "its traffic uses the host's network card, which the network VM takes over".into(),
                fix: "list a dedicated storage card in host_owned (it stays with the host; stated in the plan), or accept that storage goes through the network VM".into(),
                blocks: pool.kind == "ceph" || pool.kind == "rbd",
                later: false,
            }),
            other => items.push(Item {
                area: "storage".into(),
                what: format!("storage \"{}\" has the type \"{other}\"", pool.id),
                why: "this check does not know the type".into(),
                fix: "its path is not touched by the migration; check it by hand".into(),
                blocks: false,
                later: false,
            }),
        }
    }
    if let Some(c) = &inv.cluster {
        if c.nodes > 1 {
            let (what, blocks) = match c.quorum_margin {
                Some(m) if m < 1 => (
                    format!(
                        "taking this node away would leave the cluster of {} nodes without quorum",
                        c.nodes
                    ),
                    true,
                ),
                Some(_) => (
                    format!(
                        "this node is one of {}; quorum survives its absence",
                        c.nodes
                    ),
                    false,
                ),
                None => (
                    format!(
                        "this node is one of {}; the quorum margin is not known",
                        c.nodes
                    ),
                    false,
                ),
            };
            items.push(Item {
                area: "cluster".into(),
                what,
                why: "one node is migrated after the other; a mixed cluster (some nodes server, some occlumency) works meanwhile, but a guest with a passed-through device cannot move to or from a migrated node".into(),
                fix: "move this node's guests to the other nodes first, migrate it, rejoin, then do the next node".into(),
                blocks,
                later: false,
            });
        }
    }
    if !super::root_is_zfs(p) {
        items.push(Item {
            area: "host".into(),
            what: "this machine does not run on ZFS".into(),
            why: "there is no boot environment, so there is no safe way back".into(),
            fix: "not possible on this machine: move it to a ZFS install first".into(),
            blocks: true,
            later: false,
        });
    }

    // space
    let mut parts = vec![
        (
            "role packages, kernel and initramfs in a new boot environment".to_string(),
            STAGE_BYTES,
        ),
        ("network VM image".to_string(), NETVM_BYTES),
        (
            "copy of the node database and /etc/horcrux (way back)".to_string(),
            inv.db_bytes.max(1 << 20) * 2 + (64 << 20),
        ),
    ];
    let qcow_overlay = inv.vms().count() as u64 * (16 << 20);
    parts.push((
        "per-guest records and restore points".to_string(),
        qcow_overlay,
    ));
    let need: u64 = parts.iter().map(|x| x.1).sum();
    let have = p.free_bytes("/");
    if let Some(h) = have {
        if h < need {
            items.push(Item {
                area: "host".into(),
                what: format!(
                    "not enough free space on / : {} needed, {} free",
                    human(need),
                    human(h)
                ),
                why: "the new boot environment and the way-back copies live there".into(),
                fix: "free the difference, or enlarge the root dataset quota".into(),
                blocks: true,
                later: false,
            });
        }
    }

    // what only the host hardening step would break: kept, shown under its own heading, and it never blocks the adoption
    if !HARDENING_AVAILABLE {
        for i in items.iter_mut() {
            if matches!(i.area.as_str(), "pci" | "gpu" | "usb" | "bridge") {
                i.later = true;
            }
        }
    }
    // the old "no guests" guard is replaced by this migration
    pre.retain(|c| c.id != "conflicts.guest_hostdev");
    let hard_verdict = {
        let mut v = verdict_of(&pre);
        if items.iter().any(|i| i.blocks) {
            v = Verdict::NoGo;
        }
        v
    };
    let now_pre: Vec<Check> = pre
        .iter()
        .filter(|c| HARDENING_AVAILABLE || !hardening_only(&c.id))
        .cloned()
        .collect();
    let now_items = || items.iter().filter(|i| !i.later);
    let mut verdict = verdict_of(&now_pre);
    if now_items().any(|i| i.blocks) {
        verdict = Verdict::NoGo;
    } else if verdict == Verdict::Go && now_items().next().is_some() {
        verdict = Verdict::GoWithWarnings;
    }
    let hardening = Hardening {
        available: HARDENING_AVAILABLE,
        verdict: hard_verdict,
        text: if HARDENING_AVAILABLE {
            "the host hardening step is part of this migration".into()
        } else {
            format!(
                "The strict host (hardened kernel, your network card handed to the network VM) is not part of this version: it comes with the network VM. This machine would say {} to it today. Nothing of it happens now.",
                hard_verdict.as_str()
            )
        },
    };

    if HARDENING_AVAILABLE {
        will_change.insert(0, "Your host gets the strict role: sshd and host services off, network cards claimed by the network VM, a hardened kernel in a new boot environment.".into());
        will_change.push("One reboot of the host. The tool never reboots by itself.".into());
    } else {
        will_change.insert(0, "Your host itself is not changed: same kernel, same network, same sshd, no reboot. Only the guests get a label and a place in the domain list.".into());
    }
    if HARDENING_AVAILABLE && !claimed_nics.is_empty() {
        will_change.push(format!(
            "Network card(s) {} go to the network VM. The cut-over is tested before the switch and goes back by itself if you do not confirm in time.",
            claimed_nics.join(", ")
        ));
    }
    let n_dom = guests.iter().filter(|g| g.becomes == "domain").count();
    let headline = match verdict {
        Verdict::NoGo => {
            let mut why: Vec<String> = now_pre
                .iter()
                .filter(|c| c.status == Status::Block)
                .map(|c| c.evidence.clone())
                .collect();
            why.extend(now_items().filter(|i| i.blocks).map(|i| i.what.clone()));
            format!("This machine cannot do it yet: {}.", why.join("; "))
        }
        Verdict::GoWithWarnings => format!("This machine can do it. {n_dom} guest(s) become domains; read what will not work the same afterwards."),
        Verdict::Go => format!("This machine can do it. {n_dom} guest(s) become domains and nothing needs your attention."),
    };
    let mut downtime: Vec<String> = guests
        .iter()
        .filter(|g| g.down_secs_est > 0)
        .map(|g| {
            format!(
                "\"{}\": about {} (stop, host reboot, start)",
                g.name,
                dur(g.down_secs_est)
            )
        })
        .collect();
    if downtime.is_empty() {
        downtime.push(if HARDENING_AVAILABLE {
            "no guest is running now; only the host reboots".into()
        } else {
            "none: no guest is stopped or restarted, the host does not reboot and the web page keeps running".into()
        });
    }
    let mut stays = vec![
        "all virtual machines and containers, their disks and snapshots".to_string(),
        "networks, firewall rules, users, rights, backup jobs and schedules".to_string(),
    ];
    stays.push(format!(
        "{} guest(s), {} backup job(s), {} firewall rule(s), {} user(s) are counted before and compared after",
        inv.guests.len(),
        inv.backup_jobs,
        inv.firewall_rules,
        inv.users
    ));
    MigrateReport {
        schema_version: REPORT_SCHEMA,
        verdict,
        hardening,
        headline,
        can_do: pre
            .iter()
            .filter(|c| c.status == Status::Ok)
            .map(|c| format!("{}: {}", c.id, c.evidence))
            .collect(),
        will_change,
        will_not_work: items,
        guests,
        downtime,
        downtime_basis: format!(
            "estimate, not measured on this machine: {STOP_SECS} s to stop, {HOST_REBOOT_SECS} s host reboot, {BOOT_SECS} s to start; a stopped guest has no downtime"
        ),
        space: Space {
            need_bytes: need,
            have_bytes: have,
            parts,
        },
        preflight: pre,
        stays,
    }
}

fn kind_word(k: GuestKind) -> &'static str {
    match k {
        GuestKind::Vm => "VM",
        GuestKind::Container => "container",
    }
}

fn norm_pci(a: &str) -> String {
    if a.matches(':').count() == 1 {
        format!("0000:{a}")
    } else {
        a.to_string()
    }
}

fn iface_pci(p: &Probe, iface: &str) -> Option<String> {
    p.link_name(&format!("/sys/class/net/{iface}/device"))
}

pub fn human(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64)
    } else {
        format!("{} MiB", b >> 20)
    }
}

fn dur(s: u64) -> String {
    if s >= 120 {
        format!("{} minutes", s.div_ceil(60))
    } else {
        format!("{s} seconds")
    }
}

pub fn render_text(r: &MigrateReport) -> String {
    let mut o = String::new();
    o.push_str(&format!(
        "{}\nVerdict: {}\n\n",
        r.headline,
        r.verdict.as_str()
    ));
    o.push_str("What will be different:\n");
    for l in &r.will_change {
        o.push_str(&format!("  - {l}\n"));
    }
    o.push_str("\nWhat will stay as it is:\n");
    for l in &r.stays {
        o.push_str(&format!("  - {l}\n"));
    }
    o.push_str("\nWhat will not work the same afterwards:\n");
    if r.will_not_work.iter().all(|i| i.later) {
        o.push_str("  - nothing found\n");
    }
    for i in r.will_not_work.iter().filter(|i| !i.later) {
        o.push_str(&format!(
            "  - [{}]{} {}\n      because: {}\n      what to do: {}\n",
            i.area,
            if i.blocks { " NOT POSSIBLE:" } else { "" },
            i.what,
            i.why,
            i.fix
        ));
    }
    if r.will_not_work.iter().any(|i| i.later) {
        o.push_str("\nWhat will not work once the host hardening step arrives (nothing of this happens in this version):\n");
        for i in r.will_not_work.iter().filter(|i| i.later) {
            o.push_str(&format!(
                "  - [{}] {}\n      because: {}\n      what to do: {}\n",
                i.area, i.what, i.why, i.fix
            ));
        }
    }
    o.push_str(&format!("\nHost hardening: {}\n", r.hardening.text));
    o.push_str("\nGuests:\n");
    for g in &r.guests {
        o.push_str(&format!(
            "  - {} ({}): becomes {}{}\n",
            g.name,
            g.id,
            if g.becomes == "domain" {
                "a domain, label UNTRUSTED unless you choose"
            } else {
                "a normal server workload (it must stay on a server node)"
            },
            if g.notes.is_empty() {
                String::new()
            } else {
                format!("; {}", g.notes.join("; "))
            }
        ));
    }
    o.push_str("\nHow long guests are down:\n");
    for l in &r.downtime {
        o.push_str(&format!("  - {l}\n"));
    }
    o.push_str(&format!("  ({})\n", r.downtime_basis));
    o.push_str(&format!(
        "\nSpace needed: {} (free on /: {})\n",
        human(r.space.need_bytes),
        r.space
            .have_bytes
            .map(human)
            .unwrap_or_else(|| "unknown".into())
    ));
    for (n, b) in &r.space.parts {
        o.push_str(&format!("  - {}: {}\n", n, human(*b)));
    }
    o.push_str("\nNothing has been changed.\n");
    o
}

//! Bridges & VLANs. Creating is immediate (a new bridge cannot cut anyone off). Changing an existing bridge is staged:
//! the edit shows in the pending bar with what will change, Apply puts it on the live bridge with a 2 minute revert
//! timer on the node, and the roll-back dialog keeps it or undoes it. A bridge that guests still use cannot be deleted; the button says which guests.

use super::super::super::components::table::RowActions;
use super::super::super::components::*;
use super::super::super::icons::Icon;
use super::super::super::ui::{use_ui, DialogSpec};
use super::netapi::{self, BridgeEdit, BridgePending};
use super::shared::*;
use crate::api::{self, BridgeInfo, HostInterface, ManagedBond, ManagedVlan, NewBridge};
use leptos::*;
use std::collections::BTreeMap;

/// A change waiting in the bar for one bridge. `None` = untouched.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Stage {
    pub ports: Option<String>,
    pub address: Option<String>,
    pub trunk: Option<String>,
}

#[derive(Clone, PartialEq)]
struct BrRow {
    info: BridgeInfo,
    mgmt: bool,
    users: Vec<(String, String)>,
}

/// Applied but not yet kept: what to put back, and the node's deadline.
#[derive(Clone, PartialEq)]
struct Roll {
    prev: Vec<(String, BridgeEdit)>,
    deadline: i64,
}

/// Keep a change. A change to the network the browser sits on can drop the first answer: ask once more.
async fn confirm_retry(n: &str) -> Result<(), api::ApiError> {
    let mut last = None;
    for attempt in 0..4 {
        if attempt > 0 {
            gloo_timers::future::TimeoutFuture::new(1500).await;
        }
        // Nothing waiting (already kept, or the node undid it): there is nothing to confirm.
        if let Ok(p) = netapi::pending_bridges().await {
            if !p.iter().any(|x| x.bridge == n) {
                return Ok(());
            }
            match api::confirm_bridge_change(n).await {
                Ok(()) => return Ok(()),
                Err(e) if e.message.contains("Failed to fetch") => last = Some(e),
                Err(e) => return Err(e),
            }
        }
    }
    Err(last.unwrap_or(api::ApiError {
        message: "the node did not answer".into(),
    }))
}

/// Did the node take this edit? (Used when the answer to the request was lost.)
fn landed(b: &BridgeInfo, e: &BridgeEdit) -> bool {
    e.address
        .as_ref()
        .is_none_or(|a| (a.is_empty() && b.addresses.is_empty()) || b.addresses.contains(a))
        && e.ports.as_ref().is_none_or(|p| {
            let mut have = host_ports(b);
            let mut want = p.clone();
            have.sort();
            want.sort();
            have == want
        })
}

pub const BOND_MODES: [(&str, &str); 7] = [
    ("active-backup", "Active backup (any switch)"),
    ("802.3ad", "LACP 802.3ad (switch must support it)"),
    ("balance-rr", "Round robin"),
    ("balance-xor", "Balance XOR"),
    ("broadcast", "Broadcast"),
    ("balance-tlb", "Adaptive transmit balancing"),
    ("balance-alb", "Adaptive load balancing"),
];

/// Bridges the container runtimes make for themselves: hidden until asked for.
pub fn is_runtime_net(name: &str) -> bool {
    name == "docker0"
        || name.starts_with("br-")
        || name.starts_with("podman")
        || name.starts_with("cni")
        || name.starts_with("veth")
        || name.starts_with("tap")
}

pub fn iface_kind(i: &HostInterface) -> String {
    match i.kind.as_str() {
        "physical" => "Network card".into(),
        "wireless" => "Wi-Fi".into(),
        "bond" => "Bond".into(),
        "vlan" => match (&i.vlan_parent, i.vlan_id) {
            (Some(p), Some(id)) => format!("VLAN {id} on {p}"),
            _ => "VLAN".into(),
        },
        "bridge" => "Bridge".into(),
        "wireguard" => "WireGuard".into(),
        o => o.to_string(),
    }
}

pub fn iface_state(i: &HostInterface) -> (&'static str, String) {
    match (i.state.as_str(), i.carrier) {
        ("up", true) | ("unknown", true) => ("running", "Up".into()),
        ("down", _) => ("stopped", "Down".into()),
        (_, false) => ("stopped", "No link".into()),
        (_, _) => ("paused", i.state.clone()),
    }
}

pub fn speed(m: u32) -> String {
    if m >= 1000 && m.is_multiple_of(1000) {
        format!("{} Gb/s", m / 1000)
    } else {
        format!("{m} Mb/s")
    }
}

fn host_ports(b: &BridgeInfo) -> Vec<String> {
    b.ports
        .iter()
        .filter(|p| !p.starts_with("tap") && !p.starts_with("veth"))
        .cloned()
        .collect()
}

fn trunk_text(b: &BridgeInfo) -> String {
    let mut all: Vec<String> = Vec::new();
    for (p, v) in &b.port_vlans {
        if p.starts_with("tap") || p.starts_with("veth") {
            continue;
        }
        for x in v {
            if !all.contains(x) {
                all.push(x.clone());
            }
        }
    }
    all.join(", ")
}

/// "none" or empty means no ports / no address.
fn norm(s: &str) -> String {
    let t = s.trim();
    if t.eq_ignore_ascii_case("none") || t == "—" {
        String::new()
    } else {
        t.to_string()
    }
}

fn looks_like_cidr(a: &str) -> bool {
    match a.split_once('/') {
        Some((ip, n)) => {
            ip.split('.').count() == 4
                && ip.split('.').all(|o| o.parse::<u8>().is_ok())
                && n.parse::<u8>().is_ok_and(|n| n <= 32)
                || ip.contains(':') && n.parse::<u8>().is_ok_and(|n| n <= 128)
        }
        None => false,
    }
}

/// The next free `vmbrN` name.
pub fn next_bridge_name(taken: &[String]) -> String {
    (0..100)
        .map(|n| format!("vmbr{n}"))
        .find(|n| !taken.contains(n))
        .unwrap_or_else(|| "vmbr0".into())
}

#[component]
pub fn Bridges() -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let bridges = create_rw_signal(Load::<Vec<BridgeInfo>>::Loading);
    let ifaces = create_rw_signal(Load::<Vec<HostInterface>>::Loading);
    let vlans = create_rw_signal(Vec::<ManagedVlan>::new());
    let bonds = create_rw_signal(Vec::<ManagedBond>::new());
    let guests = create_rw_signal(Vec::<horcrux_common::VmConfig>::new());
    let mgmt_if = create_rw_signal(Vec::<String>::new());
    let pend = create_rw_signal(Vec::<BridgePending>::new());
    let staged = create_rw_signal(BTreeMap::<String, Stage>::new());
    let roll = create_rw_signal(None::<Roll>);
    let now = create_rw_signal(now_secs());
    let form = create_rw_signal("");
    let show_rt = create_rw_signal(false);
    let busy = create_rw_signal(false);
    let br_sort = create_rw_signal(("name", true));
    let if_sort = create_rw_signal(("name", true));

    // create-bridge fields
    let f_name = create_rw_signal(String::new());
    let f_addr = create_rw_signal(String::new());
    let f_trunk = create_rw_signal(String::new());
    let f_aware = create_rw_signal(true);
    let f_ports = create_rw_signal(Vec::<String>::new());
    // create-vlan fields
    let v_parent = create_rw_signal(String::new());
    let v_id = create_rw_signal(String::new());
    let v_name = create_rw_signal(String::new());
    let v_addr = create_rw_signal(String::new());
    // create-bond fields
    let b_name = create_rw_signal("bond0".to_string());
    let b_mode = create_rw_signal("active-backup".to_string());
    let b_members = create_rw_signal(Vec::<String>::new());
    let b_addr = create_rw_signal(String::new());

    // A poll already in flight when the change is kept or rolled back must not open the dialog again: keep/roll back bump this.
    let epoch = horcrux_ui_base::LoadSeq::default();
    let load = move || {
        let started = epoch.start();
        spawn_local(async move {
            bridges.set(Load::from(api::list_bridges().await));
            ifaces.set(Load::from(api::list_host_interfaces().await));
            if let Ok(v) = api::list_vlans().await {
                vlans.set(v);
            }
            if let Ok(b) = api::list_bonds().await {
                bonds.set(b);
            }
            if let Ok(g) = api::get_vms().await {
                guests.set(g);
            }
            if let Ok(m) = netapi::mgmt_view().await {
                let mut v = m.record.interfaces.clone();
                v.push(m.record.address_interface.clone());
                mgmt_if.set(v);
            }
            if let Ok(p) = netapi::pending_bridges().await {
                // A change another session made and nobody kept yet: show its countdown here too.
                if horcrux_ui_base::while_mounted!(roll.try_get_untracked()).is_none()
                    && started.is_current()
                {
                    if let Some(d) = p.iter().map(|x| x.revert_at).min() {
                        roll.set(Some(Roll {
                            prev: vec![],
                            deadline: d,
                        }));
                    }
                }
                pend.set(p);
            }
        });
    };
    let refresh = poll(10, load);
    // one-second tick for the countdown
    let alive = alive_flag();
    spawn_local(async move {
        while alive.get() {
            gloo_timers::future::TimeoutFuture::new(1000).await;
            if !alive.get() {
                break;
            }
            if horcrux_ui_base::while_mounted!(roll.try_get_untracked()).is_some() {
                now.set(now_secs());
            }
        }
    });
    let seconds_left = Signal::derive(move || {
        roll.with(|r| r.as_ref().map(|r| (r.deadline - now.get()).max(0) as u32))
            .unwrap_or(0)
    });
    // the node reverted by itself: say so
    create_effect(move |_| {
        if roll.with(|r| r.is_some()) && seconds_left.get() == 0 && now.get() > 0 {
            let had = roll.get_untracked().is_some();
            if had {
                roll.set(None);
                ui.info("Not kept: the node put the old bridge settings back.");
                refresh.call(());
            }
        }
    });

    let rows: Signal<Vec<BrRow>> = create_memo(move |_| -> Vec<BrRow> {
        let list = bridges.with(|b| b.ready().cloned().unwrap_or_default());
        let mg = mgmt_if.get();
        let gs = guests.get();
        list.into_iter()
            .filter(|b| show_rt.get() || b.managed || !is_runtime_net(&b.name))
            .map(|b| {
                let users = gs
                    .iter()
                    .filter(|g| g.hardware.nets.iter().any(|n| n.bridge == b.name))
                    .map(|g| (g.id.clone(), g.name.clone()))
                    .collect();
                BrRow {
                    mgmt: mg.contains(&b.name),
                    users,
                    info: b,
                }
            })
            .collect()
    })
    .into();
    let if_rows: Signal<Vec<HostInterface>> = create_memo(move |_| -> Vec<HostInterface> {
        ifaces
            .with(|i| i.ready().cloned().unwrap_or_default())
            .into_iter()
            .filter(|i| i.kind != "bridge")
            .filter(|i| {
                show_rt.get()
                    || !(is_runtime_net(&i.name)
                        || matches!(i.kind.as_str(), "veth" | "tap" | "virtual"))
            })
            .collect()
    })
    .into();
    let hidden_rt = Signal::derive(move || {
        bridges.with(|b| {
            b.ready()
                .map(|l| {
                    l.iter()
                        .filter(|b| !b.managed && is_runtime_net(&b.name))
                        .count()
                })
                .unwrap_or(0)
        })
    });

    // ---- staging ------------------------------------------------------------------------------------------------
    let stage = move |name: String, f: Box<dyn Fn(&mut Stage)>| {
        staged.update(|m| {
            let e = m.entry(name.clone()).or_default();
            f(e);
        });
        // an edit back to the current value is no change
        let cur = bridges.with(|b| {
            b.ready()
                .and_then(|l| l.iter().find(|x| x.name == name).cloned())
        });
        if let Some(cur) = cur {
            staged.update(|m| {
                if let Some(s) = m.get_mut(&name) {
                    if s.ports
                        .as_deref()
                        .is_some_and(|p| split_list(&norm(p)) == host_ports(&cur))
                    {
                        s.ports = None;
                    }
                    if s.address.as_deref().is_some_and(|a| {
                        norm(a) == cur.addresses.first().cloned().unwrap_or_default()
                    }) {
                        s.address = None;
                    }
                    if s.trunk
                        .as_deref()
                        .is_some_and(|t| split_list(t) == split_list(&trunk_text(&cur)))
                    {
                        s.trunk = None;
                    }
                    if *s == Stage::default() {
                        m.remove(&name);
                    }
                }
            });
        }
    };

    let items = Signal::derive(move || {
        let mut out = Vec::new();
        let cur = bridges.with(|b| b.ready().cloned().unwrap_or_default());
        for (n, s) in staged.get() {
            let Some(b) = cur.iter().find(|b| b.name == n) else {
                continue;
            };
            if let Some(p) = &s.ports {
                let before = host_ports(b).join(", ");
                out.push(PendingItem {
                    what: format!(
                        "{n}: ports {} → {}",
                        if before.is_empty() {
                            "none".into()
                        } else {
                            before
                        },
                        if norm(p).is_empty() {
                            "none".into()
                        } else {
                            split_list(p).join(", ")
                        }
                    ),
                    when: "live bridge, guests keep running",
                });
            }
            if let Some(a) = &s.address {
                out.push(PendingItem {
                    what: format!(
                        "{n}: address {} → {}",
                        b.addresses
                            .first()
                            .cloned()
                            .unwrap_or_else(|| "none".into()),
                        if norm(a).is_empty() {
                            "none".into()
                        } else {
                            norm(a)
                        }
                    ),
                    when: "live bridge",
                });
            }
            if let Some(t) = &s.trunk {
                let before = trunk_text(b);
                out.push(PendingItem {
                    what: format!(
                        "{n}: VLANs {} → {}",
                        if before.is_empty() {
                            "none".into()
                        } else {
                            before
                        },
                        if t.trim().is_empty() {
                            "none".into()
                        } else {
                            split_list(t).join(", ")
                        }
                    ),
                    when: "live bridge",
                });
            }
        }
        out
    });

    let apply = Callback::new(move |_| {
        if busy.get_untracked() {
            return;
        }
        let list = staged.get_untracked();
        let cur = bridges.with_untracked(|b| b.ready().cloned().unwrap_or_default());
        busy.set(true);
        spawn_local(async move {
            let mut prev = Vec::new();
            let mut failed = 0;
            for (n, s) in list {
                let Some(b) = cur.iter().find(|b| b.name == n) else {
                    continue;
                };
                let edit = BridgeEdit {
                    address: s.address.as_ref().map(|a| norm(a)),
                    ports: s.ports.as_ref().map(|p| split_list(&norm(p))),
                    trunk_vlans: s.trunk.as_ref().map(|t| split_list(t)),
                    comment: None,
                };
                let back = BridgeEdit {
                    address: s
                        .address
                        .as_ref()
                        .map(|_| b.addresses.first().cloned().unwrap_or_default()),
                    ports: s.ports.as_ref().map(|_| host_ports(b)),
                    trunk_vlans: s.trunk.as_ref().map(|_| split_list(&trunk_text(b))),
                    comment: None,
                };
                let sent = match netapi::edit_bridge(&n, &edit, Some(120)).await {
                    Err(e) if e.message.contains("Failed to fetch") => {
                        // The answer was lost (a change to the path the browser uses does that). Ask the node what it did.
                        gloo_timers::future::TimeoutFuture::new(1500).await;
                        match api::list_bridges().await {
                            Ok(l) if l.iter().any(|b| b.name == n && landed(b, &edit)) => Ok(()),
                            _ => Err(e),
                        }
                    }
                    r => r,
                };
                match sent {
                    Ok(()) => prev.push((n.clone(), back)),
                    Err(e) => {
                        failed += 1;
                        ui.bad(format!("{n} was not changed: {}", e.message));
                    }
                }
            }
            busy.set(false);
            if failed == 0 {
                staged.set(BTreeMap::new());
            }
            if !prev.is_empty() {
                let p = netapi::pending_bridges().await.unwrap_or_default();
                let d = p
                    .iter()
                    .map(|x| x.revert_at)
                    .min()
                    .unwrap_or(now_secs() + 120);
                now.set(now_secs());
                roll.set(Some(Roll { prev, deadline: d }));
            }
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    });
    let discard = Callback::new(move |_| staged.set(BTreeMap::new()));

    let keep = Callback::new(move |_| {
        epoch.start();
        // The bridges just applied (known at once) plus whatever the node reports waiting (a change made elsewhere).
        let mut names: Vec<String> = roll
            .get_untracked()
            .map(|r| r.prev.iter().map(|(n, _)| n.clone()).collect())
            .unwrap_or_default();
        for p in pend.get_untracked() {
            if !names.contains(&p.bridge) {
                names.push(p.bridge);
            }
        }
        roll.set(None);
        spawn_local(async move {
            let mut ok = 0;
            for n in &names {
                match confirm_retry(n).await {
                    Ok(()) => ok += 1,
                    Err(e) => ui.bad(format!("Could not keep the change on {n}: {}", e.message)),
                }
            }
            if ok > 0 {
                ui.ok("Kept. The bridge settings are now the saved ones.");
            }
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    });
    let back_out = Callback::new(move |_| {
        epoch.start();
        let r = roll.get_untracked();
        let Some(r) = r else { return };
        if r.prev.is_empty() {
            ui.info(format!(
                "This change was made elsewhere; the node undoes it by itself in {} s.",
                seconds_left.get_untracked()
            ));
            return;
        }
        roll.set(None);
        spawn_local(async move {
            for (n, back) in &r.prev {
                let _ = confirm_retry(n).await;
                if let Err(e) = netapi::edit_bridge(n, back, None).await {
                    ui.bad(format!("{n} was not rolled back: {}", e.message));
                }
            }
            ui.ok("Rolled back to what it was.");
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    });

    // ---- create / delete ---------------------------------------------------------------------------------------
    let open_form = move |which: &'static str| {
        if which == "bridge" && f_name.get_untracked().is_empty() {
            let taken: Vec<String> = bridges.with_untracked(|b| {
                b.ready()
                    .map(|l| l.iter().map(|x| x.name.clone()).collect::<Vec<_>>())
                    .unwrap_or_default()
            });
            f_name.set(next_bridge_name(&taken));
        }
        form.set(which);
    };
    let create_bridge = move |_| {
        let name = f_name.get_untracked().trim().to_string();
        if name.is_empty() {
            ui.bad("Give the bridge a name, e.g. vmbr1.");
            return;
        }
        let addr = norm(&f_addr.get_untracked());
        if !addr.is_empty() && !looks_like_cidr(&addr) {
            ui.bad("The address needs a prefix length, e.g. 10.10.0.1/24.");
            return;
        }
        let trunk = split_list(&f_trunk.get_untracked());
        let b = NewBridge {
            name: name.clone(),
            vlan_aware: f_aware.get_untracked(),
            address: Some(addr).filter(|a| !a.is_empty()),
            ports: f_ports.get_untracked(),
            trunk_vlans: trunk,
            comment: None,
        };
        busy.set(true);
        spawn_local(async move {
            match api::create_bridge(&b).await {
                Ok(_) => {
                    ui.ok(format!("Bridge {name} is live. Guests can use it now."));
                    form.set("");
                    f_name.set(String::new());
                    f_addr.set(String::new());
                    f_trunk.set(String::new());
                    f_ports.set(vec![]);
                }
                Err(e) => ui.bad(format!("Bridge {name} was not created: {}", e.message)),
            }
            busy.set(false);
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };
    let create_vlan = move |_| {
        let Ok(id) = v_id.get_untracked().trim().parse::<u16>() else {
            ui.bad("A VLAN id is a number from 1 to 4094.");
            return;
        };
        if v_parent.get_untracked().is_empty() {
            ui.bad("Choose the interface the VLAN sits on.");
            return;
        }
        let v = ManagedVlan {
            name: v_name.get_untracked().trim().to_string(),
            parent: v_parent.get_untracked(),
            id,
            address: Some(v_addr.get_untracked().trim().to_string()).filter(|a| !a.is_empty()),
            comment: None,
        };
        busy.set(true);
        spawn_local(async move {
            match api::create_vlan(&v).await {
                Ok(v) => {
                    ui.ok(format!("VLAN interface {} is live.", v.name));
                    form.set("");
                    v_id.set(String::new());
                    v_name.set(String::new());
                    v_addr.set(String::new());
                }
                Err(e) => ui.bad(format!("The VLAN was not created: {}", e.message)),
            }
            busy.set(false);
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };
    let create_bond = move |_| {
        let members = b_members.get_untracked();
        if members.len() < 2 {
            ui.bad("A bond needs at least two network cards. Tick them in the list.");
            return;
        }
        let b = ManagedBond {
            name: b_name.get_untracked().trim().to_string(),
            mode: b_mode.get_untracked(),
            slaves: members,
            miimon: 100,
            xmit_hash_policy: None,
            address: Some(b_addr.get_untracked().trim().to_string()).filter(|a| !a.is_empty()),
            comment: None,
        };
        busy.set(true);
        spawn_local(async move {
            match api::create_bond(&b).await {
                Ok(b) => {
                    ui.ok(format!(
                        "Bond {} is live ({}).",
                        b.name,
                        b.slaves.join(", ")
                    ));
                    form.set("");
                    b_members.set(vec![]);
                }
                Err(e) => ui.bad(format!("The bond was not created: {}", e.message)),
            }
            busy.set(false);
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };
    let delete_bridge = move |r: BrRow| {
        let n = r.info.name.clone();
        let body = format!("{n} is removed from the host now. No guest uses it.");
        ui.confirm(DialogSpec {
            title: format!("Delete bridge {n}?"),
            body,
            confirm: "Delete bridge".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let n = n.clone();
                spawn_local(async move {
                    match api::delete_bridge(&n).await {
                        Ok(()) => ui.ok(format!("Bridge {n} deleted.")),
                        Err(e) => ui.bad(format!("{n} was not deleted: {}", e.message)),
                    }
                    if mounted.try_get_value().is_some() {
                        refresh.call(())
                    };
                });
            }),
        });
    };
    let delete_iface = move |i: HostInterface, is_bond: bool| {
        let n = i.name.clone();
        ui.confirm(DialogSpec {
            title: format!(
                "Delete {} {n}?",
                if is_bond { "bond" } else { "VLAN interface" }
            ),
            body: if is_bond {
                format!("{n} is removed now; its network cards are released.")
            } else {
                format!("{n} is removed from the host now; anything using it loses that network.")
            },
            confirm: "Delete".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let n = n.clone();
                spawn_local(async move {
                    let r = if is_bond {
                        api::delete_bond(&n).await
                    } else {
                        api::delete_vlan(&n).await
                    };
                    match r {
                        Ok(()) => ui.ok(format!("{n} deleted.")),
                        Err(e) => ui.bad(format!("{n} was not deleted: {}", e.message)),
                    }
                    if mounted.try_get_value().is_some() {
                        refresh.call(())
                    };
                });
            }),
        });
    };

    // ---- the tables ---------------------------------------------------------------------------------------------
    let value_of = move |name: String, pick: fn(&Stage) -> Option<String>, cur: String| {
        Signal::derive({
            let name = name.clone();
            move || {
                staged
                    .with(|m| m.get(&name).and_then(pick))
                    .unwrap_or_else(|| cur.clone())
            }
        })
    };
    let state_of = move |name: String, pick: fn(&Stage) -> Option<String>| {
        Signal::derive(move || {
            if staged.with(|m| m.get(&name).and_then(pick).is_some()) {
                "dirty"
            } else {
                "live"
            }
        })
    };
    let cols = vec![
        Col::new("name", "Name", move |r: &BrRow| {
            let n = r.info.name.clone();
            view! {
                <b class="mono" data-testid="net-bridge-name">{n}</b>
                {r.mgmt.then(|| view! { <span class="tag" title="The node is reached through this bridge">"management"</span> })}
                {(!r.info.managed && !r.mgmt).then(|| view! { <span class="tag" title="Part of the host's own network configuration">"host config"</span> })}
            }
            .into_view()
        })
        .sort(|a, b| a.info.name.cmp(&b.info.name)),
        Col::new("state", "State", |r: &BrRow| {
            let (cls, t) = if r.info.up { ("running", "Up") } else { ("stopped", "Down") };
            view! { <StatusChip state=cls label=t/> }.into_view()
        })
        .hide_phone(),
        Col::new("ports", "Ports", move |r: &BrRow| {
            let n = r.info.name.clone();
            let cur = {
                let p = host_ports(&r.info).join(", ");
                if p.is_empty() { "none".to_string() } else { p }
            };
            if !r.info.managed {
                return view! { <span class="mono muted">{cur}</span> }.into_view();
            }
            let n2 = n.clone();
            view! {
                <InlineEdit value=value_of(n.clone(), |s| s.ports.clone(), cur) state=state_of(n.clone(), |s| s.ports.clone())
                    label=format!("ports of {n}") testid=format!("net-ports-{n}") mono=true
                    on_commit=Callback::new(move |v: String| {
                        let want = split_list(&norm(&v));
                        let known = ifaces.with_untracked(|i| i.ready().cloned().unwrap_or_default());
                        for p in &want {
                            match known.iter().find(|i| &i.name == p) {
                                None => { ui.bad(format!("{p} is not an interface on this host.")); return; }
                                Some(i) if !i.bridge_port_ok && i.master.as_deref() != Some(n2.as_str()) => {
                                    ui.bad(format!("{p} cannot be a port: {}", i.bridge_port_note.clone().unwrap_or_else(|| "it is in use".into())));
                                    return;
                                }
                                _ => {}
                            }
                        }
                        stage(n2.clone(), Box::new(move |s| s.ports = Some(v.clone())));
                    })/>
            }
            .into_view()
        }),
        Col::new("vlans", "VLANs carried", move |r: &BrRow| {
            let n = r.info.name.clone();
            let cur = trunk_text(&r.info);
            if !(r.info.managed && r.info.vlan_aware) {
                return view! { <span class="mono muted">{if r.info.vlan_aware { if cur.is_empty() { "—".to_string() } else { cur } } else { "not VLAN-aware".to_string() }}</span> }.into_view();
            }
            let n2 = n.clone();
            let shown = if cur.is_empty() { "none".to_string() } else { cur };
            view! {
                <InlineEdit value=value_of(n.clone(), |s| s.trunk.clone(), shown) state=state_of(n.clone(), |s| s.trunk.clone())
                    label=format!("VLANs on {n}") testid=format!("net-vlans-{n}") mono=true
                    on_commit=Callback::new(move |v: String| {
                        let v = norm(&v);
                        for t in split_list(&v) {
                            let ok = t.split('-').all(|x| x.parse::<u16>().is_ok_and(|n| (1..=4094).contains(&n)));
                            if !ok { ui.bad(format!("\"{t}\" is not a VLAN id (1-4094) or a range like 100-110.")); return; }
                        }
                        stage(n2.clone(), Box::new(move |s| s.trunk = Some(v.clone())));
                    })/>
            }
            .into_view()
        })
        .hide_phone(),
        Col::new("addr", "Address", move |r: &BrRow| {
            let n = r.info.name.clone();
            let cur = r.info.addresses.first().cloned().unwrap_or_else(|| "none".into());
            if !r.info.managed {
                return view! { <span class="mono muted">{r.info.addresses.join(", ")}</span> }.into_view();
            }
            let n2 = n.clone();
            view! {
                <InlineEdit value=value_of(n.clone(), |s| s.address.clone(), cur) state=state_of(n.clone(), |s| s.address.clone())
                    label=format!("address of {n}") testid=format!("net-addr-{n}") mono=true
                    on_commit=Callback::new(move |v: String| {
                        let a = norm(&v);
                        if !a.is_empty() && !looks_like_cidr(&a) { ui.bad("Write the address with its prefix length, e.g. 10.10.0.1/24."); return; }
                        stage(n2.clone(), Box::new(move |s| s.address = Some(v.clone())));
                    })/>
            }
            .into_view()
        })
        .hide_phone(),
        Col::new("users", "Used by", |r: &BrRow| {
            if r.users.is_empty() {
                return view! { <span class="muted">"no guest"</span> }.into_view();
            }
            let n = r.users.len();
            let first = r.users.first().cloned();
            view! {
                <span data-testid="net-bridge-users">
                    {first.map(|(id, name)| view! { <a href=format!("/vms/{id}")>{name}</a> })}
                    {(n > 1).then(|| view! { <span class="muted">{format!(" +{} more", n - 1)}</span> })}
                </span>
            }
            .into_view()
        })
        .sort(|a, b| b.users.len().cmp(&a.users.len())),
    ];
    let br_actions: RowActions<BrRow> = std::rc::Rc::new(move |r: &BrRow| {
        let r2 = r.clone();
        let name = r.info.name.clone();
        let blocked = !r.info.managed || r.mgmt;
        // The guests that use a bridge change while the row stays: read them live, not from the row as it was first drawn.
        let users = create_memo(move |_| -> Vec<String> {
            guests.with(|g| {
                g.iter()
                    .filter(|v| v.hardware.nets.iter().any(|n| n.bridge == name))
                    .map(|v| v.name.clone())
                    .collect()
            })
        });
        let mgmt = r.mgmt;
        let unmanaged = !r.info.managed;
        let dis = move || blocked || users.with(|u| !u.is_empty());
        let tip = move || {
            let u = users.get();
            if mgmt {
                "This is how you reach this node".to_string()
            } else if unmanaged {
                "Part of the host's own network configuration".to_string()
            } else if !u.is_empty() {
                format!(
                    "{} use it. Move their network cards to another bridge first.",
                    u.join(", ")
                )
            } else {
                "Delete this bridge".to_string()
            }
        };
        view! {
            <button class="btn sm ghost danger" type="button" disabled=dis title=tip aria-label=format!("Delete {}", r.info.name) data-testid="net-bridge-delete"
                on:click=move |_| delete_bridge(r2.clone())><Icon name="trash" class="sm"/></button>
        }
        .into_view()
    });

    let if_cols = vec![
        Col::new("name", "Name", |i: &HostInterface| {
            view! { <b class="mono">{i.name.clone()}</b> }.into_view()
        })
        .sort(|a, b| a.name.cmp(&b.name)),
        Col::new("kind", "Type", |i: &HostInterface| {
            view! { <span>{iface_kind(i)}</span> }.into_view()
        }),
        Col::new("state", "State", |i: &HostInterface| {
            let (c, t) = iface_state(i);
            view! { <StatusChip state=c label=t/> }.into_view()
        })
        .hide_phone(),
        Col::new("speed", "Speed", |i: &HostInterface| {
            view! { <span class="muted">{i.speed_mbps.map(speed).unwrap_or_default()}</span> }
                .into_view()
        })
        .hide_phone()
        .sort(|a, b| a.speed_mbps.cmp(&b.speed_mbps)),
        Col::new("addr", "Addresses", |i: &HostInterface| {
            view! { <span class="mono muted">{i.addresses.join(", ")}</span> }.into_view()
        })
        .hide_phone(),
        Col::new("member", "Member of", |i: &HostInterface| {
            view! { <span class="mono muted">{i.master.clone().unwrap_or_default()}</span> }
                .into_view()
        })
        .hide_phone(),
        Col::new("mac", "MAC", |i: &HostInterface| {
            view! { <span class="mono faint">{i.mac.clone().unwrap_or_default()}</span> }
                .into_view()
        })
        .hide_phone(),
    ];
    let if_actions: RowActions<HostInterface> = std::rc::Rc::new(move |i: &HostInterface| {
        let is_bond = i.kind == "bond" && bonds.with(|b| b.iter().any(|x| x.name == i.name));
        let is_vlan = i.kind == "vlan" && vlans.with(|v| v.iter().any(|x| x.name == i.name));
        let ii = i.clone();
        (is_bond || is_vlan)
            .then(|| view! {
                <button class="btn sm ghost danger" type="button" aria-label=format!("Delete {}", ii.name) data-testid="net-iface-delete"
                    on:click=move |_| delete_iface(ii.clone(), is_bond)><Icon name="trash" class="sm"/></button>
            })
            .into_view()
    });

    let sub = Signal::derive(move || {
        let n = bridges.with(|b| {
            b.ready().map(|l| {
                l.iter()
                    .filter(|b| b.managed || !is_runtime_net(&b.name))
                    .count()
            })
        });
        let up = bridges.with(|b| {
            b.ready().map(|l| {
                l.iter()
                    .filter(|b| b.up && (b.managed || !is_runtime_net(&b.name)))
                    .count()
            })
        });
        match (n, up) {
            (Some(n), Some(u)) => format!("{n} {}, {u} up. Changes to a bridge are checked first and undone by themselves if you do not keep them.", if n == 1 { "bridge" } else { "bridges" }),
            _ => String::new(),
        }
    });
    view! {
        <div class="page" data-testid="network-bridges">
            <NetHead active="/network/bridges" title="Network" sub=sub>
                <button class="btn pri" type="button" data-testid="net-create-bridge" on:click=move |_| open_form("bridge")><Icon name="plus" class="sm"/>"Create bridge"</button>
                <button class="btn" type="button" data-testid="net-create-vlan" on:click=move |_| open_form("vlan")>"Create VLAN"</button>
                <button class="btn" type="button" data-testid="net-create-bond" on:click=move |_| open_form("bond")>"Create bond"</button>
            </NetHead>

            {move || (!pend.get().is_empty() && roll.with(|r| r.is_none())).then(|| view! {
                <Banner kind="warn">"A bridge change is waiting to be kept or undone."</Banner>
            })}

            {move || match form.get() {
                "bridge" => view! {
                    <Card title="Create bridge" icon="net" sub="Live as soon as you press Create. It cannot cut off the node: a port that carries the node's own address is refused.".to_string()
                        right=frag(move || view! { <button class="btn sm ghost" type="button" on:click=move |_| form.set("")>"Close"</button> }.into_view())>
                        <div class="frm">
                            <Field label="Name" hint="vmbr plus a number is the usual name."><Txt value=f_name label="Bridge name" placeholder="vmbr1" testid="net-f-name" mono=true/></Field>
                            <Field label="Ports" hint="Network cards to plug in. Leave empty for a bridge guests share on their own.">
                                <div class="row wrap" data-testid="net-f-ports">
                                    {move || ifaces.with(|i| i.ready().cloned().unwrap_or_default()).into_iter().filter(|i| matches!(i.kind.as_str(), "physical" | "bond" | "vlan")).map(|i| {
                                        let n = i.name.clone();
                                        let n2 = n.clone();
                                        let ok = i.bridge_port_ok;
                                        let note = i.bridge_port_note.clone().unwrap_or_default();
                                        let on = Signal::derive(move || f_ports.with(|p| p.contains(&n2)));
                                        view! {
                                            <span title=note.clone()>
                                                <button type="button" class="chip" class:on=move || on.get() disabled=!ok
                                                    on:click=move |_| f_ports.update(|p| if let Some(x) = p.iter().position(|q| *q == n) { p.remove(x); } else { p.push(n.clone()); })>
                                                    {i.name.clone()}</button>
                                            </span>
                                        }
                                    }).collect_view()}
                                </div>
                            </Field>
                            <Field label="Address" hint="Optional. Gives the node itself an address on this bridge."><Txt value=f_addr label="Host address" placeholder="10.10.0.1/24" mono=true/></Field>
                            <Field label="VLANs" hint="Guests can carry a VLAN tag on a VLAN-aware bridge (the default)."><Toggle on=f_aware label="VLAN-aware"/></Field>
                            <Field label="VLANs carried by the ports" hint="Optional, advanced. Ids and ranges, e.g. 20, 30, 100-110. Empty: whatever the guests ask for."><Txt value=f_trunk label="Trunk VLANs" placeholder="20, 30, 100-110" mono=true/></Field>
                            <div></div>
                            <div class="row"><button class="btn pri" type="button" disabled=move || busy.get() data-testid="net-f-create" on:click=create_bridge>"Create"</button>
                                <button class="btn" type="button" on:click=move |_| form.set("")>"Cancel"</button></div>
                        </div>
                    </Card>
                }.into_view(),
                "vlan" => view! {
                    <Card title="Create VLAN interface" icon="net" sub="A tagged sub-interface of a network card, bond or bridge.".to_string()
                        right=frag(move || view! { <button class="btn sm ghost" type="button" on:click=move |_| form.set("")>"Close"</button> }.into_view())>
                        <div class="frm">
                            <Field label="On interface">
                                <select class="in" aria-label="VLAN on" data-testid="net-v-parent" on:change=move |e| v_parent.set(event_target_value(&e))>
                                    <option value="">"Choose an interface…"</option>
                                    {move || ifaces.with(|i| i.ready().cloned().unwrap_or_default()).into_iter().filter(|i| matches!(i.kind.as_str(), "physical" | "bond" | "bridge")).map(|i| view! { <option value=i.name.clone()>{i.name.clone()}</option> }).collect_view()}
                                </select>
                            </Field>
                            <Field label="VLAN id" hint="1 to 4094."><input class="in mono" type="number" min="1" max="4094" aria-label="VLAN id" data-testid="net-v-id" prop:value=move || v_id.get() on:input=move |e| v_id.set(event_target_value(&e))/></Field>
                            <Field label="Name" hint="Optional. Without one it is called parent.id, e.g. eno1.20.".to_string()><Txt value=v_name label="VLAN name" mono=true/></Field>
                            <Field label="Address" hint="Optional."><Txt value=v_addr label="VLAN address" placeholder="10.20.0.1/24" mono=true/></Field>
                            <div></div>
                            <div class="row"><button class="btn pri" type="button" disabled=move || busy.get() data-testid="net-v-create" on:click=create_vlan>"Create"</button>
                                <button class="btn" type="button" on:click=move |_| form.set("")>"Cancel"</button></div>
                        </div>
                    </Card>
                }.into_view(),
                "bond" => view! {
                    <Card title="Create bond" icon="net" sub="Two or more network cards as one link.".to_string()
                        right=frag(move || view! { <button class="btn sm ghost" type="button" on:click=move |_| form.set("")>"Close"</button> }.into_view())>
                        <div class="frm">
                            <Field label="Name"><Txt value=b_name label="Bond name" mono=true/></Field>
                            <Field label="Mode" hint="Active backup works with any switch."><select class="in" aria-label="Bond mode" on:change=move |e| b_mode.set(event_target_value(&e))>
                                {BOND_MODES.iter().map(|(v, l)| view! { <option value=*v selected=move || b_mode.get() == *v>{*l}</option> }).collect_view()}</select></Field>
                            <Field label="Members" hint="Pick at least two.">
                                <div class="row wrap">
                                    {move || ifaces.with(|i| i.ready().cloned().unwrap_or_default()).into_iter().filter(|i| i.kind == "physical").map(|i| {
                                        let n = i.name.clone(); let n2 = n.clone();
                                        let on = Signal::derive(move || b_members.with(|p| p.contains(&n2)));
                                        view! { <span title=i.bridge_port_note.clone().unwrap_or_default()><button type="button" class="chip" class:on=move || on.get() disabled=!i.bridge_port_ok
                                            on:click=move |_| b_members.update(|p| if let Some(x) = p.iter().position(|q| *q == n) { p.remove(x); } else { p.push(n.clone()); })>{i.name.clone()}</button></span> }
                                    }).collect_view()}
                                </div>
                            </Field>
                            <Field label="Address" hint="Optional."><Txt value=b_addr label="Bond address" placeholder="10.30.0.1/24" mono=true/></Field>
                            <div></div>
                            <div class="row"><button class="btn pri" type="button" disabled=move || busy.get() on:click=create_bond>"Create"</button>
                                <button class="btn" type="button" on:click=move |_| form.set("")>"Cancel"</button></div>
                        </div>
                    </Card>
                }.into_view(),
                _ => ().into_view(),
            }}

            <h2 class="sect">"Bridges"</h2>
            {move || not_ready(bridges.get(), refresh)}
            <DataTable rows=rows cols=cols key=|r: &BrRow| r.info.name.clone() sort=br_sort actions=br_actions testid="net-bridges" label="Bridges"
                empty=frag(move || bridges.with(|b| b.ready().is_some()).then(|| view! {
                    <EmptyState icon="net" title="No bridges yet" text="A bridge is what guests plug their network cards into. Create one and it is live at once.">
                        <button class="btn pri" type="button" on:click=move |_| open_form("bridge")>"Create bridge"</button>
                    </EmptyState> }).into_view())/>

            <div class="row" style="margin-top:18px">
                <h2 class="sect grow" style="margin:0">"Network interfaces"</h2>
                {move || (hidden_rt.get() > 0 || show_rt.get()).then(|| view! {
                    <Chip label="Container and virtual interfaces" count=Signal::derive(move || Some(hidden_rt.get())) on=show_rt on_click=Callback::new(move |_| show_rt.update(|v| *v = !*v))/>
                })}
            </div>
            {move || not_ready(ifaces.get(), refresh)}
            <DataTable rows=if_rows cols=if_cols key=|i: &HostInterface| i.name.clone() sort=if_sort actions=if_actions testid="net-ifaces" label="Network interfaces"/>

            <PendingBar items=items on_apply=apply on_discard=discard apply_label="Apply to the live bridge"
                says="Applied to the running bridge with a 2 minute timer. Keep it, or it is undone by itself."/>
            {move || roll.get().map(|_| view! {
                <RollbackDialog title="Keep the new bridge settings?"
                    body="They are live now. If guests or the node lost their connection, do nothing: the old settings come back by themselves."
                    seconds_left=seconds_left on_keep=keep on_rollback=back_out/>
            })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_needs_a_prefix() {
        assert!(looks_like_cidr("10.10.0.1/24"));
        assert!(!looks_like_cidr("10.10.0.1"));
        assert!(!looks_like_cidr("10.10.0.300/24"));
        assert!(!looks_like_cidr("10.10.0.1/33"));
        assert!(looks_like_cidr("fd00::1/64"));
    }

    #[test]
    fn none_means_empty() {
        assert_eq!(norm(" none "), "");
        assert_eq!(norm("eno1"), "eno1");
        assert_eq!(split_list(&norm("None")), Vec::<String>::new());
    }

    #[test]
    fn next_free_bridge_name() {
        assert_eq!(next_bridge_name(&[]), "vmbr0");
        assert_eq!(next_bridge_name(&["vmbr0".into(), "vmbr1".into()]), "vmbr2");
        assert_eq!(next_bridge_name(&["vmbr1".into()]), "vmbr0");
    }

    #[test]
    fn runtime_bridges_are_hidden() {
        assert!(is_runtime_net("docker0"));
        assert!(is_runtime_net("br-1a2b3c"));
        assert!(!is_runtime_net("vmbr0"));
    }

    #[test]
    fn speeds() {
        assert_eq!(speed(1000), "1 Gb/s");
        assert_eq!(speed(2500), "2500 Mb/s");
        assert_eq!(speed(100), "100 Mb/s");
    }
}

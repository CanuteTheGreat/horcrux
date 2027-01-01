//! Management address: the link the node is reached on. The page shows the real state, lets you stage a change, says
//! what it will write, and applies it either at the next boot (never risks the connection) or now with a roll-back
//! timer on the node: if you do not keep the change in time, the old link comes back by itself.

use super::super::super::components::*;
use super::super::super::{clock, ui::use_ui};
use super::netapi::{self, MgmtViewX};
use super::shared::*;
use crate::api::{self, HostInterface, MgmtBond, MgmtRecord};
use leptos::*;

fn join_vlan(base: &str, vlan: Option<u16>) -> String {
    match vlan {
        Some(v) => format!("{base}.{v}"),
        None => base.to_string(),
    }
}

/// What the edit changes, line by line. Empty = nothing changed.
pub fn diff(old: &MgmtRecord, new: &MgmtRecord, when: &'static str) -> Vec<PendingItem> {
    let mut v = Vec::new();
    let mut add = |what: String| v.push(PendingItem { what, when });
    if old.interfaces != new.interfaces {
        add(format!(
            "Network cards: {} → {}",
            old.interfaces.join(", "),
            new.interfaces.join(", ")
        ));
    }
    if old.vlan != new.vlan {
        let f = |v: Option<u16>| {
            v.map(|v| v.to_string())
                .unwrap_or_else(|| "untagged".into())
        };
        add(format!("VLAN: {} → {}", f(old.vlan), f(new.vlan)));
    }
    if old.mode != new.mode || old.address != new.address {
        let f = |r: &MgmtRecord| {
            if r.mode == "static" {
                r.address.clone().unwrap_or_default()
            } else {
                "DHCP".into()
            }
        };
        add(format!("Address: {} → {}", f(old), f(new)));
    }
    if old.gateway != new.gateway {
        add(format!(
            "Gateway: {} → {}",
            old.gateway.clone().unwrap_or_else(|| "none".into()),
            new.gateway.clone().unwrap_or_else(|| "none".into())
        ));
    }
    if old.dns != new.dns {
        add(format!(
            "DNS: {} → {}",
            if old.dns.is_empty() {
                "none".into()
            } else {
                old.dns.join(", ")
            },
            if new.dns.is_empty() {
                "none".into()
            } else {
                new.dns.join(", ")
            }
        ));
    }
    if old.bond != new.bond && new.interfaces.len() > 1 {
        add(format!(
            "Bond: {} → {}",
            old.bond
                .as_ref()
                .map(|b| b.mode.clone())
                .unwrap_or_else(|| "none".into()),
            new.bond
                .as_ref()
                .map(|b| b.mode.clone())
                .unwrap_or_default()
        ));
    }
    v
}

/// Checks that need no node: what the person typed is a valid layout. `Err` says what to fix.
pub fn check(r: &MgmtRecord) -> Result<(), String> {
    if r.interfaces.is_empty() {
        return Err("Choose at least one network card.".into());
    }
    if r.interfaces.len() > 1 && r.bond.is_none() {
        return Err("More than one card needs a bond mode.".into());
    }
    if let Some(v) = r.vlan {
        if !(1..=4094).contains(&v) {
            return Err("A VLAN id is 1 to 4094; leave it empty for untagged.".into());
        }
    }
    if r.mode == "static" {
        let a = r.address.clone().unwrap_or_default();
        let ok = a.split_once('/').is_some_and(|(ip, n)| {
            ip.split('.').count() == 4
                && ip.split('.').all(|o| o.parse::<u8>().is_ok())
                && n.parse::<u8>().is_ok_and(|n| n <= 32)
        });
        if !ok {
            return Err("A fixed address needs its prefix length, e.g. 192.0.2.10/24.".into());
        }
        if r.gateway
            .as_deref()
            .is_some_and(|g| !g.is_empty() && g.parse::<std::net::Ipv4Addr>().is_err())
        {
            return Err("The gateway must be an IPv4 address.".into());
        }
    }
    Ok(())
}

#[component]
pub fn Management() -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let view_ = create_rw_signal(Load::<MgmtViewX>::Loading);
    let ifaces = create_rw_signal(Vec::<HostInterface>::new());
    let nics = create_rw_signal(Vec::<String>::new());
    let vlan = create_rw_signal(String::new());
    let mode = create_rw_signal("dhcp".to_string());
    let addr = create_rw_signal(String::new());
    let gw = create_rw_signal(String::new());
    let dns = create_rw_signal(String::new());
    let bmode = create_rw_signal("active-backup".to_string());
    let when = create_rw_signal("now");
    let dirty_loaded = create_rw_signal(false);
    let busy = create_rw_signal(false);
    let roll = create_rw_signal(None::<i64>);
    let now = create_rw_signal(now_secs());
    let new_url = create_rw_signal(None::<String>);

    let fill = move |m: &MgmtViewX| {
        let r = &m.record;
        nics.set(r.interfaces.clone());
        vlan.set(r.vlan.map(|v| v.to_string()).unwrap_or_default());
        mode.set(if r.mode == "static" {
            "static".into()
        } else {
            "dhcp".into()
        });
        addr.set(r.address.clone().unwrap_or_default());
        gw.set(r.gateway.clone().unwrap_or_default());
        dns.set(r.dns.join(", "));
        bmode.set(
            r.bond
                .as_ref()
                .map(|b| b.mode.clone())
                .unwrap_or_else(|| "active-backup".into()),
        );
    };
    let load = move || {
        spawn_local(async move {
            let l = Load::from(netapi::mgmt_view().await);
            if let Load::Ready(m) = &l {
                if !horcrux_ui_base::while_mounted!(dirty_loaded.try_get_untracked()) {
                    fill(m);
                    dirty_loaded.set(true);
                }
                let dl = m
                    .pending_confirm
                    .as_ref()
                    .and_then(|p| p.get("deadline"))
                    .and_then(|d| d.as_i64());
                if let Some(d) = dl {
                    if horcrux_ui_base::while_mounted!(roll.try_get_untracked()).is_none() {
                        roll.set(Some(d));
                    }
                }
            }
            view_.set(l);
            if let Ok(i) = api::list_host_interfaces().await {
                ifaces.set(i);
            }
        });
    };
    let refresh = poll(10, load);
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
        roll.get()
            .map(|d| (d - now.get()).max(0) as u32)
            .unwrap_or(0)
    });
    create_effect(move |_| {
        if roll.get().is_some() && seconds_left.get() == 0 {
            roll.set(None);
            ui.info("Not kept: the node put the old management link back.");
            refresh.call(());
        }
    });

    // The layout the form describes.
    let draft = Signal::derive(move || -> Option<MgmtRecord> {
        let old = view_.with(|v| v.ready().map(|m| m.record.clone()))?;
        let cards = nics.get();
        let v = vlan.get().trim().parse::<u16>().ok();
        let stat = mode.get() == "static";
        let bond = if cards.len() > 1 {
            let mut b = old.bond.clone().unwrap_or(MgmtBond {
                name: "bond0".into(),
                mode: "active-backup".into(),
                miimon: 100,
                xmit_hash_policy: None,
                lacp_rate: None,
                primary: None,
            });
            b.mode = bmode.get();
            Some(b)
        } else {
            None
        };
        let base = match &bond {
            Some(b) => b.name.clone(),
            None => cards.first().cloned().unwrap_or_default(),
        };
        Some(MgmtRecord {
            interfaces: cards,
            bond,
            vlan: v,
            address_interface: join_vlan(&base, v),
            mode: if stat { "static".into() } else { "dhcp".into() },
            address: stat
                .then(|| addr.get().trim().to_string())
                .filter(|a| !a.is_empty()),
            gateway: stat
                .then(|| gw.get().trim().to_string())
                .filter(|a| !a.is_empty()),
            dns: if stat {
                split_list(&dns.get())
            } else {
                old.dns.clone()
            },
            ..old
        })
    });
    let vlan_bad = Signal::derive(move || {
        !vlan.get().trim().is_empty() && vlan.get().trim().parse::<u16>().is_err()
    });
    let items = Signal::derive(move || {
        let Some(old) = view_.with(|v| v.ready().map(|m| m.record.clone())) else {
            return vec![];
        };
        let Some(new) = draft.get() else {
            return vec![];
        };
        diff(
            &old,
            &new,
            if when.get() == "now" {
                "now, with roll-back"
            } else {
                "at next boot"
            },
        )
    });
    let problem = Signal::derive(move || {
        if vlan_bad.get() {
            return Some("A VLAN id is 1 to 4094; leave it empty for untagged.".to_string());
        }
        if items.get().is_empty() {
            return None;
        }
        draft.get().and_then(|d| check(&d).err())
    });

    let apply = Callback::new(move |_| {
        let Some(new) = draft.get_untracked() else {
            return;
        };
        if let Err(m) = check(&new) {
            ui.bad(m);
            return;
        }
        let now_ = when.get_untracked() == "now";
        busy.set(true);
        let old_addrs = view_.with_untracked(|v| {
            v.ready()
                .map(|m| m.live.addresses.clone())
                .unwrap_or_default()
        });
        spawn_local(async move {
            match netapi::mgmt_save(&new, now_, 120).await {
                Ok(r) => {
                    if now_ && r.pending_confirm {
                        let d = r
                            .rollback_deadline
                            .map(|d| d as i64)
                            .unwrap_or(now_secs() + 120);
                        now.set(now_secs());
                        let changed = new.mode == "static"
                            && new.address.as_ref().is_some_and(|a| {
                                !old_addrs
                                    .iter()
                                    .any(|o| o.split('/').next() == a.split('/').next())
                            });
                        new_url.set(changed.then(|| {
                            new.address
                                .clone()
                                .unwrap_or_default()
                                .split('/')
                                .next()
                                .unwrap_or("")
                                .to_string()
                        }));
                        roll.set(Some(d));
                    } else if now_ && r.applied {
                        ui.info("Applied now. This node has no roll-back timer installed (horcrux-netguard), so nothing will undo it if the link is wrong.");
                    } else if r.applied {
                        ui.ok("Applied.");
                    } else {
                        ui.ok("Saved. It takes effect at the next boot; the running link is untouched.");
                    }
                    dirty_loaded.set(false);
                }
                Err(e) => ui.bad(format!("Nothing was changed: {}", e.message)),
            }
            busy.set(false);
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    });
    let discard = Callback::new(move |_| {
        if let Some(m) = view_.with_untracked(|v| v.ready().cloned()) {
            fill(&m);
        }
    });
    let answer = move |keep: bool| {
        roll.set(None);
        new_url.set(None);
        spawn_local(async move {
            match netapi::mgmt_answer(keep).await {
                Ok(()) => {
                    if keep {
                        ui.ok("Kept. The new management link is the saved one.")
                    } else {
                        ui.ok("Rolled back to the old management link.")
                    }
                }
                Err(e) => ui.bad(format!("The node did not take the answer: {}", e.message)),
            }
            dirty_loaded.set(false);
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };

    // Cards that can carry the management link: wired NICs and bonds the node lists, plus whatever it uses now.
    let nic_choices = Signal::derive(move || -> Vec<String> {
        let mut names: Vec<String> = view_.with(|v| {
            v.ready()
                .map(|m| m.record.interfaces.clone())
                .unwrap_or_default()
        });
        for i in ifaces.get() {
            if matches!(i.kind.as_str(), "physical" | "bond") && !names.contains(&i.name) {
                names.push(i.name);
            }
        }
        names
    });

    let ready = create_memo(move |_| view_.with(|v| v.ready().is_some()));
    let mode_seg = create_rw_signal("dhcp");
    create_effect(move |_| {
        let m = mode.get();
        let want = if m == "static" { "static" } else { "dhcp" };
        if mode_seg.get_untracked() != want {
            mode_seg.set(want);
        }
    });
    create_effect(move |_| mode.set(mode_seg.get().to_string()));
    let state_card = move || {
        view_.with(|v| {
            v.ready().map(|m| {
                let r = m.record.clone();
                let live = m.live.clone();
                let healthy = live.address_interface_up && !live.addresses.is_empty();
                view! {
                    <div class="kv">
                        <div class="k">"State"</div>
                        <div>{if healthy { view! { <IconChip state="ok" icon="check" label="Healthy"/> }.into_view() } else { view! { <IconChip state="bad" icon="err" label="The link is down"/> }.into_view() }}</div>
                        <div class="k">"Address"</div><div class="mono" data-testid="mgmt-address">{if live.addresses.is_empty() { "none".to_string() } else { live.addresses.join(", ") }}</div>
                        <div class="k">"On"</div><div class="mono" data-testid="mgmt-iface">{r.address_interface.clone()}</div>
                        <div class="k">"Addressing"</div><div>{if r.mode == "static" { "Fixed address".to_string() } else { "DHCP".to_string() }}</div>
                        {r.gateway.clone().map(|g| view! { <div class="k">"Gateway"</div><div class="mono">{g}</div> })}
                        {(!r.dns.is_empty()).then(|| view! { <div class="k">"DNS"</div><div class="mono">{r.dns.join(", ")}</div> })}
                        {r.vlan.map(|v| view! { <div class="k">"VLAN"</div><div>{v}</div> })}
                        <div class="k">{if r.interfaces.len() > 1 { "Bond members" } else { "Network card" }}</div>
                        <div class="row wrap">{live.members.iter().map(|mb| {
                            let up = mb.link == "up";
                            view! { <span class="st"><i class=if up { "dot running" } else { "dot stopped" }></i><span class="mono">{mb.name.clone()}</span><span class="muted">{format!(" {}", mb.link)}</span></span> }
                        }).collect_view()}</div>
                        {live.bond_mode.clone().map(|b| view! { <div class="k">"Bond mode"</div><div>{b}</div> })}
                        {live.active_member.clone().map(|a| view! { <div class="k">"Carrying traffic"</div><div class="mono">{a}</div> })}
                        {live.lacp_partner.clone().map(|p| view! { <div class="k">"LACP partner"</div><div class="mono">{p}</div> })}
                    </div>
                }
            })
        })
    };
    let says = Signal::derive(move || {
        if when.get() == "now" {
            "Applied to the running link with a 2 minute roll-back timer. Keep it, or it is undone by itself."
        } else {
            "Saved for the next boot. The running link is not touched."
        }
    });
    let when_seg = create_rw_signal("now");
    create_effect(move |_| when.set(when_seg.get()));

    view! {
        <div class="page" data-testid="network-management">
            <NetHead active="/network/management" title="Network" sub="The address this node is reached on."/>
            {move || not_ready(view_.get(), refresh)}
            <Show when=move || ready.get() fallback=|| ()>
                <div class="cols">
                    <Card title="Right now" icon="net" sub=Signal::derive(move || format!("Checked {}", clock::time(now_secs())))>{state_card}</Card>
                    <Card title="Change it" icon="net" sub="Nothing is written until you press Apply.".to_string()>
                        <div class="frm">
                            <Field label="Network cards" hint="Two or more make a bond.">
                                <div class="row wrap">{move || nic_choices.get().into_iter().map(|name| {
                                    let n = name.clone(); let n2 = n.clone();
                                    let on = Signal::derive(move || nics.with(|p| p.contains(&n2)));
                                    view! { <button type="button" class="chip" class:on=move || on.get() data-testid=format!("mgmt-nic-{n}")
                                        on:click=move |_| nics.update(|p| if let Some(x) = p.iter().position(|q| *q == n) { p.remove(x); } else { p.push(n.clone()); })>{name.clone()}</button> }
                                }).collect_view()}</div>
                            </Field>
                            {move || (nics.with(|n| n.len()) > 1).then(|| view! {
                                <Field label="Bond mode" hint="Active backup works with any switch."><select class="in" aria-label="Bond mode" on:change=move |e| bmode.set(event_target_value(&e))>
                                    {super::bridges::BOND_MODES.iter().map(|(v, l)| view! { <option value=*v selected=move || bmode.get() == *v>{*l}</option> }).collect_view()}</select></Field>
                            })}
                            <Field label="VLAN" hint="Empty = untagged."><input class="in mono" type="text" inputmode="numeric" aria-label="VLAN id" data-testid="mgmt-vlan" prop:value=move || vlan.get() on:input=move |e| vlan.set(event_target_value(&e))/></Field>
                            <Field label="Addressing"><Seg options=vec![("dhcp", "DHCP"), ("static", "Fixed address")] value=mode_seg/></Field>
                            {move || (mode.get() == "static").then(|| view! {
                                <Field label="Address" hint="With its prefix length."><Txt value=addr label="Address" placeholder="192.0.2.10/24" testid="mgmt-addr" mono=true/></Field>
                                <Field label="Gateway"><Txt value=gw label="Gateway" placeholder="192.0.2.1" mono=true/></Field>
                                <Field label="DNS servers" hint="Separate with commas."><Txt value=dns label="DNS servers" placeholder="192.0.2.1" mono=true/></Field>
                            })}
                            <Field label="When" hint="Now: tests the new link and rolls it back by itself if you cannot reach it. At next boot: never risks the connection.".to_string()>
                                <Seg options=vec![("now", "Now"), ("boot", "At next boot")] value=when_seg/>
                            </Field>
                        </div>
                        {move || problem.get().map(|p| view! { <div class="banner warn" role="status" data-testid="mgmt-problem"><div class="grow">{p}</div></div> })}
                    </Card>
                </div>
            </Show>
            <PendingBar items=items on_apply=apply on_discard=discard apply_label="Apply" says="Now: applied to the running link with a 2 minute roll-back timer; keep it or it is undone. At next boot: saved, the running link is not touched."/>
            {move || roll.get().map(|_| {
                let url = new_url.get();
                view! {
                    <RollbackDialog title="Keep the new management link?"
                        body=match url { Some(u) => format!("The node should now answer on {u}. Open that address in another tab to check. If you cannot reach it, do nothing: the old link comes back by itself."), None => "The new link is live. If you lost the connection, do nothing: the old link comes back by itself.".to_string() }
                        seconds_left=seconds_left on_keep=Callback::new(move |_| answer(true)) on_rollback=Callback::new(move |_| answer(false))/>
                }
            })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec() -> MgmtRecord {
        MgmtRecord {
            version: 1,
            interfaces: vec!["eno1".into()],
            bond: None,
            vlan: None,
            address_interface: "eno1".into(),
            mode: "dhcp".into(),
            address: None,
            gateway: None,
            dns: vec![],
            stack: None,
        }
    }

    #[test]
    fn no_change_no_lines() {
        assert!(diff(&rec(), &rec(), "now").is_empty());
    }

    #[test]
    fn static_address_is_described() {
        let mut n = rec();
        n.mode = "static".into();
        n.address = Some("192.0.2.10/24".into());
        n.gateway = Some("192.0.2.1".into());
        let d = diff(&rec(), &n, "now");
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].what, "Address: DHCP → 192.0.2.10/24");
        assert_eq!(d[1].what, "Gateway: none → 192.0.2.1");
    }

    #[test]
    fn checks_catch_what_the_node_would_refuse() {
        let mut n = rec();
        assert!(check(&n).is_ok());
        n.interfaces.push("eno2".into());
        assert!(check(&n).unwrap_err().contains("bond"));
        n.interfaces.pop();
        n.vlan = Some(5000);
        assert!(check(&n).unwrap_err().contains("1 to 4094"));
        n.vlan = None;
        n.mode = "static".into();
        assert!(check(&n).unwrap_err().contains("prefix"));
        n.address = Some("192.0.2.10/24".into());
        n.gateway = Some("nope".into());
        assert!(check(&n).unwrap_err().contains("gateway"));
        n.gateway = None;
        assert!(check(&n).is_ok());
        n.interfaces.clear();
        assert!(check(&n).is_err());
    }
}

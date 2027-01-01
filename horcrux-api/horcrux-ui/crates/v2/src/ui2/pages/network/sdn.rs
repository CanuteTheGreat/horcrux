//! SDN: zones (how a virtual network reaches the wire), VNets (each one is a Linux bridge guests plug into), subnets with
//! IPAM (address use, allocate, release). The VNet table shows the bridge the node really has for each VNet.

use super::super::super::components::table::RowActions;
use super::super::super::components::*;
use super::super::super::icons::Icon;
use super::super::super::ui::{use_ui, DialogSpec};
use super::shared::*;
use crate::api::sdn_zones::{
    self as sdn, AllocateRequest, Allocation, IpamView, Subnet, VNet, VNetStatus, Zone,
};
use leptos::*;
use std::rc::Rc;

fn opt(s: String) -> Option<String> {
    Some(s.trim().to_string()).filter(|x| !x.is_empty())
}

pub fn zone_kind(t: &str) -> &'static str {
    match t {
        "simple" => "Simple: isolated bridge",
        "vlan" => "VLAN on an uplink",
        "qinq" => "QinQ: stacked VLAN",
        "vxlan" => "VXLAN tunnel to peers",
        _ => "Other",
    }
}

#[component]
pub fn Sdn() -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let part = create_rw_signal("zones");
    let zones = create_rw_signal(Load::<Vec<Zone>>::Loading);
    let vnets = create_rw_signal(Load::<Vec<VNet>>::Loading);
    let subnets = create_rw_signal(Load::<Vec<Subnet>>::Loading);
    let status = create_rw_signal(Vec::<VNetStatus>::new());
    let ipam = create_rw_signal(None::<IpamView>);
    let open_subnet = create_rw_signal(None::<String>);
    let busy = create_rw_signal(false);
    let (zs, vs, ss, is) = (
        create_rw_signal(("id", true)),
        create_rw_signal(("id", true)),
        create_rw_signal(("cidr", true)),
        create_rw_signal(("ip", true)),
    );
    let z_id = create_rw_signal(String::new());
    let z_type = create_rw_signal("simple".to_string());
    let z_uplink = create_rw_signal(String::new());
    let z_outer = create_rw_signal(String::new());
    let z_local = create_rw_signal(String::new());
    let z_peers = create_rw_signal(String::new());
    let z_mtu = create_rw_signal(String::new());
    let v_id = create_rw_signal(String::new());
    let v_zone = create_rw_signal(String::new());
    let v_tag = create_rw_signal(String::new());
    let v_aware = create_rw_signal(false);
    let s_vnet = create_rw_signal(String::new());
    let s_cidr = create_rw_signal(String::new());
    let s_gw = create_rw_signal(String::new());
    let s_snat = create_rw_signal(false);
    let a_ip = create_rw_signal(String::new());
    let a_host = create_rw_signal(String::new());
    let a_mac = create_rw_signal(String::new());

    let load = move || {
        spawn_local(async move {
            zones.set(Load::from(sdn::list_zones().await));
            vnets.set(Load::from(sdn::list_vnets().await));
            subnets.set(Load::from(sdn::list_subnets().await));
            if let Ok(s) = sdn::sdn_status().await {
                status.set(s);
            }
            if let Some(id) = horcrux_ui_base::while_mounted!(open_subnet.try_get_untracked()) {
                ipam.set(sdn::get_ipam(&id).await.ok());
            }
        });
    };
    let refresh = poll(10, load);
    create_effect(move |_| match open_subnet.get() {
        Some(id) => spawn_local(async move { ipam.set(sdn::get_ipam(&id).await.ok()) }),
        None => ipam.set(None),
    });

    let zone_rows: Signal<Vec<Zone>> =
        create_memo(move |_| zones.with(|z| z.ready().cloned().unwrap_or_default())).into();
    let vnet_rows: Signal<Vec<VNet>> =
        create_memo(move |_| vnets.with(|z| z.ready().cloned().unwrap_or_default())).into();
    let subnet_rows: Signal<Vec<Subnet>> =
        create_memo(move |_| subnets.with(|z| z.ready().cloned().unwrap_or_default())).into();
    let alloc_rows: Signal<Vec<Allocation>> = create_memo(move |_| {
        ipam.with(|i| {
            i.as_ref()
                .map(|i| i.allocations.clone())
                .unwrap_or_default()
        })
    })
    .into();

    let done = move |what: String, r: Result<(), crate::api::ApiError>| {
        match r {
            Ok(()) => ui.ok(what),
            Err(e) => ui.bad(format!("Not done: {}", e.message)),
        }
        refresh.call(());
    };
    let add_zone = move |_| {
        let kind = z_type.get_untracked();
        let id = z_id.get_untracked().trim().to_string();
        if id.is_empty() {
            ui.bad("Give the zone an id, e.g. lab.");
            return;
        }
        if (kind == "vlan" || kind == "qinq") && z_uplink.get_untracked().trim().is_empty() {
            ui.bad("A VLAN or QinQ zone needs the uplink interface it rides on.");
            return;
        }
        if kind == "vxlan" && z_local.get_untracked().trim().is_empty() {
            ui.bad("A VXLAN zone needs this node's own address.");
            return;
        }
        let z = Zone {
            id: id.clone(),
            zone_type: kind.clone(),
            description: String::new(),
            uplink: if kind == "vlan" || kind == "qinq" {
                opt(z_uplink.get_untracked())
            } else {
                None
            },
            local_ip: if kind == "vxlan" {
                opt(z_local.get_untracked())
            } else {
                None
            },
            peers: if kind == "vxlan" {
                split_list(&z_peers.get_untracked())
            } else {
                vec![]
            },
            mtu: z_mtu.get_untracked().trim().parse().ok(),
            dst_port: None,
            outer_vlan: if kind == "qinq" {
                z_outer.get_untracked().trim().parse().ok()
            } else {
                None
            },
        };
        spawn_local(async move {
            let r = sdn::create_zone(&z).await.map(|_| ());
            if r.is_ok() {
                z_id.set(String::new());
            }
            done(format!("Zone {id} created."), r);
        });
    };
    let add_vnet = move |_| {
        let id = v_id.get_untracked().trim().to_string();
        if id.is_empty() || v_zone.get_untracked().is_empty() {
            ui.bad("A VNet needs a name and the zone it belongs to.");
            return;
        }
        let v = VNet {
            id: id.clone(),
            zone: v_zone.get_untracked(),
            alias: None,
            tag: v_tag.get_untracked().trim().parse().ok(),
            vlan_aware: v_aware.get_untracked(),
        };
        spawn_local(async move {
            let r = sdn::create_vnet(&v).await.map(|_| ());
            if r.is_ok() {
                v_id.set(String::new());
            }
            done(
                format!(
                    "VNet {id} created: bridge {id} exists on this node. Guests can use it now."
                ),
                r,
            );
        });
    };
    let add_subnet = move |_| {
        let vnet = s_vnet.get_untracked();
        if vnet.is_empty() || s_cidr.get_untracked().trim().is_empty() {
            ui.bad("A subnet needs a VNet and a network, e.g. 10.50.0.0/24.");
            return;
        }
        let s = Subnet {
            id: String::new(),
            vnet: vnet.clone(),
            cidr: s_cidr.get_untracked().trim().to_string(),
            gateway: opt(s_gw.get_untracked()),
            snat: s_snat.get_untracked(),
        };
        spawn_local(async move {
            let r = sdn::create_subnet(&vnet, &s).await.map(|_| ());
            if r.is_ok() {
                s_cidr.set(String::new());
                s_gw.set(String::new());
            }
            done(format!("Subnet {} added to {vnet}.", s.cidr), r);
        });
    };
    let confirm_delete = move |what: &'static str, id: String, body: String| {
        ui.confirm(DialogSpec {
            title: format!("Delete {what} {id}?"),
            body,
            confirm: "Delete".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let id = id.clone();
                spawn_local(async move {
                    let r = match what {
                        "zone" => sdn::delete_zone(&id).await,
                        "VNet" => sdn::delete_vnet(&id).await,
                        _ => sdn::delete_subnet(&id).await,
                    };
                    done(format!("{what} {id} deleted."), r);
                });
            }),
        });
    };
    let apply_all = move |_| {
        busy.set(true);
        spawn_local(async move {
            match sdn::apply_all().await {
                Ok(rs) => {
                    let bad: Vec<String> = rs
                        .iter()
                        .filter(|r| !r.ok)
                        .map(|r| format!("{}: {}", r.target, r.error.clone().unwrap_or_default()))
                        .collect();
                    if bad.is_empty() {
                        ui.ok(format!(
                            "Applied: {} items are as configured on this node.",
                            rs.len()
                        ))
                    } else {
                        ui.bad(format!("Applied, but {}", bad.join("; ")))
                    }
                }
                Err(e) => ui.bad(format!("Not applied: {}", e.message)),
            }
            busy.set(false);
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };
    let allocate = move |_| {
        let Some(id) = open_subnet.get_untracked() else {
            return;
        };
        let r = AllocateRequest {
            ip: opt(a_ip.get_untracked()),
            hostname: opt(a_host.get_untracked()),
            mac: opt(a_mac.get_untracked()),
        };
        spawn_local(async move {
            match sdn::allocate_ip(&id, &r).await {
                Ok(a) => {
                    ui.ok(format!("{} reserved.", a.ip));
                    a_ip.set(String::new());
                    a_host.set(String::new());
                    a_mac.set(String::new());
                }
                Err(e) => ui.bad(format!("Nothing reserved: {}", e.message)),
            }
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };

    let zone_cols = vec![
        Col::new("id", "Zone", |z: &Zone| {
            view! { <b>{z.id.clone()}</b> }.into_view()
        })
        .sort(|a, b| a.id.cmp(&b.id)),
        Col::new("type", "How it reaches the wire", |z: &Zone| {
            view! { <span>{zone_kind(&z.zone_type)}</span> }.into_view()
        }),
        Col::new("with", "Uplink / peers", |z: &Zone| {
            let t = match (&z.uplink, &z.local_ip) {
                (Some(u), _) => u.clone(),
                (None, Some(l)) => format!("{l} → {}", z.peers.join(", ")),
                _ => String::new(),
            };
            view! { <span class="mono muted">{t}</span> }.into_view()
        })
        .hide_phone(),
        Col::new("mtu", "MTU", |z: &Zone| {
            view! { <span class="muted">{z.mtu.map(|m| m.to_string()).unwrap_or_default()}</span> }
                .into_view()
        })
        .hide_phone()
        .right(),
    ];
    let zone_actions: RowActions<Zone> = Rc::new(move |z: &Zone| {
        let id = z.id.clone();
        let n = vnets.with(|v| {
            v.ready()
                .map(|l| l.iter().filter(|x| x.zone == id).count())
                .unwrap_or(0)
        });
        view! { <button class="btn sm ghost danger" type="button" aria-label=format!("Delete {id}") on:click=move |_| confirm_delete("zone", id.clone(),
            format!("The zone is removed from this node now.{}", if n > 0 { format!(" {n} VNets use it and stop working.") } else { String::new() }))><Icon name="trash" class="sm"/></button> }.into_view()
    });
    let vnet_cols = vec![
        Col::new("id", "VNet", |v: &VNet| view! { <b class="mono">{v.id.clone()}</b> }.into_view()).sort(|a, b| a.id.cmp(&b.id)),
        Col::new("zone", "Zone", |v: &VNet| view! { <span>{v.zone.clone()}</span> }.into_view()),
        Col::new("tag", "VLAN", |v: &VNet| view! { <span class="muted">{v.tag.map(|t| t.to_string()).unwrap_or_default()}{if v.vlan_aware { " · aware" } else { "" }}</span> }.into_view()).hide_phone(),
        Col::new("state", "On this node", move |v: &VNet| {
            let st = status.with(|s| s.iter().find(|x| x.vnet == v.id).cloned());
            match st {
                None => view! { <span class="muted">"—"</span> }.into_view(),
                Some(s) if !s.bridge_present => view! { <StatusChip state="failed" label=s.error.clone().unwrap_or_else(|| "Bridge missing".into())/> }.into_view(),
                Some(s) => view! { <span><StatusChip state=if s.up { "running" } else { "stopped" } label=if s.up { "Up" } else { "Down" }/><span class="mono muted">{format!(" {}", s.addresses.join(", "))}</span></span> }.into_view(),
            }
        }),
    ];
    let vnet_actions: RowActions<VNet> = Rc::new(move |v: &VNet| {
        let id = v.id.clone();
        view! { <button class="btn sm ghost danger" type="button" aria-label=format!("Delete {id}") on:click=move |_| confirm_delete("VNet", id.clone(), "The bridge is removed from this node now; guests on it lose their network.".into())><Icon name="trash" class="sm"/></button> }.into_view()
    });
    let subnet_cols = vec![
        Col::new("cidr", "Subnet", move |s: &Subnet| {
            let id = s.id.clone(); let id2 = id.clone();
            view! { <button class="btn sm ghost" type="button" data-testid="sdn-open-subnet" on:click=move |_| open_subnet.update(|o| *o = if o.as_deref() == Some(id2.as_str()) { None } else { Some(id2.clone()) })><b class="mono">{s.cidr.clone()}</b></button> }.into_view()
        }).sort(|a, b| a.cidr.cmp(&b.cidr)),
        Col::new("vnet", "VNet", |s: &Subnet| view! { <span class="mono">{s.vnet.clone()}</span> }.into_view()),
        Col::new("gw", "Gateway", |s: &Subnet| view! { <span class="mono muted">{s.gateway.clone().unwrap_or_default()}</span> }.into_view()).hide_phone(),
        Col::new("snat", "Out to the internet", |s: &Subnet| view! { <span class="muted">{if s.snat { "masquerade" } else { "no" }}</span> }.into_view()).hide_phone(),
    ];
    let subnet_actions: RowActions<Subnet> = Rc::new(move |s: &Subnet| {
        let id = s.id.clone();
        view! { <button class="btn sm ghost danger" type="button" aria-label=format!("Delete {}", s.cidr) on:click=move |_| confirm_delete("subnet", id.clone(), "Its address records are deleted with it.".into())><Icon name="trash" class="sm"/></button> }.into_view()
    });
    let alloc_cols = || {
        vec![
            Col::new("ip", "Address", |a: &Allocation| {
                view! { <b class="mono">{a.ip.clone()}</b> }.into_view()
            })
            .sort(|a, b| a.ip.cmp(&b.ip)),
            Col::new("host", "Name", |a: &Allocation| {
                view! { <span>{a.hostname.clone().unwrap_or_default()}</span> }.into_view()
            }),
            Col::new("kind", "Kind", |a: &Allocation| {
                view! { <span class="muted">{a.kind.clone()}</span> }.into_view()
            })
            .hide_phone(),
            Col::new("mac", "MAC", |a: &Allocation| {
                view! { <span class="mono faint">{a.mac.clone().unwrap_or_default()}</span> }
                    .into_view()
            })
            .hide_phone(),
        ]
    };
    let alloc_actions = move || -> RowActions<Allocation> {
        Rc::new(move |a: &Allocation| {
            let (sub, ip) = (a.subnet.clone(), a.ip.clone());
            view! { <button class="btn sm ghost danger" type="button" aria-label=format!("Release {ip}") on:click=move |_| { let (sub, ip) = (sub.clone(), ip.clone()); spawn_local(async move { let r = sdn::release_ip(&sub, &ip).await; done(format!("{ip} released."), r); }) }><Icon name="trash" class="sm"/></button> }.into_view()
        })
    };

    let sub = Signal::derive(move || {
        zones.with(|z| {
            z.ready()
                .map(|z| {
                    format!(
                        "{} zones, {} VNets",
                        z.len(),
                        vnets.with(|v| v.ready().map(|v| v.len()).unwrap_or(0))
                    )
                })
                .unwrap_or_default()
        })
    });
    let vis = move |p: &'static str| move || if part.get() == p { "" } else { "none" };

    view! {
        <div class="page" data-testid="network-sdn">
            <NetHead active="/network/sdn" title="Network" sub=sub>
                <button class="btn" type="button" disabled=move || busy.get() data-testid="sdn-apply" title="Make this node match the configuration" on:click=apply_all>"Apply configuration"</button>
            </NetHead>
            <div class="muted" style="margin-bottom:10px">"A zone says how a VNet reaches the wire. Each VNet becomes a bridge on this node that guests plug into; a subnet puts the gateway on it and can masquerade traffic out. The configuration is per node and re-applied when Horcrux starts."</div>
            <Seg options=vec![("zones", "Zones"), ("vnets", "VNets"), ("subnets", "Subnets & addresses")] value=part/>
            <div style="height:10px"></div>
            <div style:display=vis("zones")>
                <Card title="Create zone" icon="plus">
                    <div class="row wrap">
                        <input class="in mono" style="width:120px" aria-label="Zone id" placeholder="lab" data-testid="sdn-z-id" prop:value=move || z_id.get() on:input=move |e| z_id.set(event_target_value(&e))/>
                        <select class="in" style="width:auto" aria-label="Zone type" data-testid="sdn-z-type" on:change=move |e| z_type.set(event_target_value(&e))>
                            <option value="simple">"Simple (isolated bridge)"</option><option value="vlan">"VLAN"</option><option value="qinq">"QinQ (stacked VLAN)"</option><option value="vxlan">"VXLAN"</option></select>
                        {move || matches!(z_type.get().as_str(), "vlan" | "qinq").then(|| view! { <input class="in mono" style="width:120px" aria-label="Uplink" placeholder="uplink eth0" prop:value=move || z_uplink.get() on:input=move |e| z_uplink.set(event_target_value(&e))/> })}
                        {move || (z_type.get() == "qinq").then(|| view! { <input class="in mono" style="width:110px" aria-label="Service VLAN" placeholder="S-VLAN 200" prop:value=move || z_outer.get() on:input=move |e| z_outer.set(event_target_value(&e))/> })}
                        {move || (z_type.get() == "vxlan").then(|| view! {
                            <input class="in mono" style="width:140px" aria-label="This node" placeholder="this node 10.0.0.11" prop:value=move || z_local.get() on:input=move |e| z_local.set(event_target_value(&e))/>
                            <input class="in mono" style="width:200px" aria-label="Peers" placeholder="peers 10.0.0.12, 10.0.0.13" prop:value=move || z_peers.get() on:input=move |e| z_peers.set(event_target_value(&e))/> })}
                        <input class="in mono" style="width:90px" aria-label="MTU" placeholder="MTU" prop:value=move || z_mtu.get() on:input=move |e| z_mtu.set(event_target_value(&e))/>
                        <button class="btn pri" type="button" data-testid="sdn-z-create" on:click=add_zone>"Create"</button>
                    </div>
                </Card>
                <div style="height:10px"></div>
                {move || not_ready(zones.get(), refresh)}
                <DataTable rows=zone_rows cols=zone_cols key=|z: &Zone| z.id.clone() sort=zs actions=zone_actions testid="sdn-zones" label="Zones"
                    empty=frag(move || zones.with(|r| r.ready().is_some()).then(|| view! { <EmptyState icon="net" title="No zones" text="Start with a simple zone: an isolated bridge for guests that only talk to each other."/> }).into_view())/>
            </div>
            <div style:display=vis("vnets")>
                <Card title="Create VNet" icon="plus">
                    <div class="row wrap">
                        <input class="in mono" style="width:120px" aria-label="VNet name" placeholder="net1" data-testid="sdn-v-id" prop:value=move || v_id.get() on:input=move |e| v_id.set(event_target_value(&e))/>
                        <select class="in" style="width:auto" aria-label="Zone" data-testid="sdn-v-zone" on:change=move |e| v_zone.set(event_target_value(&e))>
                            <option value="">"Zone…"</option>{move || zone_rows.get().into_iter().map(|z| view! { <option value=z.id.clone()>{z.id.clone()}</option> }).collect_view()}</select>
                        <input class="in mono" style="width:90px" aria-label="VLAN tag" placeholder="VLAN tag" prop:value=move || v_tag.get() on:input=move |e| v_tag.set(event_target_value(&e))/>
                        <label class="row"><Toggle on=v_aware label="VLAN-aware"/><span class="muted">"VLAN-aware"</span></label>
                        <button class="btn pri" type="button" data-testid="sdn-v-create" on:click=add_vnet>"Create"</button>
                    </div>
                </Card>
                <div style="height:10px"></div>
                {move || not_ready(vnets.get(), refresh)}
                <DataTable rows=vnet_rows cols=vnet_cols key=|v: &VNet| v.id.clone() sort=vs actions=vnet_actions testid="sdn-vnets" label="VNets"
                    empty=frag(move || vnets.with(|r| r.ready().is_some()).then(|| view! { <EmptyState icon="net" title="No VNets" text="Create a zone first, then a VNet in it."/> }).into_view())/>
            </div>
            <div style:display=vis("subnets")>
                <Card title="Create subnet" icon="plus">
                    <div class="row wrap">
                        <select class="in" style="width:auto" aria-label="VNet" data-testid="sdn-s-vnet" on:change=move |e| s_vnet.set(event_target_value(&e))>
                            <option value="">"VNet…"</option>{move || vnet_rows.get().into_iter().map(|v| view! { <option value=v.id.clone()>{v.id.clone()}</option> }).collect_view()}</select>
                        <input class="in mono" style="width:150px" aria-label="Network" placeholder="10.50.0.0/24" data-testid="sdn-s-cidr" prop:value=move || s_cidr.get() on:input=move |e| s_cidr.set(event_target_value(&e))/>
                        <input class="in mono" style="width:130px" aria-label="Gateway" placeholder="gateway" prop:value=move || s_gw.get() on:input=move |e| s_gw.set(event_target_value(&e))/>
                        <label class="row"><Toggle on=s_snat label="Masquerade"/><span class="muted">"Masquerade to the internet"</span></label>
                        <button class="btn pri" type="button" data-testid="sdn-s-create" on:click=add_subnet>"Create"</button>
                    </div>
                </Card>
                <div style="height:10px"></div>
                {move || not_ready(subnets.get(), refresh)}
                <DataTable rows=subnet_rows cols=subnet_cols key=|s: &Subnet| s.id.clone() sort=ss actions=subnet_actions testid="sdn-subnets" label="Subnets"
                    empty=frag(move || subnets.with(|r| r.ready().is_some()).then(|| view! { <EmptyState icon="net" title="No subnets" text="A subnet gives a VNet its gateway address and an address pool."/> }).into_view())/>
                {move || ipam.get().map(|i| { let (total, used) = (i.total, i.used); view! {
                    <Card title="Addresses" icon="net" sub=format!("{}: {} used, {} free of {}", i.subnet, i.used, i.free, i.total)>
                        <Bar pct=Signal::derive(move || if total == 0 { 0.0 } else { used as f64 * 100.0 / total as f64 }) label=format!("{used} of {total} addresses used")/>
                        <div class="row wrap" style="margin:8px 0">
                            <input class="in mono" style="width:130px" aria-label="Address" placeholder="next free" prop:value=move || a_ip.get() on:input=move |e| a_ip.set(event_target_value(&e))/>
                            <input class="in" style="width:130px" aria-label="Name" placeholder="name" prop:value=move || a_host.get() on:input=move |e| a_host.set(event_target_value(&e))/>
                            <input class="in mono" style="width:150px" aria-label="MAC" placeholder="MAC (optional)" prop:value=move || a_mac.get() on:input=move |e| a_mac.set(event_target_value(&e))/>
                            <button class="btn pri" type="button" data-testid="sdn-a-add" on:click=allocate>"Reserve"</button>
                        </div>
                    </Card>
                } })}
                {move || (open_subnet.get().is_some()).then(|| view! {
                    <DataTable rows=alloc_rows cols=alloc_cols() key=|a: &Allocation| a.ip.clone() sort=is actions=alloc_actions() testid="sdn-ipam" label="Reserved addresses"
                        empty=frag(|| view! { <div class="muted" style="padding:10px">"Nothing reserved in this subnet."</div> }.into_view())/>
                })}
            </div>
        </div>
    }
}

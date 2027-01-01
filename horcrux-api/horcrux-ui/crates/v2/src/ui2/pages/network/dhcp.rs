//! DHCP & DNS per network: a server on a bridge or VNet. Create it from the bridge (the range is suggested from the
//! bridge's own address), see who holds a lease right now, pin an address to a MAC, delete the network.

use super::super::super::clock;
use super::super::super::components::table::RowActions;
use super::super::super::components::*;
use super::super::super::icons::Icon;
use super::super::super::ui::{use_ui, DialogSpec};
use super::shared::*;
use crate::api::{self, BridgeInfo, DhcpLease, DhcpNetwork, DhcpStaticLease};
use leptos::*;
use std::collections::HashMap;
use std::rc::Rc;

/// Suggested server address, range and gateway for a bridge address like 10.10.0.1/24 (a /24 or wider is assumed to have
/// its host part in the last octet; anything else gets no suggestion).
pub fn suggest(addr_cidr: &str) -> Option<(String, String, String)> {
    let (ip, n) = addr_cidr.split_once('/')?;
    let n: u8 = n.parse().ok()?;
    let o: Vec<u8> = ip
        .split('.')
        .map(|x| x.parse().ok())
        .collect::<Option<Vec<_>>>()?;
    if o.len() != 4 || !(16..=29).contains(&n) {
        return None;
    }
    let (start, end) = if n <= 24 { (100u8, 200u8) } else { return None };
    Some((
        ip.to_string(),
        format!("{}.{}.{}.{start}", o[0], o[1], o[2]),
        format!("{}.{}.{}.{end}", o[0], o[1], o[2]),
    ))
}

fn is_mac(s: &str) -> bool {
    let p: Vec<&str> = s.split(':').collect();
    p.len() == 6
        && p.iter()
            .all(|x| x.len() == 2 && u8::from_str_radix(x, 16).is_ok())
}

#[component]
pub fn Dhcp() -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let nets = create_rw_signal(Load::<Vec<DhcpNetwork>>::Loading);
    let bridges = create_rw_signal(Vec::<BridgeInfo>::new());
    let leases = create_rw_signal(HashMap::<String, Vec<DhcpLease>>::new());
    let open = create_rw_signal(None::<String>);
    let creating = create_rw_signal(false);
    let sort = create_rw_signal(("id", true));
    let lsort = create_rw_signal(("ip", true));
    let busy = create_rw_signal(false);
    let bridge = create_rw_signal(String::new());
    let vlan = create_rw_signal(String::new());
    let address = create_rw_signal(String::new());
    let r_start = create_rw_signal(String::new());
    let r_end = create_rw_signal(String::new());
    let gateway = create_rw_signal(String::new());
    let dns = create_rw_signal(String::new());
    let upstream = create_rw_signal(String::new());
    let domain = create_rw_signal(String::new());
    let lease_time = create_rw_signal("12h".to_string());
    let dns_on = create_rw_signal(true);
    let advanced = create_rw_signal(false);
    let sl_mac = create_rw_signal(String::new());
    let sl_ip = create_rw_signal(String::new());
    let sl_host = create_rw_signal(String::new());

    let load = move || {
        spawn_local(async move {
            let l = api::list_dhcp_networks().await;
            if let Ok(list) = &l {
                let mut m = HashMap::new();
                for n in list {
                    if let Ok(ls) = api::dhcp_leases(&n.id).await {
                        m.insert(n.id.clone(), ls);
                    }
                }
                leases.set(m);
            }
            nets.set(Load::from(l));
            if let Ok(b) = api::list_bridges().await {
                bridges.set(b);
            }
        });
    };
    let refresh = poll(10, load);

    // choosing the bridge fills in what can be known from it
    let pick_bridge = move |name: String| {
        bridge.set(name.clone());
        let b = bridges.with_untracked(|b| b.iter().find(|x| x.name == name).cloned());
        if let Some((srv, s, e)) = b
            .and_then(|b| b.addresses.first().cloned())
            .and_then(|a| suggest(&a))
        {
            let cidr = bridges
                .with_untracked(|b| {
                    b.iter()
                        .find(|x| x.name == name)
                        .and_then(|b| b.addresses.first().cloned())
                })
                .unwrap_or_default();
            address.set(cidr);
            r_start.set(s);
            r_end.set(e);
            gateway.set(srv);
        }
    };
    let rows: Signal<Vec<DhcpNetwork>> =
        create_memo(move |_| nets.with(|n| n.ready().cloned().unwrap_or_default())).into();
    let lease_rows: Signal<Vec<DhcpLease>> = create_memo(move |_| match open.get() {
        Some(id) => leases.with(|m| m.get(&id).cloned().unwrap_or_default()),
        None => vec![],
    })
    .into();
    let static_rows: Signal<Vec<DhcpStaticLease>> = create_memo(move |_| match open.get() {
        Some(id) => nets.with(|n| {
            n.ready()
                .and_then(|l| {
                    l.iter()
                        .find(|x| x.id == id)
                        .map(|x| x.static_leases.clone())
                })
                .unwrap_or_default()
        }),
        None => vec![],
    })
    .into();
    let ssort = create_rw_signal(("mac", true));

    let create = move |_| {
        let (b, a, s, e) = (
            bridge.get_untracked(),
            address.get_untracked(),
            r_start.get_untracked(),
            r_end.get_untracked(),
        );
        if b.is_empty() {
            ui.bad("Choose the bridge the DHCP server listens on.");
            return;
        }
        if a.trim().is_empty() || s.trim().is_empty() || e.trim().is_empty() {
            ui.bad("A DHCP network needs the server's address and the first and last address it hands out.");
            return;
        }
        let nonempty = |x: String| Some(x.trim().to_string()).filter(|x| !x.is_empty());
        let n = DhcpNetwork {
            bridge: b,
            vlan: vlan.get_untracked().trim().parse().ok(),
            address: a.trim().into(),
            range_start: s.trim().into(),
            range_end: e.trim().into(),
            gateway: nonempty(gateway.get_untracked()),
            dns_servers: split_list(&dns.get_untracked()),
            upstream_dns: split_list(&upstream.get_untracked()),
            domain: nonempty(domain.get_untracked()),
            lease_time: lease_time.get_untracked(),
            dns_enabled: dns_on.get_untracked(),
            enabled: true,
            ..Default::default()
        };
        busy.set(true);
        spawn_local(async move {
            match api::create_dhcp_network(&n).await {
                Ok(n) => {
                    ui.ok(format!(
                        "DHCP network {} is serving {} – {}.",
                        n.id, n.range_start, n.range_end
                    ));
                    creating.set(false);
                    open.set(Some(n.id));
                }
                Err(e) => ui.bad(format!("The DHCP network was not created: {}", e.message)),
            }
            busy.set(false);
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };
    let del_net = move |n: DhcpNetwork| {
        ui.confirm(DialogSpec {
            title: format!("Delete DHCP network {}?", n.id),
            body: format!("The server on {} stops now. Guests keep the addresses they have until their lease ends; after that they get none from here. Its {} pinned addresses are deleted.", n.bridge, n.static_leases.len()),
            confirm: "Delete network".into(), danger: true,
            on_confirm: Callback::new(move |_| {
                let id = n.id.clone();
                spawn_local(async move {
                    match api::delete_dhcp_network(&id).await { Ok(()) => { ui.ok(format!("DHCP network {id} deleted.")); open.set(None) }, Err(e) => ui.bad(format!("{id} was not deleted: {}", e.message)) }
                    if mounted.try_get_value().is_some() { refresh.call(()) };
                });
            }),
        });
    };
    let pin = move |_| {
        let Some(id) = open.get_untracked() else {
            return;
        };
        let (mac, ip) = (
            sl_mac.get_untracked().trim().to_lowercase(),
            sl_ip.get_untracked().trim().to_string(),
        );
        if !is_mac(&mac) {
            ui.bad("A MAC address looks like aa:bb:cc:dd:ee:ff.");
            return;
        }
        if ip.parse::<std::net::Ipv4Addr>().is_err() {
            ui.bad("The address must be an IPv4 address, e.g. 192.168.20.50.");
            return;
        }
        let l = DhcpStaticLease {
            mac: mac.clone(),
            ip: ip.clone(),
            hostname: Some(sl_host.get_untracked().trim().to_string()).filter(|h| !h.is_empty()),
        };
        spawn_local(async move {
            match api::add_dhcp_static_lease(&id, &l).await {
                Ok(_) => {
                    ui.ok(format!("{mac} will always get {ip}."));
                    sl_mac.set(String::new());
                    sl_ip.set(String::new());
                    sl_host.set(String::new());
                }
                Err(e) => ui.bad(format!("The address was not pinned: {}", e.message)),
            }
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };
    let unpin = move |mac: String| {
        let Some(id) = open.get_untracked() else {
            return;
        };
        spawn_local(async move {
            match api::delete_dhcp_static_lease(&id, &mac).await {
                Ok(()) => ui.ok(format!("{mac} is no longer pinned.")),
                Err(e) => ui.bad(format!("Not removed: {}", e.message)),
            }
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };

    let cols = vec![
        Col::new("id", "Network", move |n: &DhcpNetwork| {
            let id = n.id.clone(); let id2 = id.clone();
            view! { <button class="btn sm ghost" type="button" data-testid="dhcp-open" on:click=move |_| open.update(|o| *o = if o.as_deref() == Some(id2.as_str()) { None } else { Some(id2.clone()) })><b>{id}</b></button> }.into_view()
        }).sort(|a, b| a.id.cmp(&b.id)),
        Col::new("if", "On", |n: &DhcpNetwork| view! { <span class="mono">{n.bridge.clone()}{n.vlan.map(|v| format!(" · VLAN {v}")).unwrap_or_default()}</span> }.into_view()),
        Col::new("range", "Hands out", |n: &DhcpNetwork| view! { <span class="mono" data-testid="dhcp-range">{format!("{} – {}", n.range_start, n.range_end)}</span> }.into_view()).hide_phone(),
        Col::new("leases", "In use now", move |n: &DhcpNetwork| {
            let c = leases.with(|m| m.get(&n.id).map(|l| l.len()));
            view! { <span data-testid="dhcp-leases">{match c { Some(c) => format!("{c}"), None => "—".to_string() }}</span> }.into_view()
        }).right(),
        Col::new("state", "State", |n: &DhcpNetwork| {
            let (c, t) = if !n.enabled { ("stopped", "Off") } else if n.running { ("running", "Serving") } else if !n.serving_here { ("paused", "Served by another node") } else { ("failed", "Not running") };
            view! { <StatusChip state=c label=t/> }.into_view()
        }),
        Col::new("dns", "DNS", |n: &DhcpNetwork| view! { <span class="muted">{if n.dns_enabled { format!("on{}", n.domain.clone().map(|d| format!(" · {d}")).unwrap_or_default()) } else { "off".to_string() }}</span> }.into_view()).hide_phone(),
    ];
    let actions: RowActions<DhcpNetwork> = Rc::new(move |n: &DhcpNetwork| {
        let n2 = n.clone();
        view! { <button class="btn sm ghost danger" type="button" aria-label=format!("Delete {}", n2.id) on:click=move |_| del_net(n2.clone())><Icon name="trash" class="sm"/></button> }.into_view()
    });
    let lease_cols = || {
        vec![
            Col::new("ip", "Address", |l: &DhcpLease| {
                view! { <b class="mono">{l.ip.clone()}</b> }.into_view()
            })
            .sort(|a, b| a.ip.cmp(&b.ip)),
            Col::new("mac", "MAC", |l: &DhcpLease| {
                view! { <span class="mono muted">{l.mac.clone()}</span> }.into_view()
            }),
            Col::new("host", "Host", |l: &DhcpLease| {
                view! { <span>{l.hostname.clone().unwrap_or_default()}</span> }.into_view()
            }),
            Col::new("exp", "Until", |l: &DhcpLease| {
                view! { <span class="muted">{clock::date_time(l.expires)}</span> }.into_view()
            })
            .hide_phone()
            .sort(|a, b| a.expires.cmp(&b.expires)),
        ]
    };
    let static_cols = || {
        vec![
            Col::new("mac", "MAC", |l: &DhcpStaticLease| {
                view! { <span class="mono">{l.mac.clone()}</span> }.into_view()
            })
            .sort(|a, b| a.mac.cmp(&b.mac)),
            Col::new("ip", "Always gets", |l: &DhcpStaticLease| {
                view! { <b class="mono">{l.ip.clone()}</b> }.into_view()
            }),
            Col::new("host", "Name", |l: &DhcpStaticLease| {
                view! { <span>{l.hostname.clone().unwrap_or_default()}</span> }.into_view()
            })
            .hide_phone(),
        ]
    };
    let static_actions = move || -> RowActions<DhcpStaticLease> {
        Rc::new(move |l: &DhcpStaticLease| {
            let m = l.mac.clone();
            view! { <button class="btn sm ghost danger" type="button" aria-label=format!("Unpin {m}") on:click=move |_| unpin(m.clone())><Icon name="trash" class="sm"/></button> }.into_view()
        })
    };
    let sub = Signal::derive(move || {
        nets.with(|n| {
            n.ready()
                .map(|l| format!("{} DHCP networks", l.len()))
                .unwrap_or_default()
        })
    });

    view! {
        <div class="page" data-testid="network-dhcp">
            <NetHead active="/network/dhcp" title="Network" sub=sub>
                <button class="btn pri" type="button" data-testid="dhcp-create" on:click=move |_| creating.set(true)><Icon name="plus" class="sm"/>"Create DHCP network"</button>
            </NetHead>
            {move || creating.get().then(|| view! {
                <Card title="Create DHCP network" icon="net" sub="A DHCP and DNS server on one bridge. Starts as soon as you press Create.".to_string()
                    right=frag(move || view! { <button class="btn sm ghost" type="button" on:click=move |_| creating.set(false)>"Close"</button> }.into_view())>
                    <div class="frm">
                        <Field label="Bridge" hint="Choosing a bridge with an address fills in the rest.">
                            <select class="in" aria-label="Bridge" data-testid="dhcp-f-bridge" on:change=move |e| pick_bridge(event_target_value(&e))>
                                <option value="">"Choose a bridge…"</option>
                                {move || bridges.get().into_iter().filter(|b| b.managed || !super::bridges::is_runtime_net(&b.name)).map(|b| view! { <option value=b.name.clone()>{format!("{}{}", b.name, b.addresses.first().map(|a| format!("  ({a})")).unwrap_or_default())}</option> }).collect_view()}
                            </select>
                        </Field>
                        <Field label="Server address" hint="The server's own address on that bridge, with prefix."><Txt value=address label="Server address" placeholder="192.168.20.1/24" testid="dhcp-f-addr" mono=true/></Field>
                        <Field label="First address"><Txt value=r_start label="Range start" placeholder="192.168.20.100" testid="dhcp-f-start" mono=true/></Field>
                        <Field label="Last address"><Txt value=r_end label="Range end" placeholder="192.168.20.200" testid="dhcp-f-end" mono=true/></Field>
                        <Field label="Gateway" hint="Optional. What clients use to leave the network."><Txt value=gateway label="Gateway" mono=true/></Field>
                        <div></div><div><button class="btn sm ghost" type="button" on:click=move |_| advanced.update(|a| *a = !*a)>{move || if advanced.get() { "Hide more options" } else { "More options" }}</button></div>
                        {move || advanced.get().then(|| view! {
                            <Field label="VLAN" hint="Optional."><Txt value=vlan label="VLAN" mono=true/></Field>
                            <Field label="DNS for clients" hint="Default: this server."><Txt value=dns label="DNS servers" mono=true/></Field>
                            <Field label="Upstream resolvers" hint="Default: the node's own."><Txt value=upstream label="Upstream resolvers" mono=true/></Field>
                            <Field label="Domain"><Txt value=domain label="Domain" placeholder="lab.example"/></Field>
                            <Field label="Lease time"><Txt value=lease_time label="Lease time" placeholder="12h" mono=true/></Field>
                            <Field label="Answer DNS"><Toggle on=dns_on label="DNS server"/></Field>
                        })}
                        <div></div>
                        <div class="row"><button class="btn pri" type="button" disabled=move || busy.get() data-testid="dhcp-f-create" on:click=create>"Create"</button>
                            <button class="btn" type="button" on:click=move |_| creating.set(false)>"Cancel"</button></div>
                    </div>
                </Card>
            })}
            {move || not_ready(nets.get(), refresh)}
            <DataTable rows=rows cols=cols key=|n: &DhcpNetwork| n.id.clone() sort=sort actions=actions testid="dhcp-networks" label="DHCP networks"
                empty=frag(move || nets.with(|r| r.ready().is_some()).then(|| view! {
                    <EmptyState icon="net" title="No DHCP networks" text="Guests on a bridge need an address. Create a DHCP network and the bridge hands them out.">
                        <button class="btn pri" type="button" on:click=move |_| creating.set(true)>"Create DHCP network"</button></EmptyState> }).into_view())/>
            {move || open.get().map(|id| view! {
                <div class="cards3" style="margin-top:14px;grid-template-columns:repeat(2,minmax(0,1fr))">
                    <Card title="In use now" icon="net" sub=format!("{id}: addresses handed out")>
                        <DataTable rows=lease_rows cols=lease_cols() key=|l: &DhcpLease| format!("{}{}", l.mac, l.ip) sort=lsort testid="dhcp-lease-list" label="Active leases"
                            empty=frag(|| view! { <div class="muted" style="padding:10px">"No guest holds an address from this network right now."</div> }.into_view())/>
                    </Card>
                    <Card title="Pinned addresses" icon="net" sub="A MAC address that always gets the same address.".to_string()>
                        <div class="row wrap" style="margin-bottom:8px">
                            <input class="in mono" style="width:160px" aria-label="MAC address" placeholder="aa:bb:cc:dd:ee:ff" data-testid="dhcp-s-mac" prop:value=move || sl_mac.get() on:input=move |e| sl_mac.set(event_target_value(&e))/>
                            <input class="in mono" style="width:130px" aria-label="IP address" placeholder="192.168.20.50" data-testid="dhcp-s-ip" prop:value=move || sl_ip.get() on:input=move |e| sl_ip.set(event_target_value(&e))/>
                            <input class="in" style="width:110px" aria-label="Name" placeholder="name" prop:value=move || sl_host.get() on:input=move |e| sl_host.set(event_target_value(&e))/>
                            <button class="btn pri" type="button" data-testid="dhcp-s-add" on:click=pin>"Pin"</button>
                        </div>
                        <DataTable rows=static_rows cols=static_cols() key=|l: &DhcpStaticLease| l.mac.clone() sort=ssort actions=static_actions() testid="dhcp-static-list" label="Pinned addresses"
                            empty=frag(|| view! { <div class="muted" style="padding:10px">"Nothing pinned."</div> }.into_view())/>
                    </Card>
                </div>
            })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_is_suggested_from_the_bridge_address() {
        assert_eq!(
            suggest("10.10.0.1/24"),
            Some((
                "10.10.0.1".into(),
                "10.10.0.100".into(),
                "10.10.0.200".into()
            ))
        );
        assert_eq!(suggest("10.10.0.1"), None);
        assert_eq!(suggest("10.10.0.1/30"), None);
    }

    #[test]
    fn macs() {
        assert!(is_mac("aa:bb:cc:dd:ee:ff"));
        assert!(!is_mac("aa:bb:cc:dd:ee"));
        assert!(!is_mac("zz:bb:cc:dd:ee:ff"));
    }
}

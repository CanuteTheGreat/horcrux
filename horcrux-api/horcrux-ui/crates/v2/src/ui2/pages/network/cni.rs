//! Container networks: CNI networks, which containers are attached to them, and network policies (who may talk to whom),
//! with the real enforcement state of the policies (did the rules reach nftables).

use super::super::super::components::table::RowActions;
use super::super::super::components::*;
use super::super::super::icons::Icon;
use super::super::super::ui::{use_ui, DialogSpec};
use super::netapi::{self, Policy};
use super::shared::*;
use crate::api::sdn::{
    self, AttachRequest, CniAttachment, CniNetwork, DetachRequest, EnforcementStatus,
    PolicyChangeResponse,
};
use crate::api::{self, Container};
use leptos::*;
use serde_json::json;
use std::rc::Rc;

fn opt(s: String) -> Option<String> {
    Some(s.trim().to_string()).filter(|x| !x.is_empty())
}

#[component]
pub fn ContainerNets() -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let part = create_rw_signal("networks");
    let nets = create_rw_signal(Load::<Vec<CniNetwork>>::Loading);
    let atts = create_rw_signal(Load::<Vec<CniAttachment>>::Loading);
    let pols = create_rw_signal(Load::<Vec<Policy>>::Loading);
    let enf = create_rw_signal(None::<EnforcementStatus>);
    let cts = create_rw_signal(Vec::<Container>::new());
    let (ns_, as_, ps_) = (
        create_rw_signal(("name", true)),
        create_rw_signal(("ct", true)),
        create_rw_signal(("name", true)),
    );
    let n_name = create_rw_signal(String::new());
    let n_plugin = create_rw_signal("bridge".to_string());
    let n_bridge = create_rw_signal(String::new());
    let n_subnet = create_rw_signal(String::new());
    let n_gw = create_rw_signal(String::new());
    let at_ct = create_rw_signal(String::new());
    let at_net = create_rw_signal(String::new());
    let at_labels = create_rw_signal(String::new());
    let p_name = create_rw_signal(String::new());
    let p_ns = create_rw_signal("default".to_string());
    let p_sel = create_rw_signal(String::new());
    let p_in = create_rw_signal(true);
    let p_out = create_rw_signal(false);
    let p_from = create_rw_signal(String::new());
    let p_port = create_rw_signal(String::new());

    let load = move || {
        spawn_local(async move {
            nets.set(Load::from(sdn::list_networks().await));
            atts.set(Load::from(sdn::list_attachments().await));
            pols.set(Load::from(netapi::policies().await));
            enf.set(sdn::get_enforcement().await.ok());
            if let Ok(c) = api::get_containers().await {
                cts.set(
                    c.into_iter()
                        .filter(|c| c.status.eq_ignore_ascii_case("running"))
                        .collect(),
                );
            }
        });
    };
    let refresh = poll(10, load);
    let net_rows: Signal<Vec<CniNetwork>> =
        create_memo(move |_| nets.with(|r| r.ready().cloned().unwrap_or_default())).into();
    let att_rows: Signal<Vec<CniAttachment>> =
        create_memo(move |_| atts.with(|r| r.ready().cloned().unwrap_or_default())).into();
    let pol_rows: Signal<Vec<Policy>> =
        create_memo(move |_| pols.with(|r| r.ready().cloned().unwrap_or_default())).into();

    let done = move |what: String, r: Result<(), crate::api::ApiError>| {
        match r {
            Ok(()) => ui.ok(what),
            Err(e) => ui.bad(format!("Not done: {}", e.message)),
        }
        refresh.call(());
    };
    let create_net = move |_| {
        let name = n_name.get_untracked().trim().to_string();
        if name.is_empty() {
            ui.bad("Give the network a name.");
            return;
        }
        let body = json!({ "name": name, "plugin_type": n_plugin.get_untracked(), "bridge": opt(n_bridge.get_untracked()), "subnet": opt(n_subnet.get_untracked()), "gateway": opt(n_gw.get_untracked()) });
        spawn_local(async move {
            let r = api::post_json::<CniNetwork, _>("/cni/networks", &body)
                .await
                .map(|_| ());
            if r.is_ok() {
                n_name.set(String::new());
                n_subnet.set(String::new());
                n_gw.set(String::new());
            }
            done(format!("Container network {name} created."), r);
        });
    };
    let del_net = move |n: String| {
        let used = atts.with(|a| {
            a.ready()
                .map(|l| l.iter().filter(|x| x.network_name == n).count())
                .unwrap_or(0)
        });
        ui.confirm(DialogSpec {
            title: format!("Delete container network {n}?"),
            body: if used > 0 {
                format!("{used} containers are attached to it and lose that connection.")
            } else {
                "No container is attached to it.".into()
            },
            confirm: "Delete".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let n = n.clone();
                spawn_local(async move {
                    let r = sdn::delete_network(&n).await;
                    done(format!("{n} deleted."), r);
                })
            }),
        });
    };
    let attach = move |_| {
        let (ct, net) = (at_ct.get_untracked(), at_net.get_untracked());
        if ct.is_empty() || net.is_empty() {
            ui.bad("Pick a running container and a network.");
            return;
        }
        let req = AttachRequest {
            container_id: ct,
            network_name: net,
            labels: sdn::parse_labels(&at_labels.get_untracked()),
            ..Default::default()
        };
        spawn_local(async move {
            match sdn::attach(&req).await {
                Ok(a) => ui.ok(format!(
                    "Attached to {} as {} ({}).",
                    a.network_name, a.interface_name, a.ip_address
                )),
                Err(e) => ui.bad(format!("Not attached: {}", e.message)),
            }
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };
    let detach = move |a: CniAttachment| {
        spawn_local(async move {
            let r = sdn::detach(&DetachRequest {
                container_id: a.container_id.clone(),
                network_name: a.network_name.clone(),
            })
            .await
            .map(|_| ());
            done(format!("Detached from {}.", a.network_name), r);
        });
    };
    let create_policy = move |_| {
        let name = p_name.get_untracked().trim().to_string();
        if name.is_empty() {
            ui.bad("Give the policy a name.");
            return;
        }
        let mut types = vec![];
        if p_in.get_untracked() {
            types.push("Ingress");
        }
        if p_out.get_untracked() {
            types.push("Egress");
        }
        if types.is_empty() {
            types.push("Ingress");
        }
        let from = sdn::parse_labels(&p_from.get_untracked());
        let port = p_port.get_untracked().trim().parse::<u16>().ok();
        let ingress = if from.is_empty() && port.is_none() {
            vec![]
        } else {
            vec![
                json!({ "from": if from.is_empty() { vec![] } else { vec![json!({"PodSelector": {"match_labels": from, "match_expressions": []}})] },
                         "ports": port.map(|p| vec![json!({"protocol": "TCP", "port": p, "end_port": null})]).unwrap_or_default() }),
            ]
        };
        let body = json!({ "id": uuid::Uuid::new_v4().to_string(), "name": name, "namespace": p_ns.get_untracked(),
            "pod_selector": { "match_labels": sdn::parse_labels(&p_sel.get_untracked()), "match_expressions": [] },
            "policy_types": types, "ingress": ingress, "egress": [], "enabled": true });
        spawn_local(async move {
            match api::post_json::<PolicyChangeResponse, _>("/network-policies", &body).await {
                Ok(r) => {
                    enf.set(Some(r.enforcement));
                    p_name.set(String::new());
                    ui.ok(format!("Policy {name} saved. {}", r.message))
                }
                Err(e) => ui.bad(format!("The policy was not saved: {}", e.message)),
            }
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };
    let del_policy = move |id: String, name: String| {
        ui.confirm(DialogSpec {
            title: format!("Delete policy {name}?"),
            body: "Traffic it blocked or allowed follows the other policies again.".into(),
            confirm: "Delete".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let id = id.clone();
                spawn_local(async move {
                    let r = netapi::delete_policy(&id).await;
                    done("Policy deleted.".into(), r);
                })
            }),
        });
    };

    let net_cols = vec![
        Col::new("name", "Network", |n: &CniNetwork| {
            view! { <b>{n.name.clone()}</b> }.into_view()
        })
        .sort(|a, b| a.name.cmp(&b.name)),
        Col::new("plugin", "Type", |n: &CniNetwork| {
            view! { <span class="mono muted">{n.plugin_type.clone()}</span> }.into_view()
        }),
        Col::new("bridge", "Bridge", |n: &CniNetwork| {
            view! { <span class="mono">{n.bridge.clone().unwrap_or_default()}</span> }.into_view()
        })
        .hide_phone(),
        Col::new("subnet", "Subnet", |n: &CniNetwork| {
            view! { <span class="mono">{n.ipam.subnet.clone().unwrap_or_default()}</span> }
                .into_view()
        }),
        Col::new("n", "Containers", move |n: &CniNetwork| {
            let c = atts.with(|a| {
                a.ready()
                    .map(|l| l.iter().filter(|x| x.network_name == n.name).count())
            });
            view! { <span>{c.map(|c| c.to_string()).unwrap_or_else(|| "—".into())}</span> }
                .into_view()
        })
        .right(),
    ];
    let net_actions: RowActions<CniNetwork> = Rc::new(move |n: &CniNetwork| {
        let nm = n.name.clone();
        view! { <button class="btn sm ghost danger" type="button" aria-label=format!("Delete {nm}") on:click=move |_| del_net(nm.clone())><Icon name="trash" class="sm"/></button> }.into_view()
    });
    let att_cols = vec![
        Col::new("ct", "Container", |a: &CniAttachment| {
            view! { <b>{a.guest.clone().unwrap_or_else(|| a.container_id.clone())}</b> }.into_view()
        })
        .sort(|a, b| a.container_id.cmp(&b.container_id)),
        Col::new("net", "Network", |a: &CniAttachment| {
            view! { <span>{a.network_name.clone()}</span> }.into_view()
        }),
        Col::new("ip", "Address", |a: &CniAttachment| {
            view! { <span class="mono">{a.ip_address.clone()}</span> }.into_view()
        }),
        Col::new("if", "Interface", |a: &CniAttachment| {
            view! { <span class="mono muted">{a.interface_name.clone()}</span> }.into_view()
        })
        .hide_phone(),
        Col::new("mac", "MAC", |a: &CniAttachment| {
            view! { <span class="mono faint">{a.mac_address.clone()}</span> }.into_view()
        })
        .hide_phone(),
    ];
    let att_actions: RowActions<CniAttachment> = Rc::new(move |a: &CniAttachment| {
        let a2 = a.clone();
        view! { <button class="btn sm ghost" type="button" on:click=move |_| detach(a2.clone())>"Detach"</button> }.into_view()
    });
    let pol_cols = vec![
        Col::new("name", "Policy", |p: &Policy| {
            view! { <b>{p.name.clone()}</b> }.into_view()
        })
        .sort(|a, b| a.name.cmp(&b.name)),
        Col::new("ns", "Namespace", |p: &Policy| {
            view! { <span class="muted">{p.namespace.clone()}</span> }.into_view()
        }),
        Col::new("t", "Controls", |p: &Policy| {
            view! { <span>{p.policy_types.join(" + ")}</span> }.into_view()
        }),
        Col::new("on", "State", |p: &Policy| {
            view! { <StatusChip state=if p.enabled { "running" } else { "stopped" } label=if p.enabled { "On" } else { "Off" }/> }.into_view()
        }),
    ];
    let pol_actions: RowActions<Policy> = Rc::new(move |p: &Policy| {
        let (id, nm) = (p.id.clone(), p.name.clone());
        view! { <button class="btn sm ghost danger" type="button" aria-label=format!("Delete {nm}") on:click=move |_| del_policy(id.clone(), nm.clone())><Icon name="trash" class="sm"/></button> }.into_view()
    });
    let vis = move |p: &'static str| move || if part.get() == p { "" } else { "none" };

    view! {
        <div class="page" data-testid="network-containers">
            <NetHead active="/network/containers" title="Network" sub="Networks for containers, what is attached to them, and who may talk to whom."/>
            <Seg options=vec![("networks", "Networks"), ("attached", "Attached containers"), ("policies", "Policies")] value=part/>
            <div style="height:10px"></div>
            <div style:display=vis("networks")>
                <Card title="Create container network" icon="plus">
                    <div class="row wrap">
                        <input class="in" style="width:140px" aria-label="Network name" placeholder="name" data-testid="cni-n-name" prop:value=move || n_name.get() on:input=move |e| n_name.set(event_target_value(&e))/>
                        <select class="in" style="width:auto" aria-label="Type" on:change=move |e| n_plugin.set(event_target_value(&e))><option value="bridge">"Bridge"</option><option value="macvlan">"Macvlan"</option><option value="ipvlan">"Ipvlan"</option></select>
                        <input class="in mono" style="width:120px" aria-label="Bridge" placeholder="bridge" prop:value=move || n_bridge.get() on:input=move |e| n_bridge.set(event_target_value(&e))/>
                        <input class="in mono" style="width:150px" aria-label="Subnet" placeholder="10.88.0.0/16" prop:value=move || n_subnet.get() on:input=move |e| n_subnet.set(event_target_value(&e))/>
                        <input class="in mono" style="width:130px" aria-label="Gateway" placeholder="gateway" prop:value=move || n_gw.get() on:input=move |e| n_gw.set(event_target_value(&e))/>
                        <button class="btn pri" type="button" data-testid="cni-n-create" on:click=create_net>"Create"</button>
                    </div>
                </Card>
                <div style="height:10px"></div>
                {move || not_ready(nets.get(), refresh)}
                <DataTable rows=net_rows cols=net_cols key=|n: &CniNetwork| n.name.clone() sort=ns_ actions=net_actions testid="cni-networks" label="Container networks"
                    empty=frag(move || nets.with(|r| r.ready().is_some()).then(|| view! { <EmptyState icon="net" title="No container networks" text="Create one above; containers attach to it by name."/> }).into_view())/>
            </div>
            <div style:display=vis("attached")>
                <Card title="Attach a container" icon="plus" sub="Running containers only.".to_string()>
                    <div class="row wrap">
                        <select class="in" style="width:auto" aria-label="Container" data-testid="cni-a-ct" on:change=move |e| at_ct.set(event_target_value(&e))>
                            <option value="">"Container…"</option>{move || cts.get().into_iter().map(|c| view! { <option value=c.id.clone()>{c.name.clone()}</option> }).collect_view()}</select>
                        <select class="in" style="width:auto" aria-label="Network" data-testid="cni-a-net" on:change=move |e| at_net.set(event_target_value(&e))>
                            <option value="">"Network…"</option>{move || net_rows.get().into_iter().map(|n| view! { <option value=n.name.clone()>{n.name.clone()}</option> }).collect_view()}</select>
                        <input class="in mono" style="width:200px" aria-label="Labels" placeholder="labels: app=web, tier=db" prop:value=move || at_labels.get() on:input=move |e| at_labels.set(event_target_value(&e))/>
                        <button class="btn pri" type="button" data-testid="cni-a-attach" on:click=attach>"Attach"</button>
                    </div>
                </Card>
                <div style="height:10px"></div>
                {move || not_ready(atts.get(), refresh)}
                <DataTable rows=att_rows cols=att_cols key=|a: &CniAttachment| format!("{}/{}", a.container_id, a.network_name) sort=as_ actions=att_actions testid="cni-attachments" label="Attached containers"
                    empty=frag(move || atts.with(|r| r.ready().is_some()).then(|| view! { <EmptyState icon="ct" title="Nothing attached" text="Attach a running container to a network above."/> }).into_view())/>
            </div>
            <div style:display=vis("policies")>
                {move || enf.get().map(|e| {
                    if e.applied { view! { <Banner kind="ok">{format!("Enforced: {} rules for {} endpoints are in the host firewall ({}).", e.rules, e.endpoints, e.table)}</Banner> }.into_view() }
                    else { view! { <Banner kind="warn">{format!("Not enforced yet: {}", e.error.clone().unwrap_or_else(|| "no policy is active".into()))}</Banner> }.into_view() }
                })}
                <Card title="Create policy" icon="plus" sub="Without an allow rule, a policy denies all traffic into the containers it selects.".to_string()>
                    <div class="row wrap">
                        <input class="in" style="width:140px" aria-label="Policy name" placeholder="name" data-testid="cni-p-name" prop:value=move || p_name.get() on:input=move |e| p_name.set(event_target_value(&e))/>
                        <input class="in" style="width:110px" aria-label="Namespace" placeholder="namespace" prop:value=move || p_ns.get() on:input=move |e| p_ns.set(event_target_value(&e))/>
                        <input class="in mono" style="width:170px" aria-label="Applies to labels" placeholder="applies to: app=db" prop:value=move || p_sel.get() on:input=move |e| p_sel.set(event_target_value(&e))/>
                        <label class="row"><Toggle on=p_in label="Incoming"/><span class="muted">"incoming"</span></label>
                        <label class="row"><Toggle on=p_out label="Outgoing"/><span class="muted">"outgoing"</span></label>
                        <input class="in mono" style="width:170px" aria-label="Allow from labels" placeholder="allow from: app=web" prop:value=move || p_from.get() on:input=move |e| p_from.set(event_target_value(&e))/>
                        <input class="in mono" style="width:90px" aria-label="Allow TCP port" placeholder="TCP port" prop:value=move || p_port.get() on:input=move |e| p_port.set(event_target_value(&e))/>
                        <button class="btn pri" type="button" data-testid="cni-p-create" on:click=create_policy>"Create"</button>
                    </div>
                </Card>
                <div style="height:10px"></div>
                {move || not_ready(pols.get(), refresh)}
                <DataTable rows=pol_rows cols=pol_cols key=|p: &Policy| p.id.clone() sort=ps_ actions=pol_actions testid="cni-policies" label="Network policies"
                    empty=frag(move || pols.with(|r| r.ready().is_some()).then(|| view! { <EmptyState icon="shield" title="No policies" text="Everything can talk to everything until you create one."/> }).into_view())/>
            </div>
        </div>
    }
}

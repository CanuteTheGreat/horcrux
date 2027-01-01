//! Storage > Shares, SAN & Ceph > SAN (`/storage/san`, `/storage/san/new`): every LUN with each path and its state,
//! iSCSI / NVMe-oF targets, shared LVM storages and Fibre Channel HBAs; and the five-step "Add SAN storage" wizard.
//! A node without the SAN tools answers 424; the page then says what is missing and what to do.

use super::super::super::components::{
    Banner, Btn, EmptyState, IconChip, LinkBtn, Skeleton, StatusChip, Toggle,
};
use super::super::super::ui::{use_ui, DialogSpec};
use super::super::super::{fmt, links};
use super::common::{err_text, FormError, ShareNav, StorageHead};
use crate::api::san as s;
use crate::api::{self, ApiError};
use leptos::*;
use leptos_router::use_query_map;

/// Chip state for a path state word.
pub fn path_class(st: &str) -> &'static str {
    match st {
        "active" => "ok",
        "standby" => "info",
        "failed" => "failed",
        _ => "stopped",
    }
}

fn tool_chip(name: &'static str, on: bool, what: &'static str) -> impl IntoView {
    view! {
        <div class="opt" style="cursor:default" title=what>
            <div><b>{name}</b><span>{if on { "installed" } else { "missing" }}</span></div>
            <span class="grow"></span>
            {if on { view! { <IconChip state="ok" icon="check" label="Ready"/> }.into_view() } else { view! { <IconChip state="warn" icon="warn" label="Missing"/> }.into_view() }}
        </div>
    }
}

#[component]
pub fn SanPage() -> impl IntoView {
    let ui = use_ui();
    let q = use_query_map();
    let node = Memo::new(move |_| q.with(|m| m.get("node").cloned()).filter(|n| !n.is_empty()));
    let tick = create_rw_signal(0u32);
    let alive = store_value(true);
    on_cleanup(move || alive.set_value(false));
    spawn_local(async move {
        while alive.try_get_value() == Some(true) {
            gloo_timers::future::TimeoutFuture::new(10_000).await;
            if alive.try_get_value() == Some(true) {
                tick.update(|t| *t += 1);
            }
        }
    });
    let paths = create_local_resource(
        move || (node.get(), tick.get()),
        |(n, _)| async move { s::get_paths(n.as_deref()).await },
    );
    let status = create_local_resource(move || tick.get(), |_| async { s::get_status().await });
    let targets = create_local_resource(move || tick.get(), |_| async { s::get_targets().await });
    let nvme = create_local_resource(
        move || tick.get(),
        |_| async { s::get_nvme_targets().await },
    );
    let lvms = create_local_resource(move || tick.get(), |_| async { s::get_lvm().await });
    let fc = create_local_resource(move || tick.get(), |_| async { s::get_fc().await });
    let nodes = create_local_resource(|| (), |_| async { api::get_cluster_nodes().await });
    let busy = create_rw_signal(false);

    let act = move |ok: &'static str,
                    f: std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<(), ApiError>>>,
    >| {
        busy.set(true);
        spawn_local(async move {
            match f.await {
                Ok(()) => ui.ok(ok),
                Err(e) => ui.bad(err_text(&e)),
            }
            busy.set(false);
            tick.update(|t| *t += 1);
        });
    };
    let apply_now = move |_| {
        act(
            "Applied the SAN setup on this node",
            Box::pin(async { s::apply().await.map(|_| ()) }),
        )
    };
    let rescan = move |_| {
        act(
            "Rescanned the Fibre Channel HBAs",
            Box::pin(async { s::fc_rescan().await.map(|_| ()) }),
        )
    };
    let confirm_delete =
        move |title: String, body: &'static str, done: &'static str, id: String, kind: u8| {
            ui.confirm(DialogSpec {
                title,
                body: body.into(),
                confirm: "Remove".into(),
                danger: true,
                on_confirm: Callback::new(move |_| {
                    let id = id.clone();
                    act(
                        done,
                        Box::pin(async move {
                            match kind {
                                0 => s::delete_target(&id).await,
                                1 => s::delete_nvme_target(&id).await,
                                _ => s::delete_lvm(&id).await,
                            }
                        }),
                    );
                }),
            });
        };

    let blocked = move || {
        paths
            .get()
            .and_then(|r| r.err())
            .and_then(|e| e.unavailable())
    };
    let node_label = move || {
        node.get()
            .or_else(|| status.get().and_then(|r| r.ok()).map(|s| s.node))
            .unwrap_or_default()
    };
    view! {
        <div class="page" data-testid="san-page">
            <StorageHead sub="LUNs with every path, targets and shared LVM. Targets and storages apply to every cluster node.".to_string()>
                <Btn on_click=Callback::new(apply_now) disabled=busy testid="san-apply">"Apply now"</Btn>
                <LinkBtn href="/storage/san/new".to_string() kind="pri" icon="plus">"Add SAN storage"</LinkBtn>
            </StorageHead>
            <ShareNav active="san"/>
            {move || blocked().map(|u| view! {
                <Banner kind="info"><b>{u.what.clone()}</b>" "{u.todo.clone()}</Banner>
            })}
            {move || status.get().and_then(|r| r.ok()).map(|st| view! {
                <section class="card" style="margin-bottom:12px" data-testid="san-tools">
                    <div class="card-h">"Tools on "{st.node.clone()}<span class="sub">"what this node needs for each kind of SAN"</span></div>
                    <div class="card-b"><div class="grid" style="grid-template-columns:repeat(auto-fill,minmax(180px,1fr));gap:8px">
                        {tool_chip("iSCSI", st.tools.iscsiadm, "iscsiadm: log in to iSCSI targets")}
                        {tool_chip("Multipath", st.tools.multipathd, "multipathd: one device per LUN over all paths")}
                        {tool_chip("NVMe", st.tools.nvme, "nvme-cli: NVMe over Fabrics")}
                        {tool_chip("Shared LVM locks", st.tools.lvmlockd && st.tools.sanlock, "lvmlockd and sanlock: one volume group on many nodes")}
                    </div>
                    {st.last_apply.clone().map(|a| (!a.errors.is_empty() || !a.missing.is_empty()).then(|| view! {
                        <div style="margin-top:10px"><Banner kind="warn"><b>"The last apply was not clean. "</b>
                            {a.errors.join("; ")}{(!a.missing.is_empty()).then(|| format!(" Missing: {}.", a.missing.join(", ")))}</Banner></div>
                    }))}
                    </div>
                </section>
            })}
            <section class="card" style="margin-bottom:12px">
                <div class="card-h">"LUNs and paths"<span class="sub">{move || format!("on {}", node_label())}</span><span class="grow"></span>
                    {move || nodes.get().and_then(|r| r.ok()).filter(|n| n.len() > 1).map(|n| view! {
                        <select class="in" aria-label="Node" data-testid="san-node" on:change=move |e| {
                            let v = event_target_value(&e);
                            links::go(&if v.is_empty() { "/storage/san".to_string() } else { format!("/storage/san?node={}", urlencoding::encode(&v)) });
                        }>
                            <option value="" selected=move || node.get().is_none()>"This node"</option>
                            {n.into_iter().map(|c| { let (v, sel) = (c.name.clone(), Some(c.name.clone()) == node.get_untracked()); view! { <option value=v.clone() selected=sel>{v.clone()}</option> } }).collect_view()}
                        </select>
                    })}
                </div>
                <div class="card-b">
                    {move || match paths.get() {
                        None => view! { <Skeleton lines=3/> }.into_view(),
                        Some(Err(e)) if e.unavailable().is_none() => view! { <p class="muted">{err_text(&e)}</p> }.into_view(),
                        Some(Err(_)) => view! { <p class="muted">"Paths cannot be read until the tools above are installed."</p> }.into_view(),
                        Some(Ok(p)) if p.luns.is_empty() => view! {
                            <EmptyState icon="db" title="No SAN LUNs on this node"
                                text="Add an iSCSI or NVMe over Fabrics target, or zone a Fibre Channel LUN to this node's HBA. Its LUNs then show up here with every path.">
                                <LinkBtn href="/storage/san/new".to_string() kind="pri" icon="plus">"Add SAN storage"</LinkBtn>
                            </EmptyState>
                        }.into_view(),
                        Some(Ok(p)) => view! {
                            <div class="tw"><table class="tbl cards" data-testid="san-luns">
                                <thead><tr><th>"LUN"</th><th>"Target"</th><th>"Device"</th><th class="right">"Size"</th><th>"Paths"</th><th class="hp">"Path detail"</th></tr></thead>
                                <tbody>{p.luns.into_iter().map(|l| {
                                    let failed = l.failed_paths;
                                    view! { <tr data-testid="san-lun">
                                        <td><span class="mono">{l.wwid.clone()}</span>
                                            {l.lun.map(|n| view! { <div class="faint">{format!("LUN {n}")}</div> })}
                                            {l.vendor.clone().map(|v| view! { <div class="faint">{format!("{v} {}", l.product.clone().unwrap_or_default())}</div> })}</td>
                                        <td class="mono">{l.target.clone().unwrap_or_default()}</td>
                                        <td class="mono">{l.device.clone()}</td>
                                        <td class="right">{l.size_bytes.map(fmt::bytes).unwrap_or_default()}</td>
                                        <td><StatusChip state="ok" label={format!("{} active", l.active_paths)}/>" "
                                            <StatusChip state={if failed > 0 { "failed" } else { "stopped" }} label={format!("{failed} failed")}/></td>
                                        <td class="hp"><ul style="margin:0;padding-left:16px">{l.paths.into_iter().map(|x| view! {
                                            <li><StatusChip state={path_class(&x.state)} label={x.state.clone()}/>" "<span class="mono">{x.dev.clone()}</span>
                                                " "{x.transport.clone()}" "{x.portal.clone().unwrap_or_default()}
                                                {x.local_address.clone().map(|a| view! { <span class="faint">{format!(" via {a}")}</span> })}</li>
                                        }).collect_view()}</ul></td></tr> }
                                }).collect_view()}</tbody></table></div>
                            {(!p.errors.is_empty()).then(|| view! { <p class="muted">{p.errors.join("; ")}</p> })}
                        }.into_view(),
                    }}
                </div>
            </section>
            <div class="cols" style="grid-template-columns:minmax(0,1fr) minmax(0,1fr);margin-bottom:12px">
                <section class="card">
                    <div class="card-h">"Targets"</div>
                    <div class="card-b">
                        {move || {
                            let t = targets.get().and_then(|r| r.ok()).unwrap_or_default();
                            let n = nvme.get().and_then(|r| r.ok()).unwrap_or_default();
                            if t.is_empty() && n.is_empty() {
                                view! { <p class="muted" data-testid="san-no-targets">"No targets yet. The wizard takes a portal address, finds every path and logs in on every node."</p> }.into_view()
                            } else {
                                view! {
                                    <div class="tw"><table class="tbl cards" data-testid="san-targets">
                                        <thead><tr><th>"Name"</th><th>"Kind"</th><th>"Addresses"</th><th class="hp">"Nodes"</th><th></th></tr></thead>
                                        <tbody>
                                        {t.into_iter().map(|x| { let id = x.id.clone(); view! {
                                            <tr><td><b>{x.id.clone()}</b><div class="mono faint trunc">{x.iqn.clone()}</div></td><td>"iSCSI"</td>
                                                <td class="mono">{x.portals.join(", ")}</td><td class="hp">{x.nodes.join(", ")}</td>
                                                <td class="act"><span class="rowact"><button class="btn sm ghost danger" type="button" data-testid="san-target-delete" on:click=move |_| confirm_delete(
                                                    format!("Remove target {id}?"), "Every node logs out of it. Storages built on its LUNs stop working.", "Target removed; every node logged out", id.clone(), 0)>"Remove"</button></span></td></tr> } }).collect_view()}
                                        {n.into_iter().map(|x| { let id = x.id.clone(); view! {
                                            <tr><td><b>{x.id.clone()}</b><div class="mono faint trunc">{x.subnqn.clone()}</div></td><td>{format!("NVMe/{}", x.transport.to_uppercase())}</td>
                                                <td class="mono">{x.addresses.join(", ")}</td><td class="hp">{x.nodes.join(", ")}</td>
                                                <td class="act"><span class="rowact"><button class="btn sm ghost danger" type="button" data-testid="san-target-delete" on:click=move |_| confirm_delete(
                                                    format!("Remove subsystem {id}?"), "Every node disconnects from it. Storages built on its namespaces stop working.", "Subsystem removed; every node disconnected", id.clone(), 1)>"Remove"</button></span></td></tr> } }).collect_view()}
                                        </tbody></table></div> }.into_view()
                            }
                        }}
                    </div>
                </section>
                <section class="card">
                    <div class="card-h">"Shared LVM storages"</div>
                    <div class="card-b">
                        {move || {
                            let l = lvms.get().and_then(|r| r.ok()).unwrap_or_default();
                            if l.is_empty() {
                                view! { <p class="muted">"None yet. The last steps of the wizard put a shared volume group on a LUN and add it as storage on every node."</p> }.into_view()
                            } else {
                                view! { <div class="tw"><table class="tbl cards" data-testid="san-lvm">
                                    <thead><tr><th>"Storage"</th><th>"Volume group"</th><th class="hp">"LUN"</th><th class="hp">"Snapshots"</th><th class="hp">"Removed volumes"</th><th></th></tr></thead>
                                    <tbody>{l.into_iter().map(|x| { let id = x.id.clone(); view! {
                                        <tr><td><b>{x.id.clone()}</b></td><td class="mono">{x.vg_name.clone()}</td><td class="hp mono trunc">{x.device.clone()}</td>
                                            <td class="hp">{if x.snapshot_as_volume_chain { "volume chain" } else { "none" }}</td>
                                            <td class="hp">{match (x.wipe_removed, x.discard_removed) { (true, true) => "zeroed, then discarded", (true, false) => "zeroed", (false, true) => "discarded", _ => "kept as is" }}</td>
                                            <td class="act"><span class="rowact"><button class="btn sm ghost danger" type="button" data-testid="san-lvm-delete" on:click=move |_| confirm_delete(
                                                format!("Remove storage {id}?"), "The storage is removed on every node. The volume group and its data stay on the LUN.", "Storage removed (the volume group stays on the LUN)", id.clone(), 2)>"Remove"</button></span></td></tr> } }).collect_view()}</tbody>
                                </table></div> }.into_view()
                            }
                        }}
                    </div>
                </section>
            </div>
            <section class="card">
                <div class="card-h">"Fibre Channel"<span class="grow"></span>
                    <Btn sm=true on_click=Callback::new(rescan) disabled=Signal::derive(move || busy.get() || fc.get().and_then(|r| r.ok()).is_none_or(|f| f.hosts.is_empty())) testid="san-fc-rescan">"Rescan HBAs"</Btn></div>
                <div class="card-b">
                    {move || match fc.get().and_then(|r| r.ok()) {
                        None => view! { <Skeleton lines=2/> }.into_view(),
                        Some(f) if f.hosts.is_empty() => view! { <p class="muted" data-testid="san-no-fc">"This node has no Fibre Channel HBA. FC LUNs need no setup here: once the fabric zones a LUN to an HBA it appears above with every path."</p> }.into_view(),
                        Some(f) => view! { <div class="tw"><table class="tbl cards" data-testid="san-fc">
                            <thead><tr><th>"HBA"</th><th>"WWPN"</th><th>"State"</th><th>"Speed"</th><th class="hp">"Remote target ports"</th></tr></thead>
                            <tbody>{f.hosts.iter().map(|h| {
                                let rports: Vec<s::FcRemotePort> = f.remote_ports.iter().filter(|r| r.host == h.host).cloned().collect();
                                let st = h.port_state.clone().unwrap_or_default();
                                view! { <tr><td>{h.name.clone()}</td><td class="mono">{h.wwpn.clone().unwrap_or_default()}</td>
                                    <td><StatusChip state={if st == "Online" { "ok" } else { "failed" }} label={if st.is_empty() { "Unknown".to_string() } else { st.clone() }}/></td>
                                    <td>{h.speed.clone().unwrap_or_default()}</td>
                                    <td class="hp"><ul style="margin:0;padding-left:16px">{rports.into_iter().map(|r| view! {
                                        <li><span class="mono">{r.wwpn.clone().unwrap_or_default()}</span>" "{r.roles.clone().unwrap_or_default()}" "{r.port_state.clone().unwrap_or_default()}
                                            {format!(" ({} LUNs)", r.luns.len())}</li> }).collect_view()}</ul></td></tr> }
                            }).collect_view()}</tbody></table></div> }.into_view(),
                    }}
                </div>
            </section>
        </div>
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Iscsi,
    Nvme,
}

/// Split a free-text list of portals / addresses on commas, spaces and newlines.
pub fn split_addresses(s: &str) -> Vec<String> {
    s.split([',', ' ', '\n'])
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .collect()
}

#[component]
pub fn SanWizard() -> impl IntoView {
    let step = create_rw_signal(1u8);
    let kind = create_rw_signal(Kind::Iscsi);
    let addrs = create_rw_signal(String::new());
    let chap_user = create_rw_signal(String::new());
    let chap_secret = create_rw_signal(String::new());
    let found_iscsi = create_rw_signal(Vec::<s::DiscoveredTarget>::new());
    let found_nvme = create_rw_signal(Vec::<s::DiscoveredSubsystem>::new());
    let picked = create_rw_signal(String::new());
    let target_id = create_rw_signal(String::new());
    let luns = create_rw_signal(Vec::<s::LunView>::new());
    let lun = create_rw_signal(String::new());
    let storage_id = create_rw_signal(String::new());
    let vg_name = create_rw_signal(String::new());
    let chain = create_rw_signal(true);
    let discard = create_rw_signal(true);
    let wipe = create_rw_signal(false);
    let create_vg = create_rw_signal(true);
    let busy = create_rw_signal(false);
    let error = create_rw_signal(None::<String>);
    let done = create_rw_signal(None::<s::ApplyReport>);
    let fail = move |e: ApiError| {
        busy.set(false);
        error.set(Some(err_text(&e)));
    };

    let discover = move |_| {
        error.set(None);
        let a = split_addresses(&addrs.get_untracked());
        if a.is_empty() {
            error.set(Some(
                "Enter at least one portal or discovery address".into(),
            ));
            return;
        }
        busy.set(true);
        spawn_local(async move {
            match horcrux_ui_base::while_mounted!(kind.try_get_untracked()) {
                Kind::Iscsi => match s::discover_iscsi(a).await {
                    Ok(r) => {
                        busy.set(false);
                        if let Some(t) = r.targets.first() {
                            picked.set(t.iqn.clone());
                        }
                        if r.targets.is_empty() && !r.errors.is_empty() {
                            error.set(Some(r.errors.join("; ")));
                        }
                        found_iscsi.set(r.targets);
                        step.set(2);
                    }
                    Err(e) => fail(e),
                },
                Kind::Nvme => match s::discover_nvme(a).await {
                    Ok(r) => {
                        busy.set(false);
                        if let Some(t) = r.subsystems.first() {
                            picked.set(t.subnqn.clone());
                        }
                        if r.subsystems.is_empty() && !r.errors.is_empty() {
                            error.set(Some(r.errors.join("; ")));
                        }
                        found_nvme.set(r.subsystems);
                        step.set(2);
                    }
                    Err(e) => fail(e),
                },
            }
        });
    };
    let add_target = move |_| {
        error.set(None);
        let id = target_id.get_untracked().trim().to_string();
        let name = picked.get_untracked();
        if id.is_empty() || name.is_empty() {
            error.set(Some("Pick a target and give it an ID".into()));
            return;
        }
        busy.set(true);
        let a = split_addresses(&addrs.get_untracked());
        spawn_local(async move {
            let r = match horcrux_ui_base::while_mounted!(kind.try_get_untracked()) {
                Kind::Iscsi => {
                    let u = horcrux_ui_base::while_mounted!(chap_user.try_get_untracked());
                    let Some(secret) = chap_secret.try_get_untracked() else {
                        return;
                    };
                    let chap = (!u.trim().is_empty()).then_some((u, secret));
                    s::create_iscsi_target(&id, &name, a, chap).await
                }
                Kind::Nvme => s::create_nvme_target(&id, &name, a).await,
            };
            if let Err(e) = r {
                return fail(e);
            }
            let _ = s::apply().await;
            match s::get_paths(None).await {
                Ok(p) => {
                    let mine: Vec<s::LunView> = p
                        .luns
                        .into_iter()
                        .filter(|l| l.target.as_deref() == Some(name.as_str()))
                        .collect();
                    if let Some(l) = mine.first() {
                        lun.set(l.wwid.clone());
                    }
                    luns.set(mine);
                    busy.set(false);
                    step.set(3);
                }
                Err(e) => fail(e),
            }
        });
    };
    let refresh_luns = move |_| {
        let name = picked.get_untracked();
        spawn_local(async move {
            let _ = s::apply().await;
            if let Ok(p) = s::get_paths(None).await {
                luns.set(
                    p.luns
                        .into_iter()
                        .filter(|l| l.target.as_deref() == Some(name.as_str()))
                        .collect(),
                );
            }
        });
    };
    let finish = move |_| {
        error.set(None);
        let req = s::CreateLvm {
            id: storage_id.get_untracked().trim().to_string(),
            vg_name: vg_name.get_untracked().trim().to_string(),
            device: lun.get_untracked(),
            wipe_removed: wipe.get_untracked(),
            discard_removed: discard.get_untracked(),
            snapshot_as_volume_chain: chain.get_untracked(),
            create_vg: create_vg.get_untracked(),
        };
        busy.set(true);
        spawn_local(async move {
            match s::create_lvm(&req).await {
                Ok(r) => {
                    busy.set(false);
                    done.set(Some(r));
                    step.set(6);
                }
                Err(e) => fail(e),
            }
        });
    };

    let steps = ["Target", "Paths", "LUN", "Storage", "Review"];
    let check = |sig: RwSignal<bool>, label: &'static str, hint: &'static str| {
        view! { <label>{label}</label><div class="row"><Toggle on=sig label=label/><span class="muted">{hint}</span></div> }
    };
    view! {
        <div class="page" data-testid="san-wizard">
            <StorageHead sub="Every cluster node logs in on every path the array advertises; the LUN gets one multipath device and a shared volume group.".to_string()/>
            <ShareNav active="san"/>
            <div class="steps" aria-label="Steps">
                {steps.iter().enumerate().map(|(i, name)| {
                    let n = (i + 1) as u8;
                    view! { <span class="step" class:act=move || step.get() == n class:done=move || n < step.get()>{format!("{n}. {name}")}</span> }
                }).collect_view()}
            </div>
            <FormError error=error/>
            <section class="card"><div class="card-b" style="max-width:760px">
            {move || match step.get() {
                1 => view! {
                    <div class="frm">
                        <label>"Transport"</label>
                        <div class="row" role="radiogroup">
                            <div class="opt" class:on=move || kind.get() == Kind::Iscsi role="radio" tabindex="0" data-testid="san-kind-iscsi" on:click=move |_| kind.set(Kind::Iscsi)><div><b>"iSCSI"</b><span>"Over the network, any array"</span></div></div>
                            <div class="opt" class:on=move || kind.get() == Kind::Nvme role="radio" tabindex="0" data-testid="san-kind-nvme" on:click=move |_| kind.set(Kind::Nvme)><div><b>"NVMe over TCP"</b><span>"Lower latency"</span></div></div>
                        </div>
                        <label for="san-addr">{move || if kind.get() == Kind::Iscsi { "Portals" } else { "Discovery controllers" }}</label>
                        <input id="san-addr" class="in full" placeholder="10.0.0.10" data-testid="san-addr" prop:value=move || addrs.get() on:input=move |e| addrs.set(event_target_value(&e))/>
                        <div class="hintt">{move || if kind.get() == Kind::Iscsi { "Host or host:port, separated by commas." } else { "Host or host:port (default port 8009), separated by commas." }}</div>
                        {move || (kind.get() == Kind::Iscsi).then(|| view! {
                            <label for="san-cu">"CHAP user"</label>
                            <input id="san-cu" class="in full" autocomplete="off" placeholder="optional" prop:value=move || chap_user.get() on:input=move |e| chap_user.set(event_target_value(&e))/>
                            <label for="san-cs">"CHAP secret"</label>
                            <input id="san-cs" class="in full" type="password" autocomplete="new-password" placeholder="optional" prop:value=move || chap_secret.get() on:input=move |e| chap_secret.set(event_target_value(&e))/>
                        })}
                    </div>
                    <div class="ft" style="display:flex;justify-content:flex-end;gap:8px;margin-top:14px">
                        <a class="btn" href="/storage/san">"Cancel"</a>
                        <Btn kind="pri" testid="san-discover" disabled=busy on_click=Callback::new(discover)>{move || if busy.get() { "Discovering…" } else { "Discover" }}</Btn>
                    </div>
                }.into_view(),
                2 => view! {
                    <h3>"Discovered paths"</h3>
                    {move || {
                        let rows: Vec<(String, Vec<String>)> = match kind.get() {
                            Kind::Iscsi => found_iscsi.get().into_iter().map(|t| (t.iqn, t.portals)).collect(),
                            Kind::Nvme => found_nvme.get().into_iter().map(|t| (t.subnqn, t.addresses)).collect(),
                        };
                        if rows.is_empty() {
                            view! { <p class="muted">"The array answered but offers no target to this node. Check its access list (initiator name or host NQN), then go back and discover again."</p> }.into_view()
                        } else {
                            rows.into_iter().map(|(name, ps)| { let (n2, n3) = (name.clone(), name.clone()); view! {
                                <div class="opt" class:on=move || picked.get() == n2 role="radio" tabindex="0" style="margin-bottom:6px" on:click=move |_| picked.set(n3.clone())>
                                    <div><b class="mono">{name.clone()}</b><span>{format!("{} paths: {}", ps.len(), ps.join(", "))}</span></div></div> } }).collect_view()
                        }
                    }}
                    <div class="frm" style="margin-top:10px">
                        <label for="san-tid">"Target ID"</label>
                        <input id="san-tid" class="in full" placeholder="array1" data-testid="san-target-id" prop:value=move || target_id.get() on:input=move |e| target_id.set(event_target_value(&e))/>
                        <div class="hintt">"Letters, digits, - and _."</div>
                    </div>
                    <div class="ft" style="display:flex;justify-content:flex-end;gap:8px;margin-top:14px">
                        <Btn on_click=Callback::new(move |_| step.set(1))>"Back"</Btn>
                        <Btn kind="pri" testid="san-add-target" disabled=busy on_click=Callback::new(add_target)>{move || if busy.get() { "Logging in on every path…" } else { "Add target and log in" }}</Btn>
                    </div>
                }.into_view(),
                3 => view! {
                    <h3>"Pick the LUN"</h3>
                    {move || {
                        let l = luns.get();
                        if l.is_empty() {
                            view! { <p class="muted">"No LUN from this target yet. Map a LUN to this node on the array, then press Refresh."</p> }.into_view()
                        } else {
                            l.into_iter().map(|x| { let (w2, w3) = (x.wwid.clone(), x.wwid.clone()); view! {
                                <div class="opt" class:on=move || lun.get() == w2 role="radio" tabindex="0" style="margin-bottom:6px" on:click=move |_| lun.set(w3.clone())>
                                    <div><b class="mono">{x.wwid.clone()}</b><span>{format!("{} · {} active of {} paths", x.size_bytes.map(fmt::bytes).unwrap_or_default(), x.active_paths, x.paths.len())}</span></div></div> } }).collect_view()
                        }
                    }}
                    <div class="ft" style="display:flex;justify-content:flex-end;gap:8px;margin-top:14px">
                        <Btn on_click=Callback::new(refresh_luns)>"Refresh"</Btn>
                        <Btn kind="pri" disabled=Signal::derive(move || lun.get().is_empty()) on_click=Callback::new(move |_| step.set(4))>"Next"</Btn>
                    </div>
                }.into_view(),
                4 => view! {
                    <h3>"LVM storage on the LUN"</h3>
                    <div class="frm">
                        <label for="san-sid">"Storage ID"</label>
                        <input id="san-sid" class="in full" placeholder="san-lvm" data-testid="san-storage-id" prop:value=move || storage_id.get() on:input=move |e| storage_id.set(event_target_value(&e))/>
                        <label for="san-vg">"Volume group"</label>
                        <input id="san-vg" class="in full" placeholder="vg_san" data-testid="san-vg" prop:value=move || vg_name.get() on:input=move |e| vg_name.set(event_target_value(&e))/>
                        {check(create_vg, "Create the volume group", "Off: use a volume group that is already on the LUN")}
                        {check(chain, "Snapshots", "As a volume chain (qcow2 volumes on thick LVM)")}
                        {check(discard, "Discard removed volumes", "Gives the space back to the array")}
                        {check(wipe, "Zero removed volumes", "Slower; nobody can read old data from the LUN")}
                    </div>
                    <div class="ft" style="display:flex;justify-content:flex-end;gap:8px;margin-top:14px">
                        <Btn on_click=Callback::new(move |_| step.set(3))>"Back"</Btn>
                        <Btn kind="pri" disabled=Signal::derive(move || storage_id.get().trim().is_empty() || vg_name.get().trim().is_empty()) on_click=Callback::new(move |_| step.set(5))>"Next"</Btn>
                    </div>
                }.into_view(),
                5 => view! {
                    <h3>"Review"</h3>
                    <p class="muted">"This logs in on every path on every node, puts a volume group on the LUN and adds it as storage. Nothing is written to the LUN before you press Finish."</p>
                    <div class="kv">
                        <div class="k">"Target"</div><div><span class="mono">{move || picked.get()}</span>{move || format!(" ({})", target_id.get())}</div>
                        <div class="k">"LUN"</div><div class="mono">{move || lun.get()}</div>
                        <div class="k">"Storage"</div><div>{move || format!("{} on volume group {}", storage_id.get(), vg_name.get())}</div>
                        <div class="k">"Snapshots"</div><div>{move || if chain.get() { "volume chain" } else { "none" }}</div>
                        <div class="k">"Removed volumes"</div><div>{move || match (wipe.get(), discard.get()) { (true, true) => "zeroed, then discarded", (true, false) => "zeroed", (false, true) => "discarded", _ => "kept as is" }}</div>
                    </div>
                    <div class="ft" style="display:flex;justify-content:flex-end;gap:8px;margin-top:14px">
                        <Btn on_click=Callback::new(move |_| step.set(4))>"Back"</Btn>
                        <Btn kind="pri" testid="san-finish" disabled=busy on_click=Callback::new(finish)>{move || if busy.get() { "Creating…" } else { "Finish" }}</Btn>
                    </div>
                }.into_view(),
                _ => view! {
                    <h3>"SAN storage added"</h3>
                    {move || done.get().map(|r| view! { <div class="muted">{(!r.actions.is_empty()).then(|| r.actions.join(" · "))}{(!r.errors.is_empty()).then(|| format!(" Problems: {}", r.errors.join("; ")))}</div> })}
                    <div class="row" style="margin-top:12px">
                        <LinkBtn href="/storage/san".to_string()>"Open the SAN page"</LinkBtn>
                        <LinkBtn href="/storage".to_string() kind="pri">"Open Storage"</LinkBtn>
                    </div>
                }.into_view(),
            }}
            </div></section>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_split_on_commas_spaces_and_lines() {
        assert_eq!(
            split_addresses("10.0.0.1, 10.0.0.2:3260\n10.0.0.3"),
            vec!["10.0.0.1", "10.0.0.2:3260", "10.0.0.3"]
        );
        assert!(split_addresses("  ,  ").is_empty());
    }

    #[test]
    fn path_states_map_to_chips() {
        assert_eq!(path_class("active"), "ok");
        assert_eq!(path_class("failed"), "failed");
        assert_eq!(path_class("unmapped"), "stopped");
    }
}

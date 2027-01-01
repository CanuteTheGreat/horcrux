//! Storage > Shares, SAN & Ceph > Ceph (`/storage/ceph`): health and capacity of the cluster, where OSDs and monitors may
//! go, maintenance flags, OSDs, pools, monitors and CRUSH rules; and, when Ceph is not installed, the install steps
//! (release, cluster, review, live log) and the upgrade steps in Ceph's own order. Everything is the node's answer.

use super::super::super::components::{
    Banner, Bar, Btn, EmptyState, IconChip, Skeleton, StatusChip, Toggle,
};
use super::super::super::fmt;
use super::super::super::ui::use_ui;
use super::common::{err_text, FormError, Modal, ShareNav, StorageHead, TaskLog, TypeToConfirm};
use crate::api::ceph as c;
use crate::api::platform as p;
use leptos::*;

/// (chip state, word) for Ceph's own health word.
pub fn health_chip(h: &str) -> (&'static str, String) {
    match h {
        "HEALTH_OK" => ("ok", "Healthy".into()),
        "HEALTH_WARN" => ("warn", "Warning".into()),
        "HEALTH_ERR" => ("failed", "Error".into()),
        other => ("stopped", other.to_string()),
    }
}

#[component]
pub fn CephPage() -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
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
    let status = create_local_resource(move || tick.get(), |_| async { c::ceph_status().await });
    let placement =
        create_local_resource(move || tick.get(), |_| async { c::ceph_placement().await });
    let up = Signal::derive(move || {
        status
            .get()
            .and_then(|r| r.ok())
            .is_some_and(|s| s.reachable)
    });
    let monitors = create_local_resource(
        move || (up.get(), tick.get()),
        |(u, _)| async move {
            if u {
                c::ceph_monitors().await.unwrap_or_default()
            } else {
                vec![]
            }
        },
    );
    let osds = create_local_resource(
        move || (up.get(), tick.get()),
        |(u, _)| async move {
            if u {
                c::ceph_osds().await.unwrap_or_default()
            } else {
                vec![]
            }
        },
    );
    let pools = create_local_resource(
        move || (up.get(), tick.get()),
        |(u, _)| async move {
            if u {
                c::ceph_pools().await.unwrap_or_default()
            } else {
                vec![]
            }
        },
    );
    let rules = create_local_resource(
        move || (up.get(), tick.get()),
        |(u, _)| async move {
            if u {
                c::ceph_crush_rules().await.unwrap_or_default()
            } else {
                vec![]
            }
        },
    );
    let flags = create_local_resource(
        move || (up.get(), tick.get()),
        |(u, _)| async move {
            if u {
                c::ceph_flags().await.unwrap_or_default()
            } else {
                vec![]
            }
        },
    );

    let new_pool = create_rw_signal(false);
    let new_rule = create_rw_signal(false);
    let new_osd = create_rw_signal(false);
    let del_pool = create_rw_signal(None::<String>);
    let reload = Callback::new(move |_| tick.update(|t| *t += 1));

    let osd_do = move |id: u64, action: &'static str| {
        spawn_local(async move {
            match c::ceph_osd_action(id, action).await {
                Ok(()) => ui.ok(format!("osd.{id} marked {action}")),
                Err(e) => ui.bad(err_text(&e)),
            }
            if mounted.try_get_value().is_some() {
                reload.call(())
            };
        });
    };
    let set_flag = move |f: String, on: bool| {
        spawn_local(async move {
            match c::ceph_set_flag(&f, on).await {
                Ok(_) => ui.ok(format!("{f} {}", if on { "set" } else { "cleared" })),
                Err(e) => ui.bad(err_text(&e)),
            }
            if mounted.try_get_value().is_some() {
                reload.call(())
            };
        });
    };

    view! {
        <div class="page" data-testid="ceph-page">
            <StorageHead sub="Cluster storage that runs on three or more nodes.".to_string()/>
            <ShareNav active="ceph"/>
            <InstallCard/>
            {move || match status.get() {
                None => view! { <Skeleton lines=3/> }.into_view(),
                Some(Err(e)) => view! { <Banner kind="warn"><b>"Ceph could not be asked. "</b>{err_text(&e)}</Banner> }.into_view(),
                Some(Ok(s)) if !s.reachable => view! {
                    <div data-testid="ceph-unavailable"><EmptyState icon="db" title="No Ceph cluster answers on this node"
                        text=s.error.clone().unwrap_or_else(|| "Install Ceph above and create a cluster, or join an existing one. Pools, OSDs and the rest appear here once a cluster answers.".into())/></div>
                }.into_view(),
                Some(Ok(s)) => {
                    let (st, word) = health_chip(&s.health);
                    let used = fmt::share(s.bytes_used, s.bytes_total);
                    view! {
                        <section class="card" style="margin-bottom:12px" data-testid="ceph-status">
                            <div class="card-h">"Cluster health"<StatusChip state=st label=word/><span class="sub mono">{s.fsid.clone().unwrap_or_default()}</span></div>
                            <div class="card-b">
                                {(!s.health_checks.is_empty()).then(|| view! { <ul style="margin:0 0 10px;padding-left:18px">{s.health_checks.iter().map(|h| view! { <li><b>{h.name.clone()}</b>{format!(" ({}): {}", h.severity, h.summary)}</li> }).collect_view()}</ul> })}
                                <div class="row" style="gap:10px;margin-bottom:10px">
                                    <Bar pct=used label=format!("{used:.0} % used") style="flex:1"/>
                                    <span data-testid="ceph-capacity">{format!("{} used of {} ({} free)", fmt::bytes(s.bytes_used), fmt::bytes(s.bytes_total), fmt::bytes(s.bytes_avail))}</span>
                                </div>
                                <div class="counts" style="border:0;padding:0;flex-wrap:wrap">
                                    <div class="stat"><b>{format!("{} of {}", s.mons_in_quorum.len(), s.mons_total)}</b><span>"monitors in quorum"</span></div>
                                    <div class="stat"><b>{format!("{} / {} / {}", s.osds_up, s.osds_in, s.osds_total)}</b><span>"OSDs up / in / total"</span></div>
                                    <div class="stat"><b>{s.pgs_total}</b><span>{format!("placement groups in {}", fmt::plural(s.pools as usize, "pool"))}</span></div>
                                    <div class="stat"><b>{if s.mgr_available { "active" } else { "missing" }}</b><span>{format!("manager, {} standby", s.mgr_standbys)}</span></div>
                                </div>
                                {(!s.pg_states.is_empty()).then(|| view! { <p class="muted" style="margin:10px 0 0">{s.pg_states.iter().map(|(n, k)| format!("{n}: {k}")).collect::<Vec<_>>().join(" · ")}</p> })}
                            </div>
                        </section>
                    }.into_view()
                }
            }}
            {move || placement.get().and_then(|r| r.ok()).map(|pl| {
                let list = |v: &[String]| if v.is_empty() { "none".to_string() } else { v.join(", ") };
                view! {
                    <section class="card" style="margin-bottom:12px" data-testid="ceph-placement">
                        <div class="card-h">"Where Ceph may run"</div>
                        <div class="card-b"><div class="kv">
                            <div class="k">"OSD hosts"</div><div data-testid="ceph-placement-osd">{list(&pl.osd_nodes)}</div>
                            <div class="k">"Monitor hosts"</div><div data-testid="ceph-placement-mon">{list(&pl.mon_nodes)}</div>
                        </div>
                        {pl.osd_refused.clone().into_iter().map(|(n, why)| view! { <p class="muted" style="margin:8px 0 0">{format!("{n} cannot host OSDs: {why}")}</p> }).collect_view()}
                        {pl.warnings.clone().into_iter().map(|w| view! { <div style="margin-top:8px"><Banner kind="warn">{w}</Banner></div> }).collect_view()}
                        </div>
                    </section>
                }
            })}
            <Show when=move || up.get()>
                <section class="card" style="margin-bottom:12px">
                    <div class="card-h">"Maintenance flags"<span class="sub">"switch on before maintenance, off afterwards"</span></div>
                    <div class="card-b"><div class="row" style="flex-wrap:wrap;gap:18px" data-testid="ceph-flags">
                        {move || flags.get().unwrap_or_default().into_iter().map(|f| {
                            let n = f.name.clone();
                            let on = create_rw_signal(f.set);
                            let n2 = n.clone();
                            create_effect(move |prev: Option<bool>| { let v = on.get(); if prev.is_some_and(|p| p != v) { set_flag(n2.clone(), v) } v });
                            view! { <span class="row"><Toggle on=on label=n.clone()/><span>{n}</span></span> }
                        }).collect_view()}
                    </div></div>
                </section>
                <section class="card" style="margin-bottom:12px">
                    <div class="card-h">"OSDs"<span class="grow"></span><Btn sm=true kind="danger" icon="plus" testid="ceph-osd-new" on_click=Callback::new(move |_| new_osd.set(true))>"Create OSD"</Btn></div>
                    <div class="card-b"><div class="tw"><table class="tbl cards" data-testid="ceph-osds">
                        <thead><tr><th>"OSD"</th><th>"Host"</th><th class="hp">"Class"</th><th>"Status"</th><th>"In"</th><th class="right hp">"CRUSH weight"</th><th></th></tr></thead>
                        <tbody>{move || osds.get().unwrap_or_default().into_iter().map(|o| { let id = o.id; view! {
                            <tr><td><b>{o.name.clone()}</b></td><td>{o.host.clone()}</td><td class="hp">{o.device_class.clone().unwrap_or_default()}</td>
                                <td><StatusChip state=if o.status == "up" { "ok" } else { "failed" } label=o.status.clone()/></td>
                                <td>{if o.is_in { "in" } else { "out" }}</td><td class="right hp">{format!("{:.2}", o.crush_weight)}</td>
                                <td class="act"><span class="rowact">{if o.is_in {
                                    view! { <button class="btn sm ghost" type="button" data-testid="osd-out" on:click=move |_| osd_do(id, "out")>"Mark out"</button> }.into_view()
                                } else {
                                    view! { <button class="btn sm ghost" type="button" data-testid="osd-in" on:click=move |_| osd_do(id, "in")>"Mark in"</button> }.into_view()
                                }}</span></td></tr> } }).collect_view()}</tbody>
                    </table></div></div>
                </section>
                <section class="card" style="margin-bottom:12px">
                    <div class="card-h">"Pools"<span class="grow"></span><Btn sm=true kind="pri" icon="plus" testid="ceph-pool-new" on_click=Callback::new(move |_| new_pool.set(true))>"Create pool"</Btn></div>
                    <div class="card-b"><div class="tw"><table class="tbl cards" data-testid="ceph-pools">
                        <thead><tr><th>"Pool"</th><th class="right">"Copies / min"</th><th class="right hp">"PGs"</th><th class="hp">"Used for"</th><th class="right">"Stored"</th><th class="right hp">"Objects"</th><th></th></tr></thead>
                        <tbody>{move || pools.get().unwrap_or_default().into_iter().map(|pl| { let n = pl.name.clone(); view! {
                            <tr><td><b>{pl.name.clone()}</b></td><td class="right">{format!("{}/{}", pl.size, pl.min_size)}</td><td class="right hp">{pl.pg_num}</td>
                                <td class="hp">{pl.applications.join(", ")}</td><td class="right">{fmt::bytes(pl.stored_bytes)}</td><td class="right hp">{pl.objects}</td>
                                <td class="act"><span class="rowact"><button class="btn sm ghost danger" type="button" data-testid="ceph-pool-delete" on:click=move |_| del_pool.set(Some(n.clone()))>"Delete"</button></span></td></tr> } }).collect_view()}</tbody>
                    </table></div></div>
                </section>
                <div class="cols" style="grid-template-columns:minmax(0,1fr) minmax(0,1fr)">
                    <section class="card">
                        <div class="card-h">"Monitors"</div>
                        <div class="card-b" data-testid="ceph-mons">{move || monitors.get().unwrap_or_default().into_iter().map(|m| view! {
                            <div class="row" style="padding:4px 0"><b>{m.name.clone()}</b><span class="faint">{format!("rank {}", m.rank)}</span><span class="mono muted">{m.address.clone()}</span><span class="grow"></span>
                                {if m.in_quorum { view! { <IconChip state="ok" icon="check" label="In quorum"/> }.into_view() } else { view! { <IconChip state="failed" icon="warn" label="Out of quorum"/> }.into_view() }}</div>
                        }).collect_view()}</div>
                    </section>
                    <section class="card">
                        <div class="card-h">"CRUSH rules"<span class="grow"></span><Btn sm=true icon="plus" testid="ceph-rule-new" on_click=Callback::new(move |_| new_rule.set(true))>"Create rule"</Btn></div>
                        <div class="card-b" data-testid="ceph-rules">{move || rules.get().unwrap_or_default().into_iter().map(|r| view! {
                            <div style="padding:4px 0"><b>{r.name.clone()}</b><span class="faint">{format!(" · id {}", r.id)}</span>
                                <div class="muted">{format!("from {}, spread over {}", r.root.clone().unwrap_or_else(|| "the whole tree".into()), r.failure_domain.clone().unwrap_or_else(|| "hosts".into()))}</div></div>
                        }).collect_view()}</div>
                    </section>
                </div>
            </Show>
            {move || new_pool.get().then(|| view! { <NewPool rules=Signal::derive(move || rules.get().unwrap_or_default()) on_close=Callback::new(move |_| new_pool.set(false)) done=reload/> })}
            {move || new_rule.get().then(|| view! { <NewRule on_close=Callback::new(move |_| new_rule.set(false)) done=reload/> })}
            {move || new_osd.get().then(|| view! { <NewOsd on_close=Callback::new(move |_| new_osd.set(false)) done=reload/> })}
            {move || del_pool.get().map(|n| {
                let n2 = n.clone();
                view! { <TypeToConfirm title=format!("Delete pool {n}?") body="Deleting a pool destroys all the data in it. VM disks that live in it are lost. This cannot be undone."
                    expect=n.clone() button="Delete pool" on_close=Callback::new(move |_| del_pool.set(None))
                    on_confirm=Callback::new(move |_| { let n = n2.clone(); spawn_local(async move {
                        match c::ceph_delete_pool(&n).await { Ok(()) => ui.ok(format!("Pool {n} deleted")), Err(e) => ui.bad(err_text(&e)) }
                        if mounted.try_get_value().is_some() { reload.call(()) };
                    }); })/> }
            })}
        </div>
    }
}

#[component]
fn NewPool(
    rules: Signal<Vec<c::CrushRule>>,
    on_close: Callback<()>,
    done: Callback<()>,
) -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let name = create_rw_signal(String::new());
    let pg = create_rw_signal("32".to_string());
    let size = create_rw_signal("3".to_string());
    let app = create_rw_signal("rbd".to_string());
    let rule = create_rw_signal(String::new());
    let err = create_rw_signal(None::<String>);
    let go = move |_| {
        let (n, pg, sz, a, r) = (
            name.get_untracked().trim().to_string(),
            pg.get_untracked().trim().parse().unwrap_or(0),
            size.get_untracked().trim().parse().unwrap_or(0),
            app.get_untracked(),
            rule.get_untracked(),
        );
        if n.is_empty() {
            err.set(Some("Give the pool a name".into()));
            return;
        }
        spawn_local(async move {
            match c::ceph_create_pool(&n, pg, sz, &a, &r).await {
                Ok(()) => {
                    ui.ok(format!("Pool {n} created"));
                    if mounted.try_get_value().is_some() {
                        on_close.call(());
                        done.call(());
                    }
                }
                Err(e) => err.set(Some(err_text(&e))),
            }
        });
    };
    view! {
        <Modal title="Create a Ceph pool" on_close=on_close testid="ceph-pool-dialog">
            <FormError error=err/>
            <div class="frm" style="margin-top:8px">
                <label for="cp-n">"Name"</label><input id="cp-n" class="in full" placeholder="rbd-fast" data-testid="ceph-pool-name" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                <label for="cp-a">"Used for"</label>
                <select id="cp-a" class="in" on:change=move |e| app.set(event_target_value(&e))>
                    <option value="rbd" selected=true>"VM disks (rbd)"</option><option value="cephfs">"cephfs"</option><option value="rgw">"rgw"</option><option value="">"nothing yet"</option>
                </select>
                <label for="cp-c">"Copies of the data"</label><input id="cp-c" class="in" type="number" min="1" style="width:90px" prop:value=move || size.get() on:input=move |e| size.set(event_target_value(&e))/>
                <label for="cp-p">"Placement groups"</label><input id="cp-p" class="in" style="width:90px" prop:value=move || pg.get() on:input=move |e| pg.set(event_target_value(&e))/>
                <div class="hintt">"A power of 2. 32 is right for a small cluster."</div>
                <label for="cp-r">"CRUSH rule"</label>
                <select id="cp-r" class="in" on:change=move |e| rule.set(event_target_value(&e))>
                    <option value="">"cluster default"</option>
                    {move || rules.get().into_iter().map(|r| view! { <option value=r.name.clone()>{r.name.clone()}</option> }).collect_view()}
                </select>
            </div>
            <div class="ft"><button class="btn" type="button" on:click=move |_| on_close.call(())>"Cancel"</button>
                <button class="btn pri" type="button" data-testid="ceph-pool-create" on:click=go>"Create pool"</button></div>
        </Modal>
    }
}

#[component]
fn NewRule(on_close: Callback<()>, done: Callback<()>) -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let name = create_rw_signal(String::new());
    let class = create_rw_signal("nvme".to_string());
    let domain = create_rw_signal("host".to_string());
    let err = create_rw_signal(None::<String>);
    let go = move |_| {
        let (n, d, k) = (
            name.get_untracked().trim().to_string(),
            domain.get_untracked(),
            class.get_untracked(),
        );
        if n.is_empty() {
            err.set(Some("Give the rule a name".into()));
            return;
        }
        spawn_local(async move {
            match c::ceph_create_crush_rule(&n, &d, &k).await {
                Ok(()) => {
                    ui.ok(format!("CRUSH rule {n} created"));
                    if mounted.try_get_value().is_some() {
                        on_close.call(());
                        done.call(());
                    }
                }
                Err(e) => err.set(Some(err_text(&e))),
            }
        });
    };
    view! {
        <Modal title="Create a CRUSH rule" on_close=on_close testid="ceph-rule-dialog">
            <FormError error=err/>
            <div class="frm" style="margin-top:8px">
                <label for="cr-n">"Name"</label><input id="cr-n" class="in full" placeholder="nvme-host" data-testid="ceph-rule-name" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                <label for="cr-k">"Disks"</label>
                <select id="cr-k" class="in" on:change=move |e| class.set(event_target_value(&e))>
                    <option value="nvme" selected=true>"NVMe only"</option><option value="ssd">"SSD only"</option><option value="hdd">"HDD only"</option><option value="">"any"</option>
                </select>
                <label for="cr-d">"Copies on different"</label>
                <select id="cr-d" class="in" on:change=move |e| domain.set(event_target_value(&e))>
                    <option value="host" selected=true>"hosts"</option><option value="osd">"disks (single node)"</option><option value="chassis">"chassis"</option><option value="rack">"racks"</option>
                </select>
            </div>
            <div class="ft"><button class="btn" type="button" on:click=move |_| on_close.call(())>"Cancel"</button>
                <button class="btn pri" type="button" data-testid="ceph-rule-create" on:click=go>"Create rule"</button></div>
        </Modal>
    }
}

#[component]
fn NewOsd(on_close: Callback<()>, done: Callback<()>) -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let dev = create_rw_signal(String::new());
    let confirm = create_rw_signal(false);
    view! {
        <Show when=move || !confirm.get() fallback=move || {
            let d = dev.get_untracked();
            let d2 = d.clone();
            view! { <TypeToConfirm title=format!("Erase {d} and use it for Ceph?") body="Creating an OSD erases the whole disk. Everything on it is lost."
                expect=d button="Erase and create OSD" on_close=on_close
                on_confirm=Callback::new(move |_| { let d = d2.clone(); spawn_local(async move {
                    match c::ceph_create_osd(&d).await { Ok(()) => ui.ok(format!("OSD creation on {d} started")), Err(e) => ui.bad(err_text(&e)) }
                    if mounted.try_get_value().is_some() { done.call(()) };
                }); })/> }
        }>
            <Modal title="Create an OSD" on_close=on_close testid="ceph-osd-dialog">
                <p class="muted">"Gives one blank whole disk of this node to Ceph. You confirm once more before anything is erased."</p>
                <div class="frm" style="margin-top:8px">
                    <label for="co-d">"Blank disk"</label>
                    <input id="co-d" class="in full" placeholder="/dev/nvme1n1" data-testid="ceph-osd-device" prop:value=move || dev.get() on:input=move |e| dev.set(event_target_value(&e))/>
                </div>
                <div class="ft"><button class="btn" type="button" on:click=move |_| on_close.call(())>"Cancel"</button>
                    <button class="btn danger" type="button" data-testid="ceph-osd-next" disabled=move || dev.get().trim().is_empty() on:click=move |_| { dev.update(|d| *d = d.trim().to_string()); confirm.set(true) }>"Continue"</button></div>
            </Modal>
        </Show>
    }
}

fn mode_label(m: &str) -> &'static str {
    match m {
        "new" => "Create a new cluster",
        "join" => "Join an existing cluster",
        _ => "Install the packages only",
    }
}

/// Install Ceph (release, cluster, review, live log), or when it is installed: the release and the upgrade steps.
#[component]
fn InstallCard() -> impl IntoView {
    let rel = create_rw_signal(None::<p::CephReleases>);
    let upg = create_rw_signal(None::<p::CephUpgradeStatus>);
    let msg = create_rw_signal(None::<(bool, String)>);
    let task = create_rw_signal(None::<(String, String)>);
    let step = create_rw_signal(0usize);
    let choice = create_rw_signal(String::new());
    let mode = create_rw_signal("new".to_string());
    let (public_net, cluster_net, mon_ip) = (
        create_rw_signal(String::new()),
        create_rw_signal(String::new()),
        create_rw_signal(String::new()),
    );
    let peer = create_rw_signal(String::new());
    let peer_user = create_rw_signal("root".to_string());
    let peer_pw = create_rw_signal(String::new());
    let up_target = create_rw_signal(String::new());
    let gen = horcrux_ui_base::LoadSeq::default();
    let load = move || {
        let mine = gen.start();
        spawn_local(async move {
            match p::ceph_releases().await {
                Ok(r) => {
                    if !mine.is_current() {
                        return;
                    }
                    if horcrux_ui_base::while_mounted!(choice.try_get_untracked()).is_empty() {
                        if let Some(m) = r.installed_major.or(r.recommended) {
                            choice.set(m.to_string());
                        }
                    }
                    let installed = r.installed_major.is_some();
                    rel.set(Some(r));
                    if installed {
                        if let Ok(u) = p::ceph_upgrade_status().await {
                            if horcrux_ui_base::while_mounted!(up_target.try_get_untracked())
                                .is_empty()
                            {
                                if let Some(t) = u.targets.first() {
                                    up_target.set(t.to_string());
                                }
                            }
                            upg.set(Some(u));
                        }
                    }
                }
                Err(e) => msg.set(Some((false, err_text(&e)))),
            }
        });
    };
    create_effect(move |_| load());
    let started = move |r: Result<p::TaskStarted, crate::api::ApiError>, what: String| match r {
        Ok(t) => {
            msg.set(None);
            task.set(Some((t.upid, what)));
        }
        Err(e) => msg.set(Some((false, err_text(&e)))),
    };
    let handled = store_value(String::new());
    let task_done = Callback::new(move |st: String| {
        let upid = horcrux_ui_base::while_mounted!(task.try_get_untracked())
            .map(|(u, _)| u)
            .unwrap_or_default();
        if horcrux_ui_base::while_mounted!(handled.try_get_value()) == upid {
            return;
        }
        handled.set_value(upid);
        msg.set(Some(if st == "ok" {
            (true, "Done.".to_string())
        } else {
            (
                false,
                "The task did not finish. Read its log above, fix the cause and run it again."
                    .to_string(),
            )
        }));
        load();
    });
    let label_of = move |m: u64| {
        rel.get_untracked()
            .and_then(|r| {
                r.releases
                    .iter()
                    .find(|x| x.major == m)
                    .map(|x| p::release_label(x.major, &x.name))
            })
            .unwrap_or_else(|| format!("Ceph {m}"))
    };
    let cluster_missing = move || -> Option<&'static str> {
        match mode.get().as_str() {
            "new" if public_net.get().trim().is_empty() => Some("Enter the public network."),
            "join" if peer.get().trim().is_empty() => Some("Enter a cluster member."),
            "join" if peer_pw.get().is_empty() => Some("Enter the administrator's password."),
            _ => None,
        }
    };
    let install = move |_| {
        let Ok(major) = choice.get_untracked().parse::<u64>() else {
            return;
        };
        let opt = |s: String| (!s.trim().is_empty()).then(|| s.trim().to_string());
        let b = match mode.get_untracked().as_str() {
            "new" => {
                serde_json::json!({"mode": "new", "public_network": public_net.get_untracked().trim(), "cluster_network": opt(cluster_net.get_untracked()), "mon_ip": opt(mon_ip.get_untracked())})
            }
            "join" => {
                serde_json::json!({"mode": "join", "peer": peer.get_untracked().trim(), "username": peer_user.get_untracked().trim(), "password": peer_pw.get_untracked(), "mon_ip": opt(mon_ip.get_untracked())})
            }
            _ => serde_json::json!({"mode": "none"}),
        };
        let what = format!("Install {}", label_of(major));
        spawn_local(async move {
            let r = p::ceph_install(major, b).await;
            peer_pw.set(String::new());
            let ok = r.is_ok();
            started(r, what);
            if ok {
                step.set(3);
            }
        });
    };
    let upgrade = move |steps: Vec<String>| {
        let Ok(major) = up_target.get_untracked().parse::<u64>() else {
            return;
        };
        let what = if steps.is_empty() {
            format!("Upgrade to {}", label_of(major))
        } else {
            format!("Upgrade step: {}", steps.join(", "))
        };
        spawn_local(async move {
            started(p::ceph_upgrade(major, steps).await, what);
        });
    };
    let opt_card = |sig: RwSignal<String>,
                    value: String,
                    title: String,
                    detail: String,
                    tag: Option<&'static str>| {
        let (v1, v2) = (value.clone(), value);
        view! {
            <div class="opt" class:on=move || sig.get() == v1 role="radio" tabindex="0" on:click=move |_| sig.set(v2.clone())>
                <div><b>{title}{tag.map(|t| view! { <span class="tag" style="margin-left:8px">{t}</span> })}</b><span>{detail}</span></div></div>
        }
    };
    view! {
        <section class="card" style="margin-bottom:12px" data-testid="ceph-install">
            <div class="card-h">"Ceph release"</div>
            <div class="card-b">
                {move || msg.get().map(|(ok, m)| view! { <div style="margin-bottom:8px"><Banner kind=if ok { "ok" } else { "crit" }>{m}</Banner></div> })}
                {move || rel.get().map(|r| {
                    if !r.package_manager && r.installed.is_none() {
                        return view! { <p class="muted" data-testid="ceph-no-portage"><b>"Ceph is installed through Portage, which this node does not have. "</b>"Install Ceph with the distribution's own packages; Horcrux then manages the cluster on this page."</p> }.into_view();
                    }
                    if r.releases.is_empty() && r.installed.is_none() {
                        return view! { <p class="muted" data-testid="ceph-no-release"><b>{format!("The package repositories of this node carry no Ceph release for {}. ", r.arch)}</b>"Sync the repositories, then look again. "<a class="btn sm" href="/system/packages">"Open Updates"</a></p> }.into_view();
                    }
                    let install_running = step.get_untracked() == 3 && task.get_untracked().is_some_and(|(u, _)| handled.get_value() != u);
                    match r.installed.clone().filter(|_| !install_running) {
                        None => {
                            let releases = r.releases.clone();
                            let rec = r.recommended;
                            view! {
                                <div class="steps">{["Release", "Cluster", "Review", "Install"].iter().enumerate().map(|(i, n)| view! { <span class="step" class:act=move || step.get() == i class:done=move || i < step.get()>{format!("{}. {n}", i + 1)}</span> }).collect_view()}</div>
                                {move || match step.get() {
                                    0 => view! {
                                        <p class="muted">"Ceph is not installed on this node. Pick the release; updates then stay on it until you upgrade."</p>
                                        <div class="col" role="radiogroup" aria-label="Ceph release">{releases.iter().map(|x| opt_card(choice, x.major.to_string(), p::release_label(x.major, &x.name), format!("Version {} from {}", x.newest, x.repo),
                                            if rec == Some(x.major) { Some("Recommended") } else if x.keyword == "testing" { Some("Testing") } else { None })).collect_view()}</div>
                                    }.into_view(),
                                    1 => view! {
                                        <div class="col" role="radiogroup" aria-label="What next">
                                            {opt_card(mode, "new".into(), mode_label("new").into(), "The first monitor and manager run on this node.".into(), None)}
                                            {opt_card(mode, "join".into(), mode_label("join").into(), "This node joins a cluster that another Horcrux node runs.".into(), None)}
                                            {opt_card(mode, "none".into(), mode_label("none").into(), "Install the release; create or join a cluster later.".into(), None)}
                                        </div>
                                        <div class="frm" style="margin-top:12px;max-width:640px">
                                            {move || (mode.get() == "new").then(|| view! {
                                                <label for="ci-pn">"Public network (CIDR)"</label><input id="ci-pn" class="in full" placeholder="10.0.0.0/24" data-testid="ceph-public-net" prop:value=move || public_net.get() on:input=move |e| public_net.set(event_target_value(&e))/>
                                                <div class="hintt">"Clients and monitors talk on this network."</div>
                                                <label for="ci-cn">"Cluster network"</label><input id="ci-cn" class="in full" placeholder="optional, e.g. 10.1.0.0/24" prop:value=move || cluster_net.get() on:input=move |e| cluster_net.set(event_target_value(&e))/>
                                                <div class="hintt">"A separate network for OSD replication; empty uses the public network."</div>
                                            })}
                                            {move || (mode.get() == "join").then(|| view! {
                                                <label for="ci-pe">"A cluster member"</label><input id="ci-pe" class="in full" placeholder="node1.example.net" prop:value=move || peer.get() on:input=move |e| peer.set(event_target_value(&e))/>
                                                <label for="ci-pu">"Administrator there"</label><input id="ci-pu" class="in full" prop:value=move || peer_user.get() on:input=move |e| peer_user.set(event_target_value(&e))/>
                                                <label for="ci-pw">"Password"</label><input id="ci-pw" class="in full" type="password" autocomplete="off" prop:value=move || peer_pw.get() on:input=move |e| peer_pw.set(event_target_value(&e))/>
                                                <div class="hintt">"Used once to fetch the cluster's join material; it is not stored."</div>
                                            })}
                                            {move || (mode.get() != "none").then(|| view! {
                                                <label for="ci-mi">"This node's monitor address"</label><input id="ci-mi" class="in full" placeholder="optional: its address in the public network" prop:value=move || mon_ip.get() on:input=move |e| mon_ip.set(event_target_value(&e))/>
                                            })}
                                        </div>
                                    }.into_view(),
                                    2 => view! {
                                        <div class="kv" id="ceph-install-summary">
                                            <div class="k">"Release"</div><div>{move || choice.get().parse::<u64>().map(label_of).unwrap_or_default()}</div>
                                            <div class="k">"Then"</div><div>{move || mode_label(&mode.get())}</div>
                                            {move || (mode.get() == "new").then(|| view! { <div class="k">"Public network"</div><div>{public_net.get()}</div><div class="k">"Cluster network"</div><div>{let c = cluster_net.get(); if c.trim().is_empty() { "same as public".to_string() } else { c }}</div> })}
                                            {move || (mode.get() == "join").then(|| view! { <div class="k">"Cluster member"</div><div>{format!("{} as {}", peer.get(), peer_user.get())}</div> })}
                                        </div>
                                        <p class="muted">"The install runs as a task; its output appears here and on the Tasks page."</p>
                                    }.into_view(),
                                    _ => view! { {move || task.get().map(|(u, t)| view! { <TaskLog upid=u title=t on_done=task_done/> })} }.into_view(),
                                }}
                                <div class="row" style="margin-top:12px;justify-content:flex-end">
                                    {move || (1..3).contains(&step.get()).then(|| view! { <button class="btn" type="button" on:click=move |_| step.update(|s| *s -= 1)>"Back"</button> })}
                                    {move || (step.get() == 1).then(|| cluster_missing().map(|m| view! { <span class="muted" data-testid="ceph-install-missing">{m}</span> }))}
                                    {move || (step.get() < 2).then(|| view! { <button class="btn pri" type="button" data-testid="ceph-install-next" disabled=move || (step.get() == 0 && choice.get().is_empty()) || (step.get() == 1 && cluster_missing().is_some()) on:click=move |_| step.update(|s| *s += 1)>"Next"</button> })}
                                    {move || (step.get() == 2).then(|| view! { <button class="btn pri" type="button" data-testid="ceph-install-submit" on:click=install>"Install Ceph"</button> })}
                                </div>
                            }.into_view()
                        }
                        Some(v) => {
                            let label = r.installed_major.map(label_of).unwrap_or_default();
                            view! {
                                <div class="kv" data-testid="ceph-installed">
                                    <div class="k">"Installed"</div><div>{format!("{label}, version {v}")}</div>
                                    <div class="k">"Updates"</div><div>{r.pinned.map(|m| format!("stay on release {m}")).unwrap_or_else(|| "follow the repositories".into())}</div>
                                </div>
                                {move || task.get().map(|(u, t)| view! { <TaskLog upid=u title=t on_done=task_done/> })}
                                {move || upg.get().map(|u| {
                                    if u.targets.is_empty() {
                                        return view! { <p class="muted" data-testid="ceph-upgrade-none">"No newer release is available in this node's repositories."</p> }.into_view();
                                    }
                                    let next = u.next_step.clone().unwrap_or_else(|| "packages".into());
                                    let next2 = next.clone();
                                    let rows = u.daemons.as_ref().map(|d| d.by_type.clone()).unwrap_or_default();
                                    let targets = u.targets.clone();
                                    view! {
                                        <h3 style="margin-top:14px">"Upgrade"</h3>
                                        <p class="muted">"Ceph upgrades in a fixed order: the packages on every node, then the monitors on every node, then managers, OSDs, MDS and RGW, and a final step once every daemon runs the new release."</p>
                                        <div class="tw"><table class="tbl" data-testid="ceph-daemon-versions"><thead><tr><th>"Daemon"</th><th>"Release"</th><th class="right">"Count"</th></tr></thead>
                                            <tbody>{rows.into_iter().flat_map(|(k, l)| l.into_iter().map(move |(m, n)| (k.clone(), m, n))).map(|(k, m, n)| view! { <tr><td>{k}</td><td>{label_of(m)}</td><td class="right">{n}</td></tr> }).collect_view()}</tbody></table></div>
                                        <p class="muted" style="margin:10px 0 4px">"Upgrade to"</p>
                                        <div class="col" role="radiogroup" aria-label="Release to upgrade to">{targets.iter().map(|t| opt_card(up_target, t.to_string(), label_of(*t), String::new(), None)).collect_view()}</div>
                                        <div class="row" style="margin-top:10px">
                                            <button class="btn pri" type="button" data-testid="ceph-upgrade-next" on:click=move |_| upgrade(vec![next2.clone()])>{format!("Run next step: {next}")}</button>
                                            <button class="btn" type="button" data-testid="ceph-upgrade-all" on:click=move |_| upgrade(vec![])>"All steps (single-node cluster)"</button>
                                        </div>
                                    }.into_view()
                                })}
                            }.into_view()
                        }
                    }
                })}
            </div>
        </section>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ceph_health_words() {
        assert_eq!(health_chip("HEALTH_OK").1, "Healthy");
        assert_eq!(health_chip("HEALTH_WARN").0, "warn");
        assert_eq!(health_chip("HEALTH_ERR").0, "failed");
        assert_eq!(health_chip("odd").1, "odd");
    }

    #[test]
    fn install_modes_are_named() {
        assert_eq!(mode_label("new"), "Create a new cluster");
        assert_eq!(mode_label("none"), "Install the packages only");
    }
}

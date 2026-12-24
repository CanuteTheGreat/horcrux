//! The pages that look across guests: all snapshots, clone jobs, templates, replication. Each says what it lists, shows the
//! real rows, and has the one action that belongs to it.

use super::super::super::components::{
    Banner, Btn, Col, DataTable, EmptyState, PageHead, Skeleton, SortState, StatusChip,
};
use super::super::super::live::use_live;
use super::super::super::ui::{use_ui, DialogSpec};
use super::super::super::{clock, links};
use super::common::*;
use crate::api::{self, VmSnapshot};
use leptos::*;
use std::rc::Rc;

#[derive(Clone)]
struct SnapRow {
    vm_id: String,
    vm_name: String,
    s: VmSnapshot,
}

#[component]
pub fn AllSnapshots() -> impl IntoView {
    let live = use_live();
    let rows = create_rw_signal(None::<Vec<SnapRow>>);
    let q = create_rw_signal(
        web_sys::window()
            .and_then(|w| w.location().search().ok())
            .and_then(|s| {
                s.trim_start_matches('?')
                    .split('&')
                    .find_map(|p| p.strip_prefix("vm=").map(str::to_string))
            })
            .unwrap_or_default(),
    );
    spawn_local(async move {
        let mut out = Vec::new();
        if let Ok(vms) = api::get_vms().await {
            for v in vms {
                if let Ok(l) = api::get_vm_snapshots(&v.id).await {
                    for s in l {
                        out.push(SnapRow {
                            vm_id: v.id.clone(),
                            vm_name: v.name.clone(),
                            s,
                        });
                    }
                }
            }
        }
        rows.put(Some(out));
    });
    let shown = Signal::derive(move || {
        let f = q.get().to_lowercase();
        rows.get()
            .unwrap_or_default()
            .into_iter()
            .filter(|r| {
                f.is_empty()
                    || r.vm_id.to_lowercase() == f
                    || r.vm_name.to_lowercase().contains(&f)
                    || r.s.name.to_lowercase().contains(&f)
            })
            .collect::<Vec<_>>()
    });
    let sort: RwSignal<SortState> = create_rw_signal(("taken", false));
    let cols = vec![
        Col::new("vm", "VM", |r: &SnapRow| view! { <a class="nm" href=format!("/vms/{}/snapshots", r.vm_id)>{r.vm_name.clone()}</a> }.into_view()).sort(|a, b| a.vm_name.cmp(&b.vm_name)),
        Col::new("name", "Snapshot", |r: &SnapRow| view! { <b>{r.s.name.clone()}</b> }.into_view()).sort(|a, b| a.s.name.cmp(&b.s.name)),
        Col::new("taken", "Taken", |r: &SnapRow| view! { <span>{clock::parse_iso(&r.s.created_at).map(clock::date_time).unwrap_or_else(|| r.s.created_at.clone())}</span> }.into_view()).sort(|a, b| a.s.created_at.cmp(&b.s.created_at)),
        Col::new("holds", "Holds", |r: &SnapRow| view! { <span class="muted">{r.s.size_label()}</span> }.into_view()).sort(|a, b| a.s.state_bytes.cmp(&b.s.state_bytes)).hide_phone(),
    ];
    let _ = live;
    view! {
        <div class="page" data-testid="all-snapshots">
            <PageHead title="Snapshots" sub="every VM's snapshots; go back or take one from the VM's own page"/>
            <div class="toolbar"><label class="field" style="min-width:240px"><crate::ui2::icons::Icon name="search" class="sm"/>
                <input type="search" placeholder="Filter by VM or snapshot" aria-label="Filter snapshots" data-testid="snaps-filter" prop:value=move || q.get() on:input=move |e| q.set(event_target_value(&e))/></label></div>
            {move || rows.get().is_none().then(|| view! { <Skeleton lines=4/> })}
            {move || rows.get().is_some().then(|| view! {
                <DataTable rows=shown cols=cols_clone(&cols) key=|r: &SnapRow| format!("{}/{}", r.vm_id, r.s.id) sort=sort testid="snaps-table" label="Snapshots"
                    empty=Rc::new(|| Fragment::new(vec![view! { <EmptyState icon="snap" title="No snapshots" text="Open a VM and take one from its Snapshots tab."><a class="btn pri" href="/vms">"Guests"</a></EmptyState> }.into_view()])) as ChildrenFn/>
            })}
        </div>
    }
}

#[component]
pub fn Clones() -> impl IntoView {
    let jobs = create_rw_signal(None::<Result<Vec<api::CloneJob>, String>>);
    let load = move || {
        spawn_local(
            async move { jobs.set(Some(api::get_clone_jobs().await.map_err(|e| err_text(&e)))) },
        )
    };
    load();
    let alive = store_value(true);
    on_cleanup(move || alive.set_value(false));
    spawn_local(async move {
        while alive.try_get_value().unwrap_or(false) {
            gloo_timers::future::TimeoutFuture::new(5000).await;
            if alive.try_get_value().unwrap_or(false) {
                load()
            }
        }
    });
    view! {
        <div class="page" data-testid="clones">
            <PageHead title="Clones" sub="copies in progress and finished"/>
            {move || match jobs.get() {
                None => view! { <Skeleton lines=3/> }.into_view(),
                Some(Err(e)) => view! { <Banner kind="crit"><b>"Clone jobs could not be read. "</b>{e}</Banner> }.into_view(),
                Some(Ok(l)) if l.is_empty() => view! { <EmptyState icon="copy" title="No clone jobs" text="Clone a VM from its menu in the list."><a class="btn pri" href="/vms">"Guests"</a></EmptyState> }.into_view(),
                Some(Ok(l)) => view! {
                    <div class="tw"><table class="tbl cards" data-testid="clones-table"><thead><tr><th>"New VM"</th><th>"From"</th><th>"Step"</th><th>"State"</th><th class="right">"Done"</th><th>"Started"</th></tr></thead><tbody>
                        {l.into_iter().map(|j| view! { <tr data-testid="clone-row"><td><b>{j.target_vm_name.clone()}</b></td><td><a class="nm" href=format!("/vms/{}", j.source_vm_id)>{j.source_vm_id.clone()}</a></td><td class="muted">{j.clone_type.clone()}</td>
                            <td><StatusChip state=match j.status.as_str() { "completed" | "done" => "ok", "failed" => "failed", _ => "info" } label=j.status.clone()/></td>
                            <td class="right mono">{format!("{:.0} %", j.progress * 100.0)}</td><td>{j.created_at.clone()}</td></tr> }).collect_view()}
                    </tbody></table></div>
                }.into_view(),
            }}
        </div>
    }
}

#[component]
pub fn Templates() -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let list = create_rw_signal(None::<Result<Vec<api::VmTemplate>, String>>);
    let load = move || {
        spawn_local(
            async move { list.set(Some(api::get_templates().await.map_err(|e| err_text(&e)))) },
        )
    };
    load();
    let deploy = create_rw_signal(None::<api::VmTemplate>);
    let name = create_rw_signal(String::new());
    let linked = create_rw_signal(false);
    let busy = create_rw_signal(false);
    let prob = create_rw_signal(None::<String>);
    view! {
        <div class="page" data-testid="templates">
            <PageHead title="Templates" sub="a VM kept as a master copy to deploy new VMs from"/>
            {move || match list.get() {
                None => view! { <Skeleton lines=3/> }.into_view(),
                Some(Err(e)) => view! { <Banner kind="crit"><b>"Templates could not be read. "</b>{e}</Banner> }.into_view(),
                Some(Ok(l)) if l.is_empty() => view! { <EmptyState icon="file" title="No templates yet" text="Open a VM, choose Make template from its menu, and it appears here."><a class="btn pri" href="/vms">"Guests"</a></EmptyState> }.into_view(),
                Some(Ok(l)) => view! {
                    <div class="tw"><table class="tbl cards" data-testid="templates-table"><thead><tr><th>"Template"</th><th>"Made from"</th><th class="right">"Disk"</th><th>"Created"</th><th></th></tr></thead><tbody>
                        {l.into_iter().map(|t| { let (t1, t2) = (t.clone(), t.clone()); view! {
                            <tr data-testid="template-row"><td><b>{t.name.clone()}</b></td><td class="muted">{t.source_vm_id.clone()}</td>
                                <td class="right mono">{api::human_bytes(t.virtual_size_bytes)}</td>
                                <td>{clock::parse_iso(&t.created_at).map(clock::date_time).unwrap_or_else(|| t.created_at.clone())}</td>
                                <td class="act"><span class="row">
                                    <Btn kind="pri" sm=true testid="template-deploy" on_click=Callback::new(move |_| { name.set(format!("{}-vm", t1.name)); prob.set(None); busy.set(false); deploy.set(Some(t1.clone())) })>"Deploy a VM"</Btn>
                                    <Btn sm=true icon_only=true icon="trash" title="Delete template" on_click=Callback::new(move |_| {
                                        let t = t2.clone();
                                        ui.confirm(DialogSpec { title: format!("Delete template {}?", t.name), body: "The template and its disk are removed. VMs already made from it are not touched.".into(), confirm: "Delete".into(), danger: true,
                                            on_confirm: Callback::new(move |_| { let id = t.id.clone(); spawn_local(async move { match api::delete_template(&id).await { Ok(()) => ui.ok("Template deleted"), Err(e) => ui.bad(format!("Not deleted: {}", err_text(&e))) } load(); }) }) });
                                    })/></span></td></tr> } }).collect_view()}
                    </tbody></table></div>
                }.into_view(),
            }}
            {move || deploy.get().map(|t| { let tid = t.id.clone(); view! {
                <FormDialog title=format!("Deploy a VM from {}", t.name) confirm="Deploy" busy=busy problem=prob on_close=Callback::new(move |_| deploy.set(None))
                    on_confirm=Callback::new(move |_| {
                        let n = name.get_untracked();
                        if n.trim().is_empty() { prob.set(Some("Give the new VM a name.".into())); return; }
                        let (tid, m) = (tid.clone(), if linked.get_untracked() { "linked" } else { "full" });
                        busy.set(true);
                        spawn_local(async move {
                            match api::clone_template(&tid, n, m).await {
                                Ok(_) => { deploy.put(None); busy.put(false); ui.ok("A new VM is being made. It appears in Guests."); live.refresh(); links::go("/vms") }
                                Err(e) => { busy.put(false); prob.put(Some(err_text(&e))) }
                            }
                        });
                    })>
                    <div class="frm"><label for="dp-name">"Name"</label><input id="dp-name" class="in full" data-testid="deploy-name" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                        <label>"Copy"</label><label class="row"><input type="checkbox" class="cb" on:change=move |e| linked.set(event_target_checked(&e))/>"Linked (small and quick, depends on the template's disk)"</label></div>
                </FormDialog> } })}
        </div>
    }
}

#[component]
pub fn Replication() -> impl IntoView {
    let ui = use_ui();
    let jobs = create_rw_signal(None::<Result<Vec<api::ReplicationJob>, String>>);
    let load = move || {
        spawn_local(async move {
            jobs.put(Some(
                api::get_replication_jobs().await.map_err(|e| err_text(&e)),
            ))
        })
    };
    load();
    let live = use_live();
    let (vm, node, pool, snap, sched) = (
        create_rw_signal(String::new()),
        create_rw_signal(String::new()),
        create_rw_signal(String::new()),
        create_rw_signal(String::new()),
        create_rw_signal("daily".to_string()),
    );
    let prob = create_rw_signal(None::<String>);
    let create = move |_| {
        let req = api::CreateReplicationRequest {
            source_vm_id: vm.get_untracked(),
            source_snapshot: snap.get_untracked().trim().to_string(),
            target_node: node.get_untracked().trim().to_string(),
            target_pool: pool.get_untracked().trim().to_string(),
            schedule: sched.get_untracked(),
            retention_count: 7,
            enabled: true,
        };
        if req.source_vm_id.is_empty() || req.target_node.is_empty() || req.target_pool.is_empty() {
            prob.set(Some(
                "Pick the VM and give the node and the storage pool it is copied to.".into(),
            ));
            return;
        }
        spawn_local(async move {
            match api::create_replication(&req).await {
                Ok(_) => {
                    prob.put(None);
                    ui.ok("Replication job created")
                }
                Err(e) => prob.put(Some(err_text(&e))),
            }
            load();
        });
    };
    view! {
        <div class="page" data-testid="replication">
            <PageHead title="Replication" sub="copy a VM's disks to another node on a schedule"/>
            <section class="card"><div class="card-h">"New replication job"</div><div class="card-b"><div class="row" style="flex-wrap:wrap" data-testid="repl-form">
                <select class="in" aria-label="VM" data-testid="repl-vm" on:change=move |e| vm.set(event_target_value(&e))><option value="">"VM…"</option>
                    {move || live.guests.get().into_iter().filter(|g| g.kind == crate::ui2::live::Kind::Vm).map(|g| view! { <option value=g.id.clone()>{format!("{} ({})", g.name, g.id)}</option> }).collect_view()}</select>
                <input class="in" placeholder="target node" aria-label="Target node" data-testid="repl-node" on:input=move |e| node.set(event_target_value(&e))/>
                <input class="in" placeholder="target storage pool" aria-label="Target pool" data-testid="repl-pool" on:input=move |e| pool.set(event_target_value(&e))/>
                <input class="in" placeholder="from snapshot (optional)" aria-label="Source snapshot" on:input=move |e| snap.set(event_target_value(&e))/>
                <select class="in" aria-label="Schedule" on:change=move |e| sched.set(event_target_value(&e))>{[("hourly", "Hourly"), ("daily", "Daily"), ("weekly", "Weekly"), ("manual", "Manual")].into_iter().map(|(v, l)| view! { <option value=v selected=v == "daily">{l}</option> }).collect_view()}</select>
                <Btn kind="pri" testid="repl-create" on_click=Callback::new(create)>"Create job"</Btn></div>
                {move || prob.get().map(|p| view! { <div class="fielderr" role="alert">{p}</div> })}</div></section>
            {move || match jobs.get() {
                None => view! { <Skeleton lines=3/> }.into_view(),
                Some(Err(e)) => view! { <Banner kind="crit"><b>"Replication could not be read. "</b>{e}</Banner> }.into_view(),
                Some(Ok(l)) if l.is_empty() => view! { <EmptyState icon="move" title="No replication jobs" text="Replication needs a second node. On a single node there is nothing to copy to."/> }.into_view(),
                Some(Ok(l)) => view! {
                    <div class="tw"><table class="tbl cards" data-testid="replication-table"><thead><tr><th>"VM"</th><th>"To"</th><th>"Schedule"</th><th>"Last"</th><th>"State"</th><th></th></tr></thead><tbody>
                        {l.into_iter().map(|j| { let (i1, i2) = (j.id.clone(), j.id.clone()); view! {
                            <tr data-testid="repl-row"><td><a class="nm" href=format!("/vms/{}", j.vm_id)>{j.vm_id.clone()}</a></td><td>{j.target_node.clone()}</td><td class="mono">{j.schedule.clone()}</td><td>{j.last_sync.clone().unwrap_or_else(|| "never".into())}</td>
                                <td><StatusChip state=match j.status.as_str() { "ok" => "ok", "failed" => "failed", "running" => "info", _ => "stopped" } label=j.status.clone()/>{j.last_error.clone().map(|e| view! { <div class="small crit-t">{e}</div> })}</td>
                                <td class="act"><span class="row">
                                    <Btn sm=true on_click=Callback::new(move |_| { let id = i1.clone(); spawn_local(async move { match api::execute_replication(&id).await { Ok(()) => ui.ok("Replication started"), Err(e) => ui.bad(format!("Not started: {}", err_text(&e))) } load(); }) })>"Run now"</Btn>
                                    <Btn sm=true icon_only=true icon="trash" title="Delete job" on_click=Callback::new(move |_| { let id = i2.clone(); ui.confirm(DialogSpec { title: "Delete this replication job?".into(), body: "Copies already made stay on the other node.".into(), confirm: "Delete".into(), danger: true,
                                        on_confirm: Callback::new(move |_| { let id = id.clone(); spawn_local(async move { match api::delete_replication(&id).await { Ok(()) => ui.ok("Job deleted"), Err(e) => ui.bad(format!("Not deleted: {}", err_text(&e))) } load(); }) }) }) })/></span></td></tr> } }).collect_view()}
                    </tbody></table></div>
                }.into_view(),
            }}
        </div>
    }
}

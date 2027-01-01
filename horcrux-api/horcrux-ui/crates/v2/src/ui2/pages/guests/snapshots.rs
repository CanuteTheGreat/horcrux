//! Snapshots tab: the VM's snapshots as a tree (children indented under their parent), take one, go back to one, clone
//! from one, delete. Going back says exactly what comes back: the disks, and the RAM state when the snapshot has it.

use super::super::super::components::{Banner, Btn, Card, EmptyState, Skeleton};
use super::super::super::live::use_live;
use super::super::super::ui::{use_ui, DialogSpec};
use super::super::super::{clock, links};
use super::common::*;
use crate::api::{self, VmSnapshot};
use leptos::*;

/// Snapshots in tree order with their depth: a parent comes before its children, siblings by time.
pub fn tree_order(list: &[VmSnapshot]) -> Vec<(usize, VmSnapshot)> {
    let mut out = Vec::new();
    fn walk(
        list: &[VmSnapshot],
        parent: Option<&str>,
        depth: usize,
        out: &mut Vec<(usize, VmSnapshot)>,
    ) {
        let mut kids: Vec<&VmSnapshot> = list
            .iter()
            .filter(|s| s.parent_id.as_deref() == parent)
            .collect();
        kids.sort_by_key(|k| k.created_at);
        for k in kids {
            out.push((depth, k.clone()));
            walk(list, Some(&k.id), depth + 1, out);
        }
    }
    walk(list, None, 0, &mut out);
    // a snapshot whose parent is gone is still shown, at the top
    for s in list {
        if !out.iter().any(|(_, o)| o.id == s.id) {
            out.push((0, s.clone()));
        }
    }
    out
}

#[component]
pub fn Snapshots(id: String) -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let gid = store_value(id);
    let guest = use_guest(move || gid.get_value());
    let up = Signal::derive(move || guest.get().is_some_and(|g| is_up(&g)));
    let list = create_rw_signal(None::<Result<Vec<VmSnapshot>, String>>);
    let load = move || {
        let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
        spawn_local(async move {
            list.put(Some(
                api::get_vm_snapshots(&id_now.clone())
                    .await
                    .map_err(|e| err_text(&e)),
            ));
        });
    };
    load();
    let name = create_rw_signal(String::new());
    let descr = create_rw_signal(String::new());
    let mem = create_rw_signal(false);
    let creating = create_rw_signal(false);
    let problem = create_rw_signal(None::<String>);
    // a default name that says when it was taken
    let fresh = move || {
        format!(
            "snap-{}",
            clock::date_time(clock::now())
                .replace([' ', ':', ','], "-")
                .replace("--", "-")
        )
    };
    name.set(fresh());
    let create = move |_| {
        let n = name.get_untracked();
        if n.trim().is_empty() {
            problem.set(Some("Give the snapshot a name.".into()));
            return;
        }
        creating.set(true);
        problem.set(None);
        let d = Some(descr.get_untracked()).filter(|d| !d.trim().is_empty());
        let m = mem.get_untracked() && up.get_untracked();
        let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
        spawn_local(async move {
            match api::create_snapshot(&id_now.clone(), n.trim(), d, m).await {
                Ok(s) => {
                    ui.ok(format!("Snapshot {} taken", s.name));
                    name.put(fresh());
                    descr.put(String::new());
                    load();
                    live.refresh();
                }
                Err(e) => problem.put(Some(err_text(&e))),
            }
            creating.put(false);
        });
    };
    let restore = move |s: VmSnapshot| {
        let running = up.get_untracked();
        let has_mem = s.memory_included;
        let sid = s.id.clone();
        let body = format!(
            "The disks of this VM go back to how they were in “{}”. Everything written since is lost (take a snapshot of the present first if you may want it). {}{}",
            s.name,
            if s.settings_saved { "Its settings (processors, memory, hardware) go back as well." } else { "This snapshot was taken before settings were saved with snapshots: only the disks go back; processors, memory and hardware stay as they are now." },
            if running { " The VM is running: it is stopped first." } else { "" }
        );
        ui.confirm(DialogSpec {
            title: format!("Go back to “{}”?", s.name),
            body,
            confirm: "Go back".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let sid = sid.clone();
                let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
                spawn_local(async move {
                    match api::restore_snapshot_with(&id_now.clone(), &sid, has_mem).await {
                        // the server says what was really rolled back (disks only, or disks and settings)
                        Ok(o) => ui.ok(format!(
                            "{}.{}",
                            if o.summary.is_empty() {
                                "Rolled back"
                            } else {
                                o.summary.as_str()
                            },
                            o.settings_note.map(|n| format!(" {n}")).unwrap_or_default()
                        )),
                        Err(e) => ui.bad(format!("Not rolled back: {}", err_text(&e))),
                    }
                    live.refresh();
                    load();
                });
            }),
        });
    };
    let delete = move |s: VmSnapshot| {
        let sid = s.id.clone();
        ui.confirm(DialogSpec {
            title: format!("Delete snapshot “{}”?", s.name),
            body: "The snapshot is removed. The VM and its other snapshots are not changed.".into(),
            confirm: "Delete".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let sid = sid.clone();
                let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
                spawn_local(async move {
                    match api::delete_snapshot(&id_now.clone(), &sid).await {
                        Ok(()) => ui.ok("Snapshot deleted"),
                        Err(e) => ui.bad(format!("Not deleted: {}", err_text(&e))),
                    }
                    load();
                });
            }),
        });
    };
    let clone_from = create_rw_signal(None::<VmSnapshot>);
    let clone_name = create_rw_signal(String::new());
    let cbusy = create_rw_signal(false);
    let cprob = create_rw_signal(None::<String>);

    view! {
        <div data-testid="snapshots">
            <Card title="Take a snapshot" icon="snap">
                <div class="row" style="flex-wrap:wrap">
                    <input class="in" aria-label="Snapshot name" data-testid="snap-name" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                    <input class="in" style="min-width:240px" aria-label="Description" placeholder="Why (optional)" prop:value=move || descr.get() on:input=move |e| descr.set(event_target_value(&e))/>
                    {move || up.get().then(|| view! { <label class="row"><input type="checkbox" class="cb" data-testid="snap-mem" prop:checked=move || mem.get() on:change=move |e| mem.set(event_target_checked(&e))/>"Include memory (resume exactly where it is)"</label> })}
                    <Btn kind="pri" icon="snap" testid="snap-create" disabled=Signal::derive(move || creating.get()) on_click=Callback::new(create)>"Take snapshot"</Btn>
                </div>
                {move || problem.get().map(|p| view! { <div class="fielderr" role="alert" data-testid="snap-problem">{p}</div> })}
                <p class="muted small">{move || if up.get() { "The VM keeps running. Without memory the snapshot is the disks as they are now." } else { "The VM is stopped: the snapshot is its disks." }}</p>
            </Card>
            {move || match list.get() {
                None => view! { <Skeleton lines=3/> }.into_view(),
                Some(Err(e)) => view! { <Banner kind="crit"><b>"Snapshots could not be read. "</b>{e}</Banner> }.into_view(),
                Some(Ok(l)) if l.is_empty() => view! {
                    <EmptyState icon="snap" title="No snapshots yet" text="A snapshot is a way back: take one before an update or a risky change."/>
                }.into_view(),
                Some(Ok(l)) => {
                    let rows = tree_order(&l);
                    view! {
                        <div class="tw"><table class="tbl cards" data-testid="snap-table"><thead><tr><th>"Name"</th><th>"Taken"</th><th>"Holds"</th><th></th></tr></thead><tbody>
                            {rows.into_iter().map(|(depth, s)| {
                                let (s1, s2, s3) = (s.clone(), s.clone(), s.clone());
                                let taken = clock::date_time(s.created_at);
                                view! {
                                    <tr data-testid="snap-row">
                                        <td><span style=format!("padding-left:{}px", depth * 18)><b data-testid="snap-row-name">{s.name.clone()}</b>
                                            {s.description.clone().filter(|d| !d.is_empty()).map(|d| view! { <span class="muted small">{format!("  {d}")}</span> })}</span></td>
                                        <td>{taken}</td>
                                        <td class="muted">{s.size_label()}</td>
                                        <td class="act"><span class="row">
                                            <Btn sm=true testid="snap-restore" disabled=up title=if up.get_untracked() { "Shut the VM down first: the node goes back only on a stopped VM" } else { "Go back to this snapshot" } on_click=Callback::new(move |_| restore(s1.clone()))>"Go back"</Btn>
                                            <Btn sm=true testid="snap-clone" on_click=Callback::new(move |_| { clone_name.set(format!("{}-from-{}", guest.get_untracked().map(|g| g.name).unwrap_or_default(), s2.name)); cprob.set(None); clone_from.set(Some(s2.clone())) })>"Clone"</Btn>
                                            <Btn sm=true icon_only=true icon="trash" title="Delete snapshot" testid="snap-delete" on_click=Callback::new(move |_| delete(s3.clone()))/>
                                        </span></td>
                                    </tr>
                                }
                            }).collect_view()}
                        </tbody></table></div>
                    }.into_view()
                }
            }}
            {move || clone_from.get().map(|s| {
                let sid = s.id.clone();
                view! {
                    <FormDialog title=format!("Clone from “{}”", s.name) confirm="Clone" busy=cbusy problem=cprob on_close=Callback::new(move |_| clone_from.set(None))
                        on_confirm=Callback::new(move |_| {
                            let n = clone_name.get_untracked();
                            if n.trim().is_empty() { cprob.set(Some("Give the clone a name.".into())); return; }
                            let sid = sid.clone();
                            cbusy.set(true);
                            let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
                            spawn_local(async move {
                                match api::clone_vm_to(&id_now.clone(), n.trim(), "full", false, None, Some(&sid), None).await {
                                    Ok(v) => { clone_from.put(None); cbusy.put(false); ui.ok(format!("A new VM {} was made from the snapshot", v.name)); live.refresh(); links::go(&format!("/vms/{}", v.id)); }
                                    Err(e) => { cbusy.put(false); cprob.put(Some(err_text(&e))); }
                                }
                            });
                        })>
                        <div class="frm"><label for="cs-name">"Name"</label><input id="cs-name" class="in full" data-testid="snap-clone-name" prop:value=move || clone_name.get() on:input=move |e| clone_name.set(event_target_value(&e))/></div>
                        <p class="muted small">"A full copy of the VM as it was at that snapshot. This VM is not changed."</p>
                    </FormDialog>
                }
            })}
        </div>
    }
}

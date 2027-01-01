//! Resource pools (`/pools`): groups of VMs, containers and storages to which a role can be granted on `/pool/<id>`.
//! Changes to the members are collected and applied together from the pending bar (nothing is saved by a single tick).

use super::super::super::components::PendingItem;
use super::super::super::components::{
    Btn, Col, DataTable, EmptyState, ErrorState, PendingBar, Skeleton, SortState,
};
use super::super::super::live::use_live;
use super::super::super::ui::{use_ui, DialogSpec};
use super::common::{err_text, FormError, Modal, StorageHead};
use crate::api::{self, ResourcePool};
use leptos::*;
use leptos_router::use_query_map;
use std::cmp::Ordering;
use std::collections::BTreeSet;

fn toggle(list: &mut Vec<String>, id: &str, on: bool) {
    list.retain(|x| x != id);
    if on {
        list.push(id.to_string());
    }
}

fn by_id(a: &ResourcePool, b: &ResourcePool) -> Ordering {
    a.id.cmp(&b.id)
}
fn by_members(a: &ResourcePool, b: &ResourcePool) -> Ordering {
    members(a).cmp(&members(b))
}
fn members(p: &ResourcePool) -> usize {
    p.vms.len() + p.containers.len() + p.storages.len()
}

/// What differs between two versions of a pool, in words: "+ VM 101", "- storage tank".
pub fn changes(old: &ResourcePool, new: &ResourcePool) -> Vec<String> {
    let mut out = Vec::new();
    let mut diff = |what: &str, a: &[String], b: &[String]| {
        let (a, b): (BTreeSet<_>, BTreeSet<_>) = (a.iter().collect(), b.iter().collect());
        for x in b.difference(&a) {
            out.push(format!("Add {what} {x}"));
        }
        for x in a.difference(&b) {
            out.push(format!("Remove {what} {x}"));
        }
    };
    diff("VM", &old.vms, &new.vms);
    diff("container", &old.containers, &new.containers);
    diff("storage", &old.storages, &new.storages);
    if old.comment != new.comment {
        out.push("Change the comment".to_string());
    }
    out
}

#[component]
pub fn ResourcePoolsPage() -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let tick = create_rw_signal(0u32);
    let pools = create_local_resource(
        move || tick.get(),
        |_| async { api::list_resource_pools().await },
    );
    let cands = create_local_resource(
        || (),
        |_| async {
            let vms: Vec<(String, String)> = api::get_vms()
                .await
                .map(|v| v.into_iter().map(|x| (x.id, x.name)).collect())
                .unwrap_or_default();
            let cts: Vec<(String, String)> = api::get_containers()
                .await
                .map(|v| v.into_iter().map(|x| (x.id, x.name)).collect())
                .unwrap_or_default();
            let st: Vec<(String, String)> = api::get_storage_pools()
                .await
                .map(|v| v.into_iter().map(|x| (x.id, x.name)).collect())
                .unwrap_or_default();
            (vms, cts, st)
        },
    );
    let q = use_query_map();
    let want = Memo::new(move |_| q.with(|m| m.get("pool").cloned()));
    let list = Signal::derive(move || pools.get().and_then(|r| r.ok()).unwrap_or_default());
    let chosen = Memo::new(move |_| {
        let l = list.get();
        want.get()
            .and_then(|w| l.iter().find(|p| p.id == w).cloned())
            .or_else(|| l.first().cloned())
    });
    let draft = create_rw_signal(None::<ResourcePool>);
    // a different pool (or fresh data) starts a fresh draft
    create_effect(move |_| draft.set(chosen.get()));
    let sort: RwSignal<SortState> = create_rw_signal(("members", false));
    let creating = create_rw_signal(false);

    let pending = Signal::derive(move || -> Vec<PendingItem> {
        match (chosen.get(), draft.get()) {
            (Some(o), Some(n)) => changes(&o, &n)
                .into_iter()
                .map(|what| PendingItem {
                    what,
                    when: "applies at once",
                })
                .collect(),
            _ => vec![],
        }
    });
    let apply = Callback::new(move |_| {
        if let Some(p) = draft.get_untracked() {
            spawn_local(async move {
                match api::update_resource_pool(&p).await {
                    Ok(_) => ui.ok(format!("Pool {} saved", p.id)),
                    Err(e) => ui.bad(err_text(&e)),
                }
                tick.update(|t| *t += 1);
            });
        }
    });
    let discard = Callback::new(move |_| draft.set(chosen.get_untracked()));
    let remove = move |id: String| {
        ui.confirm(DialogSpec {
            title: format!("Delete pool {id}?"),
            body: "The group is deleted and every permission granted on it is removed with it. The VMs, containers and storages in it are not touched.".into(),
            confirm: "Delete pool".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let id = id.clone();
                spawn_local(async move {
                    match api::delete_resource_pool(&id).await {
                        Ok(()) => ui.ok(format!("Pool {id} deleted")),
                        Err(e) => ui.bad(err_text(&e)),
                    }
                    tick.update(|t| *t += 1);
                });
            }),
        });
    };

    let cols = move || -> Vec<Col<ResourcePool>> {
        vec![
        Col::new("id", "Pool", |p: &ResourcePool| {
            view! { <a class="nm" href=format!("/pools?pool={}", urlencoding::encode(&p.id)) data-testid="rpool-row"><b>{p.id.clone()}</b></a><div class="faint">{p.comment.clone()}</div> }.into_view()
        })
        .sort(by_id),
        Col::new("members", "Members", |p: &ResourcePool| {
            view! { <span>{format!("{} VMs · {} containers · {} storages", p.vms.len(), p.containers.len(), p.storages.len())}</span> }.into_view()
        })
        .sort(by_members),
    ]
    };
    let group = move |title: &'static str,
                      all: Signal<Vec<(String, String)>>,
                      pick: fn(&mut ResourcePool) -> &mut Vec<String>| {
        view! {
            <section class="card">
                <div class="card-h">{title}<span class="sub">{move || draft.get().map(|mut p| pick(&mut p).len()).unwrap_or(0)}</span></div>
                <div class="card-b col" style="max-height:340px;overflow:auto">
                    {move || {
                        let a = all.get();
                        if a.is_empty() { return view! { <p class="muted">"None on this node."</p> }.into_view(); }
                        a.into_iter().map(|(id, name)| {
                            let (i1, i2) = (id.clone(), id.clone());
                            view! {
                                <label class="row" style="gap:8px"><input type="checkbox" class="cb" data-testid="rpool-member"
                                    prop:checked=move || draft.get().map(|mut p| pick(&mut p).contains(&i1)).unwrap_or(false)
                                    on:change=move |e| { let on = event_target_checked(&e); draft.update(|d| if let Some(p) = d { toggle(pick(p), &i2, on) }) }/>
                                    <span>{name}</span><span class="faint">{id}</span></label>
                            }
                        }).collect_view()
                    }}
                </div>
            </section>
        }
    };
    let vms = Signal::derive(move || cands.get().map(|c| c.0).unwrap_or_default());
    let cts = Signal::derive(move || cands.get().map(|c| c.1).unwrap_or_default());
    let sts = Signal::derive(move || cands.get().map(|c| c.2).unwrap_or_default());

    view! {
        <div class="page" data-testid="rpools-page">
            <StorageHead sub="Groups of VMs, containers and storages. Grant a role on /pool/<name> to delegate a whole group.".to_string()>
                <Btn kind="pri" icon="plus" testid="rpool-create" on_click=Callback::new(move |_| creating.set(true))>"Create pool"</Btn>
            </StorageHead>
            {move || match pools.get() {
                None => view! { <Skeleton lines=4/> }.into_view(),
                Some(Err(e)) => view! { <ErrorState title="Resource pools could not be read" what=err_text(&e) next="Try again."><Btn kind="pri" on_click=Callback::new(move |_| tick.update(|t| *t += 1))>"Try again"</Btn></ErrorState> }.into_view(),
                Some(Ok(l)) if l.is_empty() => view! {
                    <EmptyState icon="db" title="No resource pools yet" text="A pool groups guests and storage so you can give someone a role on all of them at once.">
                        <Btn kind="pri" icon="plus" on_click=Callback::new(move |_| creating.set(true))>"Create pool"</Btn>
                    </EmptyState>
                }.into_view(),
                Some(Ok(_)) => view! {
                    <div class="split" style="grid-template-columns:minmax(0,420px) minmax(0,1fr)">
                        <div class="card"><DataTable rows=list cols=cols() key=|p: &ResourcePool| p.id.clone() sort=sort testid="rpools-table" label="Resource pools"/></div>
                        {move || chosen.get().map(|p| {
                            let id = p.id.clone();
                            view! {
                                <div class="col" data-testid="rpool-editor">
                                    <div class="row"><h2 style="margin:0;font-size:16px">{p.id.clone()}</h2><span class="muted">{p.comment.clone()}</span><span class="grow"></span>
                                        <button class="btn sm danger" type="button" data-testid="rpool-delete" on:click=move |_| remove(id.clone())>"Delete pool"</button></div>
                                    <div class="cards3">
                                        {group("VMs", vms, |p| &mut p.vms)}
                                        {group("Containers", cts, |p| &mut p.containers)}
                                        {group("Storages", sts, |p| &mut p.storages)}
                                    </div>
                                </div>
                            }
                        })}
                    </div>
                }.into_view(),
            }}
            <PendingBar items=pending on_apply=apply on_discard=discard says="A guest or storage can be in one pool; the node refuses a second one."/>
            {move || creating.get().then(|| view! { <NewPool on_close=Callback::new(move |_| creating.set(false)) done=Callback::new(move |id: String| { creating.set(false); tick.update(|t| *t += 1); live.refresh(); super::super::super::links::go(&format!("/pools?pool={}", urlencoding::encode(&id))); })/> })}
        </div>
    }
}

#[component]
fn NewPool(on_close: Callback<()>, done: Callback<String>) -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let id = create_rw_signal(String::new());
    let comment = create_rw_signal(String::new());
    let err = create_rw_signal(None::<String>);
    let go = move |_| {
        let p = ResourcePool {
            id: id.get_untracked().trim().to_string(),
            comment: comment.get_untracked(),
            ..Default::default()
        };
        if p.id.is_empty() {
            err.set(Some("Give the pool a name".into()));
            return;
        }
        spawn_local(async move {
            match api::create_resource_pool(&p).await {
                Ok(p) => {
                    ui.ok(format!("Pool {} created", p.id));
                    if mounted.try_get_value().is_some() {
                        done.call(p.id)
                    }
                }
                Err(e) => err.set(Some(err_text(&e))),
            }
        });
    };
    view! {
        <Modal title="Create a resource pool" on_close=on_close testid="rpool-dialog">
            <FormError error=err/>
            <div class="frm" style="margin-top:8px">
                <label for="rp-id">"Name"</label><input id="rp-id" class="in full" placeholder="web" data-testid="rpool-id" prop:value=move || id.get() on:input=move |e| id.set(event_target_value(&e))/>
                <label for="rp-c">"Comment"</label><input id="rp-c" class="in full" placeholder="optional, e.g. Web tier" prop:value=move || comment.get() on:input=move |e| comment.set(event_target_value(&e))/>
            </div>
            <div class="ft"><button class="btn" type="button" on:click=move |_| on_close.call(())>"Cancel"</button>
                <button class="btn pri" type="button" data-testid="rpool-create-go" on:click=go>"Create"</button></div>
        </Modal>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_are_listed_in_words() {
        let old = ResourcePool {
            id: "web".into(),
            vms: vec!["101".into()],
            ..Default::default()
        };
        let mut new = old.clone();
        toggle(&mut new.vms, "102", true);
        toggle(&mut new.vms, "101", false);
        toggle(&mut new.storages, "tank", true);
        assert_eq!(
            changes(&old, &new),
            vec!["Add VM 102", "Remove VM 101", "Add storage tank"]
        );
        assert!(changes(&old, &old).is_empty());
    }
}

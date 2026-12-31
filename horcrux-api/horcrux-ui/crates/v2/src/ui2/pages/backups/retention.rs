//! /backup/retention: choose what to keep for one guest, see exactly which backups would go, then delete them.
//! Preview is a dry run on the server (nothing is touched); the delete button names the count and the space.

use super::super::super::components::Col;
use super::super::super::components::{
    Banner, Btn, DataTable, EmptyState, PageHead, StatusChip, Tag,
};
use super::super::super::ui::{use_ui, DialogSpec};
use super::super::super::{clock, fmt};
use super::common::*;
use crate::api::backup as bk;
use leptos::*;

#[derive(Clone)]
struct Row {
    id: String,
    at: i64,
    size: u64,
    mark: String,
}

fn prune_cols() -> Vec<Col<Row>> {
    vec![
        Col::new("at", "Taken", |r: &Row| {
            view! { <span>{clock::date_time(r.at)}</span> }.into_view()
        })
        .sort(|a, b| a.at.cmp(&b.at)),
        Col::new("size", "Size", |r: &Row| {
            view! { <span>{if r.size > 0 { fmt::bytes(r.size) } else { "—".into() }}</span> }
                .into_view()
        })
        .sort(|a, b| a.size.cmp(&b.size))
        .right(),
        Col::new("mark", "What happens", |r: &Row| {
            match r.mark.as_str() {
            "remove" => view! { <span data-testid="prune-remove"><StatusChip state="failed" label="Delete"/></span> }.into_view(),
            "protected" => view! { <span data-testid="prune-protected"><Tag text="Kept: protected"/></span> }.into_view(),
            _ => view! { <span data-testid="prune-keep"><StatusChip state="ok" label="Keep"/></span> }.into_view(),
        }
        }),
    ]
}

#[component]
pub fn Retention() -> impl IntoView {
    let ui = use_ui();
    let backups = create_rw_signal(Vec::<bk::Backup>::new());
    let storages = create_rw_signal(Vec::<bk::BackupStorage>::new());
    let target = create_rw_signal(
        leptos_router::use_query_map()
            .get_untracked()
            .get("guest")
            .cloned()
            .unwrap_or_default(),
    );
    let storage = create_rw_signal(String::new());
    let keep: [RwSignal<String>; 6] = std::array::from_fn(|_| create_rw_signal(String::new()));
    let decisions = create_rw_signal(None::<Vec<bk::PruneDecision>>);
    let err = create_rw_signal(None::<String>);
    let busy = create_rw_signal(false);
    let sort = create_rw_signal(("at", false));

    let reload = move || {
        spawn_local(async move {
            if let Ok(b) = bk::list_backups().await {
                backups.set(b);
            }
        });
    };
    create_effect(move |_| {
        reload();
        spawn_local(async move {
            if let Ok(s) = bk::list_backup_storages().await {
                storages.set(s);
            }
        });
    });
    // Guests that have backups, by name; the first is chosen when none was asked for.
    let with_backups = Signal::derive(move || {
        let mut seen: Vec<(String, String)> = Vec::new();
        for b in backups.get() {
            if !seen.iter().any(|(i, _)| *i == b.target_id) {
                seen.push((b.target_id.clone(), b.target_name.clone()));
            }
        }
        seen.sort_by_key(|a| a.1.to_lowercase());
        seen
    });
    create_effect(move |_| {
        let w = with_backups.get();
        if target.get_untracked().is_empty() || !w.iter().any(|(i, _)| *i == target.get_untracked())
        {
            if let Some((i, _)) = w.first() {
                target.set(i.clone());
            }
        }
    });
    let mine = move || {
        let t = target.get();
        backups
            .get()
            .into_iter()
            .filter(|b| b.target_id == t)
            .collect::<Vec<_>>()
    };
    let storages_here = move || {
        let mut s: Vec<String> = mine().into_iter().map(|b| b.storage).collect();
        s.sort();
        s.dedup();
        s
    };
    let policy = move || {
        let k: Vec<String> = keep.iter().map(|r| r.get_untracked()).collect();
        bk::Retention::from_fields([&k[0], &k[1], &k[2], &k[3], &k[4], &k[5]])
    };
    let request = move |dry_run: bool| -> Option<bk::PruneRequest> {
        let p = match policy() {
            Ok(p) => p,
            Err(e) => {
                err.set(Some(format!(
                    "{e} Use whole numbers, or leave a field empty."
                )));
                return None;
            }
        };
        if p == bk::Retention::default() {
            err.set(Some(
                "Say what to keep: fill in at least one number.".into(),
            ));
            return None;
        }
        Some(bk::PruneRequest {
            target_id: target.get_untracked(),
            storage: Some(storage.get_untracked()).filter(|s| !s.is_empty()),
            policy: p,
            dry_run,
        })
    };
    let preview = move |_| {
        err.set(None);
        let Some(req) = request(true) else { return };
        busy.set(true);
        spawn_local(async move {
            match bk::prune_backups(&req).await {
                Ok(d) => decisions.set(Some(d)),
                Err(e) => err.set(Some(format!("The preview failed: {}", e.message))),
            }
            busy.set(false);
        });
    };
    let removing = move || {
        decisions
            .get()
            .map(|d| {
                d.into_iter()
                    .filter(|x| x.mark == "remove")
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let rows = Signal::derive(move || {
        let all = backups.get();
        decisions
            .get()
            .unwrap_or_default()
            .into_iter()
            .map(|d| Row {
                size: all
                    .iter()
                    .find(|b| b.id == d.backup_id)
                    .map(|b| b.size)
                    .unwrap_or(0),
                id: d.backup_id,
                at: d.timestamp,
                mark: d.mark,
            })
            .collect::<Vec<_>>()
    });
    let apply = move |_| {
        let rm = removing();
        let all = backups.get_untracked();
        let space: u64 = rm
            .iter()
            .map(|d| {
                all.iter()
                    .find(|b| b.id == d.backup_id)
                    .map(|b| b.size)
                    .unwrap_or(0)
            })
            .sum();
        let Some(req) = request(false) else { return };
        let who = with_backups
            .get_untracked()
            .into_iter()
            .find(|(i, _)| *i == target.get_untracked())
            .map(|(_, n)| n)
            .unwrap_or_default();
        ui.confirm(DialogSpec {
            title: format!("Delete {} of {who}?", fmt::plural(rm.len(), "backup")),
            body: format!(
                "The backups marked Delete in the preview are removed for good, freeing {}. Protected backups and the ones you keep stay.",
                fmt::bytes(space)
            ),
            confirm: format!("Delete {}", fmt::plural(rm.len(), "backup")),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let req = bk::PruneRequest { dry_run: false, ..req.clone() };
                busy.set(true);
                spawn_local(async move {
                    match bk::prune_backups(&req).await {
                        Ok(d) => {
                            let n = d.iter().filter(|x| x.mark == "remove").count();
                            ui.ok(format!("Deleted {}.", fmt::plural(n, "backup")));
                            decisions.set(None);
                        }
                        Err(e) => err.set(Some(format!("Nothing more was deleted: {}", e.message))),
                    }
                    busy.set(false);
                    reload();
                });
            }),
        });
    };

    view! {
        <div class="page" data-testid="backup-retention">
            <PageHead title="Backups" sub="Retention"/>
            <BackupTabs active="/backup/retention"/>
            <p class="muted" style="max-width:70ch">"Backup jobs already clean up after every run with their own keep setting. Use this page to tidy one guest by hand, or to see what a setting would delete before you put it in a job."</p>
            {move || err.get().map(|e| view! { <Banner kind="crit"><span data-testid="prune-error">{e}</span></Banner> })}
            {move || if with_backups.get().is_empty() {
                view! { <EmptyState icon="backup" title="No backups to tidy" text="Nothing has been backed up yet."><a class="btn pri" href="/backup">"Back up now"</a></EmptyState> }.into_view()
            } else {
                view! {
                    <div class="card"><div class="card-b">
                        <div class="frm" style="max-width:640px">
                            <label for="pr-guest">"Guest"</label>
                            <select id="pr-guest" class="in" data-testid="prune-guest" on:change=move |e| { target.set(event_target_value(&e)); decisions.set(None); storage.set(String::new()) }>
                                {move || with_backups.get().into_iter().map(|(id, n)| { let i = id.clone(); view! { <option value=id.clone() selected=move || target.get() == i>{format!("{n} ({id})")}</option> } }).collect_view()}
                            </select>
                            <div class="hintt" data-testid="prune-have">{move || { let m = mine(); format!("{} now, {} in total", fmt::plural(m.len(), "backup"), fmt::bytes(m.iter().map(|b| b.size).sum())) }}</div>
                            <label for="pr-store">"On storage"</label>
                            <select id="pr-store" class="in" on:change=move |e| { storage.set(event_target_value(&e)); decisions.set(None) }>
                                <option value="">"All of them (each tidied on its own)"</option>
                                {move || storages_here().into_iter().map(|s| { let l = bk::storage_label(&s, &storages.get()); view! { <option value=s.clone()>{l}</option> } }).collect_view()}
                            </select>
                            <label>"Keep"</label>
                            <div class="row">
                                <span>"the last"</span>
                                <input class="in" type="number" min="0" style="width:80px" data-testid="prune-keep-0" prop:value=move || keep[0].get()
                                    on:input=move |e| { keep[0].set(event_target_value(&e)); decisions.set(None) }/>
                                <span>"backups"</span>
                            </div>
                        </div>
                        <details style="margin-top:12px"><summary class="muted" style="cursor:pointer">"Keep more history: hourly, daily, weekly, monthly, yearly"</summary>
                            <div class="frm" style="max-width:640px;margin-top:10px">
                                {[("Hourly", 1usize), ("Daily", 2), ("Weekly", 3), ("Monthly", 4), ("Yearly", 5)].into_iter().map(|(l, i)| view! {
                                    <label>{format!("Keep {}", l.to_lowercase())}</label>
                                    <input class="in" type="number" min="0" style="width:80px" data-testid=format!("prune-keep-{i}") prop:value=move || keep[i].get()
                                        on:input=move |e| { keep[i].set(event_target_value(&e)); decisions.set(None) }/>
                                }).collect_view()}
                                <div class="hintt">"Options apply in order: last, hourly, daily, weekly, monthly, yearly. Each keeps the newest backup of that many periods that no earlier option kept."</div>
                            </div>
                        </details>
                        <div class="row" style="margin-top:14px;gap:8px">
                            <Btn kind="pri" testid="prune-preview" on_click=Callback::new(preview) disabled=Signal::derive(move || busy.get())>"Preview"</Btn>
                            <span class="muted small">"Nothing is deleted by a preview."</span>
                        </div>
                    </div></div>
                }.into_view()
            }}
            {move || decisions.get().map(|_| {
                let n = removing().len();
                let total = decisions.get().map(|d| d.len()).unwrap_or(0);
                view! {
                    <div style="margin-top:14px">
                        <div class="row" style="margin-bottom:8px">
                            <b data-testid="prune-summary">{if n == 0 { "Nothing would be deleted.".to_string() } else { format!("{} of {} would be deleted.", n, fmt::plural(total, "backup")) }}</b>
                            <span class="grow"></span>
                            {(n > 0).then(|| view! { <Btn kind="danger" icon="trash" testid="prune-apply" on_click=Callback::new(apply)>{format!("Delete {}…", fmt::plural(n, "backup"))}</Btn> })}
                        </div>
                        <DataTable rows=rows cols=prune_cols() key=|r: &Row| r.id.clone() sort=sort testid="prune-table" label="What a retention setting would do"/>
                    </div>
                }
            })}
        </div>
    }
}

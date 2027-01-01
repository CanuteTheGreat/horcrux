//! /backup: is everything backed up, what ran last, where the backups are, and every archive with what you can do to it
//! (restore, check, protect, delete). Every figure is counted from the node's own lists (`/backups`, `/backup-jobs`,
//! `/backup-storages`) and nothing else.

use super::super::super::components::{
    Banner, Bar, Btn, Card, Col, DataTable, EmptyState, MenuButton, PageHead, StatusChip, Tag,
    Toggle,
};
use super::super::super::icons::Icon;
use super::super::super::live::use_live;
use super::super::super::ui::{use_ui, Command, DialogSpec, MenuEntry, MenuItem};
use super::super::super::{clock, fmt};
use super::common::*;
use super::jobs::{run_job, JobDrawer, COMPRESSION, MODES};
use crate::api::backup as bk;
use leptos::*;
use std::rc::Rc;

/// Pools whose content is files (a restored VM's disks can go there).
fn restore_pool(p: &crate::api::StoragePoolInfo) -> bool {
    matches!(
        p.pool_type.as_str(),
        "directory" | "nfs" | "cifs" | "cephfs" | "glusterfs" | "btrfs"
    ) && p.status == "active"
}

fn guest_path(b: &bk::Backup) -> String {
    if b.target_type == "vm" {
        format!("/vms/{}", b.target_id)
    } else {
        format!("/containers/{}", b.target_id)
    }
}

fn kind_word(t: &str) -> &'static str {
    if t == "vm" {
        "VM"
    } else {
        "Container"
    }
}

/// "Check" cell: what the last verification said.
pub fn verify_chip(b: &bk::Backup) -> View {
    match b.verify_state.as_deref() {
        Some("ok") => {
            let tip = b
                .verified_at
                .map(|t| format!("Checked {}", clock::date_time(t)))
                .unwrap_or_default();
            view! { <span title=tip><StatusChip state="ok" label="Checked OK"/></span> }.into_view()
        }
        Some(_) => {
            let why = b.verify_error.clone().unwrap_or_default();
            view! { <span title=why.clone()><StatusChip state="failed" label="Check failed"/></span> }.into_view()
        }
        None => view! { <Tag text="Not checked"/> }.into_view(),
    }
}

#[component]
pub fn Overview() -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let live = use_live();
    let backups = create_rw_signal(Vec::<bk::Backup>::new());
    let jobs = create_rw_signal(Vec::<bk::BackupJob>::new());
    let storages = create_rw_signal(Vec::<bk::BackupStorage>::new());
    let pools = create_rw_signal(Vec::<crate::api::StoragePoolInfo>::new());
    let loaded = create_rw_signal(false);
    let load_err = create_rw_signal(None::<String>);
    let running = create_rw_signal(Vec::<String>::new());
    let filter = create_rw_signal(String::new());
    let sort = create_rw_signal(("when", false));
    let gen = horcrux_ui_base::LoadSeq::default();

    // `?guest=<id>` (from a guest's Backup tab) filters the list and preselects "Back up now".
    let query = leptos_router::use_query_map();
    let guest_param = query
        .get_untracked()
        .get("guest")
        .cloned()
        .filter(|g| !g.is_empty());
    if let Some(g) = &guest_param {
        filter.set(g.clone());
    }

    let reload = Callback::new(move |_: ()| {
        let mine = gen.start();
        spawn_local(async move {
            let b = bk::list_backups().await;
            let j = bk::list_backup_jobs().await;
            if !mine.is_current() {
                return;
            }
            match b {
                Ok(b) => {
                    backups.set(b);
                    load_err.set(None);
                }
                Err(e) => load_err.set(Some(e.message)),
            }
            if let Ok(j) = j {
                jobs.set(j);
            }
            loaded.set(true);
        });
    });
    create_effect(move |_| {
        reload.call(());
        spawn_local(async move {
            if let Ok(s) = bk::list_backup_storages().await {
                storages.set(s);
            }
            if let Ok(p) = crate::api::get_storage_pools().await {
                pools.set(p.into_iter().filter(restore_pool).collect());
            }
        });
    });
    let h = set_interval_with_handle(
        move || {
            if mounted.try_get_value().is_some() {
                reload.call(())
            }
        },
        std::time::Duration::from_secs(8),
    )
    .ok();
    on_cleanup(move || {
        if let Some(h) = h {
            h.clear()
        }
    });

    let guests = Signal::derive(move || {
        live.guests
            .get()
            .into_iter()
            .map(|g| (g.id, g.name))
            .collect::<Vec<_>>()
    });

    // ---- drawers
    let job_open = create_rw_signal(false);
    let job_edit = create_rw_signal(None::<bk::BackupJob>);
    let now_open = create_rw_signal(false);
    let restore_open = create_rw_signal(false);
    let restore_of = create_rw_signal(None::<bk::Backup>);
    let new_job = move || {
        job_edit.set(None);
        job_open.set(true);
    };
    let back_up_now = move || now_open.set(true);
    // `?new=backup` / `?new=job` (from the palette or a link) opens the form, also when this page is already shown.
    create_effect(move |_| match query.get().get("new").map(|s| s.as_str()) {
        Some("backup") => now_open.set(true),
        Some("job") => {
            job_edit.set(None);
            job_open.set(true)
        }
        _ => {}
    });
    palette_once(
        ui,
        vec![
            Command::go("Go to", "Backups", "backup", "/backup").keys("backup restore archives"),
            Command::go("Go to", "Backup jobs", "backup", "/backup/jobs")
                .keys("schedule cron nightly"),
            Command::go("Go to", "Backup retention", "backup", "/backup/retention")
                .keys("prune keep"),
            Command::go("Go to", "Verify backups", "backup", "/backup/verify")
                .keys("check integrity"),
            Command::go(
                "Go to",
                "Snapshot schedules and quotas",
                "snap",
                "/backup/snapshots",
            ),
            Command::go("Actions", "Back up now…", "backup", "/backup?new=backup")
                .keys("backup now"),
            Command::go("Actions", "Create backup job…", "plus", "/backup?new=job")
                .keys("schedule backup"),
        ],
    );

    // ---- derived figures
    let total_size = move || backups.with(|b| b.iter().map(|x| x.size).sum::<u64>());
    let failed_jobs = move || {
        jobs.get()
            .into_iter()
            .filter(|j| j.last_status.as_deref() == Some("failed"))
            .collect::<Vec<_>>()
    };
    let uncovered = move || {
        let g = guests.get();
        let j = jobs.get();
        unscheduled(&g, &j)
            .into_iter()
            .map(|(id, n)| (id.clone(), n.clone()))
            .collect::<Vec<_>>()
    };
    let last_backup = move || backups.with(|b| b.iter().map(|x| x.timestamp).max());
    let sub = Signal::derive(move || {
        if !loaded.get() {
            return String::new();
        }
        match last_backup() {
            Some(t) => format!(
                "Last backup {} · {} · {}",
                fmt::ago(clock::now(), t),
                fmt::plural(backups.with(|b| b.len()), "archive"),
                fmt::bytes(total_size())
            ),
            None => "No backups yet".to_string(),
        }
    });

    // ---- offsite copies: one menu entry per target
    let offsite = create_rw_signal(Vec::<bk::Target>::new());
    spawn_local(async move {
        if let Ok(t) = crate::api::backup::list_backup_targets().await {
            offsite.try_set(t);
        }
    });
    let copy_to = move |b: bk::Backup, target: String| {
        let who = b.target_name.clone();
        spawn_local(async move {
            match crate::api::backup::copy_backup(&b.id, &target).await {
                Ok(_) => ui.info(format!(
                    "Copying the backup of {who} to {target} in the background. Progress is on the Offsite page."
                )),
                Err(e) => ui.bad(format!("Could not start the copy: {}", e.message)),
            }
        });
    };

    // ---- actions on one archive
    let verify = move |b: bk::Backup| {
        let id = b.id.clone();
        let who = b.target_name.clone();
        ui.info(format!("Checking the backup of {who}…"));
        spawn_local(async move {
            match bk::verify_backup(&id).await {
                Ok(v) if v.ok => ui.ok(format!(
                    "The backup of {who} is intact ({} files checked).",
                    v.files_checked
                )),
                Ok(v) => ui.bad(format!(
                    "The backup of {who} is damaged: {}. Take a new backup.",
                    v.error.unwrap_or_default()
                )),
                Err(e) => ui.bad(format!(
                    "Could not check the backup of {who}: {}",
                    e.message
                )),
            }
            if mounted.try_get_value().is_some() {
                reload.call(())
            };
        });
    };
    let protect = move |b: bk::Backup| {
        let id = b.id.clone();
        let make = !b.protected;
        spawn_local(async move {
            let req = bk::UpdateBackupRequest {
                notes: None,
                protected: Some(make),
            };
            match bk::update_backup(&id, &req).await {
                Ok(_) => ui.ok(if make {
                    "Protected: retention and Delete leave it alone."
                } else {
                    "No longer protected."
                }),
                Err(e) => ui.bad(format!("Could not change protection: {}", e.message)),
            }
            if mounted.try_get_value().is_some() {
                reload.call(())
            };
        });
    };
    let delete = move |b: bk::Backup| {
        let id = b.id.clone();
        let body = format!(
            "The archive ({}) of {} taken {} is removed from {}. This cannot be undone.",
            fmt::bytes(b.size),
            b.target_name,
            clock::date_time(b.timestamp),
            storage_name(&b.storage, &storages.get_untracked())
        );
        ui.confirm(DialogSpec {
            title: "Delete this backup?".into(),
            body,
            confirm: "Delete backup".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let id = id.clone();
                spawn_local(async move {
                    match bk::delete_backup(&id).await {
                        Ok(()) => ui.ok("Backup deleted."),
                        Err(e) => ui.bad(format!("Not deleted: {}", e.message)),
                    }
                    if mounted.try_get_value().is_some() {
                        reload.call(())
                    };
                });
            }),
        });
    };
    let restore = move |b: bk::Backup| {
        restore_of.set(Some(b));
        restore_open.set(true);
    };

    // ---- table
    let rows = Signal::derive(move || {
        let f = filter.get().to_lowercase();
        backups
            .get()
            .into_iter()
            .filter(|b| {
                f.is_empty()
                    || b.target_id.to_lowercase() == f
                    || b.target_name.to_lowercase().contains(&f)
                    || b.target_id.to_lowercase().contains(&f)
                    || b.notes
                        .clone()
                        .unwrap_or_default()
                        .to_lowercase()
                        .contains(&f)
            })
            .collect::<Vec<_>>()
    });
    let cols: Vec<Col<bk::Backup>> = vec![
        Col::new("guest", "Guest", |b: &bk::Backup| {
            let icon = if b.target_type == "vm" { "vm" } else { "ct" };
            let (path, name, id) = (guest_path(b), b.target_name.clone(), b.target_id.clone());
            view! {
                <span class="row" data-testid="backup-row">
                    <Icon name=icon class="sm"/>
                    <a class="nm" href=path.clone() rel=super::super::super::links::rel(&path)>{name}</a>
                    <span class="faint small">{id}</span>
                </span>
            }
            .into_view()
        })
        .sort(|a, b| a.target_name.to_lowercase().cmp(&b.target_name.to_lowercase())),
        Col::new("when", "Taken", |b: &bk::Backup| {
            view! { <span data-testid="backup-when" title=b.path.clone()>{clock::date_time(b.timestamp)}</span> }.into_view()
        })
        .sort(|a, b| a.timestamp.cmp(&b.timestamp)),
        Col::new("size", "Size", |b: &bk::Backup| {
            view! { <span data-testid="backup-size">{fmt::bytes(b.size)}</span> }.into_view()
        })
        .sort(|a, b| a.size.cmp(&b.size))
        .right(),
        Col::new("where", "Stored on", move |b: &bk::Backup| {
            let n = storage_name(&b.storage, &storages.get());
            view! { <span class="muted" title=b.path.clone()>{n}</span> }.into_view()
        })
        .hide_phone(),
        Col::new("check", "Check", |b: &bk::Backup| verify_chip(b)),
        Col::new("notes", "", |b: &bk::Backup| {
            let job = b.job_id.clone();
            view! {
                <span class="row">
                    {b.protected.then(|| view! { <Tag text="Protected"/> })}
                    {job.map(|j| view! { <span class="faint small">{format!("job {j}")}</span> })}
                    <span class="muted small">{b.notes.clone().unwrap_or_default()}</span>
                </span>
            }
            .into_view()
        })
        .hide_phone(),
    ];
    let actions: Rc<dyn Fn(&bk::Backup) -> View> = Rc::new(move |b: &bk::Backup| {
        super::common::visible({
            let (r, a, bb) = (b.clone(), b.clone(), b.clone());
            view! {
            <Btn sm=true icon="back" testid="backup-restore" on_click=Callback::new(move |_| restore(r.clone()))>"Restore…"</Btn>
            <MenuButton icon_only=true icon="dots" label="More" right=true testid="backup-menu" items=Callback::new(move |_| {
                let (v, p, d) = (a.clone(), a.clone(), bb.clone());
                let mut entries = vec![
                    MenuEntry::Item(MenuItem::new("Check it now", move || verify(v.clone())).icon("shield")),
                    MenuEntry::Item(MenuItem::new(if p.protected { "Remove protection" } else { "Protect from deletion" }, { let p = p.clone(); move || protect(p.clone()) }).icon("lock")),
                    MenuEntry::Sep,
                    MenuEntry::Item(MenuItem::new("Delete…", move || delete(d.clone())).icon("trash").danger().disabled(p.protected).hint(if p.protected { "protected" } else { "" })),
                ];
                for t in offsite.get_untracked() {
                    let (bk2, id) = (a.clone(), t.id.clone());
                    entries.insert(2, MenuEntry::Item(MenuItem::new(format!("Copy to {}", t.name), move || copy_to(bk2.clone(), id.clone())).icon("backup")));
                }
                entries
            })/>
        }
        .into_view()
        })
    });

    view! {
        <div class="page" data-testid="backup-overview">
            <PageHead title="Backups" sub=sub>
                <Btn icon="plus" testid="job-new" on_click=Callback::new(move |_| new_job())>"Create job"</Btn>
                <Btn kind="pri" icon="backup" testid="backup-now" on_click=Callback::new(move |_| back_up_now())>"Back up now"</Btn>
            </PageHead>
            <BackupTabs active="/backup"/>

            {move || load_err.get().map(|e| view! { <LoadError what="The backups could not be loaded." detail=e/> })}
            {move || running.get().into_iter().map(|t| view! {
                <Banner kind="info"><div class="row"><b data-testid="backup-running">{t}</b><span class="prog indet"><i></i></span></div>
                <div class="muted">"You can leave this page. It shows up in the list when it is written."</div></Banner>
            }).collect_view()}
            {move || {
                let f = failed_jobs();
                (!f.is_empty()).then(|| {
                    let first = f[0].clone();
                    let id = first.id.clone();
                    let n = f.len();
                    view! {
                        <Banner kind="crit" actions=cf(move || { let id = id.clone(); view! {
                            <Btn sm=true on_click=Callback::new(move |_| run_job(mounted, ui, id.clone(), reload))>"Run it again"</Btn>
                            <a class="btn sm" href="/backup/jobs?status=failed">"Open jobs"</a>
                        } })>
                            <b data-testid="backup-failed-banner">{if n == 1 { format!("The last run of \"{}\" failed.", first.comment.clone().unwrap_or(first.id.clone())) } else { format!("The last run of {n} jobs failed.") }}</b>
                            <div class="muted">{first.last_error.clone().unwrap_or_else(|| "Open the job for the reason.".into())}</div>
                        </Banner>
                    }
                })
            }}
            {move || {
                let u = uncovered();
                (loaded.get() && !u.is_empty()).then(|| {
                    let names = u.iter().take(4).map(|(_, n)| n.clone()).collect::<Vec<_>>().join(", ");
                    let more = if u.len() > 4 { format!(" and {} more", u.len() - 4) } else { String::new() };
                    view! {
                        <Banner kind="warn" actions=cf(move || view! { <Btn sm=true kind="pri" on_click=Callback::new(move |_| new_job())>"Create job"</Btn> })>
                            <b data-testid="backup-uncovered">{format!("{} no backup job covers.", fmt::plural(u.len(), "guest"))}</b>
                            <div class="muted">{format!("{names}{more}. If the host fails, these cannot be restored from a backup.")}</div>
                        </Banner>
                    }
                })
            }}

            <div class="cards3" style="margin:12px 0">
                <Card title="Jobs" sub=Signal::derive(move || fmt::plural(jobs.get().len(), "job"))
                    right=cf(move || view! { <a class="btn sm ghost" href="/backup/jobs">"All jobs"</a> })>
                    {move || {
                        let j = jobs.get();
                        if j.is_empty() {
                            return view! { <div class="muted">"Nothing is scheduled. A job backs up your guests by itself, every night if you like."</div>
                                <div style="margin-top:8px"><Btn kind="pri" sm=true on_click=Callback::new(move |_| new_job())>"Create job"</Btn></div> }.into_view();
                        }
                        j.into_iter().take(4).map(|job| {
                            let (state, label) = job_state(&job);
                            let (id, e1) = (job.id.clone(), job.clone());
                            let title = job.comment.clone().unwrap_or_else(|| job.id.clone());
                            let next = if job.enabled { job.next_run.map(|t| format!("Next: {}", clock::date_time(t))).unwrap_or_default() } else { "Off".into() };
                            view! {
                                <div class="row" style="padding:6px 0;border-bottom:1px solid var(--line);align-items:flex-start" data-testid="job-card">
                                    <div class="grow" style="min-width:0">
                                        <div class="row"><b>{title}</b><StatusChip state=state label=label/></div>
                                        <div class="muted small">{format!("{} · keeps {}", schedule_words(&job.schedule), job.retention.summary())}</div>
                                        <div class="muted small">{next}</div>
                                    </div>
                                    <Btn sm=true icon="play" label="Run now" title="Run now" icon_only=true on_click=Callback::new(move |_| run_job(mounted, ui, id.clone(), reload))/>
                                    <Btn sm=true icon="pen" label="Edit" title="Edit" icon_only=true on_click=Callback::new(move |_| { job_edit.set(Some(e1.clone())); job_open.set(true) })/>
                                </div>
                            }
                        }).collect_view()
                    }}
                </Card>
                <Card title="Where backups go" sub="">
                    {move || {
                        let st = storages.get();
                        let bs = backups.get();
                        if st.is_empty() { return view! { <div class="muted">"No backup storage reported by the node."</div> }.into_view(); }
                        st.into_iter().map(|s| {
                            let mine: u64 = bs.iter().filter(|b| b.storage == s.id).map(|b| b.size).sum();
                            let n = bs.iter().filter(|b| b.storage == s.id).count();
                            let used = match (s.total_gb, s.available_gb) { (Some(t), Some(a)) if t > 0 => ((t - a.min(t)) as f64) * 100.0 / t as f64, _ => 0.0 };
                            let tone = if used >= 95.0 { "crit" } else if used >= 85.0 { "warn" } else { "" };
                            let line = match (s.total_gb, s.available_gb) {
                                (Some(t), Some(a)) => format!("{} of {} GB free", a, t),
                                _ => "size not reported".into(),
                            };
                            view! {
                                <div style="padding:6px 0" data-testid="storage-row">
                                    <div class="row"><b>{bk::storage_label(&s.id, std::slice::from_ref(&s))}</b><span class="grow"></span><span class="muted small">{line}</span></div>
                                    <Bar pct=used tone=tone label=format!("{used:.0} % used")/>
                                    <div class="muted small">{format!("{} here, {}", fmt::plural(n, "backup"), fmt::bytes(mine))}</div>
                                </div>
                            }
                        }).collect_view()
                    }}
                </Card>
                <Card title="Are they good?" sub=""
                    right=cf(move || view! { <a class="btn sm ghost" href="/backup/verify">"Check them"</a> })>
                    {move || {
                        let bs = backups.get();
                        let ok = bs.iter().filter(|b| b.verify_state.as_deref() == Some("ok")).count();
                        let bad = bs.iter().filter(|b| matches!(b.verify_state.as_deref(), Some(s) if s != "ok")).count();
                        let none = bs.len() - ok - bad;
                        let is_bad = bad > 0;
                        view! {
                            <div class="kv" style="grid-template-columns:1fr auto" data-testid="verify-summary">
                                <div class="k">"Checked, intact"</div><div data-testid="verify-ok">{ok}</div>
                                <div class="k">"Check failed"</div><div data-testid="verify-bad" class:crit-t=is_bad>{bad}</div>
                                <div class="k">"Never checked"</div><div data-testid="verify-none">{none}</div>
                            </div>
                            <div class="muted small">"A check recomputes the archive checksum and compares every file with what was recorded when it was taken."</div>
                        }
                    }}
                </Card>
            </div>

            <div class="row" style="margin-bottom:8px">
                <label class="field" style="width:280px"><Icon name="search" class="sm"/>
                    <input placeholder="Filter by guest or note" aria-label="Filter backups" data-testid="backup-filter"
                        prop:value=move || filter.get() on:input=move |e| filter.set(event_target_value(&e))/></label>
                <span class="grow"></span>
                <span class="muted small" data-testid="backup-count">{move || format!("{} shown of {}", rows.get().len(), backups.with(|b| b.len()))}</span>
            </div>
            <DataTable rows=rows cols=cols key=|b: &bk::Backup| b.id.clone() sort=sort actions=actions testid="backup-table" label="Backups"
                empty=cf(move || view! {
                    {move || if !loaded.get() {
                        view! { <div class="skel"><div class="sk" style="width:80%"></div><div class="sk" style="width:60%"></div></div> }.into_view()
                    } else if backups.with(|b| b.is_empty()) {
                        view! {
                            <EmptyState icon="backup" title="No backups yet" text="Back up one guest now to see how it works, then create a job so it happens by itself.">
                                <Btn kind="pri" icon="backup" on_click=Callback::new(move |_| back_up_now())>"Back up now"</Btn>
                                <Btn icon="plus" on_click=Callback::new(move |_| new_job())>"Create job"</Btn>
                            </EmptyState>
                        }.into_view()
                    } else {
                        view! { <EmptyState icon="search" title="Nothing matches" text="No backup matches the filter. Clear it to see all of them.">
                            <Btn on_click=Callback::new(move |_| filter.set(String::new()))>"Clear filter"</Btn></EmptyState> }.into_view()
                    }}
                })/>

            <JobDrawer open=job_open editing=job_edit guests=guests storages=storages on_saved=reload/>
            <BackupNowDrawer open=now_open guests=guests storages=storages preselect=guest_param.clone() running=running on_done=reload/>
            <RestoreDrawer open=restore_open backup=restore_of guests=guests pools=pools on_done=reload/>
        </div>
    }
}

/// Palette entries once per session (the palette keeps what pages add).
pub fn palette_once(ui: crate::ui2::ui::Ui, cmds: Vec<Command>) {
    thread_local! { static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
    if !DONE.with(|d| d.replace(true)) {
        ui.add_commands(cmds);
    }
}

#[component]
fn BackupNowDrawer(
    open: RwSignal<bool>,
    #[prop(into)] guests: Signal<Vec<(String, String)>>,
    #[prop(into)] storages: Signal<Vec<bk::BackupStorage>>,
    preselect: Option<String>,
    running: RwSignal<Vec<String>>,
    on_done: Callback<()>,
) -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let target = create_rw_signal(preselect.clone().unwrap_or_default());
    let storage = create_rw_signal("local".to_string());
    let mode = create_rw_signal("snapshot".to_string());
    let comp = create_rw_signal("zstd".to_string());
    let notes = create_rw_signal(String::new());
    let protect = create_rw_signal(false);
    let err = create_rw_signal(None::<String>);
    create_effect(move |_| {
        if open.get() {
            err.set(None);
            if target.get_untracked().is_empty()
                || !guests
                    .get_untracked()
                    .iter()
                    .any(|(i, _)| *i == target.get_untracked())
            {
                if let Some((i, _)) = guests.get_untracked().first() {
                    target.set(i.clone());
                }
            }
        }
    });
    let live = use_live();
    let submit = move |ev: ev::SubmitEvent| {
        ev.prevent_default();
        let t = target.get_untracked();
        if t.is_empty() {
            err.set(Some("Pick the guest to back up.".into()));
            return;
        }
        let g = live.guests.get_untracked().into_iter().find(|g| g.id == t);
        let kind = g.as_ref().map(|g| {
            match g.kind {
                super::super::super::live::Kind::Vm => "vm",
                super::super::super::live::Kind::Ct => "container",
            }
            .to_string()
        });
        let name = g.map(|g| g.name).unwrap_or_else(|| t.clone());
        let req = bk::CreateBackupRequest {
            target_id: t,
            target_type: kind,
            storage: storage.get_untracked(),
            mode: mode.get_untracked(),
            compression: comp.get_untracked(),
            notes: non_empty(&notes.get_untracked()),
            protected: protect.get_untracked(),
        };
        let label = format!("Backing up {name}…");
        running.update(|r| r.push(label.clone()));
        open.set(false);
        notes.set(String::new());
        spawn_local(async move {
            let r = bk::create_backup(&req).await;
            running.update(|v| v.retain(|x| x != &label));
            match r {
                Ok(b) => ui.ok(format!(
                    "Backup of {name} written: {}.",
                    fmt::bytes(b.size)
                )),
                Err(e) => ui.bad(format!(
                    "The backup of {name} failed: {} Nothing was changed on the guest; fix the cause and try again.",
                    e.message
                )),
            }
            if mounted.try_get_value().is_some() {
                on_done.call(())
            };
        });
    };
    view! {
        <Drawer open=open title="Back up now" testid="backup-drawer">
            <form on:submit=submit data-testid="backup-form">
                {move || err.get().map(|e| view! { <div class="formerr show" role="alert"><div>{e}</div></div> })}
                <div class="frm">
                    <label for="bk-guest">"Guest"</label>
                    <select id="bk-guest" class="in" data-testid="backup-guest" on:change=move |e| target.set(event_target_value(&e))>
                        {move || {
                            let g = guests.get();
                            if g.is_empty() { return view! { <option value="" disabled=true selected=true>"No VMs or containers yet"</option> }.into_view(); }
                            g.into_iter().map(|(id, name)| { let i = id.clone(); view! { <option value=id.clone() selected=move || target.get() == i>{format!("{name} ({id})")}</option> } }).collect_view()
                        }}
                    </select>
                    <label for="bk-storage">"Store on"</label>
                    <select id="bk-storage" class="in" data-testid="backup-storage" on:change=move |e| storage.set(event_target_value(&e))>
                        {move || storages.get().into_iter().map(|s| {
                            let id = s.id.clone();
                            let free = s.available_gb.map(|a| format!(", {a} GB free")).unwrap_or_default();
                            view! { <option value=s.id.clone() selected=move || storage.get() == id>{format!("{}{}", bk::storage_label(&s.id, std::slice::from_ref(&s)), free)}</option> }
                        }).collect_view()}
                    </select>
                    <label for="bk-notes">"Note"</label>
                    <input id="bk-notes" class="in" placeholder="Optional: why this backup" data-testid="backup-notes"
                        prop:value=move || notes.get() on:input=move |e| notes.set(event_target_value(&e))/>
                </div>
                <div class="row" style="margin-top:12px">
                    <Toggle on=protect label="Protected"/><span>"Protected: retention and Delete never remove it"</span>
                </div>
                <details style="margin-top:14px">
                    <summary class="muted" style="cursor:pointer">"More options: mode and compression"</summary>
                    <div class="frm" style="margin-top:10px">
                        <label for="bk-mode">"Mode"</label>
                        <select id="bk-mode" class="in" on:change=move |e| mode.set(event_target_value(&e))>
                            {MODES.iter().map(|(v, l)| view! { <option value=*v selected=move || mode.get() == *v>{*l}</option> }).collect_view()}
                        </select>
                        <label for="bk-comp">"Compression"</label>
                        <select id="bk-comp" class="in" on:change=move |e| comp.set(event_target_value(&e))>
                            {COMPRESSION.iter().map(|(v, l)| view! { <option value=*v selected=move || comp.get() == *v>{*l}</option> }).collect_view()}
                        </select>
                    </div>
                </details>
                <div class="muted small" style="margin-top:14px">"What happens: the guest is copied while it keeps running, compressed, and written as one archive. Nothing on the guest changes."</div>
                <div class="row" style="justify-content:flex-end;margin-top:18px;gap:8px">
                    <button type="button" class="btn" on:click=move |_| open.set(false)>"Cancel"</button>
                    <button type="submit" class="btn pri" data-testid="backup-start">"Back up now"</button>
                </div>
            </form>
        </Drawer>
    }
}

#[component]
fn RestoreDrawer(
    open: RwSignal<bool>,
    backup: RwSignal<Option<bk::Backup>>,
    #[prop(into)] guests: Signal<Vec<(String, String)>>,
    #[prop(into)] pools: Signal<Vec<crate::api::StoragePoolInfo>>,
    on_done: Callback<()>,
) -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let live = use_live();
    let as_copy = create_rw_signal(true);
    let new_id = create_rw_signal(String::new());
    let new_name = create_rw_signal(String::new());
    let force = create_rw_signal(false);
    let start = create_rw_signal(false);
    let pool = create_rw_signal(String::new());
    let busy = create_rw_signal(false);
    let err = create_rw_signal(None::<String>);
    let exists = move |id: &str| guests.with(|g| g.iter().any(|(i, _)| i == id));
    create_effect(move |_| {
        if !open.get() {
            return;
        }
        err.set(None);
        busy.set(false);
        if let Some(b) = backup.get_untracked() {
            let taken: Vec<String> = guests.get_untracked().into_iter().map(|(i, _)| i).collect();
            let still_there = taken.contains(&b.target_id);
            as_copy.set(still_there);
            new_id.set(if still_there {
                next_free_id(&taken, &b.target_id)
            } else {
                b.target_id.clone()
            });
            new_name.set(String::new());
            force.set(false);
            start.set(false);
            pool.set(String::new());
        }
    });
    let submit = move |ev: ev::SubmitEvent| {
        ev.prevent_default();
        let Some(b) = backup.get_untracked() else {
            return;
        };
        let target = if as_copy.get_untracked() || !exists(&b.target_id) {
            non_empty(&new_id.get_untracked())
        } else {
            None
        };
        let req = bk::RestoreRequest {
            target_id: target,
            name: non_empty(&new_name.get_untracked()),
            force: force.get_untracked(),
            start: start.get_untracked(),
            storage: (b.target_type == "vm")
                .then(|| pool.get_untracked())
                .filter(|s| !s.is_empty()),
        };
        busy.set(true);
        err.set(None);
        let who = b.target_name.clone();
        spawn_local(async move {
            match bk::restore_backup(&b.id, &req).await {
                Ok(r) => {
                    busy.set(false);
                    open.set(false);
                    ui.ok(format!(
                        "Restored {who} as {} {} ({}){}.",
                        kind_word(&r.target_type),
                        r.target_id,
                        r.name,
                        if r.replaced {
                            ", replacing the old one"
                        } else {
                            ""
                        }
                    ));
                    live.refresh();
                    if mounted.try_get_value().is_some() {
                        on_done.call(())
                    };
                }
                Err(e) => {
                    busy.set(false);
                    err.set(Some(format!(
                        "The restore did not run: {} The archive is checked first and nothing existing was changed.",
                        e.message
                    )));
                }
            }
        });
    };
    view! {
        <Drawer open=open title="Restore a backup" testid="restore-drawer">
            {move || backup.get().map(|b| {
                let orig_exists = exists(&b.target_id);
                let is_vm = b.target_type == "vm";
                let orig_label = b.target_id.clone();
                view! {
                    <form on:submit=submit data-testid="restore-form">
                        <div class="muted" data-testid="restore-what">{format!("{} {} ({}) · taken {} · {}", kind_word(&b.target_type), b.target_name, b.target_id, clock::date_time(b.timestamp), fmt::bytes(b.size))}</div>
                        {move || err.get().map(|e| view! { <div class="formerr show" role="alert" data-testid="restore-error"><div>{e}</div></div> })}
                        <div class="seg" style="margin:12px 0" role="radiogroup">
                            <button type="button" class:on=move || as_copy.get() on:click=move |_| as_copy.set(true) data-testid="restore-copy">"As a new guest"</button>
                            <button type="button" class:on=move || !as_copy.get() on:click=move |_| as_copy.set(false) data-testid="restore-replace">{if orig_exists { "Replace the current one" } else { "Under its old id" }}</button>
                        </div>
                        {move || if as_copy.get() {
                            view! {
                                <div class="frm">
                                    <label for="rs-id">"New id"</label>
                                    <input id="rs-id" class="in" data-testid="restore-id" prop:value=move || new_id.get() on:input=move |e| new_id.set(event_target_value(&e))/>
                                    <div class="hintt">"Chosen for you so nothing is overwritten. Letters, digits, - _ ."</div>
                                    <label for="rs-name">"Name"</label>
                                    <input id="rs-name" class="in" placeholder="Same name as the backup" data-testid="restore-name" prop:value=move || new_name.get() on:input=move |e| new_name.set(event_target_value(&e))/>
                                </div>
                                {move || exists(&new_id.get()).then(|| view! {
                                    <div class="row" style="margin-top:10px"><Toggle on=force label="Overwrite"/><span class="crit-t">"A guest with this id exists. Turn on to overwrite it."</span></div>
                                })}
                            }.into_view()
                        } else {
                            let m = if orig_exists { format!("{} is replaced.", orig_label) } else { format!("{} no longer exists; it is created again.", orig_label) };
                            view! {
                                <Banner kind="warn"><b>{m}</b>
                                <div class="muted">"Its disks or files become what is in the backup. The archive is checked first; a damaged archive never touches the guest."</div></Banner>
                            }.into_view()
                        }}
                        {is_vm.then(|| view! {
                            <div class="frm" style="margin-top:10px">
                                <label for="rs-pool">"Disks go to"</label>
                                <select id="rs-pool" class="in" data-testid="restore-pool" on:change=move |e| pool.set(event_target_value(&e))>
                                    <option value="" selected=move || pool.get().is_empty()>"The VM storage (default)"</option>
                                    {move || pools.get().into_iter().map(|p| { let id = p.id.clone(); view! { <option value=p.id.clone() selected=move || pool.get() == id>{format!("{} ({} free)", p.name, crate::api::human_bytes(p.available_bytes))}</option> } }).collect_view()}
                                </select>
                            </div>
                        })}
                        <div class="row" style="margin-top:12px"><Toggle on=start label="Start after restore"/><span>"Start it when the restore is done"</span></div>
                        <div class="row" style="justify-content:flex-end;margin-top:18px;gap:8px">
                            <button type="button" class="btn" on:click=move |_| open.set(false)>"Cancel"</button>
                            <button type="submit" class=move || if as_copy.get() { "btn pri" } else { "btn danger" } class:busy=move || busy.get() data-testid="restore-go">
                                {move || if busy.get() { "Restoring…" } else if as_copy.get() { "Restore as new guest" } else { "Replace with backup" }}
                            </button>
                        </div>
                    </form>
                }
            })}
        </Drawer>
    }
}

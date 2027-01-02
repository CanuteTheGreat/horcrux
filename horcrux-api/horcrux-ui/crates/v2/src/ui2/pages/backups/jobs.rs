//! /backup/jobs: the scheduled jobs, one row each, with what runs when and what happened last. The job form is a drawer
//! (`JobDrawer`) that the overview opens too, so "New job" is the same form wherever it starts.

use super::super::super::components::{
    Banner, Btn, Col, DataTable, EmptyState, MenuButton, PageHead, StatusChip, Tag, Toggle,
};
use super::super::super::live::use_live;
use super::super::super::ui::{use_ui, DialogSpec, MenuEntry, MenuItem};
use super::super::super::{clock, fmt};
use super::common::*;
use crate::api::backup as bk;
use leptos::*;
use std::rc::Rc;

pub const MODES: [(&str, &str); 3] = [
    (
        "snapshot",
        "Snapshot: guests keep running (containers pause for the copy)",
    ),
    ("suspend", "Suspend: pause, copy, resume"),
    ("stop", "Stop: shut down, copy, start again"),
];
pub const COMPRESSION: [(&str, &str); 5] = [
    ("zstd", "zstd (fast, small)"),
    ("gzip", "gzip"),
    ("lzo", "lzo (fastest)"),
    ("none", "none"),
    ("dedup", "dedup (incremental, shared chunks)"),
];
pub const NOTIFY: [(&str, &str); 3] = [
    ("failure", "Only when a run fails"),
    ("always", "After every run"),
    ("never", "Never"),
];

/// Who a job backs up, in words.
pub fn targets_label(j: &bk::BackupJob, names: &dyn Fn(&str) -> String) -> String {
    if j.all_guests {
        if j.exclude.is_empty() {
            "All guests, new ones too".into()
        } else {
            format!(
                "All guests except {}",
                j.exclude
                    .iter()
                    .map(|x| names(x))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    } else {
        j.targets
            .iter()
            .map(|x| names(x))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[allow(clippy::too_many_arguments)]
pub fn build_job(
    id: &str,
    comment: &str,
    enabled: bool,
    schedule: &str,
    all_guests: bool,
    picked: &[String],
    storage: &str,
    mode: &str,
    compression: &str,
    keep: [&str; 6],
    notify: &str,
    copy_to: &[String],
) -> Result<bk::BackupJob, String> {
    if schedule.trim().is_empty() {
        return Err("Say when it runs: pick a schedule or write one.".into());
    }
    if !all_guests && picked.is_empty() {
        return Err("Pick at least one guest, or choose All guests.".into());
    }
    let (targets, exclude) = if all_guests {
        (Vec::new(), picked.to_vec())
    } else {
        (picked.to_vec(), Vec::new())
    };
    Ok(bk::BackupJob {
        id: id.trim().to_string(),
        comment: non_empty(comment),
        enabled,
        schedule: schedule.trim().to_string(),
        all_guests,
        targets,
        exclude,
        storage: storage.to_string(),
        mode: mode.to_string(),
        compression: compression.to_string(),
        retention: bk::Retention::from_fields(keep)?,
        notify: Some(notify.to_string()).filter(|n| n != "never"),
        copy_to: copy_to.to_vec(),
        ..Default::default()
    })
}

/// The form for a new job or an existing one. `editing = None` is a new job with good defaults:
/// every night, all guests, keep the last 7.
#[component]
pub fn JobDrawer(
    open: RwSignal<bool>,
    editing: RwSignal<Option<bk::BackupJob>>,
    #[prop(into)] guests: Signal<Vec<(String, String)>>,
    #[prop(into)] storages: Signal<Vec<bk::BackupStorage>>,
    on_saved: Callback<()>,
) -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let f_name = create_rw_signal(String::new());
    let f_enabled = create_rw_signal(true);
    let f_schedule = create_rw_signal("0 2 * * *".to_string());
    let f_all = create_rw_signal(true);
    let f_picked = create_rw_signal(Vec::<String>::new());
    let f_storage = create_rw_signal("local".to_string());
    let f_mode = create_rw_signal("snapshot".to_string());
    let f_comp = create_rw_signal("zstd".to_string());
    let f_notify = create_rw_signal("failure".to_string());
    let f_copy = create_rw_signal(Vec::<String>::new());
    let offsite = create_rw_signal(Vec::<bk::Target>::new());
    spawn_local(async move {
        if let Ok(t) = super::targets::list_targets().await {
            offsite.try_set(t);
        }
    });
    let keep: [RwSignal<String>; 6] = std::array::from_fn(|_| create_rw_signal(String::new()));
    let err = create_rw_signal(None::<String>);
    let busy = create_rw_signal(false);

    // Fill the form each time it opens.
    create_effect(move |_| {
        if !open.get() {
            return;
        }
        err.set(None);
        match editing.get_untracked() {
            None => {
                f_name.set(String::new());
                f_enabled.set(true);
                f_schedule.set("0 2 * * *".into());
                f_all.set(true);
                f_picked.set(Vec::new());
                f_mode.set("snapshot".into());
                f_comp.set("zstd".into());
                f_notify.set("failure".into());
                f_copy.set(Vec::new());
                for k in &keep {
                    k.set(String::new());
                }
                keep[0].set("7".into());
                let st = storages.get_untracked();
                f_storage.set(
                    st.iter()
                        .find(|s| s.id == "local")
                        .or(st.first())
                        .map(|s| s.id.clone())
                        .unwrap_or_else(|| "local".into()),
                );
            }
            Some(j) => {
                f_name.set(j.comment.clone().unwrap_or_default());
                f_enabled.set(j.enabled);
                f_schedule.set(j.schedule.clone());
                f_all.set(j.all_guests);
                f_picked.set(if j.all_guests {
                    j.exclude.clone()
                } else {
                    j.targets.clone()
                });
                f_storage.set(if j.storage.is_empty() {
                    "local".into()
                } else {
                    j.storage.clone()
                });
                f_mode.set(j.mode.clone());
                f_comp.set(j.compression.clone());
                f_notify.set(j.notify.clone().unwrap_or_else(|| "never".into()));
                f_copy.set(j.copy_to.clone());
                let r = &j.retention;
                let v = [
                    r.keep_last,
                    r.keep_hourly,
                    r.keep_daily,
                    r.keep_weekly,
                    r.keep_monthly,
                    r.keep_yearly,
                ];
                for (i, x) in v.iter().enumerate() {
                    keep[i].set(x.map(|n| n.to_string()).unwrap_or_default());
                }
            }
        }
    });

    let save = move |ev: ev::SubmitEvent| {
        ev.prevent_default();
        let k: Vec<String> = keep.iter().map(|r| r.get_untracked()).collect();
        let existing = editing.get_untracked();
        let job = match build_job(
            existing.as_ref().map(|j| j.id.as_str()).unwrap_or(""),
            &f_name.get_untracked(),
            f_enabled.get_untracked(),
            &f_schedule.get_untracked(),
            f_all.get_untracked(),
            &f_picked.get_untracked(),
            &f_storage.get_untracked(),
            &f_mode.get_untracked(),
            &f_comp.get_untracked(),
            [&k[0], &k[1], &k[2], &k[3], &k[4], &k[5]],
            &f_notify.get_untracked(),
            &f_copy.get_untracked(),
        ) {
            Ok(j) => j,
            Err(e) => {
                err.set(Some(e));
                return;
            }
        };
        busy.set(true);
        spawn_local(async move {
            let r = match &existing {
                Some(j) => bk::update_backup_job(&j.id, &job).await,
                None => bk::create_backup_job(&job).await,
            };
            busy.set(false);
            match r {
                Ok(saved) => {
                    ui.ok(match saved.next_run {
                        Some(t) => format!("Job saved. Next run: {}", clock::date_time(t)),
                        None => "Job saved.".to_string(),
                    });
                    open.set(false);
                    if mounted.try_get_value().is_some() {
                        on_saved.call(())
                    };
                }
                Err(e) => err.set(Some(format!(
                    "The job was not saved. {} Nothing changed; fix the field and save again.",
                    e.message
                ))),
            }
        });
    };

    let when = move || schedule_words(&f_schedule.get());
    view! {
        <Drawer open=open title=Signal::derive(move || if editing.get().is_some() { "Edit backup job".to_string() } else { "Create backup job".to_string() }) testid="job-drawer">
            <form on:submit=save data-testid="job-form">
                {move || err.get().map(|e| view! { <div class="formerr show" role="alert" data-testid="job-error"><div>{e}</div></div> })}
                <div class="frm">
                    <label for="job-name">"Name"</label>
                    <input id="job-name" class="in" data-testid="job-name" placeholder="Nightly, all guests"
                        prop:value=move || f_name.get() on:input=move |e| f_name.set(event_target_value(&e))/>

                    <label>"When"</label>
                    <div>
                        <select class="in" aria-label="Schedule preset" data-testid="job-preset"
                            on:change=move |e| { let v = event_target_value(&e); if !v.is_empty() { f_schedule.set(v) } }>
                            <option value="">"Choose a schedule…"</option>
                            {PRESETS.iter().map(|(c, l)| view! { <option value=*c selected=move || f_schedule.get() == *c>{*l}</option> }).collect_view()}
                        </select>
                        <div class="muted small" data-testid="job-when" style="margin-top:4px">{when}</div>
                    </div>

                    <label>"Back up"</label>
                    <div class="seg" role="radiogroup">
                        <button type="button" class:on=move || f_all.get() on:click=move |_| { f_all.set(true); f_picked.set(Vec::new()) } data-testid="job-all">"All guests"</button>
                        <button type="button" class:on=move || !f_all.get() on:click=move |_| { f_all.set(false); f_picked.set(Vec::new()) } data-testid="job-selected">"Selected guests"</button>
                    </div>
                    <div class="hintt">{move || if f_all.get() { "Every VM and container, including ones you create later. Tick any to leave out." } else { "Only the ticked guests." }}</div>

                    <label>{move || if f_all.get() { "Leave out" } else { "Guests" }}</label>
                    <div data-testid="job-guests" style="display:flex;flex-direction:column;gap:6px;max-height:190px;overflow:auto">
                        {move || {
                            let g = guests.get();
                            if g.is_empty() {
                                return view! { <span class="muted">"No VMs or containers yet."</span> }.into_view();
                            }
                            g.into_iter().map(|(id, name)| {
                                let (a, b) = (id.clone(), id.clone());
                                view! {
                                    <label class="row" style="color:var(--text)">
                                        <input type="checkbox" class="cb" prop:checked=move || f_picked.get().contains(&a)
                                            on:change=move |e| {
                                                let on = event_target_checked(&e);
                                                f_picked.update(|p| { p.retain(|x| x != &b); if on { p.push(b.clone()) } })
                                            }/>
                                        <span>{name}</span><span class="faint small">{id}</span>
                                    </label>
                                }
                            }).collect_view()
                        }}
                    </div>

                    <label for="job-storage">"Store on"</label>
                    <select id="job-storage" class="in" data-testid="job-storage" on:change=move |e| f_storage.set(event_target_value(&e))>
                        {move || storages.get().into_iter().map(|s| {
                            let id = s.id.clone();
                            let free = s.available_gb.map(|a| format!(", {a} GB free")).unwrap_or_default();
                            view! { <option value=s.id.clone() selected=move || f_storage.get() == id>{format!("{}{}", bk::storage_label(&s.id, std::slice::from_ref(&s)), free)}</option> }
                        }).collect_view()}
                    </select>

                    {move || {
                        let t = offsite.get();
                        if t.is_empty() {
                            return ().into_view();
                        }
                        view! {
                            <label>"Also copy to"</label>
                            <div data-testid="job-copy-to" style="display:flex;flex-direction:column;gap:6px">
                                {t.into_iter().map(|x| {
                                    let (a, b) = (x.id.clone(), x.id.clone());
                                    view! {
                                        <label class="row" style="color:var(--text)">
                                            <input type="checkbox" class="cb" prop:checked=move || f_copy.get().contains(&a)
                                                on:change=move |e| {
                                                    let on = event_target_checked(&e);
                                                    f_copy.update(|p| { p.retain(|v| v != &b); if on { p.push(b.clone()) } })
                                                }/>
                                            <span>{x.name.clone()}</span><span class="faint small">{format!("{} / {}", x.bucket, x.prefix)}</span>
                                        </label>
                                    }
                                }).collect_view()}
                            </div>
                            <div class="hintt">"Copied after the local backup is done, in the background. A failed copy never fails the backup; see Offsite."</div>
                        }.into_view()
                    }}

                    <label for="job-keep">"Keep"</label>
                    <div class="row">
                        <span>"the last"</span>
                        <input id="job-keep" class="in" type="number" min="1" style="width:80px" data-testid="job-keep-last"
                            prop:value=move || keep[0].get() on:input=move |e| keep[0].set(event_target_value(&e))/>
                        <span>"backups of each guest"</span>
                    </div>
                    <div class="hintt">"Older ones are deleted after each run. Protected backups are never deleted. Leave empty to keep everything."</div>
                </div>

                <details style="margin-top:14px" data-testid="job-more">
                    <summary class="muted" style="cursor:pointer">"More options: longer history, mode, compression, notices"</summary>
                    <div class="frm" style="margin-top:10px">
                        {[("Also keep hourly", 1usize), ("Also keep daily", 2), ("Also keep weekly", 3), ("Also keep monthly", 4), ("Also keep yearly", 5)].into_iter().map(|(l, i)| view! {
                            <label>{l}</label>
                            <input class="in" type="number" min="0" style="width:80px" prop:value=move || keep[i].get()
                                on:input=move |e| keep[i].set(event_target_value(&e)) data-testid=format!("job-keep-{i}")/>
                        }).collect_view()}
                        <label for="job-mode">"Mode"</label>
                        <select id="job-mode" class="in" on:change=move |e| f_mode.set(event_target_value(&e))>
                            {MODES.iter().map(|(v, l)| view! { <option value=*v selected=move || f_mode.get() == *v>{*l}</option> }).collect_view()}
                        </select>
                        <label for="job-comp">"Compression"</label>
                        <select id="job-comp" class="in" on:change=move |e| f_comp.set(event_target_value(&e))>
                            {COMPRESSION.iter().map(|(v, l)| view! { <option value=*v selected=move || f_comp.get() == *v>{*l}</option> }).collect_view()}
                        </select>
                        <label for="job-notify">"Tell me"</label>
                        <select id="job-notify" class="in" on:change=move |e| f_notify.set(event_target_value(&e))>
                            {NOTIFY.iter().map(|(v, l)| view! { <option value=*v selected=move || f_notify.get() == *v>{*l}</option> }).collect_view()}
                        </select>
                        <div class="hintt">"Uses the notification channels set up under Settings."</div>
                        <label for="job-cron">"Schedule (cron)"</label>
                        <input id="job-cron" class="in mono" data-testid="job-cron" prop:value=move || f_schedule.get()
                            on:input=move |e| f_schedule.set(event_target_value(&e))/>
                        <div class="hintt">"minute hour day month weekday, or daily, weekly, monthly."</div>
                    </div>
                </details>

                <div class="row" style="margin-top:14px">
                    <Toggle on=f_enabled label="Job enabled"/>
                    <span>{move || if f_enabled.get() { "Enabled: it runs on schedule" } else { "Off: saved, but it will not run" }}</span>
                </div>

                <div class="row" style="justify-content:flex-end;margin-top:18px;gap:8px">
                    <button type="button" class="btn" on:click=move |_| open.set(false)>"Cancel"</button>
                    <button type="submit" class="btn pri" class:busy=move || busy.get() data-testid="job-save">
                        {move || if busy.get() { "Saving…" } else { "Save job" }}
                    </button>
                </div>
            </form>
        </Drawer>
    }
}

/// Run a job now and say so; the job's own row shows the result when the run ends.
pub fn run_job(mounted: StoredValue<()>, ui: crate::ui2::ui::Ui, id: String, done: Callback<()>) {
    spawn_local(async move {
        match bk::run_backup_job(&id).await {
            Ok(_) => ui.info(format!(
                "Job {id} started. Its result shows on the job when it finishes."
            )),
            Err(e) => ui.bad(format!("Job {id} did not start: {}", e.message)),
        }
        if mounted.try_get_value().is_some() {
            done.call(())
        };
    });
}

pub fn confirm_delete_job(
    mounted: StoredValue<()>,
    ui: crate::ui2::ui::Ui,
    j: bk::BackupJob,
    done: Callback<()>,
) {
    let id = j.id.clone();
    let name = j.comment.clone().unwrap_or_else(|| j.id.clone());
    ui.confirm(DialogSpec {
        title: format!("Delete the job \"{name}\"?"),
        body: "It stops running. Backups it already made are kept and still listed.".into(),
        confirm: "Delete job".into(),
        danger: true,
        on_confirm: Callback::new(move |_| {
            let id = id.clone();
            spawn_local(async move {
                match bk::delete_backup_job(&id).await {
                    Ok(()) => ui.ok("Job deleted. Its backups are kept."),
                    Err(e) => ui.bad(format!("Job {id} was not deleted: {}", e.message)),
                }
                if mounted.try_get_value().is_some() {
                    done.call(())
                };
            });
        }),
    });
}

#[component]
pub fn JobsPage() -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let live = use_live();
    let jobs = create_rw_signal(Vec::<bk::BackupJob>::new());
    let storages = create_rw_signal(Vec::<bk::BackupStorage>::new());
    let loaded = create_rw_signal(false);
    let load_err = create_rw_signal(None::<String>);
    let only_failed = create_rw_signal(
        leptos_router::use_query_map()
            .get_untracked()
            .get("status")
            .is_some_and(|s| s == "failed"),
    );
    let open = create_rw_signal(false);
    let editing = create_rw_signal(None::<bk::BackupJob>);
    let sort = create_rw_signal(("name", true));
    let gen = horcrux_ui_base::LoadSeq::default();

    let reload = Callback::new(move |_: ()| {
        let mine = gen.start();
        spawn_local(async move {
            let r = bk::list_backup_jobs().await;
            if !mine.is_current() {
                return;
            }
            match r {
                Ok(j) => {
                    jobs.set(j);
                    load_err.set(None);
                }
                Err(e) => load_err.set(Some(e.message)),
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
        });
    });
    // A running job reports its result here: look again every 5 s while the page is open.
    let h = set_interval_with_handle(
        move || {
            if mounted.try_get_value().is_some() {
                reload.call(())
            }
        },
        std::time::Duration::from_secs(5),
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
    let name_of = move |id: &str| {
        guests
            .with(|g| g.iter().find(|(i, _)| i == id).map(|(_, n)| n.clone()))
            .unwrap_or_else(|| id.to_string())
    };
    let rows = Signal::derive(move || {
        jobs.get()
            .into_iter()
            .filter(|j| !only_failed.get() || j.last_status.as_deref() == Some("failed"))
            .collect::<Vec<_>>()
    });
    let new_job = move |_| {
        editing.set(None);
        open.set(true);
    };

    let cols: Vec<Col<bk::BackupJob>> = vec![
        Col::new("name", "Job", {
            move |j: &bk::BackupJob| {
                let title = j.comment.clone().unwrap_or_else(|| j.id.clone());
                let ej = j.clone();
                let who = targets_label(j, &name_of);
                view! {
                    <div style="display:flex;flex-direction:column;line-height:1.25;padding:4px 0" data-testid="job-row">
                        <button class="nm" type="button" style="text-align:left;font-weight:580" on:click=move |_| { editing.set(Some(ej.clone())); open.set(true) }>{title}</button>
                        <span class="muted small">{who}</span>
                    </div>
                }
                .into_view()
            }
        })
        .sort(|a, b| a.comment.cmp(&b.comment).then(a.id.cmp(&b.id))),
        Col::new("when", "Runs", |j: &bk::BackupJob| {
            let words = schedule_words(&j.schedule);
            view! { <span title=j.schedule.clone()>{words}</span> }.into_view()
        }),
        Col::new("keep", "Keeps", |j: &bk::BackupJob| {
            view! { <span>{j.retention.summary()}</span> }.into_view()
        })
        .hide_phone(),
        Col::new("last", "Last run", |j: &bk::BackupJob| {
            let (state, label) = job_state(j);
            let when = j.last_run.map(clock::date_time).unwrap_or_default();
            let tip = j.last_error.clone().unwrap_or_default();
            view! {
                <span class="row" title=tip.clone() data-testid="job-last">
                    <StatusChip state=state label=label/>
                    <span class="muted small">{when}</span>
                </span>
                {(!tip.is_empty()).then(|| view! { <div class="crit-t small" style="white-space:normal">{tip}</div> })}
            }
            .into_view()
        })
        .sort(|a, b| a.last_run.cmp(&b.last_run)),
        Col::new("next", "Next run", |j: &bk::BackupJob| {
            if !j.enabled {
                return view! { <Tag text="Off"/> }.into_view();
            }
            let t = j.next_run.map(clock::date_time).unwrap_or_else(|| "—".into());
            view! { <span data-testid="job-next">{t}</span> }.into_view()
        })
        .sort(|a, b| a.next_run.cmp(&b.next_run)),
        Col::new("on", "On", move |j: &bk::BackupJob| {
            let jj = j.clone();
            let v = !j.enabled;
            view! {
                <button type="button" class="toggle" class:on=j.enabled role="switch" aria-checked=j.enabled.to_string()
                    aria-label=format!("Job {} enabled", j.id) data-testid="job-toggle"
                    on:click=move |_| {
                        let mut j2 = jj.clone();
                        j2.enabled = v;
                        spawn_local(async move {
                            match bk::update_backup_job(&j2.id, &j2).await {
                                Ok(_) => ui.ok(if v { "Job turned on." } else { "Job turned off. It will not run until you turn it on." }),
                                Err(e) => ui.bad(format!("Job {} was not changed: {}", j2.id, e.message)),
                            }
                            if mounted.try_get_value().is_some() { reload.call(()) };
                        });
                    }><i></i></button>
            }
            .into_view()
        }),
    ];
    let actions: Rc<dyn Fn(&bk::BackupJob) -> View> = Rc::new(move |j: &bk::BackupJob| {
        super::common::visible({
            let (id, j1, j2) = (j.id.clone(), j.clone(), j.clone());
            view! {
            <Btn sm=true icon="play" testid="job-run" on_click=Callback::new(move |_| run_job(mounted, ui, id.clone(), reload))>"Run now"</Btn>
            <MenuButton icon_only=true icon="dots" label="More" testid="job-menu" right=true items=Callback::new(move |_| {
                let (a, b) = (j1.clone(), j2.clone());
                vec![
                    MenuEntry::Item(MenuItem::new("Edit…", move || { editing.set(Some(a.clone())); open.set(true) }).icon("pen")),
                    MenuEntry::Sep,
                    MenuEntry::Item(MenuItem::new("Delete…", move || confirm_delete_job(mounted, ui, b.clone(), reload)).icon("trash").danger()),
                ]
            })/>
        }
        .into_view()
        })
    });

    view! {
        <div class="page" data-testid="backup-jobs">
            <PageHead title="Backups" sub=Signal::derive(move || fmt::plural(jobs.get().len(), "job"))>
                <Btn kind="pri" icon="plus" testid="job-new" on_click=Callback::new(new_job)>"Create job"</Btn>
            </PageHead>
            <BackupTabs active="/backup/jobs"/>
            {move || load_err.get().map(|e| view! { <LoadError what="The jobs could not be loaded." detail=e/> })}
            {move || only_failed.get().then(|| view! {
                <Banner kind="warn" actions=cf(move || view! { <Btn sm=true on_click=Callback::new(move |_| only_failed.set(false))>"Show all jobs"</Btn> })>
                    "Showing only the jobs whose last run failed."
                </Banner>
            })}
            <DataTable rows=rows cols=cols key=|j: &bk::BackupJob| j.id.clone() sort=sort
                actions=actions testid="jobs-table" label="Backup jobs"
                empty=cf(move || view! {
                    {move || if loaded.get() {
                        view! {
                            <EmptyState icon="backup" title="No backup jobs yet" text="A job backs up your guests on a schedule and removes old backups on its own. One job for all guests, every night, takes one form.">
                                <Btn kind="pri" icon="plus" on_click=Callback::new(new_job)>"Create job"</Btn>
                            </EmptyState>
                        }.into_view()
                    } else {
                        view! { <div class="skel"><div class="sk" style="width:80%"></div><div class="sk" style="width:60%"></div></div> }.into_view()
                    }}
                })/>
            <JobDrawer open=open editing=editing guests=guests storages=storages on_saved=reload/>
        </div>
    }
}

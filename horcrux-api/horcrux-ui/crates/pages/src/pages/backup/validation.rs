//! /backup/verify: re-check archives (checksum, unpack, per-file checksums,
//! `qemu-img check` of every disk) one by one or all at once.
use super::common::short;
use crate::api::backup as bk;
use crate::api::backup::{save_verify_schedule, verify_schedule, verify_status};
use leptos::*;

#[component]
pub fn BackupVerifyPage() -> impl IntoView {
    let (backups, set_backups) = create_signal(Vec::<bk::Backup>::new());
    let (running, set_running) = create_signal(None::<String>);
    let (error, set_error) = create_signal(None::<String>);
    let (summary, set_summary) = create_signal(None::<String>);
    let (vstatus, set_vstatus) = create_signal(None::<bk::VerifyStatus>);
    let (sched, set_sched) = create_signal(None::<bk::VerifySchedule>);
    let (sched_msg, set_sched_msg) = create_signal(None::<String>);
    let reload_sched = move || {
        spawn_local(async move {
            if let Ok(s) = verify_status().await {
                set_vstatus.set(Some(s));
            }
            match verify_schedule().await {
                Ok(s) => set_sched.set(Some(s)),
                Err(e) => {
                    set_error.set(Some(format!("Loading the verify schedule: {}", e.message)))
                }
            }
        });
    };
    create_effect(move |_| reload_sched());
    let save_sched = move |_| {
        if let Some(s) = sched.get_untracked() {
            spawn_local(async move {
                match save_verify_schedule(&s).await {
                    Ok(s) => {
                        set_sched.set(Some(s));
                        set_sched_msg.set(Some("Saved.".into()));
                    }
                    Err(e) => set_sched_msg.set(Some(format!("Not saved: {}", e.message))),
                }
                reload_sched();
            });
        }
    };
    let edit = move |f: Box<dyn Fn(&mut bk::VerifySchedule)>| {
        set_sched.update(|s| {
            if let Some(s) = s {
                f(s)
            }
        })
    };

    let reload = move || {
        spawn_local(async move {
            match bk::list_backups().await {
                Ok(b) => set_backups.set(b),
                Err(e) => set_error.set(Some(format!("Loading backups: {}", e.message))),
            }
        });
    };
    create_effect(move |_| reload());

    let verify_one = move |id: String| {
        set_running.set(Some(id.clone()));
        spawn_local(async move {
            if let Err(e) = bk::verify_backup(&id).await {
                set_error.set(Some(format!("Verify {}: {}", short(&id), e.message)));
            }
            set_running.set(None);
            reload();
        });
    };

    let verify_all = move |_| {
        let ids: Vec<String> = backups.get().into_iter().map(|b| b.id).collect();
        spawn_local(async move {
            let (mut ok, mut bad) = (0, 0);
            for id in ids {
                set_running.set(Some(id.clone()));
                match bk::verify_backup(&id).await {
                    Ok(v) if v.ok => ok += 1,
                    _ => bad += 1,
                }
            }
            set_running.set(None);
            set_summary.set(Some(format!("Verified all backups: {ok} OK, {bad} failed")));
            reload();
        });
    };

    view! {
        <div class="backup-verify">
            <div class="page-header">
                <h1>"Verify Backups"</h1>
                <div class="header-actions">
                    <a href="/backup" class="btn btn-secondary">"Backups"</a>
                    " "
                    <button id="verify-all-btn" class="btn btn-primary" disabled=move || running.get().is_some()
                        on:click=verify_all>"Verify all"</button>
                </div>
            </div>
            <p>"Verify recomputes the archive SHA-256, unpacks it, checks every file against the checksums recorded at backup time and runs qemu-img check on every VM disk - the same checks a restore does before touching a guest."</p>
            <div class="verify-schedule" id="verify-schedule">
                <h2>"Nightly check"</h2>
                {move || vstatus.get().map(|v| view! {
                    <p id="verify-status-line">
                        {format!(
                            "{} - window {} - {} backups: {} intact, {} failed, {} never checked - oldest check {} ago - last run {}",
                            if v.enabled { "On" } else { "Off" },
                            v.window, v.backups, v.verified_ok, v.failed, v.never_verified,
                            bk::format_age(v.oldest_verified_age_seconds),
                            v.last_run.as_ref().map(|r| format!("{}: {} checked, {} failed", bk::format_time(r.finished_at), r.checked, r.failed)).unwrap_or_else(|| "never".into()),
                        )}
                    </p>
                    {v.open_alarms.iter().map(|a| view! {
                        <div class="error verify-alarm">{format!("Backup of {} cannot be restored: {}. Make a new backup of {} now.", a.target_id, a.reason, a.target_id)}</div>
                    }).collect_view()}
                })}
                {move || sched.get().map(|s| view! {
                    <div class="form-row">
                        <label><input type="checkbox" id="vs-enabled" prop:checked=s.enabled
                            on:change=move |ev| edit(Box::new({ let v = event_target_checked(&ev); move |s| s.enabled = v }))/>" Check the backups by themselves every night"</label>
                    </div>
                    <div class="form-row">
                        <label>"Window (local time) "
                            <input type="text" id="vs-start" size="5" prop:value=s.window_start.clone()
                                on:input=move |ev| edit(Box::new({ let v = event_target_value(&ev); move |s| s.window_start = v.clone() }))/>
                            " to "
                            <input type="text" id="vs-end" size="5" prop:value=s.window_end.clone()
                                on:input=move |ev| edit(Box::new({ let v = event_target_value(&ev); move |s| s.window_end = v.clone() }))/>
                        </label>
                        " "<span class="hint">"The window only decides when a new check may start; one that has started runs to its end."</span>
                    </div>
                    <div class="form-row">
                        <label>"GB per night and storage "
                            <input type="number" id="vs-budget" min="1" prop:value=s.byte_budget_gb
                                on:input=move |ev| edit(Box::new({ let v = event_target_value(&ev).parse().unwrap_or(200); move |s| s.byte_budget_gb = v }))/>
                        </label>
                    </div>
                    <div class="form-row">
                        <label><input type="checkbox" id="vs-after" prop:checked=s.after_job_check
                            on:change=move |ev| edit(Box::new({ let v = event_target_checked(&ev); move |s| s.after_job_check = v }))/>" Quick check after every backup job (a failure turns the job red)"</label>
                    </div>
                    <div class="form-row">
                        <label>"Repeat the alarm every "
                            <input type="number" id="vs-repeat" min="0" prop:value=s.repeat_alarm_days
                                on:input=move |ev| edit(Box::new({ let v = event_target_value(&ev).parse().unwrap_or(0); move |s| s.repeat_alarm_days = v }))/>
                            " days (0 = tell once)"</label>
                    </div>
                    <div class="form-row">
                        {if s.storages.is_empty() { "Per storage: none set (every storage follows the settings above; change it with `horcrux backup verify-schedule --storage NAME ...`).".to_string() } else {
                            format!("Per storage: {}", s.storages.iter().map(|(k, v)| format!("{k}: {}{}", if v.enabled { "on" } else { "off" }, v.byte_budget_gb.map(|g| format!(", {g} GB")).unwrap_or_default())).collect::<Vec<_>>().join("; "))
                        }}
                    </div>
                })}
                <button id="vs-save" class="btn btn-primary" on:click=save_sched>"Save"</button>
                {move || sched_msg.get().map(|m| view! { <span id="vs-msg">" "{m}</span> })}
            </div>
            {move || summary.get().map(|s| view! { <div class="alert alert-success" id="verify-summary">{s}</div> })}
            {move || error.get().map(|e| view! { <div class="error">{e}</div> })}
            <table class="vm-table" id="verify-table">
                <thead>
                    <tr><th>"Backup"</th><th>"Guest"</th><th>"Time"</th><th>"State"</th><th>"Checked"</th><th>"Actions"</th></tr>
                </thead>
                <tbody>
                    {move || backups.get().into_iter().map(|b| {
                        let id = b.id.clone();
                        let id2 = b.id.clone();
                        let state = match b.verify_state.as_deref() {
                            Some("ok") => view! { <span class="status-running">"OK"</span> }.into_view(),
                            Some(_) => view! { <span class="status-stopped">{format!("FAILED: {}", b.verify_error.clone().unwrap_or_default())}</span> }.into_view(),
                            None => view! { <span class="status-unknown">"not verified"</span> }.into_view(),
                        };
                        view! {
                            <tr class="verify-row" data-backup-id=b.id.clone()>
                                <td>{short(&b.id)}</td>
                                <td>{format!("{} ({})", b.target_id, b.target_name)}</td>
                                <td>{bk::format_time(b.timestamp)}</td>
                                <td class="verify-state">{state}</td>
                                <td>{b.verified_at.map(bk::format_time).unwrap_or_else(|| "-".into())}</td>
                                <td>
                                    <button class="btn btn-sm btn-secondary verify-btn"
                                        disabled=move || running.get().is_some()
                                        on:click=move |_| verify_one(id.clone())>
                                        {move || if running.get().as_deref() == Some(id2.as_str()) { "Verifying..." } else { "Verify" }}
                                    </button>
                                </td>
                            </tr>
                        }
                    }).collect_view()}
                </tbody>
            </table>
        </div>
    }
}

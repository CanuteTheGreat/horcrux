//! /backup/verify: is each archive still readable and intact? One button checks all of them and says how far it is;
//! each row can be checked alone. A check recomputes the archive checksum, unpacks it and compares every file with the
//! checksums recorded when the backup was taken.

use super::super::super::components::{Banner, Btn, Col, DataTable, EmptyState, PageHead};
use super::super::super::ui::use_ui;
use super::super::super::{clock, fmt};
use super::common::*;
use super::overview::verify_chip;
use crate::api::backup as bk;
use crate::api::backup::{save_verify_schedule, verify_schedule, verify_status};
use leptos::*;
use std::rc::Rc;

#[component]
pub fn Verify() -> impl IntoView {
    let ui = use_ui();
    let backups = create_rw_signal(Vec::<bk::Backup>::new());
    let loaded = create_rw_signal(false);
    let load_err = create_rw_signal(None::<String>);
    let current = create_rw_signal(None::<String>);
    let progress = create_rw_signal(None::<(usize, usize)>);
    let stop = create_rw_signal(false);
    let summary = create_rw_signal(None::<(String, bool)>);
    let sort = create_rw_signal(("checked", true));
    let vstatus = create_rw_signal(None::<bk::VerifyStatus>);
    let sched = create_rw_signal(None::<bk::VerifySchedule>);
    let sched_msg = create_rw_signal(None::<(String, bool)>);
    let reload_sched = move || {
        spawn_local(async move {
            if let Ok(s) = verify_status().await {
                vstatus.set(Some(s));
            }
            match verify_schedule().await {
                Ok(s) => sched.set(Some(s)),
                Err(e) => load_err.set(Some(e.message)),
            }
        });
    };
    create_effect(move |_| reload_sched());
    let save_sched = move |_| {
        if let Some(s) = sched.get_untracked() {
            spawn_local(async move {
                match save_verify_schedule(&s).await {
                    Ok(s) => {
                        sched.set(Some(s));
                        sched_msg.set(Some(("Saved.".into(), true)));
                    }
                    Err(e) => sched_msg.set(Some((format!("Not saved: {}", e.message), false))),
                }
                reload_sched();
            });
        }
    };

    let reload = move || {
        spawn_local(async move {
            match bk::list_backups().await {
                Ok(b) => {
                    backups.set(b);
                    load_err.set(None);
                }
                Err(e) => load_err.set(Some(e.message)),
            }
            loaded.set(true);
        });
    };
    create_effect(move |_| reload());

    let check_one = move |id: String| {
        current.set(Some(id.clone()));
        spawn_local(async move {
            if let Err(e) = bk::verify_backup(&id).await {
                ui.bad(format!("Could not check that backup: {}", e.message));
            }
            current.set(None);
            reload();
        });
    };
    let check_all = move |_| {
        // Never-checked and failed first: that is where the news is.
        let mut list = backups.get_untracked();
        list.sort_by_key(|b| {
            (
                b.verify_state.as_deref() == Some("ok"),
                b.verified_at.unwrap_or(0),
            )
        });
        let ids: Vec<String> = list.into_iter().map(|b| b.id).collect();
        let n = ids.len();
        stop.set(false);
        summary.set(None);
        spawn_local(async move {
            let (mut ok, mut bad, mut done) = (0usize, 0usize, 0usize);
            for id in ids {
                if horcrux_ui_base::while_mounted!(stop.try_get_untracked()) {
                    break;
                }
                progress.set(Some((done, n)));
                current.set(Some(id.clone()));
                match bk::verify_backup(&id).await {
                    Ok(v) if v.ok => ok += 1,
                    _ => bad += 1,
                }
                done += 1;
                reload();
            }
            current.set(None);
            progress.set(None);
            summary.set(Some((
                format!(
                    "Checked {done} of {n}: {ok} intact, {bad} failed.{}",
                    if horcrux_ui_base::while_mounted!(stop.try_get_untracked()) {
                        " Stopped early."
                    } else {
                        ""
                    }
                ),
                bad == 0,
            )));
            reload();
        });
    };

    let rows = Signal::derive(move || backups.get());
    let cols: Vec<Col<bk::Backup>> = vec![
        Col::new("guest", "Guest", |b: &bk::Backup| view! { <span data-testid="verify-row"><b>{b.target_name.clone()}</b>" "<span class="faint small">{b.target_id.clone()}</span></span> }.into_view())
            .sort(|a, b| a.target_name.to_lowercase().cmp(&b.target_name.to_lowercase())),
        Col::new("when", "Taken", |b: &bk::Backup| view! { <span>{clock::date_time(b.timestamp)}</span> }.into_view()).sort(|a, b| a.timestamp.cmp(&b.timestamp)),
        Col::new("size", "Size", |b: &bk::Backup| view! { <span>{fmt::bytes(b.size)}</span> }.into_view()).sort(|a, b| a.size.cmp(&b.size)).right(),
        Col::new("state", "Result", move |b: &bk::Backup| {
            if current.get().as_deref() == Some(b.id.as_str()) {
                return view! { <span class="row"><span class="prog indet"><i></i></span><span class="muted">"Checking…"</span></span> }.into_view();
            }
            verify_chip(b)
        }),
        Col::new("checked", "Last checked", |b: &bk::Backup| {
            view! { <span class="muted">{b.verified_at.map(clock::date_time).unwrap_or_else(|| "never".into())}</span> }.into_view()
        })
        .sort(|a, b| a.verified_at.unwrap_or(0).cmp(&b.verified_at.unwrap_or(0))),
    ];
    let actions: Rc<dyn Fn(&bk::Backup) -> View> = Rc::new(move |b: &bk::Backup| {
        super::common::visible({
            let id = b.id.clone();
            view! { <Btn sm=true icon="shield" testid="verify-one" disabled=Signal::derive(move || current.get().is_some()) on_click=Callback::new(move |_| check_one(id.clone()))>"Check"</Btn> }.into_view()
        })
    });
    let counts = move || {
        let b = backups.get();
        let ok = b
            .iter()
            .filter(|x| x.verify_state.as_deref() == Some("ok"))
            .count();
        let bad = b
            .iter()
            .filter(|x| matches!(x.verify_state.as_deref(), Some(s) if s != "ok"))
            .count();
        (ok, bad, b.len() - ok - bad)
    };

    view! {
        <div class="page" data-testid="backup-verify">
            <PageHead title="Backups" sub=Signal::derive(move || { let (ok, bad, none) = counts(); format!("{ok} intact · {bad} failed · {none} never checked") })>
                {move || if progress.get().is_some() {
                    view! { <Btn testid="verify-stop" on_click=Callback::new(move |_| stop.set(true))>"Stop"</Btn> }.into_view()
                } else {
                    view! { <Btn kind="pri" icon="shield" testid="verify-all" disabled=Signal::derive(move || backups.with(|b| b.is_empty()) || current.get().is_some())
                        on_click=Callback::new(check_all)>"Check all"</Btn> }.into_view()
                }}
            </PageHead>
            <BackupTabs active="/backup/verify"/>
            {move || load_err.get().map(|e| view! { <LoadError what="The backups could not be loaded." detail=e/> })}
            {move || progress.get().map(|(d, n)| view! {
                <Banner kind="info"><div class="row"><b data-testid="verify-progress">{format!("Checking backup {} of {n}…", d + 1)}</b>
                    <span class="prog"><i style=format!("width:{}%", d * 100 / n.max(1))></i></span></div>
                    <div class="muted">"Large archives take a while. You can leave this page; the check goes on only while it is open."</div></Banner>
            })}
            {move || summary.get().map(|(s, good)| view! { <Banner kind=if good { "ok" } else { "crit" }><b data-testid="verify-done">{s}</b></Banner> })}
            {move || vstatus.get().map(|v| view! {
                {v.open_alarms.clone().into_iter().map(|a| {
                    let (t1, t2, reason) = (a.target_id.clone(), a.target_id, a.reason);
                    view! { <Banner kind="crit"><b data-testid="verify-alarm">{format!("Backup of {t1} cannot be restored: {reason}.")}</b>{format!(" Make a new backup of {t2} now.")}</Banner> }
                }).collect_view()}
                <p class="muted" data-testid="verify-status-line">{format!(
                    "Nightly check: {} · window {} · {} backups: {} intact, {} failed, {} never checked · oldest check {} ago · last run {}",
                    if v.enabled { "on" } else { "off" }, v.window, v.backups, v.verified_ok, v.failed, v.never_verified,
                    bk::format_age(v.oldest_verified_age_seconds),
                    v.last_run.as_ref().map(|r| format!("{}: {} checked, {} failed", clock::date_time(r.finished_at), r.checked, r.failed)).unwrap_or_else(|| "never".into()),
                )}</p>
            })}
            {move || sched.get().map(|s| view! {
                <div class="card" data-testid="verify-schedule" style="max-width:70ch;margin-bottom:12px">
                    <h3>"Nightly check"</h3>
                    <p class="muted">"Checks the backups by itself, oldest check first, at low disk priority. The window only decides when a new check may start; one that has started runs to its end. Also on the command line: horcrux backup verify-schedule."</p>
                    <label><input type="checkbox" data-testid="vs-enabled" prop:checked=s.enabled
                        on:change=move |ev| { let v = event_target_checked(&ev); sched.update(|s| if let Some(s) = s { s.enabled = v }) }/>" Check the backups every night"</label><br/>
                    <label>"Window (local time) "
                        <input type="text" size="5" data-testid="vs-start" prop:value=s.window_start.clone()
                            on:input=move |ev| { let v = event_target_value(&ev); sched.update(|s| if let Some(s) = s { s.window_start = v }) }/>
                        " to "
                        <input type="text" size="5" data-testid="vs-end" prop:value=s.window_end.clone()
                            on:input=move |ev| { let v = event_target_value(&ev); sched.update(|s| if let Some(s) = s { s.window_end = v }) }/></label><br/>
                    <label>"GB per night and storage "
                        <input type="number" min="1" data-testid="vs-budget" prop:value=s.byte_budget_gb
                            on:input=move |ev| { let v = event_target_value(&ev).parse().unwrap_or(200); sched.update(|s| if let Some(s) = s { s.byte_budget_gb = v }) }/></label><br/>
                    <label><input type="checkbox" data-testid="vs-after" prop:checked=s.after_job_check
                        on:change=move |ev| { let v = event_target_checked(&ev); sched.update(|s| if let Some(s) = s { s.after_job_check = v }) }/>" Quick check after every backup job (a failure turns the job red)"</label><br/>
                    <label>"Repeat the alarm every "
                        <input type="number" min="0" data-testid="vs-repeat" prop:value=s.repeat_alarm_days
                            on:input=move |ev| { let v = event_target_value(&ev).parse().unwrap_or(0); sched.update(|s| if let Some(s) = s { s.repeat_alarm_days = v }) }/>
                        " days (0 = tell once)"</label><br/>
                    <p class="muted">{if s.storages.is_empty() { "Per storage: none set.".to_string() } else {
                        format!("Per storage: {}", s.storages.iter().map(|(k, v)| format!("{k}: {}{}", if v.enabled { "on" } else { "off" }, v.byte_budget_gb.map(|g| format!(", {g} GB")).unwrap_or_default())).collect::<Vec<_>>().join("; "))
                    }}</p>
                    <Btn kind="pri" testid="vs-save" on_click=Callback::new(save_sched)>"Save"</Btn>
                    {move || sched_msg.get().map(|(m, good)| view! { <span class=if good { "muted" } else { "bad" } data-testid="vs-msg">" "{m}</span> })}
                </div>
            })}
            <p class="muted" style="max-width:70ch">"A check recomputes the archive checksum, unpacks it, compares every file with the checksums recorded when it was taken and, for VM disks, runs qemu-img check. It does not touch the guest."</p>
            <DataTable rows=rows cols=cols key=|b: &bk::Backup| b.id.clone() sort=sort actions=actions testid="verify-table" label="Backup checks"
                empty=cf(move || view! {
                    {move || if loaded.get() {
                        view! { <EmptyState icon="shield" title="Nothing to check" text="There are no backups yet."><a class="btn pri" href="/backup">"Back up now"</a></EmptyState> }.into_view()
                    } else {
                        view! { <div class="skel"><div class="sk" style="width:80%"></div></div> }.into_view()
                    }}
                })/>
        </div>
    }
}

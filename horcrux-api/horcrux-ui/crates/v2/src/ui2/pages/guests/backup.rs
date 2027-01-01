//! Backup tab: take a backup now (one click, sensible defaults), the backups of this VM with what each one holds, restore
//! (as a new VM, or over this one after a clear warning), verify, protect, delete. Schedules live under Backups.

use super::super::super::components::{Banner, Btn, Card, EmptyState, Skeleton};
use super::super::super::live::use_live;
use super::super::super::ui::{use_ui, DialogSpec};
use super::super::super::{clock, fmt, links};
use super::common::*;
use crate::api::backup as bk;
use crate::api::{self};
use leptos::*;

#[component]
pub fn Backup(id: String) -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let gid = store_value(id);
    let guest = use_guest(move || gid.get_value());
    let list = create_rw_signal(None::<Result<Vec<bk::Backup>, String>>);
    let storages = create_rw_signal(Vec::<bk::BackupStorage>::new());
    let storage = create_rw_signal(String::new());
    let mode = create_rw_signal("snapshot".to_string());
    let comp = create_rw_signal("zstd".to_string());
    let busy = create_rw_signal(false);
    let load = move || {
        let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
        spawn_local(async move {
            let r = bk::list_backups().await.map(|l| {
                l.into_iter()
                    .filter(|b| b.target_type == "vm" && b.target_id == id_now.clone())
                    .collect::<Vec<_>>()
            });
            list.put(Some(r.map_err(|e| err_text(&e))));
        });
    };
    load();
    spawn_local(async move {
        if let Ok(s) = bk::list_backup_storages().await {
            if horcrux_ui_base::while_mounted!(storage.try_get_untracked()).is_empty() {
                if let Some(f) = s.first() {
                    storage.put(f.id.clone());
                }
            }
            storages.put(s);
        }
    });
    let now = move |_| {
        busy.set(true);
        let req = bk::CreateBackupRequest {
            target_id: gid.get_value(),
            target_type: Some("vm".into()),
            storage: storage.get_untracked(),
            mode: mode.get_untracked(),
            compression: comp.get_untracked(),
            notes: None,
            protected: false,
        };
        spawn_local(async move {
            match bk::create_backup(&req).await {
                Ok(b) => ui.ok(format!(
                    "Backed up: {} in {}",
                    fmt::bytes(b.size),
                    if b.storage.is_empty() {
                        "the backup storage".to_string()
                    } else {
                        b.storage
                    }
                )),
                Err(e) => ui.bad(format!("Backup failed: {}", err_text(&e))),
            }
            busy.put(false);
            load();
            live.refresh();
        });
    };
    // restore dialog state
    let rest = create_rw_signal(None::<bk::Backup>);
    let new_id = create_rw_signal(String::new());
    let new_name = create_rw_signal(String::new());
    let over = create_rw_signal(false);
    let start_after = create_rw_signal(false);
    let rbusy = create_rw_signal(false);
    let rprob = create_rw_signal(None::<String>);
    let open_restore = move |b: bk::Backup| {
        over.set(false);
        start_after.set(false);
        rprob.set(None);
        new_name.set(format!(
            "{}-restored",
            guest
                .get_untracked()
                .map(|g| g.name)
                .unwrap_or_else(|| b.target_name.clone())
        ));
        new_id.set(String::new());
        spawn_local(async move {
            if let Ok(i) = api::next_vm_id_hint().await {
                new_id.put(i);
            }
        });
        rest.set(Some(b));
    };
    let protect = move |b: bk::Backup| {
        spawn_local(async move {
            let r = bk::update_backup(
                &b.id,
                &bk::UpdateBackupRequest {
                    notes: None,
                    protected: Some(!b.protected),
                },
            )
            .await;
            if let Err(e) = r {
                ui.bad(format!("Not changed: {}", err_text(&e)));
            }
            load();
        });
    };
    let verify = move |b: bk::Backup| {
        ui.info("Checking the backup…");
        spawn_local(async move {
            match bk::verify_backup(&b.id).await {
                Ok(v) if v.ok => ui.ok(format!(
                    "The backup is intact ({} files checked)",
                    v.files_checked
                )),
                Ok(v) => ui.bad(format!(
                    "The backup is damaged: {}",
                    v.error.unwrap_or_default()
                )),
                Err(e) => ui.bad(format!("Could not check: {}", err_text(&e))),
            }
            load();
        });
    };
    let delete = move |b: bk::Backup| {
        ui.confirm(DialogSpec {
            title: "Delete this backup?".into(),
            body: format!("The archive from {} ({}) is removed from its storage. The VM itself is not touched.", clock::date_time(b.timestamp), fmt::bytes(b.size)),
            confirm: "Delete".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let id = b.id.clone();
                spawn_local(async move {
                    match bk::delete_backup(&id).await { Ok(()) => ui.ok("Backup deleted"), Err(e) => ui.bad(format!("Not deleted: {}", err_text(&e))) }
                    load();
                });
            }),
        });
    };

    view! {
        <div data-testid="backup">
            <Card title="Back up now" icon="backup" right=frag(move || view! { <a class="btn sm ghost" href="/backup/jobs" rel=links::rel("/backup/jobs") data-testid="backup-schedule">"Schedule regular backups"</a> }.into_view())>
                {move || if storages.get().is_empty() {
                    view! { <Banner kind="warn"><b>"There is no backup storage yet. "</b>"Add one under Storage first; a backup needs a place to go."</Banner> }.into_view()
                } else {
                    view! {
                        <div class="row" style="flex-wrap:wrap">
                            <select class="in" aria-label="Backup storage" data-testid="backup-storage" on:change=move |e| storage.set(event_target_value(&e))>
                                {storages.get().into_iter().map(|s| { let sel = s.id == storage.get_untracked(); view! { <option value=s.id.clone() selected=sel>{format!("{}{}", if s.name.is_empty() { s.id.clone() } else { s.name.clone() }, s.available_gb.map(|a| format!(" · {a} GB free")).unwrap_or_default())}</option> } }).collect_view()}
                            </select>
                            <select class="in" aria-label="Mode" data-testid="backup-mode" on:change=move |e| mode.set(event_target_value(&e))>
                                <option value="snapshot" selected>"While it runs (no downtime)"</option>
                                <option value="suspend">"Pause it during the copy"</option>
                                <option value="stop">"Stop it, copy, start it again"</option>
                            </select>
                            <select class="in" aria-label="Compression" on:change=move |e| comp.set(event_target_value(&e))>
                                {[("zstd", "zstd (fast, small)"), ("dedup", "deduplicated"), ("gzip", "gzip"), ("lzo", "lzo"), ("none", "none")].into_iter().map(|(v, l)| view! { <option value=v selected=v == "zstd">{l}</option> }).collect_view()}
                            </select>
                            <Btn kind="pri" icon="backup" testid="backup-now" disabled=Signal::derive(move || busy.get()) on_click=Callback::new(now)>{move || if busy.get() { "Backing up…" } else { "Back up now" }}</Btn>
                        </div>
                    }.into_view()
                }}
            </Card>
            {move || match list.get() {
                None => view! { <Skeleton lines=3/> }.into_view(),
                Some(Err(e)) => view! { <Banner kind="crit"><b>"Backups could not be read. "</b>{e}</Banner> }.into_view(),
                Some(Ok(l)) if l.is_empty() => view! { <EmptyState icon="backup" title="No backup of this VM yet" text="Press Back up now. The first one takes the longest."/> }.into_view(),
                Some(Ok(mut l)) => { l.sort_by_key(|b| std::cmp::Reverse(b.timestamp)); view! {
                    <div class="tw"><table class="tbl cards" data-testid="backup-table"><thead><tr><th>"Taken"</th><th class="right">"Size"</th><th>"Mode"</th><th>"Storage"</th><th>"Check"</th><th></th></tr></thead><tbody>
                        {l.into_iter().map(|b| { let (b1, b2, b3, b4) = (b.clone(), b.clone(), b.clone(), b.clone()); view! {
                            <tr data-testid="backup-row">
                                <td>{clock::date_time(b.timestamp)}{b.protected.then(|| view! { <span class="tag" title="Protected: retention never removes it">"protected"</span> })}</td>
                                <td class="right mono">{fmt::bytes(b.size)}</td>
                                <td class="muted">{format!("{} · {}", b.mode, b.compression)}</td>
                                <td class="muted">{b.storage.clone()}</td>
                                <td>{match (b.verify_state.as_deref(), b.verify_error.clone()) {
                                    (Some("ok"), _) => view! { <span class="st ok"><i class="dot ok"></i>"intact"</span> }.into_view(),
                                    (Some(s), e) if s != "ok" && s != "unverified" && s != "never" => view! { <span class="st failed" title=e.unwrap_or_default()><i class="dot failed"></i>{s.to_string()}</span> }.into_view(),
                                    _ => view! { <span class="faint">"not checked"</span> }.into_view(),
                                }}</td>
                                <td class="act"><span class="row">
                                    <Btn sm=true testid="backup-restore" on_click=Callback::new(move |_| open_restore(b1.clone()))>"Restore"</Btn>
                                    <Btn sm=true testid="backup-verify" on_click=Callback::new(move |_| verify(b2.clone()))>"Check"</Btn>
                                    <Btn sm=true on_click=Callback::new(move |_| protect(b3.clone()))>{if b.protected { "Unprotect" } else { "Protect" }}</Btn>
                                    <Btn sm=true icon_only=true icon="trash" title="Delete backup" on_click=Callback::new(move |_| delete(b4.clone()))/>
                                </span></td>
                            </tr> } }).collect_view()}
                    </tbody></table></div>
                }.into_view() }
            }}
            {move || rest.get().map(|b| {
                let bid = b.id.clone();
                let this = gid.get_value();
                view! {
                    <FormDialog title=format!("Restore the backup of {}", clock::date_time(b.timestamp)) confirm=Signal::derive(move || if over.get() { "Replace this VM".to_string() } else { "Restore as a new VM".to_string() }) danger=false busy=rbusy problem=rprob
                        on_close=Callback::new(move |_| rest.set(None))
                        on_confirm=Callback::new(move |_| {
                            let (o, name, nid, st) = (over.get_untracked(), new_name.get_untracked(), new_id.get_untracked(), start_after.get_untracked());
                            if !o && (nid.trim().is_empty() || name.trim().is_empty()) { rprob.set(Some("A new VM needs an ID and a name.".into())); return; }
                            let req = bk::RestoreRequest { target_id: Some(if o { this.clone() } else { nid.trim().to_string() }), name: Some(name.trim().to_string()).filter(|n| !n.is_empty()), force: o, start: st, storage: None };
                            let bid = bid.clone();
                            rbusy.set(true);
                            spawn_local(async move {
                                match bk::restore_backup(&bid, &req).await {
                                    Ok(r) => { rest.put(None); rbusy.put(false); ui.ok(format!("Restored as {} ({})", r.name, r.target_id)); live.refresh(); if !r.replaced { links::go(&format!("/vms/{}", r.target_id)) } }
                                    Err(e) => { rbusy.put(false); rprob.put(Some(err_text(&e))) }
                                }
                            });
                        })>
                        <div class="frm">
                            <label>"Restore"</label>
                            <label class="row"><input type="radio" name="rmode" class="cb" data-testid="restore-new" checked on:change=move |_| over.set(false)/>"as a new VM (this one is not touched)"</label>
                            <label></label>
                            <label class="row"><input type="radio" name="rmode" class="cb" data-testid="restore-over" on:change=move |_| over.set(true)/>"over this VM (its disks are replaced)"</label>
                            {move || (!over.get()).then(|| view! {
                                <label for="rs-id">"New ID"</label><input id="rs-id" class="in" data-testid="restore-id" prop:value=move || new_id.get() on:input=move |e| new_id.set(event_target_value(&e))/>
                                <label for="rs-name">"Name"</label><input id="rs-name" class="in" data-testid="restore-name" prop:value=move || new_name.get() on:input=move |e| new_name.set(event_target_value(&e))/>
                            })}
                            <label>"Start"</label>
                            <label class="row"><input type="checkbox" class="cb" on:change=move |e| start_after.set(event_target_checked(&e))/>"Start it when restored"</label>
                        </div>
                        {move || over.get().then(|| view! { <p class="crit-t">"Everything written to this VM since the backup is lost. The archive is checked first; nothing is touched if it is damaged."</p> })}
                    </FormDialog>
                }
            })}
        </div>
    }
}

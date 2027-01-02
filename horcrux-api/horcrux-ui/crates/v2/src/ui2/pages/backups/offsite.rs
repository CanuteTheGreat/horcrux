//! /backup/offsite: S3-compatible targets backups are copied to, the state of the copies, and restore straight
//! from a target (also for a backup this node never saw).

use super::super::super::components::{Banner, Btn, Col, DataTable, EmptyState, PageHead};
use super::super::super::ui::use_ui;
use super::super::super::{clock, fmt};
use super::common::*;
use crate::api::backup as bk;
use crate::api::backup::{
    add_backup_pull, delete_backup_pull, delete_backup_target, list_backup_pulls, list_copies,
    list_target_backups, prune_backup_target, restore_from_target, run_backup_pull,
    test_backup_target, verify_backup_target,
};
use leptos::*;
use std::rc::Rc;

#[component]
pub fn Offsite() -> impl IntoView {
    let ui = use_ui();
    let targets = create_rw_signal(Vec::<bk::Target>::new());
    let copies = create_rw_signal(Vec::<bk::CopyTask>::new());
    let loaded = create_rw_signal(false);
    let load_err = create_rw_signal(None::<String>);
    let adding = create_rw_signal(false);
    let editing = create_rw_signal(None::<bk::Target>);
    let testing = create_rw_signal(None::<String>);
    let test_out = create_rw_signal(None::<(String, bk::TargetTest)>);
    let browsing = create_rw_signal(None::<String>);
    let remote = create_rw_signal(Vec::<bk::RemoteBackup>::new());
    let new_key = create_rw_signal(None::<(String, String)>);
    let sort = create_rw_signal(("id", true));
    let sort_r = create_rw_signal(("when", false));

    let reload = move || {
        spawn_local(async move {
            match super::add::list_targets().await {
                Ok(t) => {
                    targets.try_set(t);
                    load_err.try_set(None);
                }
                Err(e) => {
                    load_err.try_set(Some(e.message));
                }
            }
            if let Ok(c) = list_copies().await {
                copies.try_set(c);
            }
            loaded.try_set(true);
        });
    };
    create_effect(move |_| reload());

    let test = move |id: String| {
        testing.set(Some(id.clone()));
        spawn_local(async move {
            match test_backup_target(&id).await {
                Ok(r) => {
                    test_out.try_set(Some((id.clone(), r)));
                }
                Err(e) => ui.bad(format!("Could not run the test: {}", e.message)),
            }
            testing.try_set(None);
            reload();
        });
    };
    let pulls = create_rw_signal(Vec::<bk::PullSource>::new());
    let (p_id, p_addr, p_every, p_keep) = (
        create_rw_signal(String::new()),
        create_rw_signal(String::new()),
        create_rw_signal("60".to_string()),
        create_rw_signal(String::new()),
    );
    let reload_pulls = move || {
        spawn_local(async move {
            if let Ok(p) = list_backup_pulls().await {
                pulls.try_set(p);
            }
        });
    };
    create_effect(move |_| reload_pulls());
    let add_pull = move |_| {
        let (every, keep) = match (
            p_every.get_untracked().trim().parse::<u32>(),
            if p_keep.get_untracked().trim().is_empty() {
                Ok(0)
            } else {
                p_keep.get_untracked().trim().parse::<u32>()
            },
        ) {
            (Ok(a), Ok(b)) => (a, b),
            _ => {
                ui.bad("Minutes between pulls and keep-last are whole numbers.");
                return;
            }
        };
        let input = bk::PullInput {
            id: p_id.get_untracked(),
            name: p_id.get_untracked(),
            address: p_addr.get_untracked(),
            every_minutes: every,
            keep_last: keep,
        };
        spawn_local(async move {
            match add_backup_pull(&input).await {
                Ok(p) => {
                    ui.ok(format!(
                        "Pull source {} added. It is pulled on its schedule, or press Pull now.",
                        p.id
                    ));
                    p_id.try_set(String::new());
                    p_addr.try_set(String::new());
                }
                Err(e) => ui.bad(format!("The pull source was not added. {}", e.message)),
            }
            reload_pulls();
        });
    };
    let run_pull = move |id: String| {
        ui.info(format!("Pulling from {id}…"));
        spawn_local(async move {
            match run_backup_pull(&id).await {
                Ok(r) if r.failed.is_empty() => ui.ok(format!(
                    "Pulled from {id}: {} new backup(s), {} already here.",
                    r.new_backups.len(),
                    r.skipped
                )),
                Ok(r) => ui.bad(format!(
                    "Pull from {id}: {} failed: {}",
                    r.failed.len(),
                    r.failed.join("; ")
                )),
                Err(e) => ui.bad(format!("Pull from {id} failed: {}", e.message)),
            }
            reload_pulls();
        });
    };
    let remove_pull = move |id: String| {
        spawn_local(async move {
            match delete_backup_pull(&id).await {
                Ok(()) => ui.ok("Pull source removed. Backups already pulled stay."),
                Err(e) => ui.bad(format!("Not removed: {}", e.message)),
            }
            reload_pulls();
        });
    };
    let verify = move |id: String| {
        ui.info(format!(
            "Checking the copies at {id}… this downloads a sample."
        ));
        spawn_local(async move {
            match verify_backup_target(&id).await {
                Ok(r) if r.last_ok == Some(true) => ui.ok(format!(
                    "The copies at {id} are good: {} backup(s) checked, {} object(s) downloaded and hashed.",
                    r.backups_checked, r.sampled_objects
                )),
                Ok(r) => ui.bad(format!(
                    "The copies at {id} have problems: {}",
                    r.last_error.clone().unwrap_or_else(|| r.problems.iter().map(|p| p.reason.clone()).collect::<Vec<_>>().join("; "))
                )),
                Err(e) => ui.bad(format!("Could not verify {id}: {}", e.message)),
            }
            reload();
        });
    };
    let prune = move |id: String| {
        spawn_local(async move {
            match prune_backup_target(&id).await {
                Ok(r) => ui.ok(format!(
                    "Retention at {id}: removed {} backup(s) and {} chunk(s), kept {}{}{}",
                    r.removed_backups.len(),
                    r.removed_chunks,
                    r.kept_backups,
                    if r.refused > 0 {
                        format!(
                            "; the target refused {} delete(s) (protection working)",
                            r.refused
                        )
                    } else {
                        String::new()
                    },
                    if r.note.is_empty() {
                        String::new()
                    } else {
                        format!(". {}", r.note)
                    },
                )),
                Err(e) => ui.bad(format!("Retention at {id} failed: {}", e.message)),
            }
            reload();
        });
    };
    let browse = move |id: String| {
        browsing.set(Some(id.clone()));
        remote.set(Vec::new());
        spawn_local(async move {
            match list_target_backups(&id).await {
                Ok(b) => {
                    remote.try_set(b);
                }
                Err(e) => ui.bad(format!("Could not read the target: {}", e.message)),
            }
        });
    };
    let remove_target = move |id: String| {
        spawn_local(async move {
            match delete_backup_target(&id).await {
                Ok(()) => ui.ok("Target removed. What is already stored there was not touched."),
                Err(e) => ui.bad(format!("Target {id} was not removed: {}", e.message)),
            }
            reload();
        });
    };
    let restore = move |target: String, r: bk::RemoteBackup| {
        ui.info(format!(
            "Restoring {} from {target}… this downloads the archive first.",
            r.target_id
        ));
        spawn_local(async move {
            match restore_from_target(&target, &r.id, &bk::RestoreRequest::default()).await {
                Ok(done) => ui.ok(format!(
                    "Restored {} {} from {target}.",
                    done.target_type, done.target_id
                )),
                Err(e) => ui.bad(format!("Restore failed: {}", e.message)),
            }
        });
    };

    let rows = Signal::derive(move || targets.get());
    let cols: Vec<Col<bk::Target>> = vec![
        Col::new("id", "Target", |t: &bk::Target| view! { <span data-testid="target-row"><b>{t.name.clone()}</b>" "<span class="faint small">{t.id.clone()}</span></span> }.into_view())
            .sort(|a, b| a.id.cmp(&b.id)),
        Col::new("where", "Bucket", |t: &bk::Target| {
            let ep = if t.endpoint.is_empty() { "AWS".to_string() } else { t.endpoint.clone() };
            view! { <span>{format!("{} / {}", t.bucket, t.prefix)}<br/><span class="faint small">{ep}</span></span> }.into_view()
        }),
        Col::new("enc", "Encrypted", |t: &bk::Target| {
            if t.encrypted {
                view! { <span class="chip ok" title="Encrypted on this node before upload; the storage provider cannot read it">"yes"</span> }.into_view()
            } else {
                view! { <span class="muted">"no"</span> }.into_view()
            }
        }),
        Col::new("keep", "Retention", |t: &bk::Target| {
            let s = match (t.keep_last, t.keep_days) {
                (0, 0) => "keep all".to_string(),
                (n, 0) => format!("last {n}"),
                (0, d) => format!("{d} days"),
                (n, d) => format!("last {n} + {d} days"),
            };
            view! { <span class="muted" data-testid="target-retention">{s}</span> }.into_view()
        }),
        Col::new("ver", "Copies verified", |t: &bk::Target| match &t.verify {
            Some(v) if v.last_ok == Some(true) => {
                let at = v.last_at.map(clock::date_time).unwrap_or_default();
                view! { <span class="chip ok" data-testid="target-verify" title=format!("{} backup(s), {} object(s) hashed", v.backups_checked, v.sampled_objects)>"good · "{at}</span> }.into_view()
            }
            Some(v) => {
                let why = v.last_error.clone().unwrap_or_else(|| v.problems.iter().map(|p| p.reason.clone()).collect::<Vec<_>>().join("; "));
                view! { <span class="chip crit" data-testid="target-verify" title=why>"PROBLEM"</span> }.into_view()
            }
            None => view! { <span class="muted" data-testid="target-verify">"never"</span> }.into_view(),
        }),
        Col::new("prot", "Hacked node?", |t: &bk::Target| {
            let (cls, word) = match t.protects_against_hacked_node {
                Some(true) => ("chip ok", "protected"),
                Some(false) if t.protection == "delete-refused" => ("chip warn", "partly"),
                Some(false) => ("chip crit", "NOT protected"),
                None => ("chip", "not tested"),
            };
            view! { <span><span class=cls data-testid="target-protection" title=t.protection_text.clone()>{word}</span><br/><span class="faint small" style="max-width:38ch;display:inline-block">{t.protection_text.clone()}</span></span> }.into_view()
        }),
        Col::new("limit", "Speed limit", |t: &bk::Target| {
            view! { <span class="muted">{if t.bandwidth_kib_s == 0 { "none".to_string() } else { format!("{} KiB/s", t.bandwidth_kib_s) }}</span> }.into_view()
        }),
        Col::new("tested", "Last test", |t: &bk::Target| match (t.last_test_ok, t.last_test_at) {
            (Some(true), Some(at)) => view! { <span class="chip ok">"works · "{clock::date_time(at)}</span> }.into_view(),
            (Some(false), _) => view! { <span class="chip crit" title=t.last_test_error.clone().unwrap_or_default()>"failed"</span> }.into_view(),
            _ => view! { <span class="muted">"not tested"</span> }.into_view(),
        }),
    ];
    let actions: Rc<dyn Fn(&bk::Target) -> View> = Rc::new(move |t: &bk::Target| {
        let (a, b, c, e, p, vv) = (
            t.id.clone(),
            t.id.clone(),
            t.id.clone(),
            t.clone(),
            t.id.clone(),
            t.id.clone(),
        );
        view! {
            <span class="row">
                <Btn sm=true icon="shield" testid="target-test" disabled=Signal::derive(move || testing.get().is_some()) on_click=Callback::new(move |_| test(a.clone()))>"Test"</Btn>
                <Btn sm=true testid="target-edit" on_click=Callback::new(move |_| { editing.set(Some(e.clone())); adding.set(true) })>"Edit"</Btn>
                <Btn sm=true testid="target-verify-now" on_click=Callback::new(move |_| verify(vv.clone()))>"Verify copies"</Btn>
                <Btn sm=true testid="target-prune" on_click=Callback::new(move |_| prune(p.clone()))>"Apply retention"</Btn>
                <Btn sm=true testid="target-browse" on_click=Callback::new(move |_| browse(b.clone()))>"Backups here"</Btn>
                <Btn sm=true testid="target-delete" on_click=Callback::new(move |_| remove_target(c.clone()))>"Remove"</Btn>
            </span>
        }
        .into_view()
    });

    let rcols = move |target: String| -> Vec<Col<bk::RemoteBackup>> {
        vec![
            Col::new("guest", "Guest", |b: &bk::RemoteBackup| {
                view! { <span data-testid="remote-row"><b>{b.target_name.clone()}</b>" "<span class="faint small">{b.target_id.clone()}</span></span> }.into_view()
            }),
            Col::new("when", "Taken", |b: &bk::RemoteBackup| {
                view! { <span>{clock::date_time(b.timestamp)}</span> }.into_view()
            })
            .sort(|a, b| a.timestamp.cmp(&b.timestamp)),
            Col::new("size", "Size", |b: &bk::RemoteBackup| {
                view! { <span>{fmt::bytes(b.size)}</span> }.into_view()
            })
            .right(),
            Col::new("node", "From node", |b: &bk::RemoteBackup| {
                view! { <span class="muted">{b.source_node.clone()}</span> }.into_view()
            }),
            Col::new("go", "", move |b: &bk::RemoteBackup| {
                let (t, b2) = (target.clone(), b.clone());
                view! { <Btn sm=true kind="pri" testid="remote-restore" on_click=Callback::new(move |_| restore(t.clone(), b2.clone()))>"Restore"</Btn> }.into_view()
            }),
        ]
    };

    view! {
        <div class="page" data-testid="backup-offsite">
            <PageHead title="Backups" sub=Signal::derive(move || format!("{} offsite target(s)", targets.get().len()))>
                <Btn kind="pri" icon="plus" testid="target-add" on_click=Callback::new(move |_| { editing.set(None); adding.set(true) })>"Add target"</Btn>
            </PageHead>
            <BackupTabs active="/backup/offsite"/>
            {move || load_err.get().map(|e| view! { <LoadError what="The offsite targets could not be loaded." detail=e/> })}
            <Banner kind="info">
                <div data-testid="offsite-protection"><b>"Does a target protect the copies from a hacked node? Only if the bucket says no: see the column Hacked node? after pressing Test."</b></div>
                <div class="muted">"This node holds the target's access key, so anyone who controls this node can use it. A key that can delete protects nothing. Use a key that may write but not delete, or switch on object lock in the bucket. Horcrux deletes at a target only by the retention rule you set (Keep the newest / Keep for days) and never forces a delete the target refuses."</div>
            </Banner>
            {move || new_key.get().map(|(id, key)| view! {
                <Banner kind="warn">
                    <div data-testid="recovery-key-box">
                        <b>{format!("Recovery key for target {id}: shown only this once")}</b>
                        <pre data-testid="recovery-key" style="user-select:all;font-size:1.1em;margin:8px 0">{key}</pre>
                        <div>"Write it down or print it and keep it away from this node. Without it nobody can read the encrypted copies: not you, not the storage provider. A new node that knows only this target and this key can restore everything."</div>
                        <div class="muted">"Horcrux keeps a copy of the key on this node (encrypted) so scheduled copies run unattended. It cannot show you the key again."</div>
                        <Btn sm=true testid="recovery-key-done" on_click=Callback::new(move |_| new_key.set(None))>"I have stored the key"</Btn>
                    </div>
                </Banner>
            })}
            {move || test_out.get().map(|(id, r)| view! {
                <Banner kind=if r.ok { "ok" } else { "crit" }>
                    <b data-testid="target-test-result">{if r.ok { format!("Target {id} works.") } else { format!("Target {id} failed the test.") }}</b>
                    <ul>{r.steps.iter().map(|s| view! { <li>{format!("{} — {} ({} ms): {}", s.name, if s.ok { "ok" } else { "FAILED" }, s.ms, s.detail)}</li> }).collect_view()}</ul>
                </Banner>
            })}
            <DataTable rows=rows cols=cols key=|t: &bk::Target| t.id.clone() sort=sort actions=actions testid="target-table" label="Offsite targets"
                empty=cf(move || view! {
                    {move || if loaded.get() {
                        view! { <EmptyState icon="shield" title="No offsite target yet" text="Add an S3-compatible bucket (AWS, Backblaze B2, MinIO, Wasabi …), then pick it in a backup job under Also copy to."></EmptyState> }.into_view()
                    } else {
                        view! { <div class="skel"><div class="sk" style="width:80%"></div></div> }.into_view()
                    }}
                })/>

            {move || browsing.get().map(|t| {
                let cols = rcols(t.clone());
                view! {
                    <h3>{format!("Backups stored at {t}")}</h3>
                    <p class="muted" style="max-width:70ch">"Only complete copies are listed. Restoring works on a node that has never seen the backup: add the same target here first."</p>
                    <DataTable rows=Signal::derive(move || remote.get()) cols=cols key=|b: &bk::RemoteBackup| b.id.clone() sort=sort_r testid="remote-table" label="Backups at the target"
                        empty=cf(|| view! { <EmptyState icon="shield" title="Nothing here" text="No complete backup is stored at this target."></EmptyState> })/>
                }
            })}

            <h3>"A second Horcrux node as offsite copy (pull mode)"</h3>
            <p class="muted" style="max-width:75ch" data-testid="pull-explain">"This node reads another Horcrux node's backups over the node-to-node channel and keeps them as its own. The other node holds no credential for this one and cannot push, change or delete anything here, so a hacked source node cannot reach these copies. The pulled backups are ordinary backups on this node (they are verified by the nightly verify and restored with the normal restore). The source must share this node's cluster secret (same cluster, or the same JWT secret)."</p>
            <table class="tbl" data-testid="pull-table">
                <thead><tr><th>"Source"</th><th>"Address"</th><th>"Every"</th><th>"Keep"</th><th>"Last pull"</th><th></th></tr></thead>
                <tbody>
                    {move || pulls.get().into_iter().map(|p| {
                        let (a, b) = (p.id.clone(), p.id.clone());
                        let res = match (p.last_ok, p.last_error.clone()) {
                            (Some(true), _) => format!("ok, {} new", p.last_new),
                            (Some(false), Some(e)) => format!("FAILED: {e}"),
                            (Some(false), None) => "FAILED".to_string(),
                            _ => "never".to_string(),
                        };
                        view! {
                            <tr data-testid="pull-row">
                                <td><b>{p.name.clone()}</b></td><td>{p.address.clone()}</td>
                                <td>{format!("{} min", p.every_minutes)}</td>
                                <td>{if p.keep_last == 0 { "all".to_string() } else { format!("last {}", p.keep_last) }}</td>
                                <td>{res}</td>
                                <td><span class="row">
                                    <Btn sm=true testid="pull-run" on_click=Callback::new(move |_| run_pull(a.clone()))>"Pull now"</Btn>
                                    <Btn sm=true testid="pull-delete" on_click=Callback::new(move |_| remove_pull(b.clone()))>"Remove"</Btn>
                                </span></td>
                            </tr>
                        }
                    }).collect_view()}
                </tbody>
            </table>
            <div class="row" style="gap:8px;margin:8px 0;flex-wrap:wrap">
                <input class="in" placeholder="name, e.g. node-a" data-testid="pull-id" prop:value=move || p_id.get() on:input=move |e| p_id.set(event_target_value(&e))/>
                <input class="in" style="min-width:26ch" placeholder="https://10.0.0.5:8006" data-testid="pull-address" prop:value=move || p_addr.get() on:input=move |e| p_addr.set(event_target_value(&e))/>
                <input class="in" style="width:9ch" placeholder="minutes" data-testid="pull-every" prop:value=move || p_every.get() on:input=move |e| p_every.set(event_target_value(&e))/>
                <input class="in" style="width:12ch" placeholder="keep last N" data-testid="pull-keep" prop:value=move || p_keep.get() on:input=move |e| p_keep.set(event_target_value(&e))/>
                <Btn kind="pri" testid="pull-add" on_click=Callback::new(add_pull)>"Add source node"</Btn>
            </div>

            <h3>"Copies"</h3>
            <table class="tbl" data-testid="copy-table">
                <thead><tr><th>"Backup"</th><th>"Target"</th><th>"State"</th><th>"Progress"</th></tr></thead>
                <tbody>
                    {move || copies.get().into_iter().map(|c| view! {
                        <tr>
                            <td>{c.backup_id.clone()}</td><td>{c.target_id.clone()}</td>
                            <td>{c.state.clone()}{c.error.clone().map(|e| format!(" — {e}")).unwrap_or_default()}</td>
                            <td>{format!("{} of {}", fmt::bytes(c.bytes_done), fmt::bytes(c.size))}</td>
                        </tr>
                    }).collect_view()}
                </tbody>
            </table>

            <AddTarget open=adding editing=editing new_key=new_key on_saved=Callback::new(move |_| reload())/>
        </div>
    }
}

#[component]
fn AddTarget(
    open: RwSignal<bool>,
    editing: RwSignal<Option<bk::Target>>,
    new_key: RwSignal<Option<(String, String)>>,
    on_saved: Callback<()>,
) -> impl IntoView {
    let ui = use_ui();
    let f = [(); 11].map(|_| create_rw_signal(String::new()));
    let (name, endpoint, bucket, prefix, access, secret, limit) =
        (f[0], f[1], f[2], f[3], f[4], f[5], f[6]);
    let (keep_last, keep_days, lock_days, sample_mb) = (f[7], f[8], f[9], f[10]);
    let virt = create_rw_signal(false);
    let encrypt = create_rw_signal(bool::default());
    let recovery = create_rw_signal(String::new());
    let err = create_rw_signal(None::<String>);
    let busy = create_rw_signal(false);
    create_effect(move |_| {
        if !open.get() {
            return;
        }
        err.set(None);
        secret.set(String::new());
        encrypt.set(false);
        recovery.set(String::new());
        match editing.get_untracked() {
            None => {
                for x in [
                    name, endpoint, bucket, prefix, access, limit, keep_last, keep_days, lock_days,
                ] {
                    x.set(String::new());
                }
                sample_mb.set("256".into());
                virt.set(false);
            }
            Some(t) => {
                name.set(t.name);
                endpoint.set(t.endpoint);
                bucket.set(t.bucket);
                prefix.set(t.prefix);
                access.set(t.access_key);
                virt.set(!t.path_style);
                let num = |n: u32| if n == 0 { String::new() } else { n.to_string() };
                keep_last.set(num(t.keep_last));
                keep_days.set(num(t.keep_days));
                lock_days.set(num(t.lock_days));
                sample_mb.set(t.verify_sample_mb.to_string());
                limit.set(if t.bandwidth_kib_s == 0 {
                    String::new()
                } else {
                    t.bandwidth_kib_s.to_string()
                });
            }
        }
    });
    let save = move |ev: ev::SubmitEvent| {
        ev.prevent_default();
        let lim = limit.get_untracked();
        let bandwidth_kib_s = if lim.trim().is_empty() {
            0
        } else {
            match lim.trim().parse::<u64>() {
                Ok(v) => v,
                Err(_) => {
                    err.set(Some(
                        "The speed limit is a number of KiB per second (empty = no limit).".into(),
                    ));
                    return;
                }
            }
        };
        let num = |s: String, what: &str| -> Result<u32, String> {
            if s.trim().is_empty() {
                Ok(0)
            } else {
                s.trim()
                    .parse::<u32>()
                    .map_err(|_| format!("{what} is a whole number (empty = off)."))
            }
        };
        let (kl, kd, ld) = match (
            num(keep_last.get_untracked(), "Keep the newest"),
            num(keep_days.get_untracked(), "Keep for days"),
            num(lock_days.get_untracked(), "Object lock days"),
        ) {
            (Ok(a), Ok(b), Ok(c)) => (a, b, c),
            (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                err.set(Some(e));
                return;
            }
        };
        let vs = match num(sample_mb.get_untracked(), "The verify sample") {
            Ok(v) => v,
            Err(e) => {
                err.set(Some(e));
                return;
            }
        };
        let input = bk::TargetInput {
            id: String::new(),
            name: name.get_untracked(),
            endpoint: endpoint.get_untracked(),
            region: "us-east-1".into(),
            bucket: bucket.get_untracked(),
            prefix: prefix.get_untracked(),
            path_style: !virt.get_untracked(),
            access_key: access.get_untracked(),
            secret_key: secret.get_untracked(),
            bandwidth_kib_s,
            keep_last: kl,
            keep_days: kd,
            lock_days: ld,
            verify_sample_mb: vs,
            encrypt: encrypt.get_untracked(),
            recovery_key: Some(recovery.get_untracked()).filter(|k| !k.trim().is_empty()),
        };
        busy.set(true);
        let existing = editing.get_untracked();
        spawn_local(async move {
            let r = match &existing {
                Some(t) => super::add::update_target(&t.id, &input).await,
                None => super::add::add_target(&input).await,
            };
            busy.try_set(false);
            match r {
                Ok(t) => {
                    if let Some(k) = t.recovery_key.clone() {
                        new_key.try_set(Some((t.id.clone(), k)));
                    }
                    ui.ok(format!("Target {} saved. Press Test to check it.", t.id));
                    secret.try_set(String::new());
                    open.try_set(false);
                    on_saved.call(());
                }
                Err(e) => {
                    err.try_set(Some(format!("The target was not saved. {}", e.message)));
                }
            }
        });
    };
    let input = |id: &'static str,
                 label: &'static str,
                 sig: RwSignal<String>,
                 ph: &'static str,
                 kind: &'static str| {
        view! {
            <label for=id>{label}</label>
            <input id=id class="in" type=kind placeholder=ph data-testid=id autocomplete="off"
                prop:value=move || sig.get() on:input=move |e| sig.set(event_target_value(&e))/>
        }
    };
    view! {
        <Drawer open=open title=Signal::derive(move || if editing.get().is_some() { "Edit offsite target".to_string() } else { "Add offsite target".to_string() }) testid="target-drawer">
            <form on:submit=save data-testid="target-form">
                {move || err.get().map(|e| view! { <div class="formerr show" role="alert" data-testid="target-error"><div>{e}</div></div> })}
                <div class="frm">
                    {input("t-name", "Name", name, "Backblaze B2, EU", "text")}
                    {input("t-endpoint", "Endpoint", endpoint, "https://s3.eu-central-003.backblazeb2.com (empty = AWS)", "text")}
                    {input("t-bucket", "Bucket", bucket, "my-horcrux-backups", "text")}
                    {input("t-prefix", "Folder in the bucket", prefix, "node1 (optional)", "text")}
                    {input("t-access", "Access key", access, "", "text")}
                    {input("t-secret", "Secret key", secret, "stored encrypted, never shown again (empty when editing = keep)", "password")}
                    {input("t-limit", "Speed limit (KiB/s)", limit, "empty = no limit", "text")}
                    <super::add::RetentionFields keep_last=keep_last keep_days=keep_days lock_days=lock_days sample_mb=sample_mb/>
                    {move || editing.get().is_none().then(|| view! {
                        <label class="row" style="color:var(--text)">
                            <input type="checkbox" class="cb" data-testid="t-encrypt" prop:checked=move || encrypt.get() on:change=move |e| encrypt.set(event_target_checked(&e))/>
                            <span>"Encrypt everything on this node before it is uploaded (you get a recovery key once; without it the copies cannot be read by anybody)"</span>
                        </label>
                        {input("t-recovery", "Recovery key", recovery, "HXRK-… (only to use an already encrypted target on a node without its key)", "password")}
                    })}
                    <label class="row" style="color:var(--text)">
                        <input type="checkbox" class="cb" prop:checked=move || virt.get() on:change=move |e| virt.set(event_target_checked(&e))/>
                        <span>"Virtual-hosted style URLs (bucket.host); leave off for MinIO"</span>
                    </label>
                </div>
                <div class="row" style="justify-content:flex-end;margin-top:18px;gap:8px">
                    <button type="button" class="btn" on:click=move |_| open.set(false)>"Cancel"</button>
                    <button type="submit" class="btn pri" class:busy=move || busy.get() data-testid="target-save">
                        {move || if busy.get() { "Saving…" } else { "Save target" }}
                    </button>
                </div>
            </form>
        </Drawer>
    }
}

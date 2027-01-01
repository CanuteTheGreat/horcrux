//! /backup/snapshots: VM snapshots (with their tree), the schedules that take them, and the quotas that cap them.
//! A snapshot is a quick point to go back to on the same host; it is not a backup (it lives next to the disk).

use super::super::super::components::{
    Banner, Bar, Btn, Col, DataTable, EmptyState, MenuButton, PageHead, Seg, StatusChip, Tag,
};
use super::super::super::live::{use_live, Kind};
use super::super::super::ui::{use_ui, DialogSpec, MenuEntry, MenuItem};
use super::super::super::{clock, fmt};
use super::common::*;
use crate::api::{
    self, delete_json, fetch_json, post_json, put_json, CreateSnapshotRequest,
    RestoreSnapshotRequest, SnapshotTreeNode, VmSnapshot,
};
use leptos::*;
use serde::Deserialize;
use std::rc::Rc;

#[derive(Clone)]
struct SnapRow {
    snap: VmSnapshot,
    depth: usize,
}

fn flatten(nodes: &[SnapshotTreeNode], depth: usize, out: &mut Vec<SnapRow>) {
    for n in nodes {
        out.push(SnapRow {
            snap: n.snapshot.clone(),
            depth,
        });
        flatten(&n.children, depth + 1, out);
    }
}

fn when(secs: i64) -> String {
    clock::date_time(secs)
}

// The server's own shapes. The classic client structs for schedules and quotas do not match what
// the server reads (it wants `frequency` / `target_id`), so this page speaks the server's.
#[derive(Clone, Deserialize)]
struct Sched {
    id: String,
    vm_id: String,
    name: String,
    frequency: serde_json::Value,
    retention_count: u32,
    enabled: bool,
    include_memory: bool,
    #[serde(default)]
    next_run: i64,
}

#[derive(Clone, Deserialize)]
struct Quota {
    id: String,
    name: String,
    quota_type: String,
    target_id: String,
    max_size_bytes: u64,
    max_count: Option<u32>,
    warning_threshold_percent: u8,
    auto_cleanup_enabled: bool,
    cleanup_policy: String,
}

/// The server's rule for a snapshot name (letters, digits, '-', '_', '.'; 1-64; not starting with '-'), as a sentence.
fn snap_name_problem(n: &str) -> Option<&'static str> {
    if n.is_empty() {
        return None;
    }
    if n.len() > 64 {
        return Some("At most 64 characters.");
    }
    if n.starts_with('-') {
        return Some("A name cannot start with a dash.");
    }
    if !n
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Some("Use letters, digits, dash, underscore or dot (no spaces).");
    }
    None
}

fn hour_utc(h: u64) -> String {
    format!("{h:02}:00 UTC")
}
const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
/// The server's `frequency` in words (its times are UTC, so the words say so).
fn freq_words(f: &serde_json::Value) -> String {
    if f.as_str() == Some("hourly") {
        return "Every hour".into();
    }
    let n = |o: &serde_json::Value, k: &str| o.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
    if let Some(d) = f.get("daily") {
        return format!("Every day at {}", hour_utc(n(d, "hour")));
    }
    if let Some(d) = f.get("weekly") {
        return format!(
            "Every {} at {}",
            DAYS[(n(d, "day") % 7) as usize],
            hour_utc(n(d, "hour"))
        );
    }
    if let Some(d) = f.get("monthly") {
        return format!(
            "Day {} of every month at {}",
            n(d, "day"),
            hour_utc(n(d, "hour"))
        );
    }
    if let Some(c) = f
        .get("custom")
        .and_then(|c| c.get("cron"))
        .and_then(|c| c.as_str())
    {
        return format!("{} (UTC)", schedule_words(c));
    }
    "—".into()
}
fn quota_scope(q: &Quota, vm_name: &str) -> String {
    match q.quota_type.as_str() {
        "pervm" => format!("Snapshots of {vm_name}"),
        "perpool" => format!("Snapshots on storage {}", q.target_id),
        _ => "All snapshots on this host".into(),
    }
}
fn cleanup_label(c: &str) -> &'static str {
    match c {
        "largest_first" => "Remove the largest first",
        "least_used_first" => "Remove the least used first",
        "manual" => "Never remove: only warn",
        _ => "Remove the oldest first",
    }
}

fn snap_cols_fn() -> Vec<Col<SnapRow>> {
    vec![
        Col::new("name", "Snapshot", |r: &SnapRow| {
            let pad = format!("padding-left:{}px", r.depth * 18);
            view! { <span class="row" style=pad data-testid="snap-row">{(r.depth > 0).then_some("↳")}<b>{r.snap.name.clone()}</b><span class="muted small">{r.snap.description.clone().unwrap_or_default()}</span></span> }.into_view()
        }),
        Col::new("at", "Taken", |r: &SnapRow| {
            view! { <span>{when(r.snap.created_at)}</span> }.into_view()
        })
        .sort(|a, b| a.snap.created_at.cmp(&b.snap.created_at)),
        Col::new("size", "Holds", |r: &SnapRow| {
            view! { <span class="muted">{r.snap.size_label()}</span> }.into_view()
        })
        .sort(|a, b| a.snap.state_bytes.cmp(&b.snap.state_bytes))
        .right(),
        Col::new("mem", "", |r: &SnapRow| {
            if r.snap.memory_included {
                view! { <Tag text="With memory"/> }.into_view()
            } else {
                ().into_view()
            }
        })
        .hide_phone(),
    ]
}

#[component]
pub fn Snapshots() -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let live = use_live();
    let section = create_rw_signal("snaps");
    let vms = Signal::derive(move || {
        live.guests
            .get()
            .into_iter()
            .filter(|g| g.kind == Kind::Vm)
            .map(|g| (g.id, g.name))
            .collect::<Vec<_>>()
    });
    let vm = create_rw_signal(
        leptos_router::use_query_map()
            .get_untracked()
            .get("vm")
            .cloned()
            .unwrap_or_default(),
    );
    create_effect(move |_| {
        let v = vms.get();
        if (vm.get_untracked().is_empty() || !v.iter().any(|(i, _)| *i == vm.get_untracked()))
            && !v.is_empty()
        {
            vm.set(v[0].0.clone());
        }
    });
    let name_of = move |id: &str| {
        vms.with(|v| v.iter().find(|(i, _)| i == id).map(|(_, n)| n.clone()))
            .unwrap_or_else(|| id.to_string())
    };

    // ---- snapshots of one VM
    let snaps = create_rw_signal(Vec::<SnapRow>::new());
    let snaps_loaded = create_rw_signal(false);
    let err = create_rw_signal(None::<String>);
    let gen = horcrux_ui_base::LoadSeq::default();
    let load_snaps = Callback::new(move |_: ()| {
        let id = vm.get_untracked();
        if id.is_empty() {
            return;
        }
        let mine = gen.start();
        spawn_local(async move {
            let tree = api::get_vm_snapshot_tree(&id).await;
            let mut rows = Vec::new();
            match tree {
                Ok(t) if !t.is_empty() => flatten(&t, 0, &mut rows),
                _ => match api::get_vm_snapshots(&id).await {
                    Ok(l) => {
                        rows = l
                            .into_iter()
                            .map(|s| SnapRow { snap: s, depth: 0 })
                            .collect()
                    }
                    Err(e) => {
                        if mine.is_current() {
                            err.set(Some(e.message));
                        }
                        return;
                    }
                },
            }
            if mine.is_current() {
                err.set(None);
                snaps.set(rows);
                snaps_loaded.set(true);
            }
        });
    });
    create_effect(move |_| {
        vm.get();
        snaps_loaded.set(false);
        load_snaps.call(());
    });

    // ---- schedules and quotas
    let schedules = create_rw_signal(Vec::<Sched>::new());
    let quotas = create_rw_signal(Vec::<Quota>::new());
    let usage = create_rw_signal(std::collections::HashMap::<String, api::QuotaUsage>::new());
    let summary = create_rw_signal(None::<api::QuotaSummary>);
    let side_loaded = create_rw_signal(false);
    let load_side = Callback::new(move |_: ()| {
        spawn_local(async move {
            if let Ok(s) = fetch_json::<Vec<Sched>>("/snapshot-schedules").await {
                schedules.set(s)
            }
            if let Ok(q) = fetch_json::<Vec<Quota>>("/snapshot-quotas").await {
                for x in &q {
                    if let Ok(u) = api::get_snapshot_quota_usage(&x.id).await {
                        usage.update(|m| {
                            m.insert(x.id.clone(), u);
                        });
                    }
                }
                quotas.set(q);
            }
            if let Ok(s) = api::get_snapshot_quota_summary().await {
                summary.set(Some(s))
            }
            side_loaded.set(true);
        });
    });
    create_effect(move |_| load_side.call(()));

    // ---- create a snapshot
    let snap_open = create_rw_signal(false);
    let s_name = create_rw_signal(String::new());
    let s_desc = create_rw_signal(String::new());
    let s_mem = create_rw_signal(false);
    let s_err = create_rw_signal(None::<String>);
    let vm_running = move || {
        live.guests.get().iter().any(|g| {
            g.id == vm.get()
                && g.kind == Kind::Vm
                && g.state == super::super::super::live::GState::Running
        })
    };
    let open_snap = move || {
        s_name.set(String::new());
        s_desc.set(String::new());
        s_mem.set(false);
        s_err.set(None);
        snap_open.set(true);
    };
    let make_snap = move |ev: ev::SubmitEvent| {
        ev.prevent_default();
        let n = s_name.get_untracked().trim().to_string();
        if n.is_empty() {
            s_err.set(Some(
                "Give the snapshot a name, for example \"before-upgrade\".".into(),
            ));
            return;
        }
        if let Some(why) = snap_name_problem(&n) {
            s_err.set(Some(why.into()));
            return;
        }
        let id = vm.get_untracked();
        let req = CreateSnapshotRequest {
            name: n.clone(),
            description: non_empty(&s_desc.get_untracked()),
            include_memory: s_mem.get_untracked() && vm_running(),
        };
        spawn_local(async move {
            match api::create_vm_snapshot(&id, req).await {
                Ok(_) => {
                    ui.ok(format!("Snapshot \"{n}\" taken."));
                    snap_open.set(false);
                    if mounted.try_get_value().is_some() {
                        load_snaps.call(())
                    };
                }
                Err(e) => s_err.set(Some(format!("The snapshot was not taken: {}", e.message))),
            }
        });
    };
    let restore = move |s: VmSnapshot| {
        let id = vm.get_untracked();
        let mem = s.memory_included;
        let settings_saved = s.settings_saved;
        let sid = s.id.clone();
        // the server refuses to roll a running VM back to a disk-only snapshot
        let stop_first = vm_running() && !mem;
        ui.confirm(DialogSpec {
            title: format!("Go back to \"{}\"?", s.name),
            body: format!(
                "The VM returns to how it was on {}. Everything written to its disks since then is lost. {}{} Snapshots taken later are kept.",
                when(s.created_at),
                if settings_saved { "Its settings (CPUs, memory, hardware) go back as well." } else { "This snapshot was taken before settings were saved with snapshots: only the disks go back; CPUs, memory and hardware stay as they are now." },
                if mem { " It resumes where the snapshot was taken (memory is restored)." } else if stop_first { " This VM is running and the snapshot holds no memory, so the VM is powered off first (like pulling the plug) and stays off; start it when you are ready." } else { " It starts from a clean boot (the snapshot holds no memory)." }
            ),
            confirm: if stop_first { "Power off and go back".into() } else { "Go back".into() },
            danger: true,
            on_confirm: Callback::new(move |_| {
                let (id, sid) = (id.clone(), sid.clone());
                spawn_local(async move {
                    if stop_first {
                        if let Err(e) = api::stop_vm(&id).await {
                            ui.bad(format!("The VM could not be powered off: {} Nothing was changed.", e.message));
                            return;
                        }
                    }
                    match api::restore_vm_snapshot(&id, &sid, RestoreSnapshotRequest { restore_memory: Some(mem), restore_settings: None }).await {
                        // the server says what was really rolled back (disks only, or disks and settings)
                        Ok(o) => ui.ok(format!(
                            "{}.{}",
                            if o.summary.is_empty() { "Rolled back" } else { o.summary.as_str() },
                            o.settings_note.map(|n| format!(" {n}")).unwrap_or_default()
                        )),
                        Err(e) => ui.bad(format!("Not restored: {} The VM was not changed.", e.message)),
                    }
                    if mounted.try_get_value().is_some() { load_snaps.call(()) };
                    live.refresh();
                });
            }),
        });
    };
    let delete_snap = move |s: VmSnapshot| {
        let id = vm.get_untracked();
        let sid = s.id.clone();
        ui.confirm(DialogSpec {
            title: format!("Delete the snapshot \"{}\"?", s.name),
            body: "The point is gone and the space it holds is freed. The VM and its current disks are not changed.".into(),
            confirm: "Delete snapshot".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let (id, sid) = (id.clone(), sid.clone());
                spawn_local(async move {
                    match api::delete_vm_snapshot(&id, &sid).await {
                        Ok(()) => ui.ok("Snapshot deleted."),
                        Err(e) => ui.bad(format!("Not deleted: {}", e.message)),
                    }
                    if mounted.try_get_value().is_some() { load_snaps.call(()) };
                });
            }),
        });
    };
    let sort_s = create_rw_signal(("at", false));
    let snap_actions: Rc<dyn Fn(&SnapRow) -> View> = Rc::new(move |r: &SnapRow| {
        super::common::visible({
            let (a, b) = (r.snap.clone(), r.snap.clone());
            view! {
            <Btn sm=true icon="back" testid="snap-restore" on_click=Callback::new(move |_| restore(a.clone()))>"Go back to this"</Btn>
            <MenuButton icon_only=true icon="dots" label="More" right=true items=Callback::new(move |_| { let b = b.clone(); vec![MenuEntry::Item(MenuItem::new("Delete…", move || delete_snap(b.clone())).icon("trash").danger())] })/>
        }.into_view()
        })
    });
    let snap_rows = Signal::derive(move || snaps.get());

    // ---- schedule form
    let sch_open = create_rw_signal(false);
    let sc_name = create_rw_signal(String::new());
    let sc_kind = create_rw_signal("daily");
    let sc_hour = create_rw_signal("2".to_string());
    let sc_day = create_rw_signal("0".to_string());
    let sc_mem = create_rw_signal(false);
    let sc_on = create_rw_signal(true);
    let sc_keep = create_rw_signal("7".to_string());
    let sc_err = create_rw_signal(None::<String>);
    let sc_freq = move |hour: u64, day: u64| -> serde_json::Value {
        match sc_kind.get_untracked() {
            "hourly" => serde_json::json!("hourly"),
            "weekly" => serde_json::json!({"weekly": {"day": day, "hour": hour}}),
            "monthly" => serde_json::json!({"monthly": {"day": day.max(1), "hour": hour}}),
            _ => serde_json::json!({"daily": {"hour": hour}}),
        }
    };
    let make_schedule = move |ev: ev::SubmitEvent| {
        ev.prevent_default();
        let n = sc_name.get_untracked().trim().to_string();
        if n.is_empty() {
            sc_err.set(Some(
                "Give the schedule a name, for example \"Nightly\".".into(),
            ));
            return;
        }
        let hour = sc_hour.get_untracked().trim().parse::<u64>().unwrap_or(99);
        let day = sc_day.get_untracked().trim().parse::<u64>().unwrap_or(99);
        let kind = sc_kind.get_untracked();
        if hour > 23 {
            sc_err.set(Some("The hour is 0 to 23.".into()));
            return;
        }
        if (kind == "weekly" && day > 6) || (kind == "monthly" && !(1..=31).contains(&day)) {
            sc_err.set(Some(if kind == "weekly" {
                "Pick a day of the week.".into()
            } else {
                "The day of the month is 1 to 31.".into()
            }));
            return;
        }
        let Ok(keep) = sc_keep.get_untracked().trim().parse::<u32>() else {
            sc_err.set(Some(
                "How many snapshots to keep must be a whole number.".into(),
            ));
            return;
        };
        if keep == 0 {
            sc_err.set(Some("Keep at least one snapshot.".into()));
            return;
        }
        let body = serde_json::json!({
            "vm_id": vm.get_untracked(), "name": n, "frequency": sc_freq(hour, day),
            "retention_count": keep, "enabled": sc_on.get_untracked(),
            "include_memory": sc_mem.get_untracked(),
        });
        spawn_local(async move {
            match post_json::<serde_json::Value, _>("/snapshot-schedules", &body).await {
                Ok(_) => {
                    ui.ok("Schedule created.");
                    sch_open.set(false);
                    if mounted.try_get_value().is_some() {
                        load_side.call(())
                    };
                }
                Err(e) => sc_err.set(Some(format!("The schedule was not saved: {}", e.message))),
            }
        });
    };
    let toggle_schedule = move |s: Sched| {
        let on = !s.enabled;
        let body = serde_json::json!({
            "vm_id": s.vm_id, "name": s.name, "frequency": s.frequency,
            "retention_count": s.retention_count, "enabled": on,
            "include_memory": s.include_memory,
        });
        spawn_local(async move {
            match put_json::<serde_json::Value, _>(&format!("/snapshot-schedules/{}", s.id), &body)
                .await
            {
                Ok(_) => ui.ok(if on {
                    "Schedule turned on."
                } else {
                    "Schedule turned off."
                }),
                Err(e) => ui.bad(format!("Not changed: {}", e.message)),
            }
            if mounted.try_get_value().is_some() {
                load_side.call(())
            };
        });
    };
    let delete_schedule = move |s: Sched| {
        let id = s.id.clone();
        ui.confirm(DialogSpec {
            title: format!("Delete the schedule \"{}\"?", s.name),
            body: "No more snapshots are taken by it. Snapshots it already took stay.".into(),
            confirm: "Delete schedule".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let id = id.clone();
                spawn_local(async move {
                    match delete_json(&format!("/snapshot-schedules/{id}")).await {
                        Ok(()) => ui.ok("Schedule deleted."),
                        Err(e) => ui.bad(format!("Not deleted: {}", e.message)),
                    }
                    if mounted.try_get_value().is_some() {
                        load_side.call(())
                    };
                });
            }),
        });
    };

    // ---- quota form
    let q_open = create_rw_signal(false);
    let q_name = create_rw_signal(String::new());
    let q_scope = create_rw_signal("pervm");
    let q_pool = create_rw_signal(String::new());
    let q_gb = create_rw_signal("50".to_string());
    let q_count = create_rw_signal("10".to_string());
    let q_warn = create_rw_signal("80".to_string());
    let q_clean = create_rw_signal("oldest_first");
    let q_auto = create_rw_signal(false);
    let q_err = create_rw_signal(None::<String>);
    let make_quota = move |ev: ev::SubmitEvent| {
        ev.prevent_default();
        let n = q_name.get_untracked().trim().to_string();
        let Ok(gb) = q_gb.get_untracked().trim().parse::<f64>() else {
            q_err.set(Some("The space limit must be a number of GB.".into()));
            return;
        };
        let count = q_count.get_untracked().trim().to_string();
        let count = if count.is_empty() {
            None
        } else {
            count.parse::<u32>().ok()
        };
        let warn = q_warn.get_untracked().trim().parse::<u8>().unwrap_or(0);
        if n.is_empty() || gb <= 0.0 || !(1..=100).contains(&warn) {
            q_err.set(Some(
                "Give the quota a name, a space limit above zero and a warning level of 1 to 100 %.".into(),
            ));
            return;
        }
        let scope = q_scope.get_untracked();
        let target = match scope {
            "perpool" => q_pool.get_untracked().trim().to_string(),
            "global" => "global".to_string(),
            _ => vm.get_untracked(),
        };
        if target.is_empty() {
            q_err.set(Some("Name the storage the quota applies to.".into()));
            return;
        }
        let body = serde_json::json!({
            "name": n,
            "quota_type": match scope { "perpool" => "per_pool", "global" => "global", _ => "per_vm" },
            "target_id": target,
            "max_size_bytes": (gb * 1073741824.0) as u64,
            "max_count": count,
            "warning_threshold_percent": warn,
            "auto_cleanup_enabled": q_auto.get_untracked(),
            "cleanup_policy": q_clean.get_untracked(),
        });
        spawn_local(async move {
            match post_json::<serde_json::Value, _>("/snapshot-quotas", &body).await {
                Ok(_) => {
                    ui.ok("Quota created.");
                    q_open.set(false);
                    if mounted.try_get_value().is_some() {
                        load_side.call(())
                    };
                }
                Err(e) => q_err.set(Some(format!("The quota was not saved: {}", e.message))),
            }
        });
    };
    let delete_quota = move |q: Quota| {
        let id = q.id.clone();
        ui.confirm(DialogSpec {
            title: format!("Delete the quota \"{}\"?", q.name),
            body: "The limit stops applying. No snapshot is removed.".into(),
            confirm: "Delete quota".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let id = id.clone();
                spawn_local(async move {
                    match delete_json(&format!("/snapshot-quotas/{id}")).await {
                        Ok(()) => ui.ok("Quota deleted."),
                        Err(e) => ui.bad(format!("Not deleted: {}", e.message)),
                    }
                    if mounted.try_get_value().is_some() {
                        load_side.call(())
                    };
                });
            }),
        });
    };

    view! {
        <div class="page" data-testid="backup-snapshots">
            <PageHead title="Backups" sub="Snapshots"/>
            <BackupTabs active="/backup/snapshots"/>
            <Banner kind="info">"A snapshot is a quick way back on this host. It is kept next to the VM's disk, so it does not protect against a failed disk. Back the VM up as well."</Banner>
            <div class="row" style="margin:12px 0">
                <Seg options=vec![("snaps", "Snapshots"), ("schedules", "Schedules"), ("quotas", "Quotas")] value=section/>
                <span class="grow"></span>
            </div>

            {move || (section.get() == "snaps").then(|| view! {
                <div class="row" style="margin-bottom:10px">
                    <label for="sn-vm" class="muted">"Virtual machine"</label>
                    <select id="sn-vm" class="in" data-testid="snap-vm" on:change=move |e| vm.set(event_target_value(&e))>
                        {move || vms.get().into_iter().map(|(id, n)| { let i = id.clone(); view! { <option value=id.clone() selected=move || vm.get() == i>{format!("{n} ({id})")}</option> } }).collect_view()}
                    </select>
                    <span class="grow"></span>
                    <Btn kind="pri" icon="snap" testid="snap-new" disabled=Signal::derive(move || vm.get().is_empty()) on_click=Callback::new(move |_| open_snap())>"Take snapshot"</Btn>
                </div>
                {move || err.get().map(|e| view! { <LoadError what="The snapshots could not be loaded." detail=e/> })}
                <DataTable rows=snap_rows cols=snap_cols_fn() key=|r: &SnapRow| r.snap.id.clone() sort=sort_s actions=snap_actions.clone() testid="snap-table" label="Snapshots"
                    empty=cf(move || view! {
                        {move || if vms.get().is_empty() {
                            view! { <EmptyState icon="vm" title="No virtual machines" text="Snapshots belong to VMs. Containers have theirs on the container's own page."><a class="btn pri" href="/vms/create">"Create a VM"</a></EmptyState> }.into_view()
                        } else if snaps_loaded.get() {
                            view! { <EmptyState icon="snap" title="No snapshots of this VM" text="Take one before an upgrade or a risky change; going back takes seconds."><Btn kind="pri" on_click=Callback::new(move |_| open_snap())>"Take snapshot"</Btn></EmptyState> }.into_view()
                        } else {
                            view! { <div class="skel"><div class="sk" style="width:70%"></div></div> }.into_view()
                        }}
                    })/>
            })}

            {move || (section.get() == "schedules").then(|| view! {
                <div class="row" style="margin-bottom:10px">
                    <span class="muted">"Take a snapshot of a VM by itself, and remove the old ones."</span><span class="grow"></span>
                    <Btn kind="pri" icon="plus" testid="sched-new" on_click=Callback::new(move |_| { sc_err.set(None); sc_name.set(String::new()); sch_open.set(true) })>"Create schedule"</Btn>
                </div>
                {move || if schedules.get().is_empty() {
                    view! { <EmptyState icon="clock" title=if side_loaded.get() { "No snapshot schedules" } else { "Loading…" } text="A schedule for the selected VM, for example every night, keeps a week of snapshots without you thinking about it."/> }.into_view()
                } else {
                    view! {
                        <div class="tw"><table class="tbl cards" data-testid="sched-table"><thead><tr><th>"Schedule"</th><th>"VM"</th><th>"When"</th><th>"Keeps"</th><th>"Next run"</th><th>"On"</th><th></th></tr></thead><tbody>
                        {schedules.get().into_iter().map(|s| {
                            let (a, b) = (s.clone(), s.clone());
                            view! { <tr data-testid="sched-row">
                                <td><b>{s.name.clone()}</b></td><td>{name_of(&s.vm_id)}</td>
                                <td>{freq_words(&s.frequency)}{s.include_memory.then_some(" · with memory")}</td>
                                <td class="muted">{format!("last {}", s.retention_count)}</td>
                                <td>{if s.next_run > 0 && s.enabled { clock::date_time(s.next_run) } else { "—".into() }}</td>
                                <td><button type="button" class="toggle" class:on=s.enabled role="switch" aria-checked=s.enabled.to_string() aria-label=format!("{} enabled", s.name) on:click=move |_| toggle_schedule(a.clone())><i></i></button></td>
                                <td class="act"><span class="rowact"><Btn sm=true icon="trash" label="Delete" title="Delete" icon_only=true on_click=Callback::new(move |_| delete_schedule(b.clone()))/></span></td>
                            </tr> }
                        }).collect_view()}
                        </tbody></table></div>
                    }.into_view()
                }}
            })}

            {move || (section.get() == "quotas").then(|| view! {
                <div class="row" style="margin-bottom:10px">
                    {move || summary.get().map(|s| view! {
                        <span class="muted" data-testid="quota-summary">{format!("{} · {} healthy · {} near the limit · {} over", fmt::plural(s.total_quotas as usize, "quota"), s.healthy_quotas, s.warning_quotas, s.exceeded_quotas)}</span>
                    })}
                    <span class="grow"></span>
                    <Btn kind="pri" icon="plus" testid="quota-new" on_click=Callback::new(move |_| { q_err.set(None); q_name.set(String::new()); q_open.set(true) })>"Create quota"</Btn>
                </div>
                {move || if quotas.get().is_empty() {
                    view! { <EmptyState icon="disk" title=if side_loaded.get() { "No snapshot quotas" } else { "Loading…" } text="A quota keeps snapshots from filling the disk: a most-count, a most-space or a most-age, with what to remove when it is reached."/> }.into_view()
                } else {
                    quotas.get().into_iter().map(|q| {
                        let u = usage.with(|m| m.get(&q.id).cloned());
                        let d = q.clone();
                        let limits_line = format!("{} · up to {}{} · warn at {} % · {}{}", quota_scope(&q, &name_of(&q.target_id)), fmt::bytes(q.max_size_bytes), q.max_count.map(|c| format!(" and {}", fmt::plural(c as usize, "snapshot"))).unwrap_or_default(), q.warning_threshold_percent, cleanup_label(&q.cleanup_policy), if q.auto_cleanup_enabled { ", automatically" } else { "" });
                        let pct = u.as_ref().map(|u| u.usage_percent as f64).unwrap_or(0.0);
                        let tone = match &u { Some(u) if u.is_exceeded => "crit", Some(u) if u.is_warning => "warn", _ => "" };
                        let line = u.as_ref().map(|u| format!("{} now, {:.1} MiB", fmt::plural(u.current_count as usize, "snapshot"), u.current_size_bytes as f64 / 1048576.0)).unwrap_or_default();
                        view! {
                            <div class="card" style="margin-bottom:10px" data-testid="quota-card"><div class="card-b">
                                <div class="row"><b>{q.name.clone()}</b>
                                    {if tone == "crit" { view! { <StatusChip state="failed" label="Over the limit"/> }.into_view() } else if tone == "warn" { view! { <StatusChip state="warn" label="Near the limit"/> }.into_view() } else { view! { <StatusChip state="ok" label="Within the limit"/> }.into_view() }}
                                    <span class="grow"></span>
                                    <Btn sm=true icon="trash" label="Delete quota" title="Delete quota" icon_only=true on_click=Callback::new(move |_| delete_quota(d.clone()))/></div>
                                <div class="muted small">{limits_line}</div>
                                <Bar pct=pct tone=tone label=format!("{pct:.0} % of the quota")/>
                                <div class="muted small">{format!("{pct:.0} % used · {line}")}</div>
                            </div></div>
                        }
                    }).collect_view()
                }}
            })}

            <Drawer open=snap_open title="Take a snapshot" testid="snap-drawer">
                <form on:submit=make_snap data-testid="snap-form">
                    {move || s_err.get().map(|e| view! { <div class="formerr show" role="alert"><div>{e}</div></div> })}
                    <div class="frm">
                        <label for="sn-name">"Name"</label>
                        <input id="sn-name" class="in" placeholder="before-upgrade" data-testid="snap-name" aria-invalid=move || snap_name_problem(s_name.get().trim()).is_some().to_string() prop:value=move || s_name.get() on:input=move |e| s_name.set(event_target_value(&e))/>
                        <div class="hintt" style="color:var(--crit-text)" data-testid="snap-name-hint">{move || snap_name_problem(s_name.get().trim()).unwrap_or("")}</div>
                        <label for="sn-desc">"Note"</label>
                        <input id="sn-desc" class="in" placeholder="Optional" prop:value=move || s_desc.get() on:input=move |e| s_desc.set(event_target_value(&e))/>
                    </div>
                    <div class="row" style="margin-top:12px">
                        <button type="button" class="toggle" class:on=move || s_mem.get() && vm_running() role="switch" aria-label="Include memory" disabled=move || !vm_running() on:click=move |_| s_mem.update(|v| *v = !*v)><i></i></button>
                        <span>{move || if vm_running() { "Include memory: going back resumes exactly where it is now" } else { "Memory can only be included while the VM runs" }}</span>
                    </div>
                    <div class="muted small" style="margin-top:12px">"What happens: the VM's disk state is saved as a point you can return to. The VM keeps running."</div>
                    <div class="row" style="justify-content:flex-end;margin-top:18px;gap:8px">
                        <button type="button" class="btn" on:click=move |_| snap_open.set(false)>"Cancel"</button>
                        <button type="submit" class="btn pri" data-testid="snap-go" disabled=move || snap_name_problem(s_name.get().trim()).is_some()>"Take snapshot"</button>
                    </div>
                </form>
            </Drawer>
            <Drawer open=sch_open title="Create snapshot schedule" testid="sched-drawer">
                <form on:submit=make_schedule>
                    {move || sc_err.get().map(|e| view! { <div class="formerr show" role="alert"><div>{e}</div></div> })}
                    <div class="frm">
                        <label>"VM"</label><div><b>{move || name_of(&vm.get())}</b></div>
                        <label for="sc-name">"Name"</label>
                        <input id="sc-name" class="in" placeholder="Nightly" data-testid="sched-name" prop:value=move || sc_name.get() on:input=move |e| sc_name.set(event_target_value(&e))/>
                        <label for="sc-kind">"How often"</label>
                        <select id="sc-kind" class="in" data-testid="sched-kind" on:change=move |e| sc_kind.set(match event_target_value(&e).as_str() { "hourly" => "hourly", "weekly" => "weekly", "monthly" => "monthly", _ => "daily" })>
                            {[("hourly", "Every hour"), ("daily", "Every day"), ("weekly", "Every week"), ("monthly", "Every month")].into_iter().map(|(c, l)| view! { <option value=c selected=move || sc_kind.get() == c>{l}</option> }).collect_view()}
                        </select>
                        {move || (sc_kind.get() == "weekly").then(|| view! {
                            <label for="sc-day">"On"</label>
                            <select id="sc-day" class="in" on:change=move |e| sc_day.set(event_target_value(&e))>
                                {DAYS.iter().enumerate().map(|(i, d)| view! { <option value=i.to_string() selected=move || sc_day.get() == i.to_string()>{*d}</option> }).collect_view()}
                            </select>
                        })}
                        {move || (sc_kind.get() == "monthly").then(|| view! {
                            <label for="sc-mday">"On day"</label>
                            <input id="sc-mday" class="in" type="number" min="1" max="31" style="width:90px" prop:value=move || sc_day.get() on:input=move |e| sc_day.set(event_target_value(&e))/>
                        })}
                        {move || (sc_kind.get() != "hourly").then(|| view! {
                            <label for="sc-hour">"At (hour, UTC)"</label>
                            <input id="sc-hour" class="in" type="number" min="0" max="23" style="width:90px" data-testid="sched-hour" prop:value=move || sc_hour.get() on:input=move |e| sc_hour.set(event_target_value(&e))/>
                        })}
                        <label for="sc-keep">"Keep the last"</label>
                        <div class="row"><input id="sc-keep" class="in" type="number" min="1" style="width:90px" data-testid="sched-keep" prop:value=move || sc_keep.get() on:input=move |e| sc_keep.set(event_target_value(&e))/><span>"snapshots; older ones are removed"</span></div>
                    </div>
                    <div class="row" style="margin-top:12px"><button type="button" class="toggle" class:on=move || sc_mem.get() role="switch" aria-label="Include memory" on:click=move |_| sc_mem.update(|v| *v = !*v)><i></i></button><span>"Include memory of a running VM"</span></div>
                    <div class="row" style="margin-top:8px"><button type="button" class="toggle" class:on=move || sc_on.get() role="switch" aria-label="Enabled" on:click=move |_| sc_on.update(|v| *v = !*v)><i></i></button><span>"On: starts at the next time above"</span></div>
                    <div class="row" style="justify-content:flex-end;margin-top:18px;gap:8px">
                        <button type="button" class="btn" on:click=move |_| sch_open.set(false)>"Cancel"</button>
                        <button type="submit" class="btn pri" data-testid="sched-save">"Create schedule"</button>
                    </div>
                </form>
            </Drawer>
            <Drawer open=q_open title="Create snapshot quota" testid="quota-drawer">
                <form on:submit=make_quota>
                    {move || q_err.get().map(|e| view! { <div class="formerr show" role="alert"><div>{e}</div></div> })}
                    <div class="frm">
                        <label for="q-name">"Name"</label>
                        <input id="q-name" class="in" placeholder="Default quota" data-testid="quota-name" prop:value=move || q_name.get() on:input=move |e| q_name.set(event_target_value(&e))/>
                        <label for="q-scope">"Applies to"</label>
                        <select id="q-scope" class="in" on:change=move |e| q_scope.set(match event_target_value(&e).as_str() { "perpool" => "perpool", "global" => "global", _ => "pervm" })>
                            <option value="pervm" selected=move || q_scope.get() == "pervm">{move || format!("Snapshots of {}", name_of(&vm.get()))}</option>
                            <option value="perpool" selected=move || q_scope.get() == "perpool">"Snapshots on one storage"</option>
                            <option value="global" selected=move || q_scope.get() == "global">"All snapshots on this host"</option>
                        </select>
                        {move || (q_scope.get() == "perpool").then(|| view! {
                            <label for="q-pool">"Storage"</label>
                            <input id="q-pool" class="in" placeholder="Name of the storage" prop:value=move || q_pool.get() on:input=move |e| q_pool.set(event_target_value(&e))/>
                        })}
                        <label for="q-gb">"Most space (GB)"</label>
                        <input id="q-gb" class="in" type="number" min="1" data-testid="quota-limit" prop:value=move || q_gb.get() on:input=move |e| q_gb.set(event_target_value(&e))/>
                        <label for="q-count">"Most snapshots"</label>
                        <input id="q-count" class="in" type="number" min="1" placeholder="No limit" prop:value=move || q_count.get() on:input=move |e| q_count.set(event_target_value(&e))/>
                        <label for="q-warn">"Warn at (%)"</label>
                        <input id="q-warn" class="in" type="number" min="1" max="100" prop:value=move || q_warn.get() on:input=move |e| q_warn.set(event_target_value(&e))/>
                        <label for="q-clean">"When it is full"</label>
                        <select id="q-clean" class="in" on:change=move |e| q_clean.set(match event_target_value(&e).as_str() { "largest_first" => "largest_first", "least_used_first" => "least_used_first", "manual" => "manual", _ => "oldest_first" })>
                            <option value="oldest_first" selected=move || q_clean.get() == "oldest_first">"Remove the oldest first"</option>
                            <option value="largest_first" selected=move || q_clean.get() == "largest_first">"Remove the largest first"</option>
                            <option value="least_used_first" selected=move || q_clean.get() == "least_used_first">"Remove the least used first"</option>
                            <option value="manual" selected=move || q_clean.get() == "manual">"Only warn, remove nothing"</option>
                        </select>
                    </div>
                    <div class="row" style="margin-top:12px"><button type="button" class="toggle" class:on=move || q_auto.get() role="switch" aria-label="Clean up by itself" on:click=move |_| q_auto.update(|v| *v = !*v)><i></i></button><span>"Remove snapshots by itself when the limit is reached"</span></div>
                    <div class="row" style="justify-content:flex-end;margin-top:18px;gap:8px">
                        <button type="button" class="btn" on:click=move |_| q_open.set(false)>"Cancel"</button>
                        <button type="submit" class="btn pri" data-testid="quota-save">"Create quota"</button>
                    </div>
                </form>
            </Drawer>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_words_follow_the_servers_frequency() {
        let j = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
        assert_eq!(freq_words(&j("\"hourly\"")), "Every hour");
        assert_eq!(
            freq_words(&j(r#"{"daily":{"hour":2}}"#)),
            "Every day at 02:00 UTC"
        );
        assert_eq!(
            freq_words(&j(r#"{"weekly":{"day":0,"hour":3}}"#)),
            "Every Sunday at 03:00 UTC"
        );
        assert_eq!(
            freq_words(&j(r#"{"monthly":{"day":1,"hour":4}}"#)),
            "Day 1 of every month at 04:00 UTC"
        );
    }

    #[test]
    fn snapshot_names_follow_the_servers_rule() {
        assert_eq!(snap_name_problem("before-upgrade_1.0"), None);
        assert_eq!(snap_name_problem(""), None);
        assert!(snap_name_problem("bad name!").is_some());
        assert!(snap_name_problem("-x").is_some());
        assert!(snap_name_problem(&"a".repeat(65)).is_some());
    }

    #[test]
    fn quota_scope_and_cleanup_words() {
        let q: Quota = serde_json::from_str(r#"{"id":"1","name":"n","quota_type":"pervm","target_id":"g03","max_size_bytes":1,"max_count":null,"warning_threshold_percent":80,"auto_cleanup_enabled":false,"cleanup_policy":"largest_first"}"#).unwrap();
        assert_eq!(quota_scope(&q, "db-primary"), "Snapshots of db-primary");
        assert_eq!(cleanup_label(&q.cleanup_policy), "Remove the largest first");
    }
}

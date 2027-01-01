//! Storage > Pools (`/storage`, `/storage/content`): every pool with its fill, one pool opened beside the list with its
//! volumes and contents, and "Create storage" that works with a type chosen and one or two fields filled.
//! Figures are the node's (`GET /storage/pools`, sizes in whole GB as the node reports them).

use super::super::super::components::{
    Banner, Bar, Btn, Col, DataTable, EmptyState, ErrorState, LinkBtn, Skeleton, SortState,
    StatusChip, Toggle,
};
use super::super::super::live::use_live;
use super::super::super::ui::{use_ui, DialogSpec};
use super::super::super::{clock, fmt, links};
use super::common::{err_text, picked_file, FormError, Modal, StorageHead};
use crate::api::{self, ContentItem, ContentTypeInfo, PoolVolume, StoragePoolInfo};
use leptos::*;
use leptos_router::use_query_map;
use std::cmp::Ordering;
use std::rc::Rc;

/// Pool types the dialog offers: (API type, label, one line, Some(reason) when it cannot be added from here).
pub const POOL_TYPES: [(&str, &str, &str, Option<&str>); 11] = [
    ("Directory", "Directory", "A folder on this host", None),
    ("Nfs", "NFS share", "A share on another machine", None),
    ("Zfs", "ZFS", "A pool or dataset on this host", None),
    ("Lvm", "LVM", "A volume group on this host", None),
    ("Iscsi", "iSCSI", "A target on the network", None),
    ("Ceph", "Ceph RBD", "A pool of a Ceph cluster", None),
    ("CephFs", "CephFS", "A mounted CephFS folder", None),
    ("BtrFs", "BtrFS", "A mounted Btrfs folder", None),
    (
        "Cifs",
        "SMB / CIFS",
        "A Windows share",
        Some("Horcrux does not keep SMB shares mounted yet. Mount it on the host and add it as a Directory."),
    ),
    (
        "GlusterFs",
        "GlusterFS",
        "A Gluster volume",
        Some("Horcrux does not keep GlusterFS volumes mounted yet. Mount it on the host and add it as a Directory."),
    ),
    (
        "S3",
        "S3",
        "Object storage",
        Some("S3 holds backups, not VM disks. Add it under Backups."),
    ),
];

/// The inputs the dialog shows for a type: label and example of the first, and of the second when there is one.
pub fn pool_fields(
    kind: &str,
) -> (
    (&'static str, &'static str),
    Option<(&'static str, &'static str)>,
) {
    match kind {
        "Zfs" => (("ZFS pool or dataset", "tank/vms"), None),
        "Lvm" => (("Volume group", "vg0"), None),
        "Ceph" => (("Ceph pool", "rbd"), None),
        "Nfs" => (
            ("NFS server", "nas.example.lan"),
            Some(("Export", "/export/vms")),
        ),
        "Iscsi" => (
            ("Portal (host:port)", "10.0.0.5:3260"),
            Some(("Target IQN", "iqn.2024-01.lan.example:vms")),
        ),
        "CephFs" => (("Mounted CephFS folder", "/mnt/cephfs/vms"), None),
        "BtrFs" => (("Btrfs folder", "/mnt/btrfs/vms"), None),
        _ => (("Folder", "/var/lib/horcrux/images"), None),
    }
}

/// The API's `path` for a pool from the dialog's inputs.
pub fn compose_pool_path(kind: &str, a: &str, b: &str) -> Result<String, String> {
    let (a, b) = (a.trim(), b.trim());
    let ((label_a, _), second) = pool_fields(kind);
    if a.is_empty() {
        return Err(format!("{label_a} is required"));
    }
    if let Some((label_b, _)) = second {
        if b.is_empty() {
            return Err(format!("{label_b} is required"));
        }
    }
    match kind {
        "Nfs" => Ok(format!("{a}:/{}", b.trim_start_matches('/'))),
        "Iscsi" => Ok(format!("iscsi://{a}/{b}")),
        "Directory" | "CephFs" | "BtrFs" if !a.starts_with('/') => Err(format!(
            "{label_a} must be an absolute path (it starts with /)"
        )),
        _ => Ok(a.to_string()),
    }
}

/// A pool path for display: a password in `scheme://user:password@host` is never shown.
pub fn display_path(p: &str) -> String {
    if let Some((scheme, rest)) = p.split_once("://") {
        if let Some((cred, host)) = rest.split_once('@') {
            if let Some((user, _)) = cred.split_once(':') {
                return format!("{scheme}://{user}:***@{host}");
            }
        }
    }
    p.to_string()
}

pub fn type_label(t: &str) -> String {
    POOL_TYPES
        .iter()
        .find(|x| x.0.eq_ignore_ascii_case(t))
        .map(|x| x.1.to_string())
        .unwrap_or_else(|| t.to_string())
}

fn pct(p: &StoragePoolInfo) -> f64 {
    fmt::share(p.used_bytes, p.total_bytes)
}

/// (chip state, word, bar tone) for a pool: what the numbers say, nothing the node did not tell.
pub fn pool_state(p: &StoragePoolInfo) -> (&'static str, &'static str, &'static str) {
    if p.status == "disabled" {
        return ("stopped", "Disabled", "");
    }
    if p.total_bytes == 0 {
        return ("ok", "Active", "");
    }
    let v = pct(p);
    if v >= 95.0 {
        ("failed", "Almost full", "crit")
    } else if v >= 85.0 {
        ("warn", "Filling up", "warn")
    } else {
        ("ok", "Active", "")
    }
}

fn by_used(a: &StoragePoolInfo, b: &StoragePoolInfo) -> Ordering {
    pct(a).partial_cmp(&pct(b)).unwrap_or(Ordering::Equal)
}
fn by_free(a: &StoragePoolInfo, b: &StoragePoolInfo) -> Ordering {
    a.available_bytes.cmp(&b.available_bytes)
}
fn by_name(a: &StoragePoolInfo, b: &StoragePoolInfo) -> Ordering {
    a.name.to_lowercase().cmp(&b.name.to_lowercase())
}
fn by_type(a: &StoragePoolInfo, b: &StoragePoolInfo) -> Ordering {
    a.pool_type.cmp(&b.pool_type)
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

#[component]
pub fn PoolsPage() -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let tick = create_rw_signal(0u32);
    let pools = create_local_resource(
        move || tick.get(),
        |_| async { api::get_storage_pools().await },
    );
    let q = use_query_map();
    let want = Memo::new(move |_| q.with(|m| m.get("pool").cloned()));
    let adding = create_rw_signal(false);
    let sort: RwSignal<SortState> = create_rw_signal(("used", false));
    let reload = Callback::new(move |_| {
        tick.update(|t| *t += 1);
        live.refresh();
    });

    let list = Signal::derive(move || pools.get().and_then(|r| r.ok()).unwrap_or_default());
    let chosen = Signal::derive(move || {
        let l = list.get();
        let w = want.get();
        w.and_then(|w| l.iter().find(|p| p.id == w || p.name == w).cloned())
            .or_else(|| l.first().cloned())
    });
    let sub = Signal::derive(move || {
        let l = list.get();
        if l.is_empty() {
            return String::new();
        }
        let (total, _, free) = api::storage_totals(&l);
        format!(
            "{} · {} free of {}",
            fmt::plural(l.len(), "pool"),
            fmt::bytes(free),
            fmt::bytes(total)
        )
    });

    let cols = move || -> Vec<Col<StoragePoolInfo>> {
        vec![
            Col::new("name", "Pool", |p: &StoragePoolInfo| {
                let href = format!("/storage?pool={}", enc(&p.id));
                view! { <a class="nm" href=href data-testid="pool-row"><b>{p.name.clone()}</b></a> }
                    .into_view()
            })
            .sort(by_name),
            Col::new("type", "Type", |p: &StoragePoolInfo| {
                view! { <span class="muted">{type_label(&p.pool_type)}</span> }.into_view()
            })
            .sort(by_type)
            .hide_phone(),
            Col::new("used", "Used", |p: &StoragePoolInfo| {
                let (_, _, tone) = pool_state(p);
                let v = pct(p);
                view! {
                    <span class="row" style="gap:8px;min-width:150px">
                        <Bar pct=v tone=tone label=format!("{:.0} % used", v) style="width:90px"/>
                        <span data-testid="pool-used-pct">{format!("{v:.0} %")}</span>
                    </span>
                }
                .into_view()
            })
            .sort(by_used),
            Col::new("free", "Free", |p: &StoragePoolInfo| {
                view! { <span data-testid="pool-free">{fmt::bytes(p.available_bytes)}</span> }
                    .into_view()
            })
            .sort(by_free)
            .right()
            .hide_phone(),
            Col::new("state", "State", |p: &StoragePoolInfo| {
                let (s, w, _) = pool_state(p);
                view! { <StatusChip state=s label=w/> }.into_view()
            }),
        ]
    };

    let row_actions: Rc<dyn Fn(&StoragePoolInfo) -> View> = Rc::new(move |p: &StoragePoolInfo| {
        let href = format!("/storage?pool={}&tab=contents", enc(&p.id));
        view! { <a class="btn sm ghost" href=href>"Open"</a> }.into_view()
    });

    let warn_banner = move || {
        let l = list.get();
        let full: Vec<_> = l
            .iter()
            .filter(|p| p.status != "disabled" && p.total_bytes > 0 && pct(p) >= 85.0)
            .cloned()
            .collect();
        (!full.is_empty()).then(|| {
            let crit = full.iter().any(|p| pct(p) >= 95.0);
            let first = full[0].clone();
            view! {
                <Banner kind=if crit { "crit" } else { "warn" }>
                    <b>{full.iter().map(|p| format!("{} is {:.0} % full", p.name, pct(p))).collect::<Vec<_>>().join(" · ")}</b>
                    " Free space by deleting what you no longer need under Contents, or grow what the pool sits on. "
                    <a class="btn sm" href=format!("/storage?pool={}&tab=contents", enc(&first.id))>"Look at it"</a>
                </Banner>
            }
        })
    };

    let new_pool = move |_| adding.set(true);
    view! {
        <div class="page" data-testid="storage-page">
            <StorageHead sub=sub>
                <Btn kind="pri" icon="plus" testid="storage-create" on_click=Callback::new(new_pool)>"Create storage"</Btn>
            </StorageHead>
            {warn_banner}
            {move || match pools.get() {
                None => view! { <Skeleton lines=5/> }.into_view(),
                Some(Err(e)) => {
                    let (what, next) = match e.unavailable() {
                        Some(u) => (u.what, u.todo),
                        None => ("The node did not return its storage list.".to_string(), "Try again; if it keeps failing, look at the node's health page.".to_string()),
                    };
                    view! {
                        <ErrorState title="Storage could not be read" what=what next=next detail=e.message.clone()>
                            <Btn kind="pri" on_click=Callback::new(move |_| reload.call(()))>"Try again"</Btn>
                        </ErrorState>
                    }.into_view()
                }
                Some(Ok(l)) if l.is_empty() => view! {
                    <EmptyState icon="db" title="No storage yet" text="Guests keep their disks, ISOs and backups on storage. A folder on this host is enough to start.">
                        <Btn kind="pri" icon="plus" on_click=Callback::new(new_pool)>"Create storage"</Btn>
                    </EmptyState>
                }.into_view(),
                Some(Ok(_)) => view! {
                    <div class="split" style="grid-template-columns:minmax(0,1fr) 420px">
                        <div class="card">
                            <DataTable rows=list cols=cols() key=|p: &StoragePoolInfo| p.id.clone() sort=sort
                                actions=row_actions.clone() testid="pools-table" label="Storage pools"/>
                        </div>
                        {move || chosen.get().map(|p| view! { <PoolSummary pool=p reload=reload/> })}
                    </div>
                    {move || chosen.get().map(|p| view! { <PoolBody pool=p/> })}
                }.into_view(),
            }}
            {move || adding.get().then(|| view! {
                <AddStorage on_close=Callback::new(move |_| adding.set(false))
                    on_done=Callback::new(move |id: String| {
                        adding.set(false);
                        reload.call(());
                        links::go(&format!("/storage?pool={}", enc(&id)));
                        ui.ok("Storage added");
                    })/>
            })}
        </div>
    }
}

/// The selected pool: its numbers, and rename / disable / remove.
#[component]
fn PoolSummary(pool: StoragePoolInfo, reload: Callback<()>) -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let editing = create_rw_signal(false);
    let (state, word, tone) = pool_state(&pool);
    let v = pct(&pool);
    let p2 = pool.clone();
    let remove = {
        let p = pool.clone();
        move || {
            let (id, name) = (p.id.clone(), p.name.clone());
            ui.confirm(DialogSpec {
                title: format!("Remove storage {name}?"),
                body: "Its files stay where they are on disk. Horcrux stops using it, so VM disks, ISOs and backups on it can no longer be used from Horcrux until you add it again.".into(),
                confirm: "Remove storage".into(),
                danger: true,
                on_confirm: Callback::new(move |_| {
                    let (id, name) = (id.clone(), name.clone());
                    spawn_local(async move {
                        match api::delete_storage_pool(&id).await {
                            Ok(()) => { ui.ok(format!("{name} removed")); links::go("/storage"); }
                            Err(e) => ui.bad(format!("{name} was not removed: {}", err_text(&e))),
                        }
                        if mounted.try_get_value().is_some() { reload.call(()) };
                    });
                }),
            });
        }
    };
    let toggle = {
        let p = pool.clone();
        move || {
            let (id, name, en) = (p.id.clone(), p.name.clone(), p.status == "disabled");
            spawn_local(async move {
                match api::update_storage_pool(&id, &name, en).await {
                    Ok(_) => ui.ok(format!(
                        "{name} {}",
                        if en { "enabled" } else { "disabled" }
                    )),
                    Err(e) => ui.bad(err_text(&e)),
                }
                if mounted.try_get_value().is_some() {
                    reload.call(())
                };
            });
        }
    };
    let disabled = pool.status == "disabled";
    view! {
        <section class="card" data-testid="pool-summary">
            <div class="card-h">
                <b data-testid="pool-name">{pool.name.clone()}</b>
                <StatusChip state=state label=word/>
                <span class="grow"></span>
                <Btn sm=true icon="pen" label="Rename" testid="pool-rename" on_click=Callback::new(move |_| editing.set(true))/>
                <Btn sm=true icon="power" label={if disabled { "Enable" } else { "Disable" }} testid="pool-toggle" on_click=Callback::new(move |_| toggle())/>
                <Btn sm=true kind="danger" icon="trash" label="Remove" testid="pool-remove" on_click=Callback::new(move |_| remove())/>
            </div>
            <div class="card-b">
                <div class="row" style="gap:10px;margin-bottom:10px">
                    <Bar pct=v tone=tone label=format!("{:.0} % used", v) style="flex:1"/>
                    <b data-testid="pool-summary-pct">{format!("{v:.0} %")}</b>
                </div>
                <div class="kv">
                    <div class="k">"Type"</div><div>{type_label(&pool.pool_type)}</div>
                    <div class="k">"Size"</div><div data-testid="pool-size">{fmt::bytes(pool.total_bytes)}</div>
                    <div class="k">"Used"</div><div data-testid="pool-used">{fmt::bytes(pool.used_bytes)}</div>
                    <div class="k">"Free"</div><div data-testid="pool-free-detail">{fmt::bytes(pool.available_bytes)}</div>
                    {pool.path.clone().map(|p| view! { <div class="k">"Location"</div><div class="mono trunc" title=display_path(&p)>{display_path(&p)}</div> })}
                    {pool.backing.clone().map(|b| view! { <div class="k">"Space comes from"</div><div class="mono trunc">{b}</div> })}
                </div>
            </div>
            {move || editing.get().then(|| view! { <EditPool pool=p2.clone() on_close=Callback::new(move |_| editing.set(false)) reload=reload/> })}
        </section>
    }
}

#[component]
fn EditPool(pool: StoragePoolInfo, on_close: Callback<()>, reload: Callback<()>) -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let name = create_rw_signal(pool.name.clone());
    let enabled = create_rw_signal(pool.status != "disabled");
    let err = create_rw_signal(None::<String>);
    let busy = create_rw_signal(false);
    let id = pool.id.clone();
    let save = move |_| {
        let (id, n, en) = (id.clone(), name.get_untracked(), enabled.get_untracked());
        if n.trim().is_empty() {
            err.set(Some("The name cannot be empty".into()));
            return;
        }
        busy.set(true);
        spawn_local(async move {
            match api::update_storage_pool(&id, n.trim(), en).await {
                Ok(_) => {
                    ui.ok("Saved");
                    if mounted.try_get_value().is_some() {
                        on_close.call(());
                        reload.call(());
                    }
                }
                Err(e) => err.set(Some(err_text(&e))),
            }
            busy.set(false);
        });
    };
    view! {
        <Modal title="Rename or disable storage" on_close=on_close testid="pool-edit">
            <FormError error=err/>
            <div class="frm" style="margin-top:10px">
                <label for="pe-name">"Name"</label>
                <input id="pe-name" class="in full" data-testid="pool-edit-name" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                <label>"In use"</label>
                <div class="row"><Toggle on=enabled label="In use"/><span class="muted">{move || if enabled.get() { "Guests can use it" } else { "Hidden from guests; nothing is deleted" }}</span></div>
            </div>
            <div class="ft">
                <button class="btn" type="button" on:click=move |_| on_close.call(())>"Cancel"</button>
                <button class="btn pri" type="button" data-testid="pool-edit-save" disabled=move || busy.get() on:click=save.clone()>"Save"</button>
            </div>
        </Modal>
    }
}

/// Volumes and contents of the selected pool.
#[component]
fn PoolBody(pool: StoragePoolInfo) -> impl IntoView {
    let q = use_query_map();
    let here = leptos_router::use_location().pathname;
    let tab = Memo::new(move |_| {
        q.with(|m| m.get("tab").cloned()).unwrap_or_else(|| {
            if here.get_untracked() == "/storage/volumes" {
                "volumes".into()
            } else {
                "contents".into()
            }
        })
    });
    let id = pool.id.clone();
    let tab_link = move |t: &'static str, label: &'static str| {
        let href = format!("/storage?pool={}&tab={t}", enc(&id));
        view! { <a class="tab" role="tab" class:act=move || tab.get() == t href=href>{label}</a> }
    };
    let id2 = pool.id.clone();
    let id3 = pool.id.clone();
    view! {
        <section class="card" style="margin-top:14px" data-testid="pool-body">
            <nav class="tabs" role="tablist" style="padding:0 12px">
                {tab_link("contents", "Contents")}
                {tab_link("volumes", "Volumes")}
            </nav>
            <div class="card-b">
                {move || if tab.get() == "volumes" {
                    view! { <Volumes pool=id2.clone()/> }.into_view()
                } else {
                    view! { <Contents pool=id3.clone()/> }.into_view()
                }}
            </div>
        </section>
    }
}

fn vol_by_name(a: &PoolVolume, b: &PoolVolume) -> Ordering {
    a.name.cmp(&b.name)
}
fn vol_by_size(a: &PoolVolume, b: &PoolVolume) -> Ordering {
    a.size_bytes.cmp(&b.size_bytes)
}
fn vol_by_alloc(a: &PoolVolume, b: &PoolVolume) -> Ordering {
    a.allocated_bytes.cmp(&b.allocated_bytes)
}

#[component]
fn Volumes(pool: String) -> impl IntoView {
    let ui = use_ui();
    let tick = create_rw_signal(0u32);
    let pid = store_value(pool);
    let vols = create_local_resource(
        move || (pid.get_value(), tick.get()),
        |(p, _)| async move { api::list_pool_volumes(&p).await },
    );
    let name = create_rw_signal(String::new());
    let size = create_rw_signal(10u64);
    let busy = create_rw_signal(false);
    let sort: RwSignal<SortState> = create_rw_signal(("size", false));
    let growing = create_rw_signal(None::<PoolVolume>);
    let rows = Signal::derive(move || vols.get().and_then(|r| r.ok()).unwrap_or_default());

    let create = move |_| {
        let n = name.get_untracked().trim().to_string();
        if n.is_empty() {
            ui.bad("Give the volume a name first");
            return;
        }
        let gb = size.get_untracked();
        busy.set(true);
        spawn_local(async move {
            match api::create_pool_volume(
                &horcrux_ui_base::while_mounted!(pid.try_get_value()),
                &n,
                gb,
            )
            .await
            {
                Ok(v) => {
                    ui.ok(format!(
                        "Volume {} created ({})",
                        v.name,
                        fmt::bytes(v.size_bytes)
                    ));
                    name.set(String::new());
                }
                Err(e) => ui.bad(err_text(&e)),
            }
            busy.set(false);
            tick.update(|t| *t += 1);
        });
    };
    let cols = move || -> Vec<Col<PoolVolume>> {
        vec![
            Col::new("name", "Volume", |v: &PoolVolume| {
                view! { <b>{v.name.clone()}</b> }.into_view()
            })
            .sort(vol_by_name),
            Col::new("format", "Format", |v: &PoolVolume| {
                view! { <span class="muted">{v.format.clone()}</span> }.into_view()
            })
            .hide_phone(),
            Col::new("size", "Size", |v: &PoolVolume| {
                fmt::bytes(v.size_bytes).into_view()
            })
            .sort(vol_by_size)
            .right(),
            Col::new("alloc", "Allocated", |v: &PoolVolume| {
                fmt::bytes(v.allocated_bytes).into_view()
            })
            .sort(vol_by_alloc)
            .right()
            .hide_phone(),
            Col::new("path", "Path", |v: &PoolVolume| {
                view! { <span class="mono faint trunc">{v.path.clone()}</span> }.into_view()
            })
            .hide_phone(),
        ]
    };
    let actions: Rc<dyn Fn(&PoolVolume) -> View> = Rc::new(move |v: &PoolVolume| {
        let (g, d) = (v.clone(), v.clone());
        view! {
            <button class="btn sm ghost" type="button" data-testid="volume-grow" on:click=move |_| growing.set(Some(g.clone()))>"Grow"</button>
            <button class="btn sm ghost danger" type="button" data-testid="volume-delete" on:click=move |_| {
                let n = d.name.clone();
                ui.confirm(DialogSpec {
                    title: format!("Delete volume {n}?"),
                    body: "The disk file is deleted from the storage and cannot be brought back. A VM that still uses it will not start.".into(),
                    confirm: "Delete volume".into(),
                    danger: true,
                    on_confirm: Callback::new(move |_| {
                        let n = n.clone();
                        spawn_local(async move {
                            match api::delete_pool_volume(&horcrux_ui_base::while_mounted!(pid.try_get_value()), &n).await {
                                Ok(()) => ui.ok(format!("{n} deleted")),
                                Err(e) => ui.bad(err_text(&e)),
                            }
                            tick.update(|t| *t += 1);
                        });
                    }),
                });
            }>"Delete"</button>
        }.into_view()
    });
    view! {
        <div data-testid="volumes">
            <div class="toolbar">
                <input class="in" placeholder="New volume name" aria-label="New volume name" data-testid="volume-name"
                    prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                <input class="in" type="number" min="1" style="width:86px" aria-label="Size in GB" data-testid="volume-size"
                    prop:value=move || size.get().to_string() on:input=move |e| size.set(event_target_value(&e).parse().unwrap_or(1))/>
                <span class="muted">"GB"</span>
                <Btn kind="pri" sm=true testid="volume-create" disabled=busy on_click=Callback::new(create)>"Create volume"</Btn>
                <span class="grow"></span>
                <span class="faint">"An empty qcow2 disk image on this storage."</span>
            </div>
            {move || match vols.get() {
                None => view! { <Skeleton lines=3/> }.into_view(),
                Some(Err(e)) => view! {
                    <ErrorState title="Volumes could not be listed" what=err_text(&e)
                        next="Volumes are disk images; storage types that hold none (for example ISO-only folders) answer this way.">
                        <Btn on_click=Callback::new(move |_| tick.update(|t| *t += 1))>"Try again"</Btn>
                    </ErrorState>
                }.into_view(),
                Some(Ok(l)) if l.is_empty() => view! {
                    <p class="muted" data-testid="volumes-empty">"No volumes on this storage yet. Create one above, or add a disk to a guest and pick this storage."</p>
                }.into_view(),
                Some(Ok(_)) => view! {
                    <DataTable rows=rows cols=cols() key=|v: &PoolVolume| v.name.clone() sort=sort actions=actions.clone() testid="volumes-table" label="Volumes"/>
                }.into_view(),
            }}
            {move || growing.get().map(|v| view! { <GrowVolume vol=v pool=pid.get_value() on_close=Callback::new(move |_| growing.set(None)) done=Callback::new(move |_| { growing.set(None); tick.update(|t| *t += 1) })/> })}
        </div>
    }
}

#[component]
fn GrowVolume(
    vol: PoolVolume,
    pool: String,
    on_close: Callback<()>,
    done: Callback<()>,
) -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let cur_gb = vol.size_bytes.div_ceil(1024 * 1024 * 1024);
    let to = create_rw_signal(cur_gb + 1);
    let err = create_rw_signal(None::<String>);
    let name = vol.name.clone();
    let n2 = name.clone();
    let go = move |_| {
        let gb = to.get_untracked();
        if gb <= cur_gb {
            err.set(Some(format!(
                "A volume can only grow. It is {cur_gb} GB now; enter a larger size."
            )));
            return;
        }
        let (p, n) = (pool.clone(), n2.clone());
        spawn_local(async move {
            match api::resize_pool_volume(&p, &n, gb).await {
                Ok(v) => {
                    ui.ok(format!("{n} is now {}", fmt::bytes(v.size_bytes)));
                    if mounted.try_get_value().is_some() {
                        done.call(())
                    };
                }
                Err(e) => err.set(Some(err_text(&e))),
            }
        });
    };
    view! {
        <Modal title=format!("Grow {name}") on_close=on_close testid="volume-grow-dialog">
            <p class="muted">{format!("It is {} now. Growing is permanent; the guest must then grow its own partition and filesystem.", fmt::bytes(vol.size_bytes))}</p>
            <FormError error=err/>
            <div class="frm" style="margin-top:10px">
                <label for="gv-size">"New size (GB)"</label>
                <input id="gv-size" class="in" type="number" data-testid="volume-grow-size" prop:value=move || to.get().to_string()
                    on:input=move |e| to.set(event_target_value(&e).parse().unwrap_or(0))/>
            </div>
            <div class="ft">
                <button class="btn" type="button" on:click=move |_| on_close.call(())>"Cancel"</button>
                <button class="btn pri" type="button" data-testid="volume-grow-confirm" on:click=go.clone()>"Grow"</button>
            </div>
        </Modal>
    }
}

fn item_by_name(a: &ContentItem, b: &ContentItem) -> Ordering {
    a.name.to_lowercase().cmp(&b.name.to_lowercase())
}
fn item_by_size(a: &ContentItem, b: &ContentItem) -> Ordering {
    a.size.cmp(&b.size)
}
fn item_by_mod(a: &ContentItem, b: &ContentItem) -> Ordering {
    a.modified.cmp(&b.modified)
}

#[component]
fn Contents(pool: String) -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let q = use_query_map();
    let tick = create_rw_signal(0u32);
    let pid = store_value(pool);
    let types = create_local_resource(|| (), |_| async { api::get_content_types().await });
    let ctype = create_rw_signal(String::new());
    create_effect(move |_| {
        if ctype.get_untracked().is_empty() {
            if let Some(Ok(t)) = types.get() {
                let want = q.with_untracked(|m| m.get("content").cloned());
                let pick = want
                    .filter(|w| t.iter().any(|x| &x.id == w))
                    .or_else(|| t.iter().find(|x| x.id == "iso").map(|x| x.id.clone()))
                    .or_else(|| t.first().map(|x| x.id.clone()));
                if let Some(p) = pick {
                    ctype.set(p);
                }
            }
        }
    });
    let items = create_local_resource(
        move || (pid.get_value(), ctype.get(), tick.get()),
        |(p, c, _)| async move {
            if c.is_empty() {
                Ok(Vec::new())
            } else {
                api::list_pool_content(&p, &c).await
            }
        },
    );
    let rows = Signal::derive(move || items.get().and_then(|r| r.ok()).unwrap_or_default());
    let sort: RwSignal<SortState> = create_rw_signal(("name", true));
    let file = create_node_ref::<html::Input>();
    let busy = create_rw_signal(None::<String>);
    let info = move || {
        types
            .get()
            .and_then(|r| r.ok())
            .and_then(|t| t.into_iter().find(|x| x.id == ctype.get()))
    };
    let upload = move |_| {
        let Some(f) = picked_file(&file) else {
            ui.bad("Choose a file to upload first");
            return;
        };
        let c = ctype.get_untracked();
        let n = f.name();
        busy.set(Some(n.clone()));
        spawn_local(async move {
            match api::upload_pool_content(
                &horcrux_ui_base::while_mounted!(pid.try_get_value()),
                &c,
                f,
            )
            .await
            {
                Ok(i) => {
                    ui.ok(format!("{} uploaded ({})", i.name, fmt::bytes(i.size)));
                    if let Some(i) = mounted.try_with_value(|_| file.get()).flatten() {
                        i.set_value("");
                    }
                }
                Err(e) => ui.bad(format!("{n} was not uploaded: {}", err_text(&e))),
            }
            busy.set(None);
            tick.update(|t| *t += 1);
        });
    };
    let cols = move || -> Vec<Col<ContentItem>> {
        vec![
            Col::new("name", "Name", |i: &ContentItem| {
                view! { <b>{i.name.clone()}</b> }.into_view()
            })
            .sort(item_by_name),
            Col::new("size", "Size", |i: &ContentItem| {
                fmt::bytes(i.size).into_view()
            })
            .sort(item_by_size)
            .right(),
            Col::new("mod", "Changed", |i: &ContentItem| {
                view! { <span class="muted">{clock::date_time(i.modified)}</span> }.into_view()
            })
            .sort(item_by_mod)
            .hide_phone(),
            Col::new("path", "Path", |i: &ContentItem| {
                view! { <span class="mono faint trunc">{i.path.clone()}</span> }.into_view()
            })
            .hide_phone(),
        ]
    };
    let actions: Rc<dyn Fn(&ContentItem) -> View> = Rc::new(move |i: &ContentItem| {
        let d = i.clone();
        view! {
            <button class="btn sm ghost danger" type="button" data-testid="content-delete" on:click=move |_| {
                let (n, c) = (d.name.clone(), d.content.clone());
                ui.confirm(DialogSpec {
                    title: format!("Delete {n}?"),
                    body: "The file is deleted from the storage and cannot be brought back.".into(),
                    confirm: "Delete".into(),
                    danger: true,
                    on_confirm: Callback::new(move |_| {
                        let (n, c) = (n.clone(), c.clone());
                        spawn_local(async move {
                            match api::delete_pool_content(&horcrux_ui_base::while_mounted!(pid.try_get_value()), &c, &n).await {
                                Ok(()) => ui.ok(format!("{n} deleted")),
                                Err(e) => ui.bad(err_text(&e)),
                            }
                            tick.update(|t| *t += 1);
                        });
                    }),
                });
            }>"Delete"</button>
        }.into_view()
    });
    view! {
        <div data-testid="contents">
            <div class="toolbar">
                <span class="chips" role="tablist" aria-label="Kind of content">
                    {move || types.get().and_then(|r| r.ok()).unwrap_or_default().into_iter().map(|t: ContentTypeInfo| {
                        let id = t.id.clone();
                        let id2 = t.id.clone();
                        view! {
                            <button class="chip" type="button" data-testid="content-type" class:on=move || ctype.get() == id
                                on:click=move |_| ctype.set(id2.clone())>{t.label.clone()}</button>
                        }
                    }).collect_view()}
                </span>
                <span class="grow"></span>
                {move || info().filter(|i| i.uploadable).map(|_| view! {
                    <input type="file" node_ref=file class="in" aria-label="File to upload" data-testid="content-file" style="height:auto;padding:3px 6px"/>
                    <Btn kind="pri" sm=true icon="up" testid="content-upload" disabled=Signal::derive(move || busy.get().is_some()) on_click=Callback::new(upload)>"Upload"</Btn>
                })}
                {move || (ctype.get() == "iso").then(|| view! { <LinkBtn href="/storage/isos".to_string() sm=true>"Download from a URL"</LinkBtn> })}
            </div>
            {move || busy.get().map(|n| view! { <div class="row" role="status" style="margin-bottom:8px"><span class="prog indet"><i></i></span><span class="muted">{format!("Uploading {n}… the file is written straight to the storage.")}</span></div> })}
            {move || info().map(|i| view! { <p class="faint" style="margin:0 0 8px">{format!("{} are kept in {} on this storage{}.", i.label.to_lowercase(), i.dir, if i.extensions.is_empty() { String::new() } else { format!(" ({})", i.extensions.join(", ")) })}</p> })}
            {move || match items.get() {
                None => view! { <Skeleton lines=3/> }.into_view(),
                Some(Err(e)) => view! {
                    <ErrorState title="Contents could not be listed" what=err_text(&e) next="Check that the storage is mounted and enabled.">
                        <Btn on_click=Callback::new(move |_| tick.update(|t| *t += 1))>"Try again"</Btn>
                    </ErrorState>
                }.into_view(),
                Some(Ok(l)) if l.is_empty() => view! {
                    <p class="muted" data-testid="contents-empty">{format!("Nothing of this kind on this storage yet{}", if info().is_some_and(|i| i.uploadable) { ". Upload a file above." } else { "." })}</p>
                }.into_view(),
                Some(Ok(_)) => view! {
                    <DataTable rows=rows cols=cols() key=|i: &ContentItem| format!("{}/{}", i.content, i.name) sort=sort actions=actions.clone() testid="contents-table" label="Contents"/>
                }.into_view(),
            }}
        </div>
    }
}

#[component]
fn AddStorage(on_close: Callback<()>, on_done: Callback<String>) -> impl IntoView {
    let mounted = store_value(());
    let kind = create_rw_signal("Directory".to_string());
    let name = create_rw_signal(String::new());
    let (a, b) = (
        create_rw_signal(String::new()),
        create_rw_signal(String::new()),
    );
    let err = create_rw_signal(None::<String>);
    let busy = create_rw_signal(false);
    let fields = Memo::new(move |_| pool_fields(&kind.get()));
    let blocked = Memo::new(move |_| {
        POOL_TYPES
            .iter()
            .find(|t| t.0 == kind.get())
            .and_then(|t| t.3)
    });
    let create = move |_| {
        err.set(None);
        let k = kind.get_untracked();
        let n = name.get_untracked().trim().to_string();
        if n.is_empty() {
            err.set(Some("Give the storage a name".into()));
            return;
        }
        let path = match compose_pool_path(&k, &a.get_untracked(), &b.get_untracked()) {
            Ok(p) => p,
            Err(e) => {
                err.set(Some(e));
                return;
            }
        };
        busy.set(true);
        spawn_local(async move {
            let body = serde_json::json!({"name": n, "storage_type": k, "path": path});
            match api::post_json::<StoragePoolInfo, _>("/storage/pools", &body).await {
                Ok(p) => {
                    if mounted.try_get_value().is_some() {
                        on_done.call(p.id)
                    }
                }
                Err(e) => err.set(Some(err_text(&e))),
            }
            busy.set(false);
        });
    };
    view! {
        <Modal title="Create storage" wide=true on_close=on_close testid="add-storage">
            <p class="muted" style="margin-bottom:10px">"Pick where the space comes from. Horcrux checks it and adds it; nothing on it is changed."</p>
            <div class="grid" style="grid-template-columns:repeat(auto-fill,minmax(180px,1fr));gap:8px;margin-bottom:12px" role="radiogroup" aria-label="Kind of storage">
                {POOL_TYPES.iter().map(|t| {
                    let v = t.0;
                    view! {
                        <div class="opt" class:on=move || kind.get() == v role="radio" tabindex="0" data-testid=format!("add-storage-type-{}", v.to_lowercase())
                            aria-checked=move || (kind.get() == v).to_string()
                            on:click=move |_| { kind.set(v.to_string()); err.set(None); }
                            on:keydown=move |e| if e.key() == "Enter" || e.key() == " " { e.prevent_default(); kind.set(v.to_string()); }>
                            <div><b>{t.1}</b><span>{t.2}</span></div>
                        </div>
                    }
                }).collect_view()}
            </div>
            {move || blocked.get().map(|r| view! { <Banner kind="info">{r}</Banner> })}
            <FormError error=err/>
            <div class="frm">
                <label for="as-name">"Name"</label>
                <input id="as-name" class="in full" placeholder="isos" data-testid="add-storage-name" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                <label for="as-a">{move || fields.get().0.0}</label>
                <input id="as-a" class="in full" data-testid="add-storage-a" placeholder=move || fields.get().0.1 prop:value=move || a.get() on:input=move |e| a.set(event_target_value(&e))/>
                {move || fields.get().1.map(|(l, ph)| view! {
                    <label for="as-b">{l}</label>
                    <input id="as-b" class="in full" data-testid="add-storage-b" placeholder=ph prop:value=move || b.get() on:input=move |e| b.set(event_target_value(&e))/>
                })}
            </div>
            <div class="ft">
                <button class="btn" type="button" on:click=move |_| on_close.call(())>"Cancel"</button>
                <button class="btn pri" type="button" data-testid="add-storage-create"
                    disabled=move || busy.get() || blocked.get().is_some() on:click=create>
                    {move || if busy.get() { "Creating…" } else { "Create" }}
                </button>
            </div>
        </Modal>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool(total_gb: u64, avail_gb: u64, status: &str) -> StoragePoolInfo {
        const GB: u64 = 1024 * 1024 * 1024;
        StoragePoolInfo {
            id: "p".into(),
            name: "p".into(),
            pool_type: "Directory".into(),
            total_bytes: total_gb * GB,
            used_bytes: (total_gb - avail_gb) * GB,
            available_bytes: avail_gb * GB,
            status: status.into(),
            path: None,
            backing: None,
        }
    }

    #[test]
    fn pool_paths_are_composed_per_type() {
        assert_eq!(
            compose_pool_path("Nfs", "nas", "/export/vms").unwrap(),
            "nas:/export/vms"
        );
        assert_eq!(
            compose_pool_path("Nfs", "nas", "export").unwrap(),
            "nas:/export"
        );
        assert!(compose_pool_path("Nfs", "nas", "")
            .unwrap_err()
            .contains("Export"));
        assert_eq!(
            compose_pool_path("Iscsi", "10.0.0.5:3260", "iqn.x:y").unwrap(),
            "iscsi://10.0.0.5:3260/iqn.x:y"
        );
        assert_eq!(
            compose_pool_path("Zfs", " tank/vms ", "").unwrap(),
            "tank/vms"
        );
        assert!(compose_pool_path("Directory", "relative/dir", "").is_err());
        assert!(compose_pool_path("Directory", " ", "").is_err());
    }

    #[test]
    fn a_password_in_a_path_is_never_shown() {
        assert_eq!(
            display_path("smb://bob:secret@host/share"),
            "smb://bob:***@host/share"
        );
        assert_eq!(display_path("/srv/x"), "/srv/x");
    }

    #[test]
    fn the_state_word_follows_the_numbers() {
        assert_eq!(pool_state(&pool(100, 50, "active")).1, "Active");
        assert_eq!(pool_state(&pool(100, 10, "active")).1, "Filling up");
        assert_eq!(pool_state(&pool(100, 3, "active")).1, "Almost full");
        assert_eq!(pool_state(&pool(100, 3, "disabled")).1, "Disabled");
        assert_eq!(pool_state(&pool(0, 0, "active")).1, "Active");
    }

    #[test]
    fn unusable_types_carry_a_reason() {
        for t in POOL_TYPES {
            let blocked = matches!(t.0, "Cifs" | "GlusterFs" | "S3");
            assert_eq!(t.3.is_some(), blocked, "{}", t.0);
        }
    }
}

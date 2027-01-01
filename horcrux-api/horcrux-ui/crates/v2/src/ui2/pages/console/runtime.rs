//! The container runtime pages: images, volumes, networks, stacks (Compose) and the live event feed, for Docker and
//! Podman. All of them sit next to the container list as tabs. Gated by the same feature as the classic pages.

use super::shared::{area_tabs, plain_error};
use crate::api;
use crate::ui2::components::{
    Banner, Btn, Col, DataTable, EmptyState, ErrorState, LinkBtn, PageHead, SortState, StatusChip,
    Tabs, Tag,
};
use crate::ui2::ui::{use_ui, DialogSpec};
use crate::ui2::{clock, fmt};
use leptos::*;
use std::rc::Rc;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{MessageEvent, WebSocket};

/// Which runtime a page manages: the picker, and what the node says about each.
#[derive(Clone, Copy)]
struct Rt {
    runtime: RwSignal<String>,
    probes: RwSignal<Vec<api::ContainerRuntimeProbe>>,
}

fn use_rt() -> Rt {
    let rt = Rt {
        runtime: create_rw_signal(String::new()),
        probes: create_rw_signal(Vec::new()),
    };
    spawn_local(async move {
        let list = api::get_container_runtimes(false)
            .await
            .map(|r| r.runtimes)
            .unwrap_or_default();
        let pick = crate::components::oci_runtime::pick_default(&list);
        let _ = rt.probes.try_set(list);
        if horcrux_ui_base::while_mounted!(rt.runtime.try_get_untracked()).is_empty() {
            let _ = rt.runtime.try_set(pick);
        }
    });
    rt
}

#[component]
fn RuntimePicker(rt: Rt) -> impl IntoView {
    view! {
        <select class="in" aria-label="Container runtime" data-testid="runtime-select"
            prop:value=move || rt.runtime.get() on:change=move |e| rt.runtime.set(event_target_value(&e))>
            {move || {
                let p = rt.probes.get();
                crate::components::oci_runtime::OCI_RUNTIMES.iter().map(|(v, l)| {
                    let label = crate::components::oci_runtime::option_label(v, l, &p);
                    let v = v.to_string();
                    let vv = v.clone();
                    view! { <option value=v selected=move || rt.runtime.get() == vv>{label}</option> }
                }).collect_view()
            }}
        </select>
    }
}

/// The frame of every runtime page: title, the area tabs, the runtime picker, and what to show when the node has no
/// Docker or Podman support at all.
#[component]
fn Area(
    title: &'static str,
    here: &'static str,
    #[prop(into)] sub: Signal<String>,
    rt: Rt,
    #[prop(optional)] right: Option<Children>,
    children: Children,
) -> impl IntoView {
    let features = crate::features::use_features();
    let tabs = Signal::derive(move || area_tabs(&features, here));
    let kids = children();
    let gated = move || features.loaded() && !features.has("docker|podman");
    view! {
        <div class="page" data-testid="runtime-page">
            <PageHead title=title sub=sub>
                <RuntimePicker rt=rt/>
                {right.map(|r| r())}
            </PageHead>
            {move || view! { <Tabs tabs=tabs.get() active=here.to_string()/> }}
            {move || gated().then(|| view! {
                <EmptyState icon="ct" title="This node has no Docker or Podman support"
                    text="This page needs a container runtime built into the node (the docker or podman option). LXC, LXD and Incus containers are managed from the container list.">
                    <LinkBtn href="/containers".to_string() kind="pri">"Show containers"</LinkBtn>
                </EmptyState>
            })}
            <div style:display={move || if gated() { "none" } else { "" }}>{kids}</div>
        </div>
    }
}

/// A runtime that is not installed or not running, said with what to do (the node's own words when it gave them).
#[component]
fn Unavailable(rt: Rt, error: RwSignal<Option<api::ApiError>>) -> impl IntoView {
    view! {
        {move || error.get().map(|e| {
            let name = rt.runtime.get();
            let probe = rt.probes.get().into_iter().find(|p| p.runtime == name);
            match e.unavailable() {
                Some(u) => view! { <ErrorState title=format!("{name} is not available here") what=u.what.clone() next=u.todo.clone()/> }.into_view(),
                None => {
                    let hint = probe.and_then(|p| if p.available { None } else { p.hint.or(p.message) });
                    view! { <ErrorState title="The node did not answer for this runtime" what=plain_error(&e.message)
                        next=hint.unwrap_or_else(|| format!("Check that {name} is installed and running, then choose Reload."))
                        detail=e.message.clone()/> }.into_view()
                }
            }
        })}
    }
}

/// Load a list for the chosen runtime, again when the runtime changes or `reload` is bumped. Older answers are dropped.
#[allow(clippy::type_complexity)]
fn use_list<
    T: Clone + 'static,
    Fut: std::future::Future<Output = Result<Vec<T>, api::ApiError>> + 'static,
>(
    rt: Rt,
    f: impl Fn(String) -> Fut + 'static,
) -> (
    RwSignal<Vec<T>>,
    RwSignal<Option<api::ApiError>>,
    RwSignal<bool>,
    RwSignal<u32>,
) {
    let rows = create_rw_signal(Vec::<T>::new());
    let error = create_rw_signal(None::<api::ApiError>);
    let loaded = create_rw_signal(false);
    let reload = create_rw_signal(0u32);
    let seq = horcrux_ui_base::LoadSeq::default();
    let f = Rc::new(f);
    create_effect(move |_| {
        let name = rt.runtime.get();
        let _ = reload.get();
        if name.is_empty() {
            return;
        }
        let n = seq.start();
        let f = f.clone();
        spawn_local(async move {
            let r = f(name).await;
            if !n.is_current() {
                return;
            }
            match r {
                Ok(v) => {
                    let _ = rows.try_set(v);
                    let _ = error.try_set(None);
                }
                Err(e) => {
                    let _ = rows.try_set(Vec::new());
                    let _ = error.try_set(Some(e));
                }
            }
            let _ = loaded.try_set(true);
        });
    });
    (rows, error, loaded, reload)
}

fn ask_remove(
    ui: crate::ui2::ui::Ui,
    what: String,
    body: &'static str,
    run: impl Fn() + Clone + 'static,
) {
    ui.confirm(DialogSpec {
        title: format!("Remove {what}?"),
        body: body.into(),
        confirm: "Remove".into(),
        danger: true,
        on_confirm: Callback::new(move |_| run()),
    });
}

// ---------------------------------------------------------------------------------------------------------------
// Images
// ---------------------------------------------------------------------------------------------------------------

#[component]
pub fn ImagesPage() -> impl IntoView {
    let ui = use_ui();
    let rt = use_rt();
    let (rows, error, loaded, reload) = use_list(rt, |r| async move { api::get_images(&r).await });
    let name = create_rw_signal(String::new());
    let tag = create_rw_signal("latest".to_string());
    let pulling = create_rw_signal(None::<String>);
    let sort = create_rw_signal::<SortState>(("size", false));
    let pull = move || {
        let n = name.get_untracked().trim().to_string();
        let t = tag.get_untracked().trim().to_string();
        let t = if t.is_empty() {
            "latest".to_string()
        } else {
            t
        };
        if n.is_empty() {
            return;
        }
        let r = rt.runtime.get_untracked();
        pulling.set(Some(format!("{n}:{t}")));
        spawn_local(async move {
            match api::pull_image(&n, &t, &r).await {
                Ok(()) => {
                    ui.ok(format!("Pulled {n}:{t}"));
                    let _ = name.try_set(String::new());
                }
                Err(e) => ui.bad(format!(
                    "Could not pull {n}:{t}: {}",
                    plain_error(&e.message)
                )),
            }
            let _ = pulling.try_set(None);
            let _ = reload.try_update(|x| *x += 1);
        });
    };
    let cols: Vec<Col<api::ImageInfo>> = vec![
        Col::new("tags", "Name", |i: &api::ImageInfo| {
            let t = if i.repo_tags.is_empty() { "<untagged>".to_string() } else { i.repo_tags.join(", ") };
            view! { <span class="mono" data-testid="images-row">{t}</span> }.into_view()
        })
        .sort(|a, b| a.repo_tags.cmp(&b.repo_tags)),
        Col::new("size", "Size", |i: &api::ImageInfo| view! { <span class="num">{fmt::bytes(i.size.max(0) as u64)}</span> }.into_view())
            .sort(|a, b| a.size.cmp(&b.size))
            .right(),
        Col::new("created", "Created", |i: &api::ImageInfo| view! { <span>{if i.created > 0 { clock::date_time(i.created) } else { "–".into() }}</span> }.into_view())
            .sort(|a, b| a.created.cmp(&b.created))
            .hide_phone(),
        Col::new("id", "ID", |i: &api::ImageInfo| view! { <code class="faint">{i.id.trim_start_matches("sha256:").chars().take(12).collect::<String>()}</code> }.into_view())
            .hide_phone(),
    ];
    let actions: crate::ui2::components::table::RowActions<api::ImageInfo> = Rc::new(
        move |i: &api::ImageInfo| {
            let id = i.id.clone();
            let label = i
                .repo_tags
                .first()
                .cloned()
                .unwrap_or_else(|| id.chars().take(12).collect());
            view! {
            <Btn sm=true kind="danger" icon="trash" testid="images-remove" on_click=Callback::new(move |_| {
                let (id, label2) = (id.clone(), label.clone());
                ask_remove(ui, label.clone(), "The image is deleted from this node. Containers made from it must be removed first. You can pull it again later.", move || {
                    let (id, label) = (id.clone(), label2.clone());
                    let r = rt.runtime.get_untracked();
                    spawn_local(async move {
                        match api::remove_image(&id, &r).await {
                            Ok(()) => ui.ok(format!("Removed {label}")),
                            Err(e) => ui.bad(format!("Could not remove {label}: {}", plain_error(&e.message))),
                        }
                        let _ = reload.try_update(|x| *x += 1);
                    });
                });
            })>"Remove"</Btn>
        }.into_view()
        },
    );
    let sub = Signal::derive(move || {
        if loaded.get() {
            format!(
                "{} on this node",
                fmt::plural(rows.with(|r| r.len()), "image")
            )
        } else {
            String::new()
        }
    });
    view! {
            <Area title="Images" here="/containers/images" sub=sub rt=rt>
                <div class="row" style="margin:10px 0;flex-wrap:wrap" data-testid="images-pull">
                    <input class="in mono" placeholder="nginx or docker.io/library/alpine" aria-label="Image to pull" data-testid="images-pull-name" style="min-width:260px"
                        prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))
                        on:keydown=move |e| if e.key() == "Enter" { pull() }/>
                    <input class="in mono" placeholder="latest" aria-label="Tag" style="width:110px" data-testid="images-pull-tag"
                        prop:value=move || tag.get() on:input=move |e| tag.set(event_target_value(&e))/>
                    <Btn kind="pri" icon="update" testid="images-pull-go" disabled=Signal::derive(move || pulling.get().is_some() || name.get().trim().is_empty())
                        on_click=Callback::new(move |_| pull())>"Pull"</Btn>
                    {move || pulling.get().map(|p| view! { <span class="muted" data-testid="images-pulling">{format!("Pulling {p}. Large images take a while.")}</span> })}
                </div>
                <Unavailable rt=rt error=error/>
                {move || (error.get().is_none() && loaded.get() && rows.with(|r| r.is_empty())).then(|| view! {
                    <EmptyState icon="ct" title="No images on this node" text="Pull one above, or create a container: its image is pulled for you."/>
                })}
                <div style:display={move || if error.get().is_none() && rows.with(|r| !r.is_empty()) { "" } else { "none" }}>
                    <DataTable rows=rows cols=cols key=|i: &api::ImageInfo| i.id.clone() sort=sort actions=actions.clone() testid="images-table" label="Images"/>
    </div>
            </Area>
        }
}

// ---------------------------------------------------------------------------------------------------------------
// Volumes and networks (the same shape)
// ---------------------------------------------------------------------------------------------------------------

#[component]
pub fn VolumesPage() -> impl IntoView {
    let ui = use_ui();
    let rt = use_rt();
    let (rows, error, loaded, reload) =
        use_list(rt, |r| async move { api::get_container_volumes(&r).await });
    let name = create_rw_signal(String::new());
    let sort = create_rw_signal::<SortState>(("name", true));
    let create = move || {
        let n = name.get_untracked().trim().to_string();
        if n.is_empty() {
            return;
        }
        let r = rt.runtime.get_untracked();
        spawn_local(async move {
            match api::create_volume(&n, &r).await {
                Ok(_) => {
                    ui.ok(format!("Created volume {n}"));
                    let _ = name.try_set(String::new());
                }
                Err(e) => ui.bad(format!(
                    "Could not create volume {n}: {}",
                    plain_error(&e.message)
                )),
            }
            let _ = reload.try_update(|x| *x += 1);
        });
    };
    let cols: Vec<Col<api::ContainerVolumeInfo>> = vec![
        Col::new("name", "Name", |v: &api::ContainerVolumeInfo| {
            view! { <span class="mono" data-testid="volumes-row">{v.name.clone()}</span> }
                .into_view()
        })
        .sort(|a, b| a.name.cmp(&b.name)),
        Col::new("driver", "Driver", |v: &api::ContainerVolumeInfo| {
            view! { <Tag text=v.driver.clone()/> }.into_view()
        })
        .hide_phone(),
        Col::new("mount", "Stored at", |v: &api::ContainerVolumeInfo| {
            view! { <code class="faint trunc">{v.mountpoint.clone()}</code> }.into_view()
        })
        .hide_phone(),
    ];
    let actions: crate::ui2::components::table::RowActions<api::ContainerVolumeInfo> = Rc::new(
        move |v: &api::ContainerVolumeInfo| {
            let n = v.name.clone();
            view! {
            <Btn sm=true kind="danger" icon="trash" testid="volumes-remove" on_click=Callback::new(move |_| {
                let n = n.clone();
                ask_remove(ui, format!("volume {n}"), "The volume and the data in it are deleted. This cannot be undone. A volume a container uses cannot be removed.", {
                    let n = n.clone();
                    move || {
                        let (n, r) = (n.clone(), rt.runtime.get_untracked());
                        spawn_local(async move {
                            match api::remove_volume(&n, &r).await {
                                Ok(()) => ui.ok(format!("Removed volume {n}")),
                                Err(e) => ui.bad(format!("Could not remove {n}: {}", plain_error(&e.message))),
                            }
                            let _ = reload.try_update(|x| *x += 1);
                        });
                    }
                });
            })>"Remove"</Btn>
        }.into_view()
        },
    );
    let sub = Signal::derive(move || {
        if loaded.get() {
            fmt::plural(rows.with(|r| r.len()), "volume")
        } else {
            String::new()
        }
    });
    view! {
            <Area title="Volumes" here="/containers/volumes" sub=sub rt=rt>
                <div class="row" style="margin:10px 0">
                    <input class="in mono" placeholder="new volume name" aria-label="Volume name" data-testid="volumes-name"
                        prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e)) on:keydown=move |e| if e.key() == "Enter" { create() }/>
                    <Btn kind="pri" icon="plus" testid="volumes-create" disabled=Signal::derive(move || name.get().trim().is_empty()) on_click=Callback::new(move |_| create())>"Create volume"</Btn>
                </div>
                <Unavailable rt=rt error=error/>
                {move || (error.get().is_none() && loaded.get() && rows.with(|r| r.is_empty())).then(|| view! {
                    <EmptyState icon="vol" title="No volumes" text="A volume keeps a container's data when the container is replaced. Create one above."/>
                })}
                <div style:display={move || if error.get().is_none() && rows.with(|r| !r.is_empty()) { "" } else { "none" }}>
                    <DataTable rows=rows cols=cols key=|v: &api::ContainerVolumeInfo| v.name.clone() sort=sort actions=actions.clone() testid="volumes-table" label="Volumes"/>
    </div>
            </Area>
        }
}

#[component]
pub fn NetworksPage() -> impl IntoView {
    let ui = use_ui();
    let rt = use_rt();
    let (rows, error, loaded, reload) =
        use_list(rt, |r| async move { api::get_container_networks(&r).await });
    let name = create_rw_signal(String::new());
    let sort = create_rw_signal::<SortState>(("name", true));
    let create = move || {
        let n = name.get_untracked().trim().to_string();
        if n.is_empty() {
            return;
        }
        let r = rt.runtime.get_untracked();
        spawn_local(async move {
            match api::create_container_network(&n, &r).await {
                Ok(_) => {
                    ui.ok(format!("Created network {n}"));
                    let _ = name.try_set(String::new());
                }
                Err(e) => ui.bad(format!(
                    "Could not create network {n}: {}",
                    plain_error(&e.message)
                )),
            }
            let _ = reload.try_update(|x| *x += 1);
        });
    };
    let cols: Vec<Col<api::ContainerNetworkInfo>> = vec![
        Col::new("name", "Name", |n: &api::ContainerNetworkInfo| {
            view! { <span class="mono" data-testid="networks-row">{n.name.clone()}</span> }
                .into_view()
        })
        .sort(|a, b| a.name.cmp(&b.name)),
        Col::new("driver", "Driver", |n: &api::ContainerNetworkInfo| {
            view! { <Tag text=n.driver.clone()/> }.into_view()
        })
        .hide_phone(),
        Col::new("scope", "Scope", |n: &api::ContainerNetworkInfo| {
            view! { <span>{n.scope.clone()}</span> }.into_view()
        })
        .hide_phone(),
        Col::new("id", "ID", |n: &api::ContainerNetworkInfo| {
            view! { <code class="faint">{n.id.chars().take(12).collect::<String>()}</code> }
                .into_view()
        })
        .hide_phone(),
    ];
    let actions: crate::ui2::components::table::RowActions<api::ContainerNetworkInfo> = Rc::new(
        move |n: &api::ContainerNetworkInfo| {
            let (id, nm) = (n.id.clone(), n.name.clone());
            view! {
            <Btn sm=true kind="danger" icon="trash" testid="networks-remove" on_click=Callback::new(move |_| {
                let (id, nm) = (id.clone(), nm.clone());
                ask_remove(ui, format!("network {nm}"), "Containers on this network lose it. A network that containers still use cannot be removed.", {
                    let (id, nm) = (id.clone(), nm.clone());
                    move || {
                        let (id, nm, r) = (id.clone(), nm.clone(), rt.runtime.get_untracked());
                        spawn_local(async move {
                            match api::remove_container_network(&id, &r).await {
                                Ok(()) => ui.ok(format!("Removed network {nm}")),
                                Err(e) => ui.bad(format!("Could not remove {nm}: {}", plain_error(&e.message))),
                            }
                            let _ = reload.try_update(|x| *x += 1);
                        });
                    }
                });
            })>"Remove"</Btn>
        }.into_view()
        },
    );
    let sub = Signal::derive(move || {
        if loaded.get() {
            fmt::plural(rows.with(|r| r.len()), "network")
        } else {
            String::new()
        }
    });
    view! {
            <Area title="Container networks" here="/containers/networks" sub=sub rt=rt>
                <div class="row" style="margin:10px 0">
                    <input class="in mono" placeholder="new network name" aria-label="Network name" data-testid="networks-name"
                        prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e)) on:keydown=move |e| if e.key() == "Enter" { create() }/>
                    <Btn kind="pri" icon="plus" testid="networks-create" disabled=Signal::derive(move || name.get().trim().is_empty()) on_click=Callback::new(move |_| create())>"Create network"</Btn>
                </div>
                <Unavailable rt=rt error=error/>
                {move || (error.get().is_none() && loaded.get() && rows.with(|r| r.is_empty())).then(|| view! {
                    <EmptyState icon="net" title="No container networks" text="Create one so containers can reach each other by name."/>
                })}
                <div style:display={move || if error.get().is_none() && rows.with(|r| !r.is_empty()) { "" } else { "none" }}>
                    <DataTable rows=rows cols=cols key=|n: &api::ContainerNetworkInfo| n.id.clone() sort=sort actions=actions.clone() testid="networks-table" label="Container networks"/>
    </div>
            </Area>
        }
}

// ---------------------------------------------------------------------------------------------------------------
// Stacks
// ---------------------------------------------------------------------------------------------------------------

/// `KEY=value` lines to the extra environment of a stack update.
pub fn parse_env(text: &str) -> std::collections::BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

#[component]
pub fn StacksPage() -> impl IntoView {
    let ui = use_ui();
    let rt = use_rt();
    let rows = create_rw_signal(Vec::<api::StackSummary>::new());
    let error = create_rw_signal(None::<api::ApiError>);
    let loaded = create_rw_signal(false);
    let reload = create_rw_signal(0u32);
    let seq = horcrux_ui_base::LoadSeq::default();
    create_effect(move |_| {
        let _ = reload.get();
        let n = seq.start();
        spawn_local(async move {
            let r = api::get_stacks().await;
            if !n.is_current() {
                return;
            }
            match r {
                Ok(v) => {
                    let _ = rows.try_set(v);
                    let _ = error.try_set(None);
                }
                Err(e) => {
                    let _ = error.try_set(Some(e));
                }
            }
            let _ = loaded.try_set(true);
        });
    });
    let name = create_rw_signal(String::new());
    let compose = create_rw_signal(String::new());
    let env_text = create_rw_signal(String::new());
    let editing = create_rw_signal(None::<String>);
    let busy = create_rw_signal(false);
    let sort = create_rw_signal::<SortState>(("name", true));

    let deploy = move || {
        let (n, y, r) = (
            name.get_untracked().trim().to_string(),
            compose.get_untracked(),
            rt.runtime.get_untracked(),
        );
        if n.is_empty() || y.trim().is_empty() {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            let mut ok = false;
            match api::deploy_stack(&n, &y, &r).await {
                Ok(_) => ok = true,
                Err(e) if api::is_transport_error(&e.message) => {
                    // the node can restart its API while pulling: look for the stack for up to 90 s
                    for _ in 0..45 {
                        if let Ok(l) = api::get_stacks().await {
                            if l.iter().any(|s| s.name == n) {
                                ok = true;
                                break;
                            }
                        }
                        gloo_timers::future::TimeoutFuture::new(2_000).await;
                    }
                    if !ok {
                        ui.bad(format!(
                            "Deploy failed: {} (the stack did not appear within 90 s)",
                            e.message
                        ));
                    }
                }
                Err(e) => ui.bad(format!("Deploy failed: {}", plain_error(&e.message))),
            }
            if ok {
                ui.ok(format!("Deployed stack {n}"));
                let _ = name.try_set(String::new());
                let _ = compose.try_set(String::new());
            }
            let _ = busy.try_set(false);
            let _ = reload.try_update(|x| *x += 1);
        });
    };
    let edit = move |id: String| {
        spawn_local(async move {
            match api::get_stack(&id).await {
                Ok(s) => {
                    let _ = compose.try_set(s.compose_yaml.unwrap_or_default());
                    let _ = name.try_set(s.name.clone());
                    let _ = rt.runtime.try_set(s.runtime.clone());
                    let _ = env_text.try_set(String::new());
                    let _ = editing.try_set(Some(s.id));
                }
                Err(e) => ui.bad(format!(
                    "Could not load the stack: {}",
                    plain_error(&e.message)
                )),
            }
        });
    };
    let cancel = move || {
        editing.set(None);
        name.set(String::new());
        compose.set(String::new());
        env_text.set(String::new());
    };
    let update = move || {
        let Some(id) = editing.get_untracked() else {
            return;
        };
        let (y, env) = (
            compose.get_untracked(),
            parse_env(&env_text.get_untracked()),
        );
        busy.set(true);
        spawn_local(async move {
            match api::update_stack(&id, Some(&y), &env).await {
                Ok(r) => {
                    ui.ok(format!(
                        "Updated: {} recreated, {} unchanged, {} added, {} removed",
                        r.recreated.len(),
                        r.unchanged.len(),
                        r.added.len(),
                        r.removed.len()
                    ));
                    let _ = editing.try_set(None);
                    let _ = name.try_set(String::new());
                    let _ = compose.try_set(String::new());
                    let _ = env_text.try_set(String::new());
                }
                Err(e) => ui.bad(format!("Update failed: {}", plain_error(&e.message))),
            }
            let _ = busy.try_set(false);
            let _ = reload.try_update(|x| *x += 1);
        });
    };
    let cols: Vec<Col<api::StackSummary>> = vec![
        Col::new("name", "Name", |s: &api::StackSummary| view! { <b data-testid="stacks-row">{s.name.clone()}</b> }.into_view())
            .sort(|a, b| a.name.cmp(&b.name)),
        Col::new("runtime", "Runtime", |s: &api::StackSummary| view! { <Tag text=s.runtime.clone()/> }.into_view()).hide_phone(),
        Col::new("services", "Services", |s: &api::StackSummary| {
            view! { <span class="row" style="flex-wrap:wrap">{s.services.iter().map(|x| view! {
                <a class="tag" href=format!("/containers/{}", urlencoding::encode(&x.container_id)) title="Open the container">{x.service_name.clone()}</a>
            }).collect_view()}</span> }.into_view()
        })
        .sort(|a, b| a.services.len().cmp(&b.services.len())),
        Col::new("updated", "Updated", |s: &api::StackSummary| view! { <span>{if s.updated_at > 0 { clock::date_time(s.updated_at) } else { "–".into() }}</span> }.into_view())
            .sort(|a, b| a.updated_at.cmp(&b.updated_at))
            .hide_phone(),
    ];
    let actions: crate::ui2::components::table::RowActions<api::StackSummary> = Rc::new(
        move |s: &api::StackSummary| {
            let (a, b, c, d) = (s.id.clone(), s.id.clone(), s.id.clone(), s.id.clone());
            let nm = s.name.clone();
            let warn = s.unsupported_features.clone();
            view! {
            {(!warn.is_empty()).then(|| view! { <span class="tag" title=warn.join(", ")>"some keys ignored"</span> })}
            <Btn sm=true icon="play" testid="stacks-start" on_click=Callback::new(move |_| { let id = a.clone(); spawn_local(async move {
                match api::start_stack(&id).await { Ok(()) => ui.ok("Started"), Err(e) => ui.bad(format!("Start failed: {}", plain_error(&e.message))) }
                let _ = reload.try_update(|x| *x += 1); }); })>"Start"</Btn>
            <Btn sm=true icon="stop" testid="stacks-stop" on_click=Callback::new(move |_| { let id = b.clone(); spawn_local(async move {
                match api::stop_stack(&id).await { Ok(()) => ui.info("Stopped"), Err(e) => ui.bad(format!("Stop failed: {}", plain_error(&e.message))) }
                let _ = reload.try_update(|x| *x += 1); }); })>"Stop"</Btn>
            <Btn sm=true icon="pen" testid="stacks-edit" on_click=Callback::new(move |_| edit(c.clone()))>"Edit"</Btn>
            <Btn sm=true kind="danger" icon="trash" testid="stacks-remove" on_click=Callback::new(move |_| {
                let (id, nm) = (d.clone(), nm.clone());
                ask_remove(ui, format!("stack {nm}"), "Every container in the stack is stopped and deleted. Volumes are kept.", move || {
                    let id = id.clone();
                    spawn_local(async move {
                        match api::remove_stack(&id).await { Ok(()) => ui.ok("Removed"), Err(e) => ui.bad(format!("Remove failed: {}", plain_error(&e.message))) }
                        let _ = reload.try_update(|x| *x += 1);
                    });
                });
            })>"Remove"</Btn>
        }.into_view()
        },
    );
    let sub = Signal::derive(move || {
        if loaded.get() {
            fmt::plural(rows.with(|r| r.len()), "stack")
        } else {
            String::new()
        }
    });
    view! {
            <Area title="Stacks" here="/containers/stacks" sub=sub rt=rt>
                <p class="muted">"A stack is a docker-compose file run as one named group of containers that reach each other by service name. Ports, environment, volumes and command are applied; Swarm deploy keys and build contexts are not."</p>
                <div class="card" style="margin:10px 0" data-testid="stacks-form">
                    <div class="card-h">{move || if editing.get().is_some() { "Edit the stack".to_string() } else { "Deploy a stack".to_string() }}</div>
                    <div class="card-b"><div class="frm">
                        <label for="stack-name">"Name"</label>
                        <input class="in" id="stack-name" placeholder="web" data-testid="stack-name" disabled=move || editing.get().is_some()
                            prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                        <label for="stack-compose">"Compose file"</label>
                        <textarea class="in mono" id="stack-compose" rows="9" data-testid="stack-compose" placeholder="services:\n  web:\n    image: nginx:alpine\n    ports:\n      - \"8080:80\""
                            prop:value=move || compose.get() on:input=move |e| compose.set(event_target_value(&e))></textarea>
                        {move || editing.get().is_some().then(|| view! {
                            <label for="stack-env">"Extra environment"</label>
                            <textarea class="in mono" id="stack-env" rows="3" placeholder="KEY=value, one per line" data-testid="stack-env"
                                prop:value=move || env_text.get() on:input=move |e| env_text.set(event_target_value(&e))></textarea>
                            <div class="hintt">"Services whose settings changed are pulled and recreated one at a time. The others keep running. Volumes are kept."</div>
                        })}
                    </div>
                    <div class="row" style="margin-top:10px">
                        {move || if editing.get().is_some() {
                            view! {
                                <Btn kind="pri" testid="stack-update" disabled=busy on_click=Callback::new(move |_| update())>"Update stack"</Btn>
                                <Btn testid="stack-cancel" on_click=Callback::new(move |_| cancel())>"Cancel"</Btn>
                            }.into_view()
                        } else {
                            view! { <Btn kind="pri" icon="plus" testid="stack-deploy" disabled=Signal::derive(move || busy.get() || name.get().trim().is_empty() || compose.get().trim().is_empty())
                                on_click=Callback::new(move |_| deploy())>"Deploy stack"</Btn> }.into_view()
                        }}
                        {move || busy.get().then(|| view! { <span class="muted">"Working. Pulling images can take a while."</span> })}
                    </div></div>
                </div>
                <Unavailable rt=rt error=error/>
                {move || (error.get().is_none() && loaded.get() && rows.with(|r| r.is_empty())).then(|| view! {
                    <EmptyState icon="ct" title="No stacks deployed" text="Paste a compose file above and press Deploy stack."/>
                })}
                <div style:display={move || if error.get().is_none() && rows.with(|r| !r.is_empty()) { "" } else { "none" }}>
                    <DataTable rows=rows cols=cols key=|s: &api::StackSummary| s.id.clone() sort=sort actions=actions.clone() testid="stacks-table" label="Stacks"/>
    </div>
            </Area>
        }
}

// ---------------------------------------------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct EventRow {
    pub time: String,
    pub kind: String,
    pub action: String,
    pub name: String,
}

fn field<'a>(v: &'a serde_json::Value, names: &[&str]) -> Option<&'a serde_json::Value> {
    names.iter().find_map(|n| v.get(*n))
}

/// One daemon event line (Docker: epoch seconds; `podman events --format json`: RFC 3339) as a row.
pub fn parse_event(line: &str) -> EventRow {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return EventRow {
            time: String::new(),
            kind: String::new(),
            action: line.to_string(),
            name: String::new(),
        };
    };
    let s =
        |x: Option<&serde_json::Value>| x.and_then(|x| x.as_str()).unwrap_or_default().to_string();
    let time = match field(&v, &["time", "Time"]) {
        Some(t) if t.is_i64() => clock::date_time(t.as_i64().unwrap_or_default()),
        Some(t) => t
            .as_str()
            .and_then(clock::parse_iso)
            .map(clock::date_time)
            .unwrap_or_default(),
        None => String::new(),
    };
    let actor = field(&v, &["Actor", "actor"]);
    let attrs = actor.and_then(|a| field(a, &["Attributes", "attributes"]));
    let mut name = s(attrs.and_then(|a| a.get("name")));
    if name.is_empty() {
        name = s(field(&v, &["Name"]));
    }
    if name.is_empty() {
        name = s(actor
            .and_then(|a| field(a, &["ID", "id"]))
            .or_else(|| field(&v, &["ID"])));
        name.truncate(12);
    }
    let mut action = s(field(&v, &["Action", "action"]));
    if action.is_empty() {
        action = s(field(&v, &["Status"]));
    }
    EventRow {
        time,
        kind: s(field(&v, &["Type", "type", "typ"])),
        action,
        name,
    }
}

#[component]
pub fn EventsPage() -> impl IntoView {
    let rt = use_rt();
    let events = create_rw_signal(Vec::<EventRow>::new());
    let connected = create_rw_signal(false);
    let note = create_rw_signal(None::<String>);
    let filter = create_rw_signal(String::new());
    let again = create_rw_signal(1u32);
    let ws_handle = store_value(None::<WebSocket>);
    let close = move || {
        if let Some(ws) = ws_handle.try_get_value().flatten() {
            ws.set_onclose(None);
            ws.set_onmessage(None);
            ws.set_onopen(None);
            let _ = ws.close();
        }
        ws_handle.set_value(None);
    };
    create_effect(move |_| {
        let r = rt.runtime.get();
        let _ = again.get();
        if r.is_empty() {
            return;
        }
        close();
        events.set(Vec::new());
        note.set(None);
        connected.set(false);
        spawn_local(async move {
            let t = match api::get_container_events_ticket(&r).await {
                Ok(t) => t,
                Err(e) => {
                    let _ = note.try_set(Some(format!(
                        "Could not connect to the {r} event stream: {}",
                        plain_error(&e.message)
                    )));
                    return;
                }
            };
            let Ok(ws) = WebSocket::new(&api::resolve_ws_url(&t.ws_path)) else {
                let _ = note.try_set(Some("Could not open the event stream.".into()));
                return;
            };
            let onopen = Closure::wrap(Box::new(move |_: JsValue| {
                let _ = connected.try_set(true);
            }) as Box<dyn FnMut(JsValue)>);
            ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
            onopen.forget();
            let onmsg = Closure::wrap(Box::new(move |e: MessageEvent| {
                if let Some(line) = e.data().as_string() {
                    let _ = events.try_update(|l| {
                        l.push(parse_event(&line));
                        if l.len() > 500 {
                            l.remove(0);
                        }
                    });
                }
            }) as Box<dyn FnMut(MessageEvent)>);
            ws.set_onmessage(Some(onmsg.as_ref().unchecked_ref()));
            onmsg.forget();
            let onclose = Closure::wrap(Box::new(move |_: JsValue| {
                let _ = connected.try_set(false);
            }) as Box<dyn FnMut(JsValue)>);
            ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));
            onclose.forget();
            ws_handle.set_value(Some(ws));
        });
    });
    on_cleanup(close);
    let shown = Signal::derive(move || {
        let f = filter.get().trim().to_lowercase();
        let mut v: Vec<EventRow> = events
            .get()
            .into_iter()
            .filter(|r| {
                f.is_empty()
                    || r.kind.to_lowercase().contains(&f)
                    || r.action.to_lowercase().contains(&f)
                    || r.name.to_lowercase().contains(&f)
            })
            .collect();
        v.reverse();
        v
    });
    let sort = create_rw_signal::<SortState>(("none", true));
    let cols: Vec<Col<EventRow>> = vec![
        Col::new("time", "Time", |r: &EventRow| {
            view! { <span class="num">{r.time.clone()}</span> }.into_view()
        }),
        Col::new("kind", "Type", |r: &EventRow| {
            view! { <Tag text=r.kind.clone()/> }.into_view()
        }),
        Col::new("action", "Action", |r: &EventRow| {
            view! { <b>{r.action.clone()}</b> }.into_view()
        }),
        Col::new("name", "Name", |r: &EventRow| {
            view! { <code>{r.name.clone()}</code> }.into_view()
        }),
    ];
    let sub = Signal::derive(move || {
        fmt::plural(events.with(|e| e.len()), "event") + " since you opened this page"
    });
    view! {
            <Area title="Events" here="/containers/events" sub=sub rt=rt>
                <div class="row" style="margin:10px 0;flex-wrap:wrap">
                    <span data-testid="events-state">
                        {move || if connected.get() { view! { <StatusChip state="running" label="Live"/> }.into_view() } else { view! { <StatusChip state="stopped" label="Not connected"/> }.into_view() }}
                    </span>
                    <input class="in" type="search" placeholder="Filter events" aria-label="Filter events" data-testid="events-filter"
                        prop:value=move || filter.get() on:input=move |e| filter.set(event_target_value(&e))/>
                    <Btn sm=true testid="events-clear" on_click=Callback::new(move |_| events.set(Vec::new()))>"Clear"</Btn>
                    <Btn sm=true icon="reboot" testid="events-reconnect" on_click=Callback::new(move |_| again.update(|n| *n += 1))>"Reconnect"</Btn>
                </div>
                {move || note.get().map(|n| view! { <Banner kind="crit"><span data-testid="events-error">{n}</span></Banner> })}
                {move || (events.with(|e| e.is_empty()) && note.get().is_none()).then(|| view! {
                    <EmptyState icon="task" title="Waiting for events" text="Starting, stopping or pulling anything shows up here as it happens. Nothing from before you opened the page is kept."/>
                })}
                <div style:display={move || if !shown.with(|s| s.is_empty()) { "" } else { "none" }}>
                    <DataTable rows=shown cols=cols key=|r: &EventRow| format!("{}{}{}{}", r.time, r.kind, r.action, r.name) sort=sort testid="events-table" label="Container events"/>
    </div>
            </Area>
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_lines_become_a_map() {
        let m = parse_env("A=1\n b = two \nnoequals\n=x\n");
        assert_eq!(m.len(), 2);
        assert_eq!(m["A"], "1");
        assert_eq!(m["b"], "two");
    }

    #[test]
    fn events_read_from_docker_and_podman() {
        let r = parse_event(
            r#"{"Type":"container","Action":"start","Actor":{"ID":"0123456789abcdef","Attributes":{"name":"web"}},"x":1}"#,
        );
        assert_eq!(
            (r.kind.as_str(), r.action.as_str(), r.name.as_str()),
            ("container", "start", "web")
        );
        let r = parse_event(
            r#"{"Type":"network","Action":"connect","Actor":{"ID":"0123456789abcdef"}}"#,
        );
        assert_eq!(r.name, "0123456789ab");
        assert_eq!(parse_event("not json").action, "not json");
        let p = parse_event(r#"{"ID":"abc","Name":"pod-ct","Status":"start","Type":"container"}"#);
        assert_eq!((p.action.as_str(), p.name.as_str()), ("start", "pod-ct"));
    }
}

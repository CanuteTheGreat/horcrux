//! Containers: the list (Docker, Podman, LXC, LXD, Incus in one table), and one container with Summary, Logs and
//! Terminal as tabs of the same page. Every figure shown comes from the node: configured limits from the container
//! list, measured CPU and memory from the shared live poll, history from the stored series.

use super::console::{Mode, TermBar, TermCtl, Terminal};
use super::shared::{area_tabs, find_container, has_system_console, is_oci, plain_error, query};
use crate::api::{self, Container};
use crate::ui2::components::{
    Banner, Bar, Btn, Card, Chart, Chip, Col, DataTable, EmptyState, ErrorState, LinkBtn,
    MenuButton, PageHead, Series, SortState, StatusChip, Tabs, Tag, Unit,
};
use crate::ui2::history::{self, Range};
use crate::ui2::live::{container_state, use_live, GState, Kind};
use crate::ui2::routes::use_param;
use crate::ui2::ui::{use_ui, DialogSpec, MenuEntry, MenuItem};
use crate::ui2::{clock, fmt, links};
use leptos::*;
use std::collections::HashSet;
use std::rc::Rc;

fn mem_limit_mb(c: &Container) -> u64 {
    if c.memory > 0 {
        c.memory
    } else {
        c.maxmem / 1024 / 1024
    }
}

/// "no limit" when the container has none, else the number with its unit.
fn limit(v: u64, unit: &str) -> String {
    if v == 0 {
        "no limit".to_string()
    } else {
        format!("{v} {unit}")
    }
}

/// Rows matching the state filter and the search text (name, image, runtime).
pub fn filter_rows(rows: &[Container], state: &str, text: &str) -> Vec<Container> {
    let t = text.trim().to_lowercase();
    rows.iter()
        .filter(|c| match state {
            "running" => container_state(&c.status) == GState::Running,
            "stopped" => container_state(&c.status) != GState::Running,
            _ => true,
        })
        .filter(|c| {
            t.is_empty()
                || c.name.to_lowercase().contains(&t)
                || c.image.to_lowercase().contains(&t)
                || c.runtime.to_lowercase().contains(&t)
                || c.id.to_lowercase().contains(&t)
        })
        .cloned()
        .collect()
}

async fn wait_for(want: &str, state: GState) -> Option<Container> {
    for _ in 0..30 {
        if let Ok(Some(c)) = find_container(want).await {
            if container_state(&c.status) == state {
                return Some(c);
            }
        }
        gloo_timers::future::TimeoutFuture::new(1000).await;
    }
    None
}

#[derive(Clone, Copy)]
struct Acts {
    ui: crate::ui2::ui::Ui,
    live: crate::ui2::live::Live,
    reload: RwSignal<u32>,
}

impl Acts {
    fn start(self, c: Container) {
        spawn_local(async move {
            match api::start_container(&c.id).await {
                Ok(()) => self.ui.ok(format!("Starting {}", c.name)),
                Err(e) => self.ui.bad(format!(
                    "{} did not start: {}",
                    c.name,
                    plain_error(&e.message)
                )),
            }
            let _ = wait_for(&c.id, GState::Running).await;
            let _ = self.reload.try_update(|n| *n += 1);
            self.live.refresh();
        });
    }
    fn stop(self, c: Container) {
        let a = self;
        let name = c.name.clone();
        a.ui.confirm(DialogSpec {
            title: format!("Stop {name}?"),
            body: "The container is stopped. Programs inside it end. Its data is kept, and you can start it again.".into(),
            confirm: "Stop".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let c = c.clone();
                spawn_local(async move {
                    match api::stop_container(&c.id).await {
                        Ok(()) => a.ui.info(format!("Stopping {}", c.name)),
                        Err(e) => a.ui.bad(format!("{} did not stop: {}", c.name, plain_error(&e.message))),
                    }
                    let _ = wait_for(&c.id, GState::Stopped).await;
                    let _ = a.reload.try_update(|n| *n += 1);
                    a.live.refresh();
                });
            }),
        });
    }
    fn delete(self, c: Container, then_go: Option<&'static str>) {
        let a = self;
        let name = c.name.clone();
        a.ui.confirm(DialogSpec {
            title: format!("Delete {name}?"),
            body: "The container and its files are removed. Volumes you created separately are kept. This cannot be undone.".into(),
            confirm: "Delete".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let c = c.clone();
                spawn_local(async move {
                    match api::delete_container(&c.id).await {
                        Ok(()) => {
                            a.ui.ok(format!("Deleted {}", c.name));
                            a.live.refresh();
                            let _ = a.reload.try_update(|n| *n += 1);
                            if let Some(p) = then_go {
                                links::go(p);
                            }
                        }
                        Err(e) => a.ui.bad(format!("{} was not deleted: {}", c.name, plain_error(&e.message))),
                    }
                });
            }),
        });
    }
}

// ---------------------------------------------------------------------------------------------------------------
// List
// ---------------------------------------------------------------------------------------------------------------

#[component]
pub fn ContainersPage() -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let features = crate::features::use_features();
    let rows = create_rw_signal(Vec::<Container>::new());
    let loaded = create_rw_signal(false);
    let error = create_rw_signal(None::<String>);
    let reload = create_rw_signal(0u32);
    let state = create_rw_signal(query("state").unwrap_or_else(|| "all".into()));
    let text = create_rw_signal(String::new());
    let sort = create_rw_signal::<SortState>(("name", true));
    let selected = create_rw_signal(HashSet::<String>::new());
    let acts = Acts { ui, live, reload };
    // an empty list on a node where no runtime works is not "no containers yet": say what is missing
    let no_runtime = create_rw_signal(false);
    spawn_local(async move {
        if let Ok(r) = api::get_container_runtimes(false).await {
            let _ = no_runtime.try_set(!r.runtimes.iter().any(|p| p.available));
        }
    });
    let seq = store_value(0u32);

    let load = move || {
        let n = seq.get_value() + 1;
        seq.set_value(n);
        spawn_local(async move {
            let r = api::get_containers().await;
            if seq.get_value() != n {
                return; // an older answer must not bring back a deleted row
            }
            match r {
                Ok(list) => {
                    let _ = rows.try_set(list);
                    let _ = error.try_set(None);
                }
                Err(e) => {
                    let _ = error.try_set(Some(plain_error(&e.message)));
                }
            }
            let _ = loaded.try_set(true);
        });
    };
    create_effect(move |_| {
        let _ = reload.get();
        load();
    });
    if let Ok(h) = set_interval_with_handle(
        move || {
            if !web_sys::window()
                .and_then(|w| w.document())
                .is_some_and(|d| d.hidden())
            {
                load();
            }
        },
        std::time::Duration::from_secs(5),
    ) {
        on_cleanup(move || h.clear());
    }

    let shown = Signal::derive(move || filter_rows(&rows.get(), &state.get(), &text.get()));
    let running = Signal::derive(move || {
        rows.with(|r| {
            r.iter()
                .filter(|c| container_state(&c.status) == GState::Running)
                .count()
        })
    });
    let total = Signal::derive(move || rows.with(|r| r.len()));
    let sub = Signal::derive(move || format!("{} running of {}", running.get(), total.get()));

    let measured = move |c: &Container| {
        live.guests.with(|g| {
            g.iter()
                .find(|x| x.kind == Kind::Ct && (x.id == c.id || x.name == c.name))
                .map(|x| (x.cpu_cores_pct, x.mem_used_mb))
        })
    };

    let cols: Vec<Col<Container>> = vec![
        Col::new("name", "Name", |c: &Container| {
            let s = container_state(&c.status);
            view! {
                <a class="nm" href=format!("/containers/{}", urlencoding::encode(&c.id)) data-testid="containers-row">
                    <i class=format!("dot {}", s.class())></i>{c.name.clone()}
                </a>
            }
            .into_view()
        })
        .sort(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
        Col::new("state", "State", |c: &Container| {
            let s = container_state(&c.status);
            view! { <StatusChip state=s.class() label=s.label()/> }.into_view()
        })
        .sort(|a, b| a.status.cmp(&b.status)),
        Col::new("runtime", "Runtime", |c: &Container| view! { <span class="tag">{c.runtime.clone()}</span> }.into_view())
            .sort(|a, b| a.runtime.cmp(&b.runtime))
            .hide_phone(),
        Col::new("image", "Image", |c: &Container| view! { <span class="mono trunc" title=c.image.clone()>{c.image.clone()}</span> }.into_view())
            .sort(|a, b| a.image.cmp(&b.image))
            .hide_phone(),
        Col::new("cpu", "CPU now", move |c: &Container| match measured(c).and_then(|m| m.0) {
            Some(p) => view! { <span class="row"><Bar pct=p style="width:60px"/><span class="num">{fmt::pct(p)}</span></span> }.into_view(),
            None => view! { <span class="faint">"–"</span> }.into_view(),
        })
        .hide_phone()
        .right(),
        Col::new("mem", "Memory", move |c: &Container| {
            let lim = mem_limit_mb(c);
            match measured(c).and_then(|m| m.1) {
                Some(u) if lim > 0 => view! { <span class="num" data-testid="containers-mem">{format!("{} of {}", fmt::mib(u), fmt::mib(lim))}</span> }.into_view(),
                Some(u) => view! { <span class="num" data-testid="containers-mem">{fmt::mib(u)}</span> }.into_view(),
                None if lim > 0 => view! { <span class="faint">{format!("limit {}", fmt::mib(lim))}</span> }.into_view(),
                None => view! { <span class="faint">"–"</span> }.into_view(),
            }
        })
        .hide_phone()
        .right(),
    ];

    let actions: crate::ui2::components::table::RowActions<Container> = Rc::new(
        move |c: &Container| {
            let up = container_state(&c.status) == GState::Running;
            let c1 = c.clone();
            let c2 = c.clone();
            let cid = urlencoding::encode(&c.id).into_owned();
            let rt = c.runtime.clone();
            let items = {
                let c = c.clone();
                Callback::new(move |_: ()| {
                    let mut v = vec![
                        MenuEntry::Item(
                            MenuItem::new("Open", {
                                let id = c.id.clone();
                                move || {
                                    links::go(&format!("/containers/{}", urlencoding::encode(&id)))
                                }
                            })
                            .icon("ct"),
                        ),
                        MenuEntry::Item(
                            MenuItem::new("Logs", {
                                let id = c.id.clone();
                                move || {
                                    links::go(&format!(
                                        "/containers/{}/logs",
                                        urlencoding::encode(&id)
                                    ))
                                }
                            })
                            .icon("task"),
                        ),
                    ];
                    if has_system_console(&c.runtime) {
                        v.push(MenuEntry::Item(
                            MenuItem::new("System console", {
                                let id = c.id.clone();
                                move || {
                                    links::go(&format!(
                                        "/containers/{}/console",
                                        urlencoding::encode(&id)
                                    ))
                                }
                            })
                            .icon("console"),
                        ));
                    }
                    v.push(MenuEntry::Sep);
                    let cc = c.clone();
                    v.push(MenuEntry::Item(
                        MenuItem::new("Delete", move || acts.delete(cc.clone(), None))
                            .danger()
                            .icon("trash"),
                    ));
                    v
                })
            };
            view! {
            {if up {
                view! {
                    <a class="btn sm icon ghost" title="Terminal" aria-label="Terminal" href=format!("/containers/{cid}/exec") data-testid="containers-terminal"><crate::ui2::icons::Icon name="term" class="sm"/></a>
                    <button class="btn sm icon ghost" type="button" title="Stop" aria-label="Stop" data-testid="containers-stop" on:click=move |_| acts.stop(c1.clone())><crate::ui2::icons::Icon name="stop" class="sm"/></button>
                }.into_view()
            } else {
                view! {
                    <button class="btn sm icon ghost" type="button" title="Start" aria-label="Start" data-testid="containers-start" on:click=move |_| acts.start(c2.clone())><crate::ui2::icons::Icon name="play" class="sm"/></button>
                }.into_view()
            }}
            <MenuButton items=items icon="dots" icon_only=true right=true label=format!("More actions for {rt}")/>
        }
        .into_view()
        },
    );

    let bulk: Rc<dyn Fn(Vec<Container>) -> View> = Rc::new(move |chosen: Vec<Container>| {
        let to_start: Vec<Container> = chosen
            .iter()
            .filter(|c| container_state(&c.status) != GState::Running)
            .cloned()
            .collect();
        let to_stop: Vec<Container> = chosen
            .iter()
            .filter(|c| container_state(&c.status) == GState::Running)
            .cloned()
            .collect();
        let all = chosen.clone();
        view! {
            <Btn sm=true icon="play" testid="containers-bulk-start" disabled=to_start.is_empty()
                on_click=Callback::new(move |_| for c in to_start.clone() { acts.start(c) })>"Start"</Btn>
            <Btn sm=true icon="stop" testid="containers-bulk-stop" disabled=to_stop.is_empty()
                on_click=Callback::new(move |_| for c in to_stop.clone() { acts.stop(c) })>"Stop"</Btn>
            <Btn sm=true kind="danger" icon="trash" testid="containers-bulk-delete"
                on_click=Callback::new(move |_| for c in all.clone() { acts.delete(c, None) })>"Delete"</Btn>
        }
        .into_view()
    });

    let tabs = Signal::derive(move || area_tabs(&features, "/containers"));

    view! {
            <div class="page" data-testid="containers-page">
                <PageHead title="Containers" sub=sub>
                    <LinkBtn href="/containers/create".to_string() kind="pri" icon="plus">"Create container"</LinkBtn>
                </PageHead>
                {move || view! { <Tabs tabs=tabs.get() active="/containers".to_string()/> }}
                <div class="row" style="margin:10px 0;flex-wrap:wrap">
                    <Chip label="All" count=Signal::derive(move || Some(total.get())) on=Signal::derive(move || state.get() == "all") on_click=Callback::new(move |_| state.set("all".into()))/>
                    <Chip label="Running" count=Signal::derive(move || Some(running.get())) on=Signal::derive(move || state.get() == "running") on_click=Callback::new(move |_| state.set("running".into()))/>
                    <Chip label="Stopped" count=Signal::derive(move || Some(total.get() - running.get())) on=Signal::derive(move || state.get() == "stopped") on_click=Callback::new(move |_| state.set("stopped".into()))/>
                    <input class="in" type="search" placeholder="Find by name, image or runtime" aria-label="Find a container" data-testid="containers-search"
                        prop:value=move || text.get() on:input=move |e| text.set(event_target_value(&e))/>
                </div>
                {move || error.get().map(|e| view! {
                    <ErrorState title="The container list is not available" what=e.clone()
                        next="Check that a container runtime (Docker, Podman, LXC, LXD or Incus) is installed and running on this node."
                        detail=e/>
                })}
                {move || (loaded.get() && error.get().is_none() && total.get() == 0).then(|| {
                    if no_runtime.get() {
                        view! {
                            <EmptyState icon="ct" title="No container runtime is working on this node" text="Install and start Docker, Podman, LXC, LXD or Incus on the node. The create page lists what each one is missing.">
                                <LinkBtn href="/containers/create".to_string() kind="pri">"See what is missing"</LinkBtn>
                            </EmptyState>
                        }.into_view()
                    } else {
                        view! {
                            <EmptyState icon="ct" title="No containers yet" text="Create one from an image or a template; it starts in seconds.">
                                <LinkBtn href="/containers/create".to_string() kind="pri" icon="plus">"Create container"</LinkBtn>
                            </EmptyState>
                        }.into_view()
                    }
                })}
                <div style:display={move || if total.get() > 0 { "" } else { "none" }}>
                    <DataTable rows=shown cols=cols key=|c: &Container| c.id.clone() sort=sort selected=selected actions=actions.clone()
                        bulk=bulk.clone() testid="containers-table" label="Containers"
                        empty=Rc::new(move || Fragment::new(vec![view! { <EmptyState title="Nothing matches" text="Clear the filter to see every container."/> }.into_view()])) as ChildrenFn/>
    </div>
            </div>
        }
}

// ---------------------------------------------------------------------------------------------------------------
// One container
// ---------------------------------------------------------------------------------------------------------------

#[component]
pub fn ContainerPage(tab: &'static str) -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let id = Signal::derive(move || use_param("id").unwrap_or_default());
    let ct = create_rw_signal(None::<Container>);
    let missing = create_rw_signal(false);
    let error = create_rw_signal(None::<String>);
    let reload = create_rw_signal(0u32);
    let acts = Acts { ui, live, reload };
    let seq = store_value(0u32);

    let load = move || {
        let want = id.get_untracked();
        let n = seq.get_value() + 1;
        seq.set_value(n);
        spawn_local(async move {
            let r = find_container(&want).await;
            if seq.get_value() != n {
                return;
            }
            match r {
                Ok(Some(c)) => {
                    crate::titles::set_subject(&c.name);
                    let _ = ct.try_set(Some(c));
                    let _ = missing.try_set(false);
                    let _ = error.try_set(None);
                }
                Ok(None) => {
                    let _ = missing.try_set(true);
                }
                Err(e) => {
                    let _ = error.try_set(Some(plain_error(&e.message)));
                }
            }
        });
    };
    create_effect(move |_| {
        let _ = reload.get();
        let _ = id.get();
        load();
    });
    if let Ok(h) = set_interval_with_handle(
        move || {
            if !web_sys::window()
                .and_then(|w| w.document())
                .is_some_and(|d| d.hidden())
            {
                load();
            }
        },
        std::time::Duration::from_secs(5),
    ) {
        on_cleanup(move || h.clear());
    }

    let runtime = create_memo(move |_| {
        ct.with(|c| c.as_ref().map(|c| c.runtime.to_lowercase()))
            .unwrap_or_else(|| query("runtime").unwrap_or_default())
    });
    let state = create_memo(move |_| {
        ct.with(|c| c.as_ref().map(|c| container_state(&c.status)))
            .unwrap_or(GState::Unknown)
    });
    let name = create_memo(move |_| {
        ct.with(|c| c.as_ref().map(|c| c.name.clone()))
            .unwrap_or_else(|| id.get())
    });
    let known = create_memo(move |_| ct.with(|c| c.is_some()));

    let tabs = Signal::derive(move || {
        let b = format!("/containers/{}", urlencoding::encode(&id.get()));
        vec![
            (b.clone(), "Summary".to_string(), None),
            (format!("{b}/logs"), "Logs".to_string(), None),
            (format!("{b}/exec"), "Terminal".to_string(), None),
        ]
    });
    let here = Signal::derive(move || {
        let b = format!("/containers/{}", urlencoding::encode(&id.get()));
        match tab {
            "logs" => format!("{b}/logs"),
            "terminal" => format!("{b}/exec"),
            _ => b,
        }
    });

    let more = Callback::new(move |_: ()| {
        let mut v: Vec<MenuEntry> = Vec::new();
        let Some(c) = ct.get_untracked() else {
            return v;
        };
        let cid = urlencoding::encode(&c.id).into_owned();
        if has_system_console(&c.runtime) {
            let p = format!("/containers/{cid}/console");
            v.push(MenuEntry::Item(
                MenuItem::new("System console (full screen)", move || links::go(&p))
                    .icon("console"),
            ));
        }
        let p = format!("/containers/{cid}/firewall");
        v.push(MenuEntry::Item(
            MenuItem::new("Firewall rules", move || links::go(&p)).icon("fw"),
        ));
        if c.runtime == "lxc" {
            let p = format!("/containers/{cid}/lxc");
            v.push(MenuEntry::Item(
                MenuItem::new("LXC settings, snapshots and clone", move || links::go(&p))
                    .icon("snap"),
            ));
        }
        if crate::features::use_features().has("cluster") {
            let p = format!("/ha/migration?guest={cid}&type=container");
            v.push(MenuEntry::Item(
                MenuItem::new("Move to another node", move || links::go(&p)).icon("move"),
            ));
        }
        v.push(MenuEntry::Sep);
        let cc = c.clone();
        v.push(MenuEntry::Item(
            MenuItem::new("Delete", move || {
                acts.delete(cc.clone(), Some("/containers"))
            })
            .danger()
            .icon("trash"),
        ));
        v
    });

    view! {
        <div class="page" data-testid="container-page">
            <div class="faint" style="margin-bottom:6px">
                <a href="/containers" rel=links::rel("/containers")>"Containers"</a>{move || format!(" › {}", name.get())}
            </div>
            {move || missing.get().then(|| view! {
                <EmptyState icon="ct" title="There is no such container on this node" text=format!("\"{}\" may have been deleted or moved to another node.", id.get())>
                    <LinkBtn href="/containers".to_string() kind="pri">"Show all containers"</LinkBtn>
                </EmptyState>
            })}
            {move || error.get().map(|e| view! { <Banner kind="crit">{format!("Could not load the container: {e}")}</Banner> })}
            {move || known.get().then(|| view! {
                <div class="row" style="margin-bottom:10px;flex-wrap:wrap" data-testid="container-head">
                    <h2 data-testid="container-name">{move || name.get()}</h2>
                    <span data-testid="container-state">{move || view! { <StatusChip state=state.get().class() label=state.get().label()/> }}</span>
                    <Tag text=runtime.get_untracked()/>
                    <span class="grow"></span>
                    {move || match state.get() {
                        GState::Running | GState::Paused => view! {
                            <Btn icon="stop" testid="container-stop" on_click=Callback::new(move |_| if let Some(c) = ct.get_untracked() { acts.stop(c) })>"Stop"</Btn>
                        }.into_view(),
                        _ => view! {
                            <Btn kind="pri" icon="play" testid="container-start" on_click=Callback::new(move |_| if let Some(c) = ct.get_untracked() { acts.start(c) })>"Start"</Btn>
                        }.into_view(),
                    }}
                    {move || (state.get() == GState::Running).then(|| view! {
                        <a class="btn" href=format!("/containers/{}/exec", urlencoding::encode(&id.get())) data-testid="container-terminal"><crate::ui2::icons::Icon name="term" class="sm"/>"Terminal"</a>
                    })}
                    <MenuButton items=more icon="dots" icon_only=true right=true label="More" testid="container-more"/>
                </div>
                {move || view! { <Tabs tabs=tabs.get() active=here/> }}
                <div style="margin-top:12px">
                    {match tab {
                        "logs" => view! { <LogsTab id=id runtime=runtime/> }.into_view(),
                        "terminal" => view! { <TerminalTab id=id runtime=runtime state=state acts=acts ct=ct/> }.into_view(),
                        _ => view! { <SummaryTab ct=ct id=id/> }.into_view(),
                    }}
                </div>
            })}
        </div>
    }
}

#[component]
fn SummaryTab(ct: RwSignal<Option<Container>>, id: Signal<String>) -> impl IntoView {
    let live = use_live();
    let range = create_rw_signal("24h");
    let measured = move || {
        let c = ct.get()?;
        live.guests.with(|g| {
            g.iter()
                .find(|x| x.kind == Kind::Ct && (x.id == c.id || x.name == c.name))
                .map(|x| (x.cpu_cores_pct, x.mem_used_mb))
        })
    };
    let hist = create_local_resource(
        move || {
            (
                id.get(),
                range.get(),
                live.last_ok_ms.get().map(|m| (m / 60000.0) as i64),
            )
        },
        |(id, r, _)| async move {
            let k = format!("container.{id}.cpu.usage");
            history::fetch(&[k.as_str()], Range::from_key(r), clock::now())
                .await
                .ok()
        },
    );
    let series = Signal::derive(move || {
        hist.get()
            .flatten()
            .map(|h| {
                vec![Series {
                    name: "CPU".into(),
                    color: "var(--s1)",
                    points: h.series[0].clone(),
                }]
            })
            .unwrap_or_default()
    });
    let times = Signal::derive(move || hist.get().flatten().map(|h| h.times).unwrap_or_default());
    let has_hist = Signal::derive(move || hist.get().flatten().is_some_and(|h| h.has_data()));
    view! {
        <div class="cols2" data-testid="container-summary" style="display:grid;grid-template-columns:repeat(auto-fit,minmax(340px,1fr));gap:14px">
            <Card title="Details" icon="ct">
                {move || ct.get().map(|c| {
                    let lim_mem = mem_limit_mb(&c);
                    view! {
                        <div class="kv">
                            <div class="k">"Name"</div><div data-testid="sum-name">{c.name.clone()}</div>
                            <div class="k">"ID"</div><div><code>{c.id.clone()}</code></div>
                            <div class="k">"Runtime"</div><div data-testid="sum-runtime">{c.runtime.clone()}</div>
                            <div class="k">{if is_oci(&c.runtime) { "Image" } else { "Template" }}</div><div><code>{c.image.clone()}</code></div>
                            <div class="k">"State"</div><div data-testid="sum-state">{c.status.clone()}</div>
                            <div class="k">"CPU limit"</div><div data-testid="sum-cpu-limit">{limit(c.cpus as u64, "vCPU")}</div>
                            <div class="k">"Memory limit"</div><div data-testid="sum-mem-limit">{if lim_mem == 0 { "no limit".to_string() } else { fmt::mib(lim_mem) }}</div>
                            <div class="k">"Created"</div><div>{c.created_at.as_deref().and_then(clock::parse_iso).map(clock::date_time).unwrap_or_else(|| "–".to_string())}</div>
                        </div>
                    }
                })}
            </Card>
            <Card title="Right now" icon="cpu" sub=Signal::derive(|| "from the node, every 5 s".to_string())>
                {move || match measured() {
                    Some((cpu, mem)) => {
                        let lim = ct.get().map(|c| mem_limit_mb(&c)).unwrap_or(0);
                        view! {
                            <div class="kv">
                                <div class="k">"Processor"</div>
                                <div>{match cpu { Some(p) => view! { <span class="row"><Bar pct=p style="width:140px"/><span class="num" data-testid="sum-cpu-now">{fmt::pct(p)}</span></span> }.into_view(), None => view! { <span class="faint">"not measured"</span> }.into_view() }}</div>
                                <div class="k">"Memory"</div>
                                <div>{match mem {
                                    Some(u) if lim > 0 => view! { <span class="row"><Bar pct=fmt::share(u, lim) * 100.0 style="width:140px"/><span class="num" data-testid="sum-mem-now">{format!("{} of {}", fmt::mib(u), fmt::mib(lim))}</span></span> }.into_view(),
                                    Some(u) => view! { <span class="num" data-testid="sum-mem-now">{fmt::mib(u)}</span> }.into_view(),
                                    None => view! { <span class="faint">"not measured"</span> }.into_view(),
                                }}</div>
                            </div>
                        }.into_view()
                    }
                    None => view! { <p class="muted" data-testid="sum-not-running">"Nothing is measured while the container is stopped."</p> }.into_view(),
                }}
            </Card>
            <Card title="Processor over time" icon="cpu"
                right=Rc::new(move || Fragment::new(vec![view! { <crate::ui2::components::Seg options=vec![("1h", "1 h"), ("24h", "24 h"), ("7d", "7 d")] value=range/> }.into_view()])) as ChildrenFn>
                {move || if has_hist.get() {
                    view! { <Chart series=series times=times unit=Unit::Percent max=Some(100.0) height=140 label="Container processor use"/> }.into_view()
                } else {
                    view! { <p class="muted" data-testid="sum-no-history">"No history is stored for this container yet. The node records it while the container runs."</p> }.into_view()
                }}
            </Card>
        </div>
    }
}

#[component]
fn LogsTab(id: Signal<String>, runtime: Memo<String>) -> impl IntoView {
    let ctl = TermCtl::new();
    view! {
        <div data-testid="container-logs">
            <div class="row" style="margin-bottom:8px;flex-wrap:wrap"><TermBar ctl=ctl mode=Mode::Logs/>
                {move || ctl.note.get().map(|n| view! { <span class="muted" data-testid="term-note">{n}</span> })}</div>
            <Terminal mode=Mode::Logs id=id runtime=Signal::derive(move || runtime.get()) command=Signal::derive(String::new) ctl=ctl/>
        </div>
    }
}

#[component]
fn TerminalTab(
    id: Signal<String>,
    runtime: Memo<String>,
    state: Memo<GState>,
    acts: Acts,
    ct: RwSignal<Option<Container>>,
) -> impl IntoView {
    let ctl = TermCtl::new();
    let cmd = create_rw_signal("/bin/sh".to_string());
    let running = create_memo(move |_| state.get() == GState::Running);
    // connect when the container runs, again if it starts later
    create_effect(move |prev: Option<bool>| {
        let now = running.get();
        if now && prev != Some(true) {
            ctl.reconnect();
        }
        now
    });
    view! {
        <div data-testid="container-terminal-tab">
            {move || if !running.get() {
                view! {
                    <EmptyState icon="term" title="The container is not running" text="A terminal needs a running container. Start it and the terminal opens by itself.">
                        <Btn kind="pri" icon="play" testid="terminal-start" on_click=Callback::new(move |_| if let Some(c) = ct.get_untracked() { acts.start(c) })>"Start it"</Btn>
                    </EmptyState>
                }.into_view()
            } else {
                view! {
                    <div class="row" style="margin-bottom:8px;flex-wrap:wrap">
                        <TermBar ctl=ctl mode=Mode::Exec/>
                        <label class="row muted">"Runs "
                            <input class="in mono" type="text" style="width:160px" placeholder="/bin/sh" aria-label="Command to run" data-testid="terminal-command"
                                prop:value=move || cmd.get() on:input=move |e| cmd.set(event_target_value(&e))
                                on:keydown=move |e| if e.key() == "Enter" { ctl.reconnect() }/></label>
                        {move || has_system_console(&runtime.get()).then(|| view! {
                            <a class="btn sm" href=format!("/containers/{}/console", urlencoding::encode(&id.get())) data-testid="terminal-system-console">"System console"</a>
                        })}
                        {move || ctl.note.get().map(|n| view! { <span class="muted" data-testid="term-note">{n}</span> })}
                    </div>
                    <Terminal mode=Mode::Exec id=id runtime=Signal::derive(move || runtime.get()) command=cmd ctl=ctl/>
                    <p class="faint" style="margin-top:6px">"Type straight into the black box. Ctrl+C and Ctrl+D work. Change the command above and press Enter to run something else."</p>
                }.into_view()
            }}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: &str, status: &str, image: &str, rt: &str) -> Container {
        Container {
            id: name.into(),
            vmid: String::new(),
            name: name.into(),
            hostname: String::new(),
            node: String::new(),
            runtime: rt.into(),
            image: image.into(),
            status: status.into(),
            cpus: 1,
            maxmem: 0,
            memory: 512,
            created_at: None,
        }
    }

    #[test]
    fn filters_by_state_and_text() {
        let rows = vec![
            c("web", "running", "nginx:1", "podman"),
            c("db", "exited", "postgres:16", "docker"),
            c("ct1", "stopped", "alpine", "lxc"),
        ];
        assert_eq!(filter_rows(&rows, "all", "").len(), 3);
        assert_eq!(filter_rows(&rows, "running", "").len(), 1);
        assert_eq!(filter_rows(&rows, "stopped", "").len(), 2);
        assert_eq!(filter_rows(&rows, "all", "POSTGRES")[0].name, "db");
        assert_eq!(filter_rows(&rows, "all", "lxc")[0].name, "ct1");
        assert!(filter_rows(&rows, "running", "db").is_empty());
    }

    #[test]
    fn limits_say_no_limit() {
        assert_eq!(limit(0, "MB"), "no limit");
        assert_eq!(limit(2, "vCPU"), "2 vCPU");
        let mut x = c("a", "running", "i", "podman");
        x.memory = 0;
        x.maxmem = 256 * 1024 * 1024;
        assert_eq!(mem_limit_mb(&x), 256);
    }
}

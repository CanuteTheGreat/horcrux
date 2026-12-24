//! The guest list: every VM and container on one page, with the numbers that move (CPU, memory) from the shared live
//! store, a search box, state chips that are also URL filters (`/vms?state=running`), tags, row actions on hover, a row
//! menu and a bulk bar. Sorted by the number the clicked column shows.

use super::super::super::actions;
use super::super::super::components::{
    Bar, Btn, Chip, Col, DataTable, EmptyState, MenuButton, PageHead, Seg, Skeleton, SortState,
};
use super::super::super::live::{use_live, GState, Guest, Kind};
use super::super::super::ui::{use_ui, DialogSpec};
use super::super::super::{fmt, links};
use super::common::*;
use crate::api;
use leptos::*;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

fn initial(param: &str) -> String {
    web_sys::window()
        .and_then(|w| w.location().search().ok())
        .and_then(|s| {
            s.trim_start_matches('?')
                .split('&')
                .find_map(|kv| kv.strip_prefix(&format!("{param}=")).map(str::to_string))
        })
        .map(|v| urlencoding::decode(&v).map(|c| c.into_owned()).unwrap_or(v))
        .unwrap_or_default()
}

/// Keep the filter in the address bar so a filtered list can be bookmarked and shared.
fn put_query(state: &str, q: &str) {
    let mut parts = Vec::new();
    if !state.is_empty() {
        parts.push(format!("state={state}"));
    }
    if !q.is_empty() {
        parts.push(format!("q={}", urlencoding::encode(q)));
    }
    if let Some(w) = web_sys::window() {
        if let Ok(h) = w.history() {
            let path = w.location().pathname().unwrap_or_default();
            let url = if parts.is_empty() {
                path
            } else {
                format!("{path}?{}", parts.join("&"))
            };
            let _ = h.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&url));
        }
    }
}

pub fn matches_state(g: &Guest, state: &str) -> bool {
    match state {
        "running" => g.state == GState::Running,
        "stopped" => matches!(g.state, GState::Stopped | GState::Unknown),
        "paused" => g.state == GState::Paused,
        "failed" => g.state == GState::Failed,
        _ => true,
    }
}

pub fn matches_text(g: &Guest, tags: &[String], q: &str) -> bool {
    let q = q.trim().to_lowercase();
    q.is_empty()
        || g.name.to_lowercase().contains(&q)
        || g.id.to_lowercase().contains(&q)
        || tags.iter().any(|t| t.to_lowercase().contains(&q))
}

fn by_name(a: &Guest, b: &Guest) -> std::cmp::Ordering {
    a.name.to_lowercase().cmp(&b.name.to_lowercase())
}
fn by_id(a: &Guest, b: &Guest) -> std::cmp::Ordering {
    a.id.cmp(&b.id)
}
fn by_state(a: &Guest, b: &Guest) -> std::cmp::Ordering {
    a.state.label().cmp(b.state.label())
}
fn by_cpu(a: &Guest, b: &Guest) -> std::cmp::Ordering {
    a.cpu_cores_pct
        .unwrap_or(-1.0)
        .total_cmp(&b.cpu_cores_pct.unwrap_or(-1.0))
}
fn by_mem(a: &Guest, b: &Guest) -> std::cmp::Ordering {
    a.mem_used_mb.unwrap_or(0).cmp(&b.mem_used_mb.unwrap_or(0))
}
fn by_cpus(a: &Guest, b: &Guest) -> std::cmp::Ordering {
    a.cpus.cmp(&b.cpus)
}

fn bulk_power(
    ui: super::super::super::ui::Ui,
    live: super::super::super::live::Live,
    rows: Vec<Guest>,
    start: bool,
) {
    let n = rows.len();
    let todo: Vec<Guest> = rows
        .into_iter()
        .filter(|g| if start { !is_up(g) } else { is_up(g) })
        .collect();
    if todo.is_empty() {
        ui.info(if start {
            "All of the selected guests are already running."
        } else {
            "None of the selected guests is running."
        });
        return;
    }
    let names = todo
        .iter()
        .take(4)
        .map(|g| g.name.clone())
        .collect::<Vec<_>>()
        .join(", ");
    let more = if todo.len() > 4 {
        format!(" and {} more", todo.len() - 4)
    } else {
        String::new()
    };
    let run = Callback::new(move |_| {
        let todo = todo.clone();
        spawn_local(async move {
            let (mut ok, mut bad) = (0, Vec::new());
            for g in todo {
                let r = match (g.kind, start) {
                    (Kind::Vm, true) => api::start_vm(&g.id).await,
                    (Kind::Ct, true) => api::start_container(&g.id).await,
                    (Kind::Vm, false) => api::shutdown_vm(&g.id, 120, false).await.map(|_| ()),
                    (Kind::Ct, false) => api::stop_container(&g.id).await,
                };
                match r {
                    Ok(()) => ok += 1,
                    Err(e) => bad.push(format!("{}: {}", g.name, err_text(&e))),
                }
            }
            if bad.is_empty() {
                ui.ok(format!(
                    "{} {}",
                    if start { "Started" } else { "Shutting down" },
                    fmt::plural(ok, "guest")
                ));
            } else {
                ui.bad(format!(
                    "{ok} done, {} failed. {}",
                    bad.len(),
                    bad.join("; ")
                ));
            }
            live.refresh();
        });
    });
    let _ = n;
    ui.confirm(DialogSpec {
        title: format!("{} {}?", if start { "Start" } else { "Shut down" }, names.clone() + &more),
        body: if start {
            "Each one is started now, one after the other. A guest that cannot start is reported with the reason; the others still start.".into()
        } else {
            "Each one gets a normal shutdown request. Guests that ignore it keep running; nothing is forced.".into()
        },
        confirm: if start { "Start".into() } else { "Shut down".into() },
        danger: !start,
        on_confirm: run,
    });
}

#[component]
pub fn GuestList() -> impl IntoView {
    provide_dlg();
    let cx = Ctx::get();
    let live = use_live();
    let ui = use_ui();
    let state = create_rw_signal(initial("state"));
    let q = create_rw_signal(initial("q"));
    let kind = create_rw_signal("");
    let sort: RwSignal<SortState> = create_rw_signal(("name", true));
    let selected = create_rw_signal(HashSet::<String>::new());
    create_effect(move |_| put_query(&state.get(), &q.get()));

    // tags come from the inventory: one request, refreshed with the list
    let tags = create_rw_signal(HashMap::<String, Vec<String>>::new());
    let tag_load = move || {
        spawn_local(async move {
            if let Ok(r) = api::search_resources("", "", "", "").await {
                tags.put(r.into_iter().map(|x| (x.id, x.tags)).collect());
            }
        });
    };
    tag_load();

    // disk sizes come from the VM configurations (the live store does not carry them)
    let disks = create_rw_signal(HashMap::<String, u64>::new());
    create_effect(move |_| {
        live.kick.get();
        spawn_local(async move {
            if let Ok(v) = api::get_vms().await {
                disks.put(
                    v.into_iter()
                        .map(|c| (c.id, c.disks.iter().map(|d| d.size_gb).sum()))
                        .collect(),
                );
            }
        });
    });
    let all = Signal::derive(move || live.guests.get());
    let counts = Signal::derive(move || {
        let g = all.get();
        let c = |s: &str| g.iter().filter(|x| matches_state(x, s)).count();
        (
            g.len(),
            c("running"),
            c("stopped"),
            c("paused"),
            c("failed"),
        )
    });
    let shown = Signal::derive(move || {
        let (st, text, k) = (state.get(), q.get(), kind.get());
        let t = tags.get();
        all.get()
            .into_iter()
            .filter(|g| matches_state(g, &st))
            .filter(|g| k.is_empty() || (k == "vm") == (g.kind == Kind::Vm))
            .filter(|g| matches_text(g, t.get(&g.id).map(|v| v.as_slice()).unwrap_or(&[]), &text))
            .collect::<Vec<_>>()
    });

    let cols: Vec<Col<Guest>> = vec![
        Col::new("name", "Name", move |g: &Guest| {
            let href = links::guest(g);
            let rel = links::rel(&href);
            let why = g.failed.clone();
            view! {
                <a class="nm" href=href rel=rel data-testid="guests-row-name">{g.name.clone()}</a>
                {why.map(|w| view! { <div class="small crit-t trunc" title=w.clone()>{w}</div> })}
            }
            .into_view()
        })
        .sort(by_name),
        Col::new("id", "ID", |g: &Guest| view! { <span class="muted mono">{g.id.clone()}</span> }.into_view())
            .sort(by_id)
            .hide_phone(),
        Col::new("kind", "Type", |g: &Guest| {
            view! { <span class="muted">{if g.kind == Kind::Vm { "VM" } else { "Container" }}</span> }.into_view()
        })
        .hide_phone(),
        Col::new("state", "State", |g: &Guest| state_chip(g)).sort(by_state),
        Col::new("cpu", "CPU", |g: &Guest| match g.cpu_cores_pct {
            Some(p) => view! {
                <span class="row nw" data-testid="guests-cpu"><Bar pct=p tone=tone(p) style="width:70px" label=format!("CPU {:.0} %", p)/>
                    <span class="mono">{format!("{:.0} %", p)}</span></span>
            }
            .into_view(),
            None => view! { <span class="faint" title="Measured while it runs">"–"</span> }.into_view(),
        })
        .sort(by_cpu),
        Col::new("mem", "Memory", |g: &Guest| match mem_pct(g) {
            Some(p) => view! {
                <span class="row nw" data-testid="guests-mem"><Bar pct=p tone=tone(p) style="width:70px" label=format!("Memory {:.0} %", p)/>
                    <span class="mono">{mem_text(g)}</span></span>
            }
            .into_view(),
            None => view! { <span class="muted mono" data-testid="guests-mem">{mem_text(g)}</span> }.into_view(),
        })
        .sort(by_mem),
        Col::new("disk", "Disk", move |g: &Guest| {
            let id = g.id.clone();
            let vm = g.kind == Kind::Vm;
            view! { <span class="mono muted" data-testid="guests-disk">{move || if !vm { "–".to_string() } else { disks.with(|d| d.get(&id).map(|gb| format!("{gb} GB")).unwrap_or_else(|| "–".into())) }}</span> }.into_view()
        })
        .sort(|a: &Guest, b: &Guest| a.id.cmp(&b.id))
        .hide_phone(),
        Col::new("cpus", "vCPUs", |g: &Guest| view! { <span class="mono">{g.cpus}</span> }.into_view())
            .sort(by_cpus)
            .right()
            .hide_phone(),
        Col::new("tags", "Tags", move |g: &Guest| {
            let id = g.id.clone();
            view! { <span class="row">{move || tags.with(|t| t.get(&id).cloned().unwrap_or_default()).into_iter().map(|x| view! { <span class="tag">{x}</span> }).collect_view()}</span> }.into_view()
        })
        .hide_phone(),
    ];

    let actions_cell: Rc<dyn Fn(&Guest) -> View> = Rc::new(move |g: &Guest| {
        let g = g.clone();
        let up = is_up(&g);
        let g_power = g.clone();
        let g_menu = g.clone();
        view! {
            <a class="btn sm icon" href=links::console(&g) rel=links::rel(&links::console(&g)) title="Open console" aria-label=format!("Open console of {}", g.name)><crate::ui2::icons::Icon name="console" class="sm"/></a>
            {if up {
                view! { <Btn sm=true icon_only=true icon="power" title="Shut down" testid="guests-shutdown" on_click=Callback::new(move |_| actions::shutdown(ui, live, g_power.clone()))/> }.into_view()
            } else {
                view! { <Btn sm=true icon_only=true icon="play" title="Start" testid="guests-start" on_click=Callback::new(move |_| actions::start(ui, live, g_power.clone()))/> }.into_view()
            }}
            <MenuButton icon="dots" icon_only=true right=true label="More actions" testid="guests-menu"
                items=Callback::new(move |_| menu_for(cx, &g_menu))/>
        }
        .into_view()
    });

    let bulk: Rc<dyn Fn(Vec<Guest>) -> View> = Rc::new(move |rows: Vec<Guest>| {
        let r1 = rows.clone();
        let r2 = rows;
        view! {
            <Btn sm=true icon="play" testid="bulk-start" on_click=Callback::new(move |_| bulk_power(ui, live, r1.clone(), true))>"Start"</Btn>
            <Btn sm=true icon="power" testid="bulk-shutdown" on_click=Callback::new(move |_| bulk_power(ui, live, r2.clone(), false))>"Shut down"</Btn>
        }
        .into_view()
    });

    let chip = move |label: &'static str, key: &'static str, n: Signal<Option<usize>>| {
        view! { <Chip label=label count=n on=Signal::derive(move || state.get() == key) on_click=Callback::new(move |_| state.set(key.to_string()))/> }
    };

    view! {
        <div class="page" data-testid="guests">
            <PageHead title="Guests" sub=Signal::derive(move || { let c = counts.get(); format!("{} · {} running", fmt::plural(c.0, "guest"), c.1) })>
                <super::sandbox::SandboxLaunch/>
                <MenuButton label="More" icon="dots" right=true testid="guests-more" items=Callback::new(move |_| more_menu())/>
                <a class="btn" href=links::create_container() rel=links::rel(links::create_container()) data-testid="guests-create-ct">"Create container"</a>
                <a class="btn pri" href=links::create_vm() rel=links::rel(links::create_vm()) data-testid="guests-create-vm">"Create VM"</a>
            </PageHead>
            <super::sandbox::LibvirtNotes/>
            <div class="toolbar">
                <label class="field" style="min-width:240px"><crate::ui2::icons::Icon name="search" class="sm"/>
                    <input type="search" placeholder="Search name, ID or tag" aria-label="Search guests" data-testid="guests-search"
                        prop:value=move || q.get() on:input=move |e| q.set(event_target_value(&e))/></label>
                <span class="chips">
                    {chip("All", "", Signal::derive(move || Some(counts.get().0)))}
                    {chip("Running", "running", Signal::derive(move || Some(counts.get().1)))}
                    {chip("Stopped", "stopped", Signal::derive(move || Some(counts.get().2)))}
                    {chip("Paused", "paused", Signal::derive(move || Some(counts.get().3)))}
                    {chip("Failed", "failed", Signal::derive(move || Some(counts.get().4)))}
                </span>
                <Seg options=vec![("", "All"), ("vm", "VMs"), ("ct", "Containers")] value=kind/>
            </div>
            {move || (!live.loaded.get()).then(|| view! { <Skeleton lines=6/> })}
            {move || live.loaded.get().then(|| { let cols_now = cols_clone(&cols); view! {
                <DataTable rows=shown cols=cols_now key=|g: &Guest| g.id.clone() sort=sort selected=selected
                    actions=actions_cell.clone() bulk=bulk.clone() testid="guests-table" label="Guests"
                    empty=Rc::new(move || {
                        let none = all.get().is_empty();
                        Fragment::new(vec![view! {
                            <EmptyState icon="vm" title=if none { "No guests yet" } else { "Nothing matches" }
                                text=if none { "Create a VM or a container to see it here." } else { "Change the search or the state filter to see more." }>
                                {none.then(|| view! { <a class="btn pri" href=links::create_vm() rel=links::rel(links::create_vm())>"Create VM"</a> })}
                            </EmptyState>
                        }.into_view()])
                    }) as ChildrenFn/>
            } })}
            <GuestDialogs/>
        </div>
    }
}

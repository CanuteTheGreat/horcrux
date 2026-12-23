//! The object tree: host, virtual machines, containers, storage. Filter box (`/` focuses it) and chips (All, Running,
//! Stopped, Needs a look). A row is a state dot, an icon, the name first, the short id second; hovering shows quick actions.
//! Counts and states come from `Live`; the tree draws nothing the node did not report.

use super::super::icons::Icon;
use super::super::live::{use_live, GState, Guest, Kind};
use super::super::{fmt, links, ui::use_ui};
use crate::api;
use leptos::*;

/// Does a guest match the typed filter? Every word must be found in the name, id, state or kind.
pub fn matches(g: &Guest, q: &str) -> bool {
    let q = q.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let hay = format!(
        "{} {} {} {}",
        g.name,
        g.id,
        g.state.label(),
        if g.kind == Kind::Vm {
            "vm virtual machine"
        } else {
            "container"
        }
    )
    .to_lowercase();
    q.split_whitespace().all(|w| hay.contains(w))
}

pub fn chip_matches(g: &Guest, chip: &str) -> bool {
    match chip {
        "running" => g.state == GState::Running,
        "stopped" => matches!(g.state, GState::Stopped | GState::Unknown),
        "problem" => g.state == GState::Failed,
        _ => true,
    }
}

fn group_head(
    key: &'static str,
    title: &'static str,
    count: Signal<String>,
    shut: RwSignal<Vec<&'static str>>,
) -> impl IntoView {
    view! {
        <button class="tg-h" type="button" aria-expanded=move || (!shut.with(|s| s.contains(&key))).to_string()
            on:click=move |_| shut.update(|s| if let Some(i) = s.iter().position(|k| *k == key) { s.remove(i); } else { s.push(key) })>
            <Icon name="chev" class="sm"/>{title}<span class="n">{move || count.get()}</span>
        </button>
    }
}

#[component]
pub fn Tree() -> impl IntoView {
    let live = use_live();
    let ui = use_ui();
    let filter = create_rw_signal(String::new());
    let chip = create_rw_signal("all");
    let shut = create_rw_signal(Vec::<&'static str>::new());
    let here = leptos_router::use_location().pathname;
    let count = move |c: &'static str| {
        live.guests
            .with(|g| g.iter().filter(|x| chip_matches(x, c)).count())
    };
    let rows = move |kind: Kind| {
        let q = filter.get();
        let c = chip.get();
        live.guests.with(|g| {
            g.iter()
                .filter(|x| x.kind == kind && chip_matches(x, c) && matches(x, &q))
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    let total = move |kind: Kind| {
        live.guests
            .with(|g| g.iter().filter(|x| x.kind == kind).count())
    };
    let count_text = move |kind: Kind| {
        Signal::derive(move || {
            let shown = rows(kind).len();
            let all = total(kind);
            if shown == all {
                all.to_string()
            } else {
                format!("{shown} / {all}")
            }
        })
    };
    let row = move |g: Guest| {
        let href = links::guest(&g);
        let active_href = href.clone();
        let rel = links::rel(&href);
        let cls = format!("ti {}", g.state.class());
        let (id1, id2) = (g.id.clone(), g.id.clone());
        let kind = g.kind;
        let running = g.state == GState::Running;
        let console = links::console(&g);
        let gname = g.name.clone();
        let started = g.clone();
        view! {
            <div class=cls class:act=move || here.get() == active_href data-testid="tree-guest" data-id=id1>
                <a class="ti-main" href=href rel=rel title=g.failed.clone().unwrap_or_default()>
                    <i class=format!("dot {}", g.state.class()) title=g.state.label()></i>
                    <Icon name=g.kind_icon() class="sm"/>
                    <span class="nm trunc">{g.name.clone()}</span>
                    <span class="id">{id2}</span>
                </a>
                <span class="q">
                    {if running {
                        view! { <a class="btn ghost sm icon" href=console rel="external" title=format!("Console of {gname}") aria-label=format!("Console of {gname}")><Icon name="console" class="sm"/></a> }.into_view()
                    } else {
                        let g2 = started.clone();
                        view! { <button class="btn ghost sm icon" type="button" title=format!("Start {}", g2.name) aria-label=format!("Start {}", g2.name)
                            on:click=move |e| {
                                e.stop_propagation();
                                let g3 = g2.clone();
                                spawn_local(async move {
                                    let r = match kind { Kind::Vm => api::start_vm(&g3.id).await, Kind::Ct => api::start_container(&g3.id).await };
                                    match r {
                                        Ok(()) => { ui.ok(format!("Starting {}", g3.name)); live.refresh(); }
                                        Err(e) => ui.bad(format!("{} did not start: {}", g3.name, e.message)),
                                    }
                                });
                            }><Icon name="play" class="sm"/></button> }.into_view()
                    }}
                </span>
            </div>
        }
    };
    let group = move |key: &'static str, title: &'static str, kind: Kind| {
        view! {
            <div class="tg" class:shut=move || shut.with(|s| s.contains(&key))>
                {group_head(key, title, count_text(kind), shut)}
                <div class="tg-b">
                    {move || {
                        let r = rows(kind);
                        if r.is_empty() {
                            let none = total(kind) == 0;
                            view! { <div class="faint tg-none">{if none { "None yet" } else { "Nothing matches" }}</div> }.into_view()
                        } else {
                            r.into_iter().map(row).collect_view()
                        }
                    }}
                </div>
            </div>
        }
    };
    let host_name = move || {
        live.node
            .get()
            .map(|n| n.hostname)
            .or_else(|| live.host.get().map(|h| h.hostname))
            .unwrap_or_else(|| "This node".into())
    };
    let problems = move || {
        count("problem")
            + live.alerts.with(|a| {
                a.iter()
                    .filter(|x| x.status == "firing" && x.severity == "critical")
                    .count()
            })
    };
    view! {
        <aside id="tree" aria-label="Guests and storage" data-testid="tree">
            <div class="tree-head" id="treehead">
                <label class="field">
                    <Icon name="search" class="sm"/>
                    <input id="treefilter" placeholder="Filter guests, storage…  ( / )" aria-label="Filter the tree" prop:value=move || filter.get()
                        on:input=move |e| filter.set(event_target_value(&e))
                        on:keydown=move |e| if e.key() == "Escape" { filter.set(String::new()); }/>
                </label>
                <div class="chips">
                    {[("all", "All"), ("running", "Running"), ("stopped", "Stopped"), ("problem", "Problem")].into_iter().map(|(k, l)| view! {
                        <button class="chip" type="button" class:on=move || chip.get() == k on:click=move |_| chip.set(k)>
                            {l}" "<span class="n">{move || count(k)}</span>
                        </button>
                    }).collect_view()}
                </div>
            </div>
            <div id="treebody">
                <a class="ti host" class:act=move || here.get() == "/" href="/">
                    <Icon name="server" class="sm"/><span class="nm trunc">{host_name}</span>
                    {move || { let p = problems(); (p > 0).then(|| view! { <span class="st warn">{format!("{p} {}", if p == 1 { "problem" } else { "problems" })}</span> }) }}
                </a>
                {group("vm", "Virtual machines", Kind::Vm)}
                {group("ct", "Containers", Kind::Ct)}
                <div class="tg" class:shut=move || shut.with(|s| s.contains(&"st"))>
                    {group_head("st", "Storage", Signal::derive(move || live.pools.with(|p| p.as_ref().map_or("…".to_string(), |p| p.len().to_string()))), shut)}
                    <div class="tg-b">
                        {move || match live.pools.get() {
                            None => view! { <div class="faint tg-none">"Loading…"</div> }.into_view(),
                            Some(p) if p.is_empty() => view! { <div class="faint tg-none">"No storage pools"</div> }.into_view(),
                            Some(p) => p.into_iter().map(|p| {
                                let pc = fmt::share(p.used_bytes, p.total_bytes);
                                let tone = if pc >= 90.0 { "crit" } else if pc >= 80.0 { "warn" } else { "" };
                                view! {
                                    <a class="ti" href=links::storage() rel=links::rel(links::storage()) title=format!("{} of {} used", fmt::bytes(p.used_bytes), fmt::bytes(p.total_bytes))>
                                        <Icon name="db" class="sm"/><span class="nm trunc">{p.name.clone()}</span>
                                        <span class=format!("bar {tone}") style="width:46px;min-width:46px;flex:none"><i style=format!("width:{pc:.0}%")></i></span>
                                    </a>
                                }
                            }).collect_view(),
                        }}
                    </div>
                </div>
            </div>
        </aside>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(name: &str, state: GState, kind: Kind) -> Guest {
        Guest {
            id: "101".into(),
            name: name.into(),
            kind,
            state,
            cpus: 1,
            mem_mb: 1024,
            cpu_cores_pct: None,
            mem_used_mb: None,
            failed: None,
        }
    }

    #[test]
    fn filter_words_all_have_to_match() {
        let a = g("web-frontend", GState::Running, Kind::Vm);
        assert!(matches(&a, ""));
        assert!(matches(&a, "web run"));
        assert!(matches(&a, "101"));
        assert!(!matches(&a, "web stopped"));
        assert!(matches(&g("dns", GState::Stopped, Kind::Ct), "container"));
    }

    #[test]
    fn chips() {
        assert!(chip_matches(&g("a", GState::Failed, Kind::Vm), "problem"));
        assert!(!chip_matches(&g("a", GState::Stopped, Kind::Vm), "problem"));
        assert!(chip_matches(&g("a", GState::Stopped, Kind::Vm), "stopped"));
        assert!(chip_matches(&g("a", GState::Running, Kind::Vm), "all"));
    }
}

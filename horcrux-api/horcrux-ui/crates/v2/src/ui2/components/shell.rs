//! The app shell: top bar, icon rail, object tree, page area, task dock, phone tab bar. Drawn once around every page;
//! full-screen routes (sign-in, consoles) skip it.

use super::super::icons::Icon;
use super::super::live::{use_live, GState};
use super::super::ui::{use_ui, MenuEntry, MenuItem};
use super::super::{clock, fmt, links, prefs, theme, world};
use super::dock::Dock;
use super::empty::StaleBanner;
use super::help::Help;
use super::overlay::{MenuButton, Overlays};
use super::palette::Palette;
use super::tree::Tree;
use crate::api;
use leptos::*;

/// Rail entries: (label, path, icon, section prefix used to mark it active).
const RAIL: &[(&str, &str, &str)] = &[
    ("Overview", "/", "home"),
    ("Guests", "guests", "vm"),
    ("Storage", "storage", "db"),
    ("Network", "network", "net"),
    ("Backups", "backups", "backup"),
    ("Updates", "updates", "update"),
    ("Settings", "settings", "gear"),
];

fn rail_path(key: &str) -> String {
    match key {
        "/" => "/".into(),
        "guests" => links::guests().into(),
        "storage" => links::storage().into(),
        "network" => links::network().into(),
        "backups" => links::backups().into(),
        "updates" => links::updates().into(),
        _ => links::settings().into(),
    }
}

/// Is `path` inside the section the rail entry `key` stands for?
pub fn in_section(key: &str, path: &str) -> bool {
    let p = path.trim_end_matches('/');
    let starts = |pre: &[&str]| {
        pre.iter()
            .any(|x| p == *x || p.starts_with(&format!("{x}/")))
    };
    match key {
        "/" => p.is_empty() || p == "/ui2" || p.starts_with("/ui2/"),
        "guests" => starts(&[
            "/vms",
            "/containers",
            "/guests",
            "/snapshots",
            "/clones",
            "/templates",
            "/replication",
        ]),
        "storage" => starts(&["/storage", "/pools", "/nas"]),
        "network" => starts(&["/network"]),
        "backups" => starts(&["/backup"]),
        "updates" => starts(&["/system/packages", "/system/boot-environments"]),
        _ => {
            starts(&[
                "/system",
                "/auth",
                "/security",
                "/monitoring",
                "/alerts",
                "/audit",
                "/ha",
                "/kubernetes",
                "/gpu",
            ]) && !starts(&["/system/packages", "/system/boot-environments"])
        }
    }
}

fn more_items() -> Vec<MenuEntry> {
    let it = |t: &str, i: &'static str, p: &'static str| {
        MenuEntry::Item(MenuItem::new(t.to_string(), move || links::go(p)).icon(i))
    };
    vec![
        MenuEntry::Label("More".into()),
        it("Security", "shield", "/security"),
        it("Monitoring and alerts", "bell", "/monitoring"),
        it("Cluster and HA", "server", "/ha"),
        it("Kubernetes", "ct", "/kubernetes"),
        it("NAS shares", "db", "/nas"),
        it("GPUs and devices", "gpu", "/gpu"),
        it("Audit log", "task", "/audit"),
        it("Task history", "task", "/tasks"),
        MenuEntry::Sep,
        it("System health", "cpu", "/system/health"),
        it("About Horcrux", "info", "/system/about"),
    ]
}

#[component]
pub fn TopBar() -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let theme_sig = theme::use_theme();
    // the signed-in user's name for the account button ("Account" until the node answers)
    let me = create_local_resource(
        || (),
        |_| async { api::get_me().await.ok().map(|m| m.user.username) },
    );
    let running = move || {
        live.guests
            .with(|g| g.iter().filter(|x| x.state == GState::Running).count())
    };
    let host = move || {
        live.node
            .get()
            .map(|n| n.hostname)
            .or_else(|| live.host.get().map(|h| h.hostname))
    };
    let user_menu = Callback::new(move |_| {
        let sig = theme_sig;
        vec![
            MenuEntry::Label("Signed in".into()),
            MenuEntry::Item(
                MenuItem::new("Switch dark / light", move || theme::toggle(sig)).icon(
                    if theme::effective(sig.get_untracked()) == theme::Theme::Dark {
                        "sun"
                    } else {
                        "moon"
                    },
                ),
            ),
            MenuEntry::Item(
                MenuItem::new("Keyboard shortcuts", move || ui.help.set(true))
                    .icon("kbd")
                    .hint("?"),
            ),
            MenuEntry::Sep,
            MenuEntry::Item(
                MenuItem::new("Use the classic look", move || {
                    world::set_local(Some(false));
                    spawn_local(async move {
                        let _ = prefs::save(serde_json::json!({"ui_v2": false})).await;
                        if let Some(w) = web_sys::window() {
                            let _ = w.location().set_href("/");
                        }
                    });
                })
                .icon("back"),
            ),
            MenuEntry::Item(
                MenuItem::new("Make the new look my default", move || {
                    world::set_local(Some(true));
                    spawn_local(async move {
                        match prefs::save(serde_json::json!({"ui_v2": true})).await {
                            Ok(_) => ui.ok("The new look is now your default on every browser."),
                            Err(e) => ui.bad(format!("Could not save that: {}", e.message)),
                        }
                    });
                })
                .icon("check"),
            ),
            MenuEntry::Sep,
            MenuEntry::Item(
                MenuItem::new("Sign out", move || {
                    spawn_local(async move {
                        let _ = api::logout().await;
                        links::go("/login");
                    });
                })
                .icon("lock"),
            ),
        ]
    });
    let create_menu = Callback::new(move |_| {
        vec![
            MenuEntry::Item(
                MenuItem::new("Virtual machine", || links::go(links::create_vm()))
                    .icon("vm")
                    .hint("C"),
            ),
            MenuEntry::Item(
                MenuItem::new("Container", || links::go(links::create_container())).icon("ct"),
            ),
        ]
    });
    view! {
        <header id="top" data-testid="topbar">
            <button class="btn ghost icon" type="button" aria-label="Show or hide the tree" title="Tree ( [ )"
                on:click=move |_| {
                    let narrow = web_sys::window().and_then(|w| w.inner_width().ok()).and_then(|v| v.as_f64()).is_some_and(|w| w <= 820.0);
                    if narrow { ui.tree_open.update(|o| *o = !*o) } else { ui.tree_hidden.update(|h| *h = !*h) }
                }><Icon name="tree"/></button>
            <a class="brand" href="/"><img alt="" src="/brand/mark.png"/><span>"Horcrux"</span></a>
            {move || host().map(|h| view! { <span class="hostpill hidephone"><Icon name="server" class="sm"/>{h}<span class="faint">"·"</span><span>{format!("{} running", running())}</span></span> })}
            <button class="search" type="button" aria-label="Search or run a command" data-testid="search" on:click=move |_| ui.palette.set(true)>
                <Icon name="search" class="sm"/><span>"Search guests, pages and actions…"</span><kbd>"Ctrl K"</kbd>
            </button>
            <span class="livedot" class:lost=move || !live.online.get() data-testid="livedot"
                title=move || if live.online.get() { "Live: this page refreshes itself every 5 seconds".to_string() } else { "The node does not answer".to_string() }>
                <i></i><span>{move || if live.online.get() { "Live" } else { "Offline" }}</span>
            </span>
            <MenuButton items=create_menu icon="plus" kind="pri" label="Create" right=true testid="create"/>
            <button class="btn ghost icon" type="button" aria-label="Switch dark / light" title="Dark / light" data-testid="theme"
                on:click=move |_| theme::toggle(theme_sig)>
                {move || view! { <Icon name=if theme::effective(theme_sig.get()) == theme::Theme::Dark { "sun" } else { "moon" }/> }}
            </button>
            <button class="btn ghost icon hidephone" type="button" aria-label="Keyboard shortcuts" title="Keyboard shortcuts ( ? )" on:click=move |_| ui.help.set(true)><Icon name="help"/></button>
            {move || {
                let name = me.get().flatten().unwrap_or_else(|| "Account".to_string());
                view! { <MenuButton items=user_menu icon="user" label=name right=true testid="user-menu"/> }
            }}
        </header>
    }
}

#[component]
pub fn Rail() -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let here = leptos_router::use_location().pathname;
    let failed = move || {
        live.guests
            .with(|g| g.iter().filter(|x| x.state == GState::Failed).count())
    };
    let more = Callback::new(move |_| more_items());
    view! {
        <nav id="rail" aria-label="Sections" data-testid="rail">
            {RAIL.iter().map(|(label, key, icon)| {
                let key = *key;
                let path = rail_path(key);
                let rel = links::rel(&path);
                view! {
                    <a href=path rel=rel class:act=move || in_section(key, &here.get()) title=*label aria-label=*label>
                        <Icon name=icon class="lg"/><span>{*label}</span>
                        {move || (key == "guests" && failed() > 0).then(|| view! { <span class="badge" title="Guests that need a look">{failed()}</span> })}
                        {move || ui.badges.with(|b| b.get(key).copied()).filter(|n| *n > 0).map(|n| view! { <span class="badge gold">{n}</span> })}
                    </a>
                }
            }).collect_view()}
            <span class="sp"></span>
            <MenuButton items=more icon="more" label="More" testid="rail-more"/>
        </nav>
    }
}

#[component]
pub fn TabBar() -> impl IntoView {
    let ui = use_ui();
    let here = leptos_router::use_location().pathname;
    let more = Callback::new(move |_| more_items());
    view! {
        <nav id="tabbar" aria-label="Sections">
            {[("Overview", "/", "home"), ("Guests", "guests", "vm"), ("Storage", "storage", "db")].into_iter().map(|(l, k, i)| {
                let path = rail_path(k);
                let rel = links::rel(&path);
                view! { <a href=path rel=rel class:act=move || in_section(k, &here.get())><Icon name=i class="lg"/>{l}</a> }
            }).collect_view()}
            <button type="button" on:click=move |_| ui.dock_open.update(|o| *o = !*o)><Icon name="task" class="lg"/>"Tasks"</button>
            <MenuButton items=more icon="more" label="More" testid="tabbar-more"/>
        </nav>
    }
}

/// The frame around a page.
#[component]
pub fn Shell(children: Children) -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let since = Signal::derive(move || {
        live.last_ok_ms
            .get()
            .map(|ms| clock::time((ms / 1000.0) as i64))
    });
    view! {
        <div id="app" class:notree=move || ui.tree_hidden.get() class:treeopen=move || ui.tree_open.get() class:offline=move || !live.online.get() data-testid="shell">
            <TopBar/>
            <Rail/>
            <Tree/>
            <main id="main" tabindex="-1">
                {move || (!live.online.get()).then(|| view! { <StaleBanner since=since on_retry=Callback::new(move |_| live.refresh())/> })}
                {children()}
            </main>
            <Dock/>
            <TabBar/>
            <div class="scrim-tree" on:click=move |_| ui.tree_open.set(false)></div>
        </div>
        <Overlays/>
        <Palette/>
        <Help/>
    }
}

/// Unused helper kept for the gallery: a one-line host summary.
pub fn host_line(running: usize, total: usize) -> String {
    format!(
        "{running} of {total} running · {}",
        fmt::plural(total, "guest")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections() {
        assert!(in_section("/", "/"));
        assert!(in_section("/", "/ui2/components"));
        assert!(!in_section("/", "/vms"));
        assert!(in_section("guests", "/vms/101/hardware"));
        assert!(in_section("guests", "/containers"));
        assert!(!in_section("guests", "/vmsx"));
        assert!(in_section("updates", "/system/packages"));
        assert!(!in_section("settings", "/system/packages"));
        assert!(in_section("settings", "/system/config"));
        assert!(in_section("storage", "/storage/isos"));
    }
}

//! Command palette (Ctrl K, the top-bar search). Objects and verbs in one list: guests by name, pages by name, actions
//! ("Start web-frontend"). Empty query shows recent picks. Arrow keys move, Enter runs, Esc closes. Every action the
//! shell offers is also here; pages add theirs with `ui.add_commands`.

use super::super::icons::Icon;
use super::super::live::{use_live, GState, Kind};
use super::super::ui::{use_ui, Action, Command};
use super::super::{actions, links, theme};
use leptos::*;

const RECENT_KEY: &str = "hx-recent";

fn recent_load() -> Vec<String> {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(RECENT_KEY).ok().flatten())
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default()
}

fn recent_push(title: &str) {
    let mut r = recent_load();
    r.retain(|x| x != title);
    r.insert(0, title.to_string());
    r.truncate(6);
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = s.set_item(RECENT_KEY, &serde_json::to_string(&r).unwrap_or_default());
    }
}

/// Pages a person looks for by name. The classic ones open the classic page until a lane ports them.
pub fn page_commands() -> Vec<Command> {
    let p =
        |t: &str, i: &'static str, path: &str, k: &str| Command::go("Go to", t, i, path).keys(k);
    vec![
        p("Overview", "home", "/", "home dashboard status"),
        p("Virtual machines", "vm", links::guests(), "guests vms list"),
        p("Containers", "ct", links::containers(), "docker podman lxc"),
        p("Storage", "db", links::storage(), "pools disks space"),
        p(
            "Disks and health",
            "disk",
            "/storage/smart",
            "smart wear temperature",
        ),
        p(
            "ISO library",
            "disk",
            "/storage/isos",
            "iso images install media",
        ),
        p("Network", "net", links::network(), "bridges vlan"),
        p(
            "Management link",
            "net",
            "/network/management",
            "management address rollback",
        ),
        p(
            "Firewall",
            "fw",
            "/network/firewall-objects",
            "rules aliases ipset",
        ),
        p("Backups", "backup", links::backups(), "backup jobs restore"),
        p("Backup jobs", "backup", "/backup/jobs", "schedule"),
        p("Updates", "update", links::updates(), "packages upgrade"),
        p("Settings", "gear", links::settings(), "configuration"),
        p("Certificates", "lock", "/system/certificates", "tls https"),
        p(
            "Users and roles",
            "user",
            links::users(),
            "accounts permissions",
        ),
        p("Sign-in sessions", "user", "/auth/sessions", "logout"),
        p("API keys", "lock", "/auth/api-keys", "token"),
        p(
            "Two-factor sign-in",
            "lock",
            "/auth/mfa",
            "mfa totp passkey",
        ),
        p("Alerts", "bell", links::alerts(), "alarms notifications"),
        p(
            "Notifications",
            "bell",
            "/monitoring/notifications",
            "email webhook",
        ),
        p("Monitoring", "cpu", "/monitoring", "metrics graphs"),
        p("Audit log", "task", "/audit", "who did what"),
        p("Task history", "task", links::tasks(), "jobs"),
        p(
            "Security",
            "shield",
            "/security",
            "hardening vulnerabilities",
        ),
        p("System health", "cpu", links::health(), "load memory disks"),
        p("Services", "gear", "/system/services", "daemons"),
        p("System logs", "file", "/system/logs", "journal"),
        p(
            "Boot environments",
            "update",
            "/system/boot-environments",
            "rollback",
        ),
        p(
            "Diagnostics",
            "info",
            "/system/diagnostics",
            "support bundle",
        ),
        p("About Horcrux", "info", "/system/about", "version licenses"),
        p("Cluster and HA", "server", "/ha", "failover migration"),
        p("Kubernetes", "ct", "/kubernetes", "k8s helm"),
        p("NAS shares", "db", "/nas", "smb nfs iscsi"),
        p("GPUs and devices", "gpu", "/gpu", "passthrough"),
        p("Snapshots", "snap", "/snapshots", "restore point"),
        p("Infrastructure map", "net", "/map", "diagram"),
        p(
            "Guest power policy",
            "power",
            "/system/power",
            "start order host shutdown",
        ),
        p(
            "Interface components",
            "tree",
            "/ui2/components",
            "design kit",
        ),
    ]
}

fn score(c: &Command, q: &str) -> i32 {
    let hay = format!(
        "{} {} {}",
        c.title,
        c.keywords,
        c.sub.clone().unwrap_or_default()
    )
    .to_lowercase();
    if !q.split_whitespace().all(|w| hay.contains(w)) {
        return -1;
    }
    let t = c.title.to_lowercase();
    let mut s = 0;
    if t.starts_with(q) {
        s += 6;
    } else if t.split_whitespace().any(|w| w.starts_with(q)) {
        s += 3;
    }
    if c.group == "Guests" {
        s += 2;
    }
    s
}

pub fn run(c: &Command) {
    recent_push(&c.title);
    match &c.action {
        Action::Go(p) => links::go(p),
        Action::Run(f) => f.call(()),
    }
}

#[component]
pub fn Palette() -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let theme_sig = theme::use_theme();
    let q = create_rw_signal(String::new());
    let hl = create_rw_signal(0usize);

    let all = Signal::derive(move || {
        let mut v: Vec<Command> = Vec::new();
        for g in live.guests.get() {
            let kind = if g.kind == Kind::Vm {
                "VM"
            } else {
                "Container"
            };
            let mut c = Command::go("Guests", g.name.clone(), g.kind_icon(), links::guest(&g))
                .with_sub(format!("{kind} {} · {}", g.id, g.state.label()))
                .keys(format!("{} {}", g.id, kind));
            c.keywords.push_str(" open");
            v.push(c);
            let g1 = g.clone();
            match g.state {
                GState::Running => {
                    v.push(
                        Command::go(
                            "Actions",
                            format!("Open console: {}", g.name),
                            "console",
                            links::console(&g),
                        )
                        .keys("console screen"),
                    );
                    v.push(
                        Command::run(
                            "Actions",
                            format!("Shut down {}", g.name),
                            "power",
                            move || actions::shutdown(ui, live, g1.clone()),
                        )
                        .keys("stop power off"),
                    );
                }
                GState::Stopped | GState::Failed | GState::Unknown => {
                    v.push(
                        Command::run("Actions", format!("Start {}", g.name), "play", move || {
                            actions::start(ui, live, g1.clone())
                        })
                        .keys("boot power on run"),
                    );
                }
                _ => {}
            }
        }
        v.extend(page_commands());
        v.push(
            Command::go(
                "Actions",
                "Create virtual machine",
                "plus",
                links::create_vm(),
            )
            .keys("new vm add"),
        );
        v.push(
            Command::go(
                "Actions",
                "Create container",
                "plus",
                links::create_container(),
            )
            .keys("new container add"),
        );
        v.push(
            Command::run("Actions", "Switch dark / light", "sun", move || {
                theme::toggle(theme_sig)
            })
            .keys("theme appearance mode"),
        );
        v.push(
            Command::run("Actions", "Keyboard shortcuts", "kbd", move || {
                ui.help.set(true)
            })
            .keys("help keys"),
        );
        v.extend(ui.extra_commands.get());
        v
    });

    let results = Signal::derive(move || {
        let query = q.get().trim().to_lowercase();
        let items = all.get();
        if query.is_empty() {
            let recent = recent_load();
            let mut out: Vec<Command> = recent
                .iter()
                .filter_map(|t| items.iter().find(|c| &c.title == t).cloned())
                .collect();
            let have: Vec<String> = out.iter().map(|c| c.title.clone()).collect();
            out.extend(
                items
                    .iter()
                    .filter(|c| c.group == "Go to" && !have.contains(&c.title))
                    .take(8)
                    .cloned(),
            );
            return (true, out);
        }
        let mut s: Vec<(i32, Command)> = items
            .into_iter()
            .map(|c| (score(&c, &query), c))
            .filter(|x| x.0 >= 0)
            .collect();
        s.sort_by_key(|x| std::cmp::Reverse(x.0));
        (false, s.into_iter().map(|x| x.1).take(14).collect())
    });

    let close = move || {
        ui.palette.set(false);
        q.set(String::new());
        hl.set(0);
    };
    view! {
        {move || ui.palette.get().then(|| view! {
            <div class="scrim" on:click=move |e| { if event_target::<web_sys::Element>(&e).class_list().contains("scrim") { close() } }>
                <div class="pal" role="dialog" aria-modal="true" aria-label="Command palette" data-testid="palette">
                    <input id="palq" autofocus placeholder="Type a guest name, a page, or an action…" aria-label="Search" autocomplete="off"
                        prop:value=move || q.get()
                        on:input=move |e| { q.set(event_target_value(&e)); hl.set(0); }
                        on:keydown=move |e| {
                            let n = results.with(|r| r.1.len());
                            match e.key().as_str() {
                                "ArrowDown" => { e.prevent_default(); hl.update(|h| *h = (*h + 1).min(n.saturating_sub(1))) }
                                "ArrowUp" => { e.prevent_default(); hl.update(|h| *h = h.saturating_sub(1)) }
                                "Enter" => { if let Some(c) = results.with(|r| r.1.get(hl.get_untracked()).cloned()) { close(); run(&c); } }
                                "Escape" => { e.stop_propagation(); close() }
                                _ => {}
                            }
                        }/>
                    <div class="res" role="listbox">
                        {move || {
                            let (recent, items) = results.get();
                            if items.is_empty() {
                                return view! { <div class="grp">"Nothing found. Try part of a guest name or a page name."</div> }.into_view();
                            }
                            let mut last = "";
                            let mut out = Vec::new();
                            if recent && !items.is_empty() { out.push(view! { <div class="grp">"Recent and common"</div> }.into_view()); }
                            for (i, c) in items.iter().enumerate() {
                                if !recent && c.group != last { out.push(view! { <div class="grp">{c.group}</div> }.into_view()); last = c.group; }
                                let c2 = c.clone();
                                out.push(view! {
                                    <button class="it" class:hl=move || hl.get() == i role="option" type="button" data-testid="palette-item"
                                        on:mouseenter=move |_| hl.set(i) on:click=move |_| { close(); run(&c2); }>
                                        <Icon name=c.icon class="sm"/>
                                        <span class="trunc">{c.title.clone()}</span>
                                        {c.sub.clone().map(|s| view! { <span class="faint trunc">{s}</span> })}
                                        <span class="t">{c.group}</span>
                                    </button>
                                }.into_view());
                            }
                            out.into_iter().collect_view()
                        }}
                    </div>
                    <div class="foot"><span>"↑↓ choose"</span><span>"Enter open"</span><span>"Esc close"</span></div>
                </div>
            </div>
        })}
    }
}

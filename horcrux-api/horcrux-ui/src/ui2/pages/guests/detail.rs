//! The guest page: header (name, state, the actions that matter, a menu with the rest), a banner when the last start
//! failed, and the tabs. The header reads the shared live store, so it is on screen at once and keeps moving.

use super::super::super::components::{Banner, Btn, ErrorState, MenuButton, Skeleton, Tabs};
use super::super::super::live::{use_live, Kind};
use super::super::super::ui::{use_ui, Command};
use super::super::super::{actions, links, routes};
use super::common::*;
use leptos::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Summary,
    Hardware,
    Snapshots,
    Backup,
    Firewall,
    Options,
    Tasks,
}

impl Tab {
    pub const ALL: [Tab; 7] = [
        Tab::Summary,
        Tab::Hardware,
        Tab::Snapshots,
        Tab::Backup,
        Tab::Firewall,
        Tab::Options,
        Tab::Tasks,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Tab::Summary => "Summary",
            Tab::Hardware => "Hardware",
            Tab::Snapshots => "Snapshots",
            Tab::Backup => "Backup",
            Tab::Firewall => "Firewall",
            Tab::Options => "Options",
            Tab::Tasks => "Tasks",
        }
    }
    pub fn suffix(self) -> &'static str {
        match self {
            Tab::Summary => "",
            Tab::Hardware => "/hardware",
            Tab::Snapshots => "/snapshots",
            Tab::Backup => "/backup",
            Tab::Firewall => "/firewall",
            Tab::Options => "/options",
            Tab::Tasks => "/tasks",
        }
    }
    pub fn href(self, id: &str) -> String {
        format!("/vms/{}{}", urlencoding::encode(id), self.suffix())
    }
}

#[component]
pub fn GuestPage(tab: Tab) -> impl IntoView {
    provide_dlg();
    let cx = Ctx::get();
    let (ui, live) = (use_ui(), use_live());
    let id = move || routes::use_param("id").unwrap_or_default();
    let guest = use_guest(id);

    // the verbs of this guest in the command palette (Ctrl K)
    create_effect(move |_| {
        if let Some(g) = guest.get() {
            let mut c = Vec::new();
            for t in Tab::ALL.iter().skip(1) {
                c.push(
                    Command::go(
                        "Guest",
                        format!("{}: {}", g.name, t.label()),
                        "vm",
                        t.href(&g.id),
                    )
                    .keys(format!("{} {}", g.id, t.label())),
                );
            }
            ui.add_commands(c);
        }
    });

    // the page is built once per guest: the live figures change every few seconds and must not rebuild the tab under the user's hands
    let state = create_memo(move |_| {
        if guest.with(|g| g.is_some()) {
            2
        } else if live.loaded.get() {
            1
        } else {
            0
        }
    });
    view! {
        <div class="page" data-testid="guest-page">
            {move || match state.get() {
                0 => view! { <Skeleton lines=5/> }.into_view(),
                1 => view! {
                    <ErrorState title="There is no VM with this ID" what=format!("The node does not know a VM called “{}”.", id())
                        why="It was deleted, or the link is old." next="Pick it from the list.">
                        <a class="btn pri" href="/vms">"All guests"</a>
                    </ErrorState>
                }.into_view(),
                _ => view! { <Header id=id() cx=cx/> {body(tab, id)} }.into_view(),
            }}
            <GuestDialogs/>
        </div>
    }
}

fn body(tab: Tab, id: impl Fn() -> String + Copy + 'static) -> View {
    match tab {
        Tab::Summary => view! { <super::summary::Summary id=id()/> }.into_view(),
        Tab::Hardware => view! { <super::hardware::Hardware id=id()/> }.into_view(),
        Tab::Snapshots => view! { <super::snapshots::Snapshots id=id()/> }.into_view(),
        Tab::Backup => view! { <super::backup::Backup id=id()/> }.into_view(),
        Tab::Firewall => view! { <super::firewall::Firewall id=id()/> }.into_view(),
        Tab::Options => view! { <super::options::Options id=id()/> }.into_view(),
        Tab::Tasks => view! { <super::tasks::GuestTasks id=id()/> }.into_view(),
    }
}

#[component]
fn Header(id: String, cx: Ctx) -> impl IntoView {
    let live = use_live();
    let current = {
        let path = web_sys::window()
            .and_then(|w| w.location().pathname().ok())
            .unwrap_or_default();
        move || path.clone()
    };
    let tabs: Vec<(String, String, Option<usize>)> = Tab::ALL
        .iter()
        .map(|t| (t.href(&id), t.label().to_string(), None))
        .collect();
    let gid = id.clone();
    // the live copy of this guest: name, state, failure line and the power button follow it
    let live_g = Signal::derive(move || {
        live.guests.with(|l| {
            l.iter()
                .find(|x| x.id == gid && x.kind == Kind::Vm)
                .cloned()
        })
    });
    let up = create_memo(move |_| live_g.with(|g| g.as_ref().is_some_and(is_up)));
    let name = create_memo(move |_| {
        live_g.with(|g| g.as_ref().map(|g| g.name.clone()).unwrap_or_default())
    });
    let failed = create_memo(move |_| live_g.with(|g| g.as_ref().and_then(|g| g.failed.clone())));
    let power = move |_| {
        if let Some(g) = live_g.get_untracked() {
            if is_up(&g) {
                actions::shutdown(cx.ui, cx.live, g)
            } else {
                actions::start(cx.ui, cx.live, g)
            }
        }
    };
    let console_href =
        Signal::derive(move || live_g.get().map(|g| links::console(&g)).unwrap_or_default());
    let snap_href = format!("/vms/{}/snapshots", urlencoding::encode(&id));
    view! {
        <nav class="crumb" aria-label="Breadcrumb">
            <a href="/vms">"Guests"</a>" › "<span>{format!("Virtual machine {id}")}</span>
        </nav>
        <div class="ph">
            <a class="btn sm icon ghost" href="/vms" title="All guests" aria-label="All guests"><crate::ui2::icons::Icon name="back" class="sm"/></a>
            <h1 data-testid="guest-name">{move || name.get()}</h1>
            <span data-testid="guest-state">{move || live_g.get().map(|x| state_chip(&x))}</span>
            <span class="sub mono">{format!("VM {id}")}</span>
            <span class="grow"></span>
            <a class="btn pri" href=move || console_href.get() rel=move || links::rel(&console_href.get()) data-testid="guest-console">"Console"</a>
            {move || if up.get() {
                view! { <Btn icon="power" testid="guest-shutdown" on_click=Callback::new(power)>"Shut down"</Btn> }.into_view()
            } else {
                view! { <Btn kind="pri" icon="play" testid="guest-start" on_click=Callback::new(power)>"Start"</Btn> }.into_view()
            }}
            <a class="btn" href=snap_href data-testid="guest-snapshot">"Snapshot"</a>
            <MenuButton icon="dots" icon_only=true right=true label="More actions" testid="guest-menu"
                items=Callback::new(move |_| live_g.get_untracked().map(|g| menu_for(cx, &g)).unwrap_or_default())/>
        </div>
        {move || failed.get().map(|why| view! {
            <Banner kind="crit">
                <b>"It did not start. "</b>{why}
            </Banner>
        })}
        <Tabs tabs=tabs active=Signal::derive(current)/>
    }
}

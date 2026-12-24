//! Pieces every Network page shares: the header with the section tabs, loading state, the poll, small helpers.

use super::super::super::components::{EmptyState, ErrorState, PageHead, Skeleton, Tabs};
use crate::api::ApiError;
use leptos::*;

/// The sections of Network, in the order an admin looks for them. (href, label).
pub const SECTIONS: &[(&str, &str)] = &[
    ("/network/bridges", "Bridges & VLANs"),
    ("/network/firewall-objects", "Firewall"),
    ("/network/dhcp", "DHCP"),
    ("/network/management", "Management link"),
    ("/network/sdn", "SDN"),
    ("/network/containers", "Container networks"),
];

/// Page title, section tabs. `active` is the section's href; `children` are the buttons on the right.
#[component]
pub fn NetHead(
    active: &'static str,
    #[prop(into)] title: String,
    #[prop(optional, into)] sub: MaybeSignal<String>,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    register_commands();
    let tabs = SECTIONS
        .iter()
        .map(|(h, l)| (h.to_string(), l.to_string(), None))
        .collect();
    view! {
        <PageHead title=title sub=sub>{children.map(|c| c())}</PageHead>
        <Tabs tabs=tabs active=active.to_string()/>
    }
}

/// What a page knows about one thing it loads.
#[derive(Clone, PartialEq, Debug)]
pub enum Load<T> {
    Loading,
    Ready(T),
    /// The node answered 424: it lacks something. (what, what to do)
    Missing(String, String),
    Failed(String),
}

impl<T> Load<T> {
    pub fn from(r: Result<T, ApiError>) -> Self {
        match r {
            Ok(v) => Load::Ready(v),
            Err(e) => match e.unavailable() {
                Some(u) => Load::Missing(u.what, u.todo),
                None => Load::Failed(e.message),
            },
        }
    }
    pub fn ready(&self) -> Option<&T> {
        match self {
            Load::Ready(v) => Some(v),
            _ => None,
        }
    }
}

/// Shows the loading skeleton, the "this node lacks" empty state or the error state; `ok` draws the ready value.
pub fn show<T: Clone + 'static>(
    l: Load<T>,
    retry: Callback<()>,
    ok: impl Fn(T) -> View + 'static,
) -> View {
    match l {
        Load::Loading => view! { <Skeleton lines=4/> }.into_view(),
        Load::Ready(v) => ok(v),
        Load::Missing(what, todo) => view! {
            <EmptyState icon="info" title="This node cannot do that yet" text=format!("{what} {todo}")/>
        }
        .into_view(),
        Load::Failed(m) => view! {
            <ErrorState title="Could not load this" what="The node answered with an error."
                next="Try again; if it stays, look at the node's health page." detail=m>
                <button class="btn pri" type="button" on:click=move |_| retry.call(())>"Try again"</button>
            </ErrorState>
        }
        .into_view(),
    }
}

/// True while the page that asked for it is open. A plain cell, not a stored value: a stored value is disposed with the page
/// and reading it from a timer that outlives the page panics.
pub fn alive_flag() -> std::rc::Rc<std::cell::Cell<bool>> {
    let alive = std::rc::Rc::new(std::cell::Cell::new(true));
    let a2 = alive.clone();
    on_cleanup(move || a2.set(false));
    alive
}

/// Run `f` now and every `secs` seconds while the page is open and the tab is visible. Returns a refresh trigger.
pub fn poll(secs: u32, f: impl Fn() + Clone + 'static) -> Callback<()> {
    let alive = alive_flag();
    let f2 = f.clone();
    f();
    spawn_local(async move {
        while alive.get() {
            gloo_timers::future::TimeoutFuture::new(secs * 1000).await;
            let visible = web_sys::window()
                .and_then(|w| w.document())
                .is_none_or(|d| !d.hidden());
            if alive.get() && visible {
                f2();
            }
        }
    });
    Callback::new(move |_| f())
}

/// Split "a, b c" into ["a","b","c"].
pub fn split_list(s: &str) -> Vec<String> {
    s.split([',', ' ', '\n'])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect()
}

pub fn now_secs() -> i64 {
    (js_sys::Date::now() / 1000.0) as i64
}

/// A text input bound to a signal.
#[component]
pub fn Txt(
    value: RwSignal<String>,
    #[prop(optional, into)] placeholder: String,
    #[prop(into)] label: String,
    #[prop(optional, into)] testid: Option<String>,
    #[prop(optional)] mono: bool,
) -> impl IntoView {
    view! {
        <input class=if mono { "in mono" } else { "in" } type="text" aria-label=label placeholder=placeholder data-testid=testid
            prop:value=move || value.get() on:input=move |e| value.set(event_target_value(&e))/>
    }
}

/// Draws only what is not the data yet: the skeleton, the "node lacks" state or the error. Nothing when ready.
pub fn not_ready<T: Clone + 'static>(l: Load<T>, retry: Callback<()>) -> View {
    match l {
        Load::Ready(_) => ().into_view(),
        other => show(other, retry, |_| ().into_view()),
    }
}

thread_local! {
    static REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Put the Network pages and verbs in the palette (Ctrl K) once per page load.
fn register_commands() {
    if REGISTERED.with(|r| r.replace(true)) {
        return;
    }
    use super::super::super::ui::{use_ui, Command};
    let g = "Network";
    use_ui().add_commands(vec![
        Command::go(g, "Bridges and VLANs", "net", "/network/bridges")
            .keys("vmbr bridge vlan bond interface nic port trunk"),
        Command::go(g, "Create a bridge", "plus", "/network/bridges").keys("new vmbr add"),
        Command::go(g, "Host firewall rules", "fw", "/network/firewall-objects")
            .keys("firewall rule allow drop port iptables nft"),
        Command::go(
            g,
            "Firewall IP sets and aliases",
            "fw",
            "/network/firewall-objects",
        )
        .keys("ipset alias macro log"),
        Command::go(g, "Management link", "net", "/network/management")
            .keys("management link ip address gateway dns bond roll back rollback"),
        Command::go(g, "DHCP and DNS", "net", "/network/dhcp").keys("dhcp dns lease range static"),
        Command::go(g, "SDN: zones, VNets, subnets", "net", "/network/sdn")
            .keys("sdn zone vnet subnet ipam vxlan"),
        Command::go(g, "Container networks", "net", "/network/containers")
            .keys("cni policy attach container network"),
    ]);
}

/// Children for props that take `ChildrenFn` (empty states, card header slots).
pub fn frag(f: impl Fn() -> View + 'static) -> ChildrenFn {
    std::rc::Rc::new(move || Fragment::from(f()))
}

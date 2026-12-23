//! Where things live. Every link the shell draws to a page that a lane has not ported yet goes to the classic page; when a
//! lane ships its v2 page it changes the one function here (that is the only edit outside its own files, listed in lanes.md).
//! A path that is a v2 route is opened inside the app, anything else is a full page load (rel="external").

use super::live::{Guest, Kind};

pub fn guest(g: &Guest) -> String {
    match g.kind {
        Kind::Vm => format!("/vms/{}", g.id),        // lane B
        Kind::Ct => format!("/containers/{}", g.id), // lane B
    }
}
pub fn guests() -> &'static str {
    "/vms" // lane B
}
pub fn containers() -> &'static str {
    "/containers" // lane B
}
pub fn guest_hardware(g: &Guest) -> String {
    match g.kind {
        Kind::Vm => format!("/vms/{}/hardware", g.id), // lane B
        Kind::Ct => format!("/containers/{}", g.id),
    }
}
pub fn console(g: &Guest) -> String {
    match g.kind {
        Kind::Vm => format!("/vms/{}/console", g.id), // lane C
        Kind::Ct => format!("/containers/{}/console", g.id), // lane C
    }
}
pub fn create_vm() -> &'static str {
    "/vms/create" // lane C
}
pub fn create_container() -> &'static str {
    "/containers/create" // lane C
}
pub fn storage() -> &'static str {
    "/storage" // lane D
}
pub fn network() -> &'static str {
    "/network" // lane E
}
pub fn backups() -> &'static str {
    "/backup" // lane F
}
pub fn updates() -> &'static str {
    "/system/packages" // lane F
}
pub fn tasks() -> &'static str {
    "/tasks" // lane B (task history)
}
pub fn settings() -> &'static str {
    "/system/config" // lane G
}
pub fn alerts() -> &'static str {
    "/alerts" // lane G
}
pub fn users() -> &'static str {
    "/auth/users" // lane G
}
pub fn health() -> &'static str {
    "/system/health" // lane G
}

/// `rel` for an anchor to `path`: `external` when the classic UI draws it, so the router does a full page load.
pub fn rel(path: &str) -> Option<&'static str> {
    if super::routes::resolve(path).is_some() {
        None
    } else {
        Some("external")
    }
}

type NavFn = Box<dyn Fn(&str)>;

thread_local! {
    static NAV: std::cell::RefCell<Option<NavFn>> = const { std::cell::RefCell::new(None) };
}

/// Called once by the v2 app (inside the Router): lets `go` navigate from event handlers.
pub fn install_nav() {
    let nav = leptos_router::use_navigate();
    NAV.with(|n| *n.borrow_mut() = Some(Box::new(move |p: &str| nav(p, Default::default()))));
}

/// Go to `path` from code (palette, keys, buttons).
pub fn go(path: &str) {
    if super::routes::resolve(path).is_some() {
        NAV.with(|n| {
            if let Some(f) = n.borrow().as_ref() {
                f(path)
            }
        });
    } else if let Some(w) = web_sys::window() {
        let _ = w.location().set_href(path);
    }
}

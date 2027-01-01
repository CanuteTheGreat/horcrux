//! Timers that end with the page.
//!
//! `leptos::set_interval` and a raw `window.set_interval` + `Closure::forget()` start a timer nobody can stop: every visit of a
//! page left one more behind, still firing after the user had gone elsewhere (a request every N seconds per leaked copy, and a
//! "could not get stored value" panic each time the callback touched the disposed page, measured 2026-12-24 with 200 route
//! changes). `poll_every` clears the timer when the calling component (or the calling effect, before it runs again) is disposed.
use leptos::*;
use std::time::Duration;

/// Call `f` every `every` for as long as the current reactive owner (component or effect run) is alive.
pub fn poll_every(every: Duration, f: impl Fn() + 'static) {
    let owner = store_value(());
    if let Ok(handle) = set_interval_with_handle(
        move || {
            if owner.try_get_value().is_some() {
                f();
            }
        },
        every,
    ) {
        on_cleanup(move || handle.clear());
    }
}

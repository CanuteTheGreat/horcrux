//! Dark / light. Default: follow the device. A choice is stored in localStorage (`hx-theme`) and put on `<html data-theme>`
//! (ui-kit/tokens.css). Without a choice the attribute is absent and the CSS follows `prefers-color-scheme`.

use leptos::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Theme {
    System,
    Dark,
    Light,
}

const KEY: &str = "hx-theme";

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

fn stored() -> Theme {
    match storage()
        .and_then(|s| s.get_item(KEY).ok().flatten())
        .as_deref()
    {
        Some("dark") => Theme::Dark,
        Some("light") => Theme::Light,
        _ => Theme::System,
    }
}

fn root() -> Option<web_sys::Element> {
    web_sys::window()?.document()?.document_element()
}

/// Put the theme on the page.
pub fn apply(t: Theme) {
    if let Some(r) = root() {
        let _ = match t {
            Theme::System => r.remove_attribute("data-theme"),
            Theme::Dark => r.set_attribute("data-theme", "dark"),
            Theme::Light => r.set_attribute("data-theme", "light"),
        };
    }
}

/// What the page looks like right now (resolves `System` with the device setting).
pub fn effective(t: Theme) -> Theme {
    match t {
        Theme::System => {
            let light = web_sys::window()
                .and_then(|w| {
                    w.match_media("(prefers-color-scheme: light)")
                        .ok()
                        .flatten()
                })
                .is_some_and(|m| m.matches());
            if light {
                Theme::Light
            } else {
                Theme::Dark
            }
        }
        t => t,
    }
}

/// The theme signal for the app; applies the stored choice at once.
pub fn provide() -> RwSignal<Theme> {
    let sig = create_rw_signal(stored());
    apply(sig.get_untracked());
    create_effect(move |_| apply(sig.get()));
    provide_context(sig);
    sig
}

pub fn use_theme() -> RwSignal<Theme> {
    use_context::<RwSignal<Theme>>().unwrap_or_else(|| create_rw_signal(Theme::System))
}

/// Flip between the two looks and remember it.
pub fn toggle(sig: RwSignal<Theme>) {
    let next = match effective(sig.get_untracked()) {
        Theme::Dark => Theme::Light,
        _ => Theme::Dark,
    };
    sig.set(next);
    if let Some(s) = storage() {
        let _ = s.set_item(KEY, if next == Theme::Dark { "dark" } else { "light" });
    }
}

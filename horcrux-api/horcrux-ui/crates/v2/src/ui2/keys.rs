//! The keyboard layer. One listener on the window. Keys never fire while typing in a field. In console routes every key
//! belongs to the guest (`console_mode`), so nothing here may run there.

use super::components::help::CHORDS;
use super::ui::Ui;
use super::{links, theme};
use leptos::*;

/// What a key press means. Pure, so it is tested without a browser.
#[derive(Debug, PartialEq, Eq)]
pub enum Key {
    Palette,
    FocusFilter,
    ToggleTree,
    ToggleTasks,
    Create,
    Help,
    Goto(&'static str),
    Escape,
    ChordStart,
    None,
}

pub fn decode(key: &str, ctrl: bool, meta: bool, chord: bool, typing: bool) -> Key {
    if (ctrl || meta) && key.eq_ignore_ascii_case("k") {
        return Key::Palette;
    }
    if key == "Escape" {
        return Key::Escape;
    }
    if typing || ctrl || meta {
        return Key::None;
    }
    if chord {
        return CHORDS
            .iter()
            .find(|(k, _, _)| *k == key.to_lowercase())
            .map_or(Key::None, |(_, _, p)| Key::Goto(p));
    }
    match key {
        "/" => Key::FocusFilter,
        "[" => Key::ToggleTree,
        "t" | "T" => Key::ToggleTasks,
        "c" | "C" => Key::Create,
        "?" => Key::Help,
        "g" | "G" => Key::ChordStart,
        _ => Key::None,
    }
}

fn typing_in(e: &web_sys::KeyboardEvent) -> bool {
    use wasm_bindgen::JsCast;
    e.target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .is_some_and(|el| {
            let tag = el.tag_name().to_ascii_lowercase();
            tag == "input"
                || tag == "textarea"
                || tag == "select"
                || el
                    .get_attribute("contenteditable")
                    .is_some_and(|v| v != "false")
        })
}

pub fn install(ui: Ui, theme_sig: RwSignal<theme::Theme>, console_mode: Signal<bool>) {
    let _ = theme_sig;
    let chord = store_value(false);
    let _h = window_event_listener(ev::keydown, move |e| {
        if console_mode.try_get_untracked().unwrap_or(true) {
            return;
        }
        let k = decode(
            &e.key(),
            e.ctrl_key(),
            e.meta_key(),
            chord.try_get_value().unwrap_or(false),
            typing_in(&e),
        );
        let was_chord = chord.try_get_value().unwrap_or(false);
        chord.set_value(false);
        match k {
            Key::Palette => {
                e.prevent_default();
                ui.palette.update(|p| *p = !*p);
            }
            Key::Escape => {
                if ui.escape() {
                    e.prevent_default();
                }
            }
            Key::FocusFilter => {
                e.prevent_default();
                if let Some(el) = web_sys::window()
                    .and_then(|w| w.document())
                    .and_then(|d| d.get_element_by_id("treefilter"))
                {
                    ui.tree_hidden.set(false);
                    ui.tree_open.set(true);
                    use wasm_bindgen::JsCast;
                    if let Ok(h) = el.dyn_into::<web_sys::HtmlElement>() {
                        let _ = h.focus();
                    }
                }
            }
            Key::ToggleTree => ui.tree_hidden.update(|h| *h = !*h),
            Key::ToggleTasks => ui.dock_open.update(|o| *o = !*o),
            Key::Create => {
                e.prevent_default();
                links::go(links::create_vm());
            }
            Key::Help => ui.help.update(|h| *h = !*h),
            Key::Goto(p) => {
                e.prevent_default();
                links::go(p);
            }
            Key::ChordStart => {
                chord.set_value(true);
                set_timeout(
                    move || chord.set_value(false),
                    std::time::Duration::from_millis(1500),
                );
            }
            Key::None => {
                let _ = was_chord;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_keys() {
        assert_eq!(decode("k", true, false, false, false), Key::Palette);
        assert_eq!(
            decode("K", false, true, false, true),
            Key::Palette,
            "Ctrl K works even in a field"
        );
        assert_eq!(decode("/", false, false, false, false), Key::FocusFilter);
        assert_eq!(
            decode("/", false, false, false, true),
            Key::None,
            "typing in a field is left alone"
        );
        assert_eq!(decode("?", false, false, false, false), Key::Help);
        assert_eq!(decode("[", false, false, false, false), Key::ToggleTree);
        assert_eq!(decode("t", false, false, false, false), Key::ToggleTasks);
        assert_eq!(decode("Escape", false, false, false, true), Key::Escape);
    }

    #[test]
    fn g_then_a_letter() {
        assert_eq!(decode("g", false, false, false, false), Key::ChordStart);
        assert_eq!(
            decode("s", false, false, true, false),
            Key::Goto("/storage")
        );
        assert_eq!(decode("O", false, false, true, false), Key::Goto("/"));
        assert_eq!(decode("z", false, false, true, false), Key::None);
        assert_eq!(decode("s", false, false, false, false), Key::None);
    }
}

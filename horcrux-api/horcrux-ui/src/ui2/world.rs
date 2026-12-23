//! The `ui_v2` switch. Two worlds share one wasm bundle: the classic UI (untouched) and the v2 shell. The choice is made
//! once per page load in `main.rs`, so the classic UI never sees v2 code or CSS and v2 never sees the old CSS:
//!
//! * `?ui=2` turns v2 on for this browser (localStorage `hx-ui2` = `1`), `?ui=1` turns it off again;
//! * per user: the `ui_v2` key of `GET /api/auth/me/prefs`. A browser that has no local choice yet asks once after sign-in
//!   (only when a session token exists) and remembers the answer;
//! * the v2 world runs only for paths in `routes::table()`; every other path loads the classic world (a full page load),
//!   so a page nobody ported yet is exactly the old page.

use wasm_bindgen::JsValue;

const KEY: &str = "hx-ui2";

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

fn query_flag() -> Option<String> {
    let s = web_sys::window()?.location().search().ok()?;
    s.trim_start_matches('?')
        .split('&')
        .find_map(|kv| kv.strip_prefix("ui=").map(str::to_string))
}

/// Parse the value of the `ui` query parameter: `Some(true)` = on, `Some(false)` = off.
pub fn parse_flag(v: &str) -> Option<bool> {
    match v {
        "2" | "on" | "v2" => Some(true),
        "1" | "off" | "classic" => Some(false),
        _ => None,
    }
}

/// Is v2 switched on for this browser? Reads `?ui=` once (and stores it), then the stored choice.
pub fn enabled() -> bool {
    if let Some(on) = query_flag().as_deref().and_then(parse_flag) {
        set_local(Some(on));
    }
    storage()
        .and_then(|s| s.get_item(KEY).ok().flatten())
        .as_deref()
        == Some("1")
}

/// The stored local choice: `None` = never decided on this browser.
pub fn local_choice() -> Option<bool> {
    storage()
        .and_then(|s| s.get_item(KEY).ok().flatten())
        .map(|v| v == "1")
}

pub fn set_local(on: Option<bool>) {
    if let Some(s) = storage() {
        let _ = match on {
            Some(true) => s.set_item(KEY, "1"),
            Some(false) => s.set_item(KEY, "0"),
            None => s.remove_item(KEY),
        };
    }
}

/// What the page should load for this path.
pub fn world_for(path: &str) -> bool {
    enabled() && super::routes::resolve(path).is_some()
}

/// Classic world, v2 switched off or undecided: ask the user's stored preference once and reload into v2 when it is on.
/// Nothing is drawn or changed for a user whose answer is "off".
pub fn sync_pref_from_server() {
    if local_choice().is_some() || crate::api::get_auth_token().is_none() {
        return;
    }
    wasm_bindgen_futures::spawn_local(async {
        let on = match super::prefs::load().await {
            Ok(p) => p.get("ui_v2").and_then(|v| v.as_bool()).unwrap_or(false),
            Err(_) => return, // not signed in yet or the node is away: ask again next page load
        };
        set_local(Some(on));
        if on {
            if let Some(w) = web_sys::window() {
                let _ = w.location().reload();
            }
        }
    });
}

/// Called once at the start of the v2 world: load the kit stylesheet and silence every other one.
/// Returns after the kit is applied (so the first paint is already styled).
pub async fn apply_kit_css() {
    use wasm_bindgen::JsCast;
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    // 1. the old sheets off (the classic world loads them from index.html)
    if let Ok(list) = js_sys::Reflect::get(&doc, &JsValue::from_str("styleSheets")) {
        let n = js_sys::Reflect::get(&list, &JsValue::from_str("length"))
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u32;
        for i in 0..n {
            if let Ok(sheet) = js_sys::Reflect::get(&list, &JsValue::from_f64(i as f64)) {
                let _ =
                    js_sys::Reflect::set(&sheet, &JsValue::from_str("disabled"), &JsValue::TRUE);
            }
        }
    }
    if let Some(b) = doc.body() {
        let _ = b.class_list().add_1("fill");
    }
    // 2. the kit, served by the API from ui-kit/kit.css
    if doc.get_element_by_id("hx-kit").is_some() {
        return;
    }
    let Ok(link) = doc.create_element("link") else {
        return;
    };
    let _ = link.set_attribute("id", "hx-kit");
    let _ = link.set_attribute("rel", "stylesheet");
    let _ = link.set_attribute("href", "/ui-kit/kit.css");
    let (tx, rx) = futures_channel_once();
    let done = tx.clone();
    let on_load = wasm_bindgen::closure::Closure::once_into_js(move || done());
    let _ = link.set_attribute("data-kit", "1");
    let _ = js_sys::Reflect::set(&link, &JsValue::from_str("onload"), &on_load);
    let done2 = tx;
    let on_err = wasm_bindgen::closure::Closure::once_into_js(move || done2());
    let _ = js_sys::Reflect::set(&link, &JsValue::from_str("onerror"), &on_err);
    if let Some(head) = doc.head() {
        let _ = head.append_child(&link);
    }
    // never wait longer than a second for the sheet
    let _ = futures_race(rx, 1000).await;
    let _ = link.dyn_ref::<web_sys::Element>();
}

type Done = std::rc::Rc<dyn Fn()>;

fn futures_channel_once() -> (Done, std::rc::Rc<std::cell::Cell<bool>>) {
    let flag = std::rc::Rc::new(std::cell::Cell::new(false));
    let f2 = flag.clone();
    (std::rc::Rc::new(move || f2.set(true)), flag)
}

async fn futures_race(flag: std::rc::Rc<std::cell::Cell<bool>>, max_ms: u32) -> bool {
    let mut waited = 0;
    while !flag.get() && waited < max_ms {
        gloo_timers::future::TimeoutFuture::new(10).await;
        waited += 10;
    }
    flag.get()
}

#[cfg(test)]
mod tests {
    use super::parse_flag;

    #[test]
    fn the_query_value_is_read_strictly() {
        assert_eq!(parse_flag("2"), Some(true));
        assert_eq!(parse_flag("1"), Some(false));
        assert_eq!(parse_flag("on"), Some(true));
        assert_eq!(parse_flag("3"), None);
        assert_eq!(parse_flag(""), None);
    }
}

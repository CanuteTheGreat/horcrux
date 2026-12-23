use horcrux_ui::{ui2, App};
use leptos::*;

fn main() {
    console_error_panic_hook::set_once();
    let path = web_sys::window()
        .and_then(|w| w.location().pathname().ok())
        .unwrap_or_default();
    if ui2::world::world_for(&path) {
        // v2 world: the kit stylesheet first, then draw (no unstyled flash)
        wasm_bindgen_futures::spawn_local(async {
            ui2::world::apply_kit_css().await;
            mount_to_body(|| view! { <ui2::App2/> });
        });
    } else {
        ui2::world::sync_pref_from_server();
        mount_to_body(|| view! { <App/> })
    }
}

//! The one true Horcrux version: what the node's package manager says is
//! installed (`GET /api/version`, no login), not the crate version this UI
//! was compiled with (a package bump does not change the crate version).
use crate::api;
use leptos::*;

/// `v0.1.0_p202612220658`, or the crate version when the node cannot say.
/// Empty until the node answered, so a wrong number is never shown first.
#[component]
pub fn ProductVersion(#[prop(optional)] bare: bool) -> impl IntoView {
    let v = create_resource(
        || (),
        |_| async {
            api::fetch_json::<serde_json::Value>("/version")
                .await
                .ok()
                .and_then(|v| {
                    v.get("version")
                        .and_then(|x| x.as_str())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
        },
    );
    view! {
        <span class="product-version" id="product-version">
            {move || v.get().map(|x| if bare { x } else { format!(" v{x}") })}
        </span>
    }
}

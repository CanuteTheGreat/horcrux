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
            let sv = api::platform::service_version().await.ok();
            let stale = sv.as_ref().is_some_and(|s| s.older_than_package());
            let text = sv
                .map(|s| s.version)
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
            (text, stale)
        },
    );
    view! {
        <span class="product-version" id="product-version">
            {move || v.get().map(|(x, _)| if bare { x } else { format!(" v{x}") })}
        </span>
        {move || v.get().filter(|(_, stale)| *stale).map(|_| view! {
            <span class="product-version-stale hx-badge" id="product-version-stale" data-testid="service-older"
                  title=format!("The running horcrux-api is older than the installed package. {}", api::platform::RESTART_HELP)>
                " restart needed"
            </span>
        })}
    }
}

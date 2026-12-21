use crate::api;
use horcrux_common::sandbox::{Launch, Network, Options, Session};
use leptos::*;
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Clone, Deserialize)]
struct Catalog {
    configured: bool,
    presets: BTreeMap<String, Options>,
    shares: Vec<String>,
    allow_full_network: bool,
}

#[component]
pub fn SandboxLaunch() -> impl IntoView {
    let (catalog, set_catalog) = create_signal(None::<Catalog>);
    let (busy, set_busy) = create_signal(false);
    let (error, set_error) = create_signal(None::<String>);
    let (preset, set_preset) = create_signal(String::new());
    let (memory, set_memory) = create_signal(String::new());
    let (cpus, set_cpus) = create_signal(String::new());
    let (network, set_network) = create_signal(String::new());
    let (clipboard, set_clipboard) = create_signal(String::new());
    let (share, set_share) = create_signal(String::new());
    let (limit, set_limit) = create_signal(String::new());
    let (command, set_command) = create_signal(String::new());

    spawn_local(async move {
        if let Ok(result) = api::fetch_json("/api/sandbox/catalog").await {
            set_catalog.set(Some(result));
        }
    });

    let start = move |options: bool| {
        set_busy.set(true);
        set_error.set(None);
        let request = if options {
            Launch {
                preset: nonempty(preset.get()),
                options: Options {
                    memory_mb: memory.get().parse().ok(),
                    cpus: cpus.get().parse().ok(),
                    network: match network.get().as_str() {
                        "off" => Some(Network::Off),
                        "internet-only" => Some(Network::InternetOnly),
                        "full" => Some(Network::Full),
                        _ => None,
                    },
                    clipboard: clipboard.get().parse().ok(),
                    share: match share.get().as_str() {
                        "" => None,
                        "none" => Some(String::new()),
                        name => name.strip_prefix("share:").map(str::to_owned),
                    },
                    time_limit_secs: limit.get().parse().ok(),
                    startup_command: nonempty(command.get()),
                },
            }
        } else {
            Launch::default()
        };
        spawn_local(async move {
            let before = sandbox_ids().await;
            match api::post_json::<Session, _>("/api/sandbox", &request).await {
                Ok(session) => {
                    if let Err(e) = window().location().assign(&session.console_url) {
                        set_error.set(Some(format!("Could not open the console: {e:?}")));
                    }
                }
                Err(e) => match launched_meanwhile(&before).await {
                    Some(session) => {
                        if let Err(e) = window().location().assign(&session.console_url) {
                            set_error.set(Some(format!("Could not open the console: {e:?}")));
                        }
                    }
                    None => set_error.set(Some(e.message)),
                },
            }
            set_busy.set(false);
        });
    };

    view! {
        <Show when=move || catalog.get().is_some_and(|c| c.configured)>
            <button class="btn" disabled=busy on:click=move |_| start(false)>
                {move || if busy.get() { "Starting sandbox…" } else { "Sandbox" }}
            </button>
            <details>
                <summary>"Sandbox options"</summary>
                <form on:submit=move |ev| {
                    ev.prevent_default();
                    start(true);
                }>
                    <label>"Preset"
                        <select on:change=move |ev| set_preset.set(event_target_value(&ev))>
                            <option value="">"Node defaults"</option>
                            {move || catalog.get().into_iter().flat_map(|c| c.presets.into_keys())
                                .map(|name| view! { <option value=name.clone()>{name}</option> })
                                .collect_view()}
                        </select>
                    </label>
                    <label>"Memory (MiB)"<input type="number" min="1"
                        on:input=move |ev| set_memory.set(event_target_value(&ev)) /></label>
                    <label>"vCPUs"<input type="number" min="1"
                        on:input=move |ev| set_cpus.set(event_target_value(&ev)) /></label>
                    <label>"Network"
                        <select on:change=move |ev| set_network.set(event_target_value(&ev))>
                            <option value="">"Use defaults"</option>
                            <option value="off">"Off"</option>
                            <option value="internet-only">"Internet only"</option>
                            <option value="full" hidden=move || !catalog.get().is_some_and(|c| c.allow_full_network)>"Full"</option>
                        </select>
                    </label>
                    <label>"Clipboard"
                        <select on:change=move |ev| set_clipboard.set(event_target_value(&ev))>
                            <option value="">"Use defaults"</option>
                            <option value="false">"Off"</option>
                            <option value="true">"On"</option>
                        </select>
                    </label>
                    <label>"Read-only share"
                        <select on:change=move |ev| set_share.set(event_target_value(&ev))>
                            <option value="">"Use defaults"</option>
                            <option value="none">"None"</option>
                            {move || catalog.get().into_iter().flat_map(|c| c.shares)
                                .map(|name| view! { <option value=format!("share:{name}")>{name}</option> })
                                .collect_view()}
                        </select>
                    </label>
                    <label>"Time limit (seconds)"<input type="number" min="1"
                        on:input=move |ev| set_limit.set(event_target_value(&ev)) /></label>
                    <label>"Startup command"<input
                        on:input=move |ev| set_command.set(event_target_value(&ev)) /></label>
                    <button type="submit" class="btn" disabled=busy>"Launch sandbox"</button>
                </form>
            </details>
            {move || error.get().map(|text| view! { <p role="alert">{text}</p> })}
        </Show>
    }
}

async fn sandbox_ids() -> Vec<String> {
    api::fetch_json::<Vec<Session>>("/api/sandbox")
        .await
        .map(|all| all.into_iter().map(|s| s.id).collect())
        .unwrap_or_default()
}

/// The launch request can fail on the wire although the node started the sandbox: a browser on
/// the node itself sees the sandbox's new network link as a network change and aborts the request
/// in flight (Chromium ERR_NETWORK_CHANGED, run 14266). The node completes the launch regardless,
/// so look for the session that appeared instead of reporting a failure (and never relaunch: that
/// would start a second desktop). A request the node rejected creates no session, so give up soon.
async fn launched_meanwhile(before: &[String]) -> Option<Session> {
    let mut idle = 0;
    for _ in 0..60 {
        let all = api::fetch_json::<Vec<Session>>("/api/sandbox")
            .await
            .unwrap_or_default();
        match all.into_iter().find(|s| !before.contains(&s.id)) {
            Some(session) if session.start_ms > 0 => return Some(session),
            Some(_) => {}
            None => {
                idle += 1;
                if idle >= 3 {
                    return None;
                }
            }
        }
        gloo_timers::future::TimeoutFuture::new(1000).await;
    }
    None
}

fn nonempty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

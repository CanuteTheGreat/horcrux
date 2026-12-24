//! The sandbox launcher of the old VM list: a throwaway desktop with chosen limits, opened in the console at once.
//! It shows only on a node that has sandboxes set up (the catalog says so). The launch can fail on the wire although the node
//! started the sandbox (a browser on the node itself sees the new network link as a change), so the new session is looked
//! for before an error is shown, and a launch is never repeated.

use super::super::super::components::Btn;
use super::common::*;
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

async fn sandbox_ids() -> Vec<String> {
    api::fetch_json::<Vec<Session>>("/api/sandbox")
        .await
        .map(|all| all.into_iter().map(|s| s.id).collect())
        .unwrap_or_default()
}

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

fn nonempty(v: String) -> Option<String> {
    let v = v.trim().to_string();
    (!v.is_empty()).then_some(v)
}

/// The "Sandbox" button (with its options dialog); draws nothing on a node without sandboxes.
#[component]
pub fn SandboxLaunch() -> impl IntoView {
    let catalog = create_rw_signal(None::<Catalog>);
    spawn_local(async move {
        if let Ok(c) = api::fetch_json::<Catalog>("/api/sandbox/catalog").await {
            catalog.put(Some(c));
        }
    });
    let open = create_rw_signal(false);
    let busy = create_rw_signal(false);
    let problem = create_rw_signal(None::<String>);
    let preset = create_rw_signal(String::new());
    let memory = create_rw_signal(String::new());
    let cpus = create_rw_signal(String::new());
    let network = create_rw_signal(String::new());
    let clipboard = create_rw_signal(String::new());
    let share = create_rw_signal(String::new());
    let limit = create_rw_signal(String::new());
    let command = create_rw_signal(String::new());

    let launch = move |with_options: bool| {
        let request = if with_options {
            Launch {
                preset: nonempty(preset.get_untracked()),
                options: Options {
                    memory_mb: memory.get_untracked().trim().parse().ok(),
                    cpus: cpus.get_untracked().trim().parse().ok(),
                    network: match network.get_untracked().as_str() {
                        "off" => Some(Network::Off),
                        "internet-only" => Some(Network::InternetOnly),
                        "full" => Some(Network::Full),
                        _ => None,
                    },
                    clipboard: clipboard.get_untracked().parse().ok(),
                    share: match share.get_untracked().as_str() {
                        "" => None,
                        "none" => Some(String::new()),
                        name => name.strip_prefix("share:").map(str::to_owned),
                    },
                    time_limit_secs: limit.get_untracked().trim().parse().ok(),
                    startup_command: nonempty(command.get_untracked()),
                },
            }
        } else {
            Launch::default()
        };
        busy.set(true);
        problem.set(None);
        spawn_local(async move {
            let before = sandbox_ids().await;
            let session = match api::post_json::<Session, _>("/api/sandbox", &request).await {
                Ok(s) => Some(s),
                Err(e) => match launched_meanwhile(&before).await {
                    Some(s) => Some(s),
                    None => {
                        problem.put(Some(e.message));
                        None
                    }
                },
            };
            if let Some(s) = session {
                if let Some(w) = web_sys::window() {
                    if let Err(e) = w.location().assign(&s.console_url) {
                        problem.put(Some(format!("Could not open the console: {e:?}")));
                    }
                }
            }
            busy.put(false);
        });
    };

    view! {
        {move || catalog.get().filter(|c| c.configured).map(|c| {
            let presets: Vec<String> = c.presets.keys().cloned().collect();
            let shares = c.shares.clone();
            let full = c.allow_full_network;
            view! {
                <Btn icon="console" testid="guests-sandbox" on_click=Callback::new(move |_| { problem.set(None); open.set(true) })>"Sandbox"</Btn>
                {move || open.get().then(|| {
                    let presets = presets.clone();
                    let shares = shares.clone();
                    view! {
                        <FormDialog title="Start a sandbox" confirm="Start sandbox" busy=busy problem=problem
                            on_close=Callback::new(move |_| open.set(false)) on_confirm=Callback::new(move |_| launch(true))>
                            <p class="muted">"A throwaway desktop that is opened in the console at once. Leave a field empty to use the node's default."</p>
                            <div class="frm"><label for="sb-preset">"Preset"</label>
                                <select id="sb-preset" class="in" on:change=move |e| preset.set(event_target_value(&e))>
                                    <option value="">"Node defaults"</option>
                                    {presets.iter().map(|n| view! { <option value=n.clone()>{n.clone()}</option> }).collect_view()}
                                </select></div>
                            <div class="frm"><label for="sb-mem">"Memory (MiB)"</label><input id="sb-mem" class="in" type="number" min="1" on:input=move |e| memory.set(event_target_value(&e))/></div>
                            <div class="frm"><label for="sb-cpus">"Processors"</label><input id="sb-cpus" class="in" type="number" min="1" on:input=move |e| cpus.set(event_target_value(&e))/></div>
                            <div class="frm"><label for="sb-net">"Network"</label>
                                <select id="sb-net" class="in" on:change=move |e| network.set(event_target_value(&e))>
                                    <option value="">"Node default"</option><option value="off">"Off"</option><option value="internet-only">"Internet only"</option>
                                    {full.then(|| view! { <option value="full">"Full"</option> })}
                                </select></div>
                            <div class="frm"><label for="sb-clip">"Clipboard"</label>
                                <select id="sb-clip" class="in" on:change=move |e| clipboard.set(event_target_value(&e))>
                                    <option value="">"Node default"</option><option value="false">"Off"</option><option value="true">"On"</option>
                                </select></div>
                            <div class="frm"><label for="sb-share">"Read-only share"</label>
                                <select id="sb-share" class="in" on:change=move |e| share.set(event_target_value(&e))>
                                    <option value="">"Node default"</option><option value="none">"None"</option>
                                    {shares.iter().map(|n| view! { <option value=format!("share:{n}")>{n.clone()}</option> }).collect_view()}
                                </select></div>
                            <div class="frm"><label for="sb-limit">"Time limit (seconds)"</label><input id="sb-limit" class="in" type="number" min="1" on:input=move |e| limit.set(event_target_value(&e))/></div>
                            <div class="frm"><label for="sb-cmd">"Startup command"</label><input id="sb-cmd" class="in full" on:input=move |e| command.set(event_target_value(&e))/></div>
                        </FormDialog>
                    }
                })}
            }
        })}
    }
}

/// "These libvirt VMs are not managed by Horcrux" and "old sources of imported VMs can be cleaned up" — the two notes the old
/// VM list showed above its table. Nothing is drawn when libvirt is absent or everything is imported.
#[component]
pub fn LibvirtNotes() -> impl IntoView {
    let unmanaged = create_rw_signal(Vec::<String>::new());
    let cleanup = create_rw_signal(Vec::<(String, u64)>::new());
    spawn_local(async move {
        let offers = api::libvirt::cleanup_pending().await.unwrap_or_default();
        let old: Vec<String> = offers
            .iter()
            .flat_map(|o| o.items.iter())
            .filter(|i| i.kind == "libvirt-domain")
            .map(|i| i.path.clone())
            .collect();
        cleanup.put(
            offers
                .iter()
                .map(|o| (o.vm_id.clone(), o.total_bytes))
                .collect(),
        );
        if let Ok(c) = api::libvirt::list_cluster().await {
            unmanaged.put(
                c.nodes
                    .into_iter()
                    .flat_map(|n| {
                        let (name, local) = (n.node, n.local);
                        let old = old.clone();
                        n.domains
                            .into_iter()
                            .filter(move |d| d.imported_as.is_none() && !old.contains(&d.domain))
                            .map(move |d| {
                                if local {
                                    d.domain
                                } else {
                                    format!("{} on {}", d.domain, name)
                                }
                            })
                    })
                    .collect(),
            );
        }
    });
    view! {
        {move || { let c = cleanup.get(); (!c.is_empty()).then(|| view! {
            <super::super::super::components::Banner kind="info">
                <span data-testid="libvirt-cleanup">{format!("Old sources of imported VMs can be cleaned up: {}. ", c.iter().map(|(id, b)| format!("{id} {}", api::libvirt::human_bytes(*b))).collect::<Vec<_>>().join(", "))}</span>
                <a class="btn sm" href="/vms/import-libvirt#imported-sources" rel="external">"Review"</a>
            </super::super::super::components::Banner>
        }) }}
        {move || { let u = unmanaged.get(); (!u.is_empty()).then(|| view! {
            <super::super::super::components::Banner kind="warn">
                <span data-testid="libvirt-unmanaged"><b>{format!("{} libvirt VM(s) on this cluster are not managed by Horcrux: ", u.len())}</b>{u.join(", ")}{" "}</span>
                <a class="btn sm pri" href="/vms/import-libvirt" rel="external">"Import into Horcrux"</a>
            </super::super::super::components::Banner>
        }) }}
    }
}

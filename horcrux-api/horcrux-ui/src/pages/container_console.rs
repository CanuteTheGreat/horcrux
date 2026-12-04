//! Live container logs, interactive exec terminal, and the Docker/Podman
//! events feed - Portainer's defining "web terminal into a container"
//! feature plus live log tailing and an events stream, all driven by the
//! same ticket-authenticated WebSocket pattern as the VM console page.
use crate::api;
use leptos::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{MessageEvent, WebSocket};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ContainerWsMode {
    Logs,
    Exec,
    /// System console (/dev/console): LXC, LXD and Incus containers.
    Console,
}

/// Live log viewer for one container. Route: `/containers/:id/logs`.
#[component]
pub fn ContainerLogsPage() -> impl IntoView {
    view! { <ContainerConsole mode=ContainerWsMode::Logs/> }
}

/// Interactive exec terminal for one container. Route: `/containers/:id/exec`.
#[component]
pub fn ContainerExecPage() -> impl IntoView {
    view! { <ContainerConsole mode=ContainerWsMode::Exec/> }
}

/// Interactive system console of an LXC/LXD/Incus container (getty, init
/// output; log history first). Route: `/containers/:id/console`.
#[component]
pub fn ContainerSystemConsolePage() -> impl IntoView {
    view! { <ContainerConsole mode=ContainerWsMode::Console/> }
}

/// What the page knows about the container before it connects.
#[derive(Debug, Clone, PartialEq)]
enum CtState {
    Loading,
    /// No such container on this node.
    Missing,
    /// Exists but is not running (status as the API reports it).
    NotRunning(String),
    Running,
    /// The list could not be read (e.g. a runtime is missing): just try.
    Unknown,
}

/// `GET /api/console/ct/:id/hxc/status`: can the Horcrux Console show this
/// system container's desktop, and why not (C6).
#[derive(Debug, Clone, Default, serde::Deserialize)]
struct DesktopStatus {
    #[serde(default)]
    available: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    prefer_classic: bool,
}

/// Incus and LXD system containers can show a desktop (the Horcrux desktop
/// agent inside them); the others have the text console only.
fn desktop_runtime(rt: &str) -> bool {
    matches!(rt, "incus" | "lxd")
}

/// A terminal or console needs a running container; logs work either way.
fn needs_running(mode: ContainerWsMode) -> bool {
    mode != ContainerWsMode::Logs
}

#[component]
fn ContainerConsole(mode: ContainerWsMode) -> impl IntoView {
    let params = leptos_router::use_params_map();
    let container_id = move || params.get().get("id").cloned().unwrap_or_default();

    // The container list links here with ?runtime=<runtime>. Start from it
    // (not "docker") so the console page's first connect already uses the
    // right runtime instead of racing a refused docker ticket.
    let query = leptos_router::use_query_map();
    let (runtime, set_runtime) = create_signal(
        query
            .get_untracked()
            .get("runtime")
            .cloned()
            .unwrap_or_else(|| "podman".to_string()),
    );
    create_effect(move |_| {
        if let Some(rt) = query.get().get("runtime") {
            // Unchanged: don't re-trigger the console's auto-connect.
            if runtime.get_untracked() != *rt {
                set_runtime.set(rt.clone());
            }
        }
    });
    let (exec_command, set_exec_command) = create_signal("/bin/sh".to_string());
    let (output, set_output) = create_signal(String::new());
    let (connected, set_connected) = create_signal(false);
    let (input_line, set_input_line) = create_signal(String::new());
    let (ws_handle, set_ws_handle) = create_signal(None::<WebSocket>);
    let (ct_state, set_ct_state) = create_signal(CtState::Loading);
    let (error, set_error) = create_signal(None::<String>);
    let (starting, set_starting) = create_signal(false);
    // Horcrux Console (C6): the container's desktop, opened first when it
    // can be shown (like a VM's); the text console stays one click away.
    let (desktop, set_desktop) = create_signal(None::<DesktopStatus>);
    let (use_desktop, set_use_desktop) = create_signal(false);
    let desktop_capable =
        move || mode == ContainerWsMode::Console && desktop_runtime(&runtime.get());
    if mode == ContainerWsMode::Console {
        create_effect(move |_| {
            let id = container_id();
            let running = ct_state.get() == CtState::Running;
            if id.is_empty() || !running || !desktop_runtime(&runtime.get()) {
                set_desktop.set(None);
                set_use_desktop.set(false);
                return;
            }
            spawn_local(async move {
                let st = api::fetch_json::<DesktopStatus>(&format!(
                    "/console/ct/{}/hxc/status",
                    urlencoding::encode(&id)
                ))
                .await
                .unwrap_or_else(|e| DesktopStatus {
                    available: false,
                    reason: Some(e.message),
                    prefer_classic: false,
                });
                if st.available && !st.prefer_classic && !crate::pages::console::classic_requested()
                {
                    set_use_desktop.set(true);
                }
                set_desktop.set(Some(st));
            });
        });
    }

    // Look the container up first: a stopped container's console used to try
    // to connect anyway and print the raw refusal, with no way to start it.
    let lookup = move || {
        let id = container_id();
        spawn_local(async move {
            match api::get_containers().await {
                Ok(list) => match list
                    .into_iter()
                    .find(|c| c.id == id || c.vmid == id || c.name == id)
                {
                    Some(c) => {
                        if query.get_untracked().get("runtime").is_none() && !c.runtime.is_empty() {
                            set_runtime.set(c.runtime.to_lowercase());
                        }
                        set_ct_state.set(if c.status.eq_ignore_ascii_case("running") {
                            CtState::Running
                        } else {
                            CtState::NotRunning(c.status)
                        });
                    }
                    None => set_ct_state.set(CtState::Missing),
                },
                Err(_) => set_ct_state.set(CtState::Unknown),
            }
        });
    };
    lookup();

    let connect = move |_: ()| {
        let id = container_id();
        let rt = runtime.get();
        let cmd = exec_command.get();
        set_output.set(String::new());
        if let Some(old) = ws_handle.get_untracked() {
            old.set_onclose(None);
            old.set_onmessage(None);
            let _ = old.close();
        }

        spawn_local(async move {
            let ticket = match mode {
                ContainerWsMode::Logs => api::get_container_logs_ticket(&id, &rt).await,
                ContainerWsMode::Exec => api::get_container_exec_ticket(&id, &cmd, &rt).await,
                ContainerWsMode::Console => api::get_container_console_ticket(&id, &rt).await,
            };
            let ticket = match ticket {
                Ok(t) => {
                    set_error.set(None);
                    t
                }
                Err(e) => {
                    logging::log!("Failed to get ws ticket: {}", e.message);
                    set_error.set(Some(format!("Could not connect: {}", e.message)));
                    return;
                }
            };

            let url = api::resolve_ws_url(&ticket.ws_path);
            let ws = match WebSocket::new(&url) {
                Ok(ws) => ws,
                Err(e) => {
                    logging::log!("Failed to open container WebSocket: {:?}", e);
                    set_error.set(Some("Could not open the connection to the server.".into()));
                    return;
                }
            };

            let onopen = Closure::wrap(Box::new(move |_: JsValue| {
                set_connected.set(true);
            }) as Box<dyn FnMut(JsValue)>);
            ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
            onopen.forget();

            // Exec output arrives as binary frames (PTY / exec stream bytes);
            // they used to be dropped, so the terminal never showed output.
            ws.set_binary_type(web_sys::BinaryType::Arraybuffer);
            let onmessage = Closure::wrap(Box::new(move |e: MessageEvent| {
                let data = e.data();
                let chunk = if let Some(txt) = data.as_string() {
                    txt
                } else if let Ok(buf) = data.dyn_into::<js_sys::ArrayBuffer>() {
                    String::from_utf8_lossy(&js_sys::Uint8Array::new(&buf).to_vec()).to_string()
                } else {
                    return;
                };
                let chunk = crate::pages::lxc::spec::strip_ansi(&chunk);
                set_output.update(|o| o.push_str(&chunk));
            }) as Box<dyn FnMut(MessageEvent)>);
            ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
            onmessage.forget();

            let onclose = Closure::wrap(Box::new(move |_: JsValue| {
                set_connected.set(false);
            }) as Box<dyn FnMut(JsValue)>);
            ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));
            onclose.forget();

            set_ws_handle.set(Some(ws));
        });
    };

    let do_send = move || {
        if let Some(ws) = ws_handle.get() {
            let mut line = input_line.get();
            // A console tty wants Enter (CR); the exec PTY takes either.
            line.push(if mode == ContainerWsMode::Console {
                '\r'
            } else {
                '\n'
            });
            let _ = ws.send_with_str(&line);
            set_input_line.set(String::new());
        }
    };

    on_cleanup(move || {
        if let Some(ws) = ws_handle.get_untracked() {
            let _ = ws.close();
        }
    });

    let title = match mode {
        ContainerWsMode::Logs => "Live Logs",
        ContainerWsMode::Exec => "Interactive Terminal",
        ContainerWsMode::Console => "Console",
    };
    // The console page connects on its own (again when the runtime changes);
    // Connect/Reconnect stays available.
    if mode == ContainerWsMode::Console {
        create_effect(move |_| {
            let rt = runtime.get();
            let st = ct_state.get();
            // a desktop-capable container waits for the desktop check; the
            // text console connects when it is chosen (or the only one)
            if use_desktop.get()
                || (desktop_runtime(&rt) && st == CtState::Running && desktop.get().is_none())
            {
                if let Some(ws) = ws_handle.get_untracked() {
                    ws.set_onclose(None);
                    let _ = ws.close();
                    set_connected.set(false);
                }
                return;
            }
            if !container_id().is_empty() && matches!(st, CtState::Running | CtState::Unknown) {
                connect(());
            }
        });
    }

    let can_connect = move || {
        !needs_running(mode) || !matches!(ct_state.get(), CtState::NotRunning(_) | CtState::Loading)
    };

    // Start from here, then connect once it runs (no trip back to the list).
    let start = move |_| {
        let id = container_id();
        set_starting.set(true);
        set_error.set(None);
        spawn_local(async move {
            if let Err(e) = api::start_container(&id).await {
                set_error.set(Some(format!(
                    "Could not start the container: {}",
                    e.message
                )));
                set_starting.set(false);
                return;
            }
            for _ in 0..30 {
                if let Ok(list) = api::get_containers().await {
                    if let Some(c) = list
                        .iter()
                        .find(|c| c.id == id || c.vmid == id || c.name == id)
                    {
                        if c.status.eq_ignore_ascii_case("running") {
                            set_ct_state.set(CtState::Running);
                            set_starting.set(false);
                            if mode == ContainerWsMode::Exec {
                                connect(());
                            }
                            return;
                        }
                    }
                }
                gloo_timers::future::TimeoutFuture::new(1000).await;
            }
            set_starting.set(false);
            set_error.set(Some(
                "The container did not reach the running state in 30 s.".into(),
            ));
            lookup();
        });
    };

    view! {
        <div class="container-list"
            class:console-page=move || use_desktop.get() && ct_state.get() == CtState::Running
                && desktop.get().is_some_and(|status| status.available)
        >
            <div class="page-header">
                <h1>{title} " — " {container_id}</h1>
                <div class="header-actions">
                    <select id="console-runtime" aria-label="Container runtime" prop:value=runtime on:change=move |ev| set_runtime.set(event_target_value(&ev))>
                        <option value="podman" selected=move || runtime.get() == "podman">"Podman"</option>
                        <option value="docker" selected=move || runtime.get() == "docker">"Docker"</option>
                        <option value="lxc" selected=move || runtime.get() == "lxc">"LXC"</option>
                        <option value="lxd" selected=move || runtime.get() == "lxd">"LXD"</option>
                        <option value="incus" selected=move || runtime.get() == "incus">"Incus"</option>
                    </select>
                    {move || {
                        if mode == ContainerWsMode::Exec {
                            view! {
                                <input
                                    type="text"
                                    aria-label="Command to run (default /bin/sh)"
                                    placeholder="/bin/sh"
                                    prop:value=exec_command
                                    on:input=move |ev| set_exec_command.set(event_target_value(&ev))
                                />
                            }.into_view()
                        } else {
                            view! {}.into_view()
                        }
                    }}
                    {move || desktop_capable().then(|| view! {
                        <select id="console-kind" aria-label="Console"
                            on:change=move |ev| set_use_desktop.set(event_target_value(&ev) == "horcrux")>
                            <option value="horcrux" selected=move || use_desktop.get()>"Horcrux Console (desktop)"</option>
                            <option value="text" selected=move || !use_desktop.get()>"Text console"</option>
                        </select>
                    })}
                    {move || (use_desktop.get() && desktop.get().map(|d| d.available).unwrap_or(false)).then(|| {
                        let key = format!("ct/{}", container_id());
                        view! {
                            <a id="console-fullpage" class="btn btn-secondary"
                                href=format!("/api/console/ct/{}/hxc", urlencoding::encode(&container_id()))
                                target="_top"
                                title="The desktop on its own page (on a phone: touch, keyboard bar, zoom)">
                                "Full page"
                            </a>
                            {match crate::pages::console::client_platform() {
                                crate::pages::console::ClientPlatform::Desktop => view! {
                                    <a id="console-desktop-app" class="btn btn-secondary"
                                        href=crate::pages::console::desktop_link(&key)
                                        title="Opens this desktop in the Horcrux Console desktop app (Linux, Windows, macOS); it asks for your password">
                                        "Open in the desktop app"
                                    </a>
                                }.into_view(),
                                crate::pages::console::ClientPlatform::Android => view! {
                                    <a id="console-android-app" class="btn btn-secondary"
                                        href=crate::pages::console::android_link(&key)
                                        title="Opens this desktop in the Horcrux Console Android app; without the app it opens on its own page">
                                        "Open in the Android app"
                                    </a>
                                }.into_view(),
                                _ => view! {}.into_view(),
                            }}
                        }
                    })}
                    <button id="console-connect" class="btn btn-primary" hidden=move || use_desktop.get() disabled=move || !can_connect() on:click=move |_| connect(())>
                        {move || if connected.get() { "Reconnect" } else { "Connect" }}
                    </button>
                    <span
                        id="console-status"
                        hidden=move || use_desktop.get()
                        class=move || format!("console-status {}", if connected.get() { "connected" } else { "disconnected" })
                    >
                        {move || if connected.get() { "● connected" } else { "○ disconnected" }}
                    </span>
                </div>
            </div>

            {move || error.get().map(|e| view! { <div class="alert alert-error" id="console-error" role="alert">{e}</div> })}
            {move || match ct_state.get() {
                CtState::Missing => view! {
                    <div class="empty-state" id="console-missing">
                        <p>{format!("There is no container \"{}\" on this node.", container_id())}</p>
                        <a href="/containers" class="btn btn-primary">"Show all containers"</a>
                    </div>
                }.into_view(),
                CtState::NotRunning(st) if needs_running(mode) => view! {
                    <div class="empty-state" id="console-stopped">
                        <p>{format!("This container is {st}. Start it to open the {}.", if mode == ContainerWsMode::Exec { "terminal" } else { "console" })}</p>
                        <button id="console-start" class="btn btn-primary" disabled=starting on:click=start>
                            {move || if starting.get() { "Starting..." } else { "Start container" }}
                        </button>
                    </div>
                }.into_view(),
                _ => view! {}.into_view(),
            }}
            {move || (use_desktop.get() && ct_state.get() == CtState::Running).then(|| {
                let st = desktop.get().unwrap_or_default();
                if !st.available {
                    return view! {
                        <div class="error-banner" id="hxc-unavailable">
                            "The Horcrux Console cannot show this container's desktop: "
                            {st.reason.unwrap_or_else(|| "checking...".into())}
                            " Choose \"Text console\" above for its console."
                        </div>
                    }
                    .into_view();
                }
                view! {
                    <div class="console-container console-stage">
                        <iframe
                            id="hxc-frame"
                            class="console-iframe"
                            src=format!("/api/console/ct/{}/hxc", urlencoding::encode(&container_id()))
                            allow="fullscreen; autoplay; clipboard-read; clipboard-write"
                            allowfullscreen=true
                        />
                    </div>
                }
                .into_view()
            })}
            {move || desktop.get().filter(|d| !d.available && !use_desktop.get()).map(|d| view! {
                <p class="form-help" id="hxc-note">
                    "Horcrux Console (desktop): " {d.reason.unwrap_or_default()}
                </p>
            })}
            <pre id="console-output" class="console-output" hidden=move || use_desktop.get()>
                {move || output.get()}
            </pre>

            {move || {
                if mode != ContainerWsMode::Logs && !use_desktop.get() {
                    view! {
                        <div class="form-section">
                            <input
                                id="console-input"
                                aria-label="Input to send to the container"
                                type="text"
                                style="width:80%"
                                placeholder="type a command, press Send"
                                prop:value=input_line
                                on:input=move |ev| set_input_line.set(event_target_value(&ev))
                                on:keydown=move |ev| {
                                    if ev.key() == "Enter" {
                                        do_send();
                                    }
                                }
                            />
                            <button class="btn btn-sm btn-primary" on:click=move |_| do_send()>"Send"</button>
                        </div>
                    }.into_view()
                } else {
                    view! {}.into_view()
                }
            }}
        </div>
    }
}

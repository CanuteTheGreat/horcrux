//! VM console page. Route: `/vms/:id/console`.
//!
//! - **VNC** embeds the server-rendered noVNC page at
//!   `/api/console/:vm_id/novnc`, which issues its own console ticket and
//!   derives ws/wss + host:port from wherever it was loaded, so it works
//!   behind TLS and from any client host (no `localhost:8006` assumptions).
//!   It is also linked directly so it can be popped out into its own tab.
//! - **Serial** gets a ticket from `POST /api/console/:vm_id/serial` and
//!   talks to `/api/console/ws/serial/:ticket`, the WebSocket bridge to the
//!   VM's QEMU serial socket - or, for LXD/Incus VMs, to the daemon's text
//!   console (its log history first, then live).
//! - **SPICE** shows the endpoint and a `.vv` download for remote-viewer.
//!   LXD/Incus VMs get SPICE + Serial (they have no VNC display); their
//!   SPICE goes through Horcrux's password-protected relay.
use crate::api;
use horcrux_common::VmConfig;
use leptos::*;
use leptos_router::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{BinaryType, MessageEvent, WebSocket};

/// Console access types
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConsoleType {
    /// Horcrux Console: QEMU D-Bus display + host encode + WebRTC.
    Horcrux,
    Vnc,
    Spice,
    Serial,
}

/// True when the page may open a live console (iframe / websocket) for a VM in
/// `status`. A VM that is not running has no console state, so connecting would
/// only spin on "Connecting..." and surface the API's error.
pub fn console_connects(status: &horcrux_common::VmStatus) -> bool {
    *status == horcrux_common::VmStatus::Running
}

/// Turn whatever a console request returned (raw JSON error body, `HTTP 422: ...`)
/// into one friendly sentence. Never echoes JSON.
pub fn friendly_console_error(raw: &str) -> String {
    // Pull the human `message` out of a JSON error body (possibly behind an
    // "HTTP 422: " prefix); anything JSON-shaped that has none is generic.
    let trimmed = raw.trim();
    let body = trimmed.find('{').map(|i| &trimmed[i..]).unwrap_or(trimmed);
    let msg = match serde_json::from_str::<serde_json::Value>(body) {
        Ok(v) => v
            .get("message")
            .or_else(|| v.get("error"))
            .and_then(|m| m.as_str())
            .unwrap_or("")
            .trim()
            .to_string(),
        Err(_) => {
            // plain text, minus a leading "HTTP nnn" status
            let t = trimmed.strip_prefix("HTTP ").unwrap_or(trimmed);
            let t = t.trim_start_matches(|c: char| c.is_ascii_digit());
            t.trim_start_matches(':').trim().to_string()
        }
    };
    let lower = msg.to_lowercase();
    if lower.contains("not running") || lower.contains("no console state") {
        "This VM is not running. Start it to get a live console.".to_string()
    } else if msg.is_empty() || msg.contains('{') {
        "The console is not available right now. Try again in a moment.".to_string()
    } else {
        format!(
            "The console could not be opened: {}",
            msg.trim_end_matches('.')
        )
    }
}

/// `GET /api/console/:vm/hxc/status` (the fields the page needs).
#[derive(Debug, Clone, Default, serde::Deserialize)]
struct HxcStatus {
    #[serde(default)]
    available: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    prefer_classic: bool,
    /// The node that runs the guest (cluster console).
    #[serde(default)]
    node: Option<String>,
}

/// `?classic=1` (the Horcrux Console's "Classic console" link).
fn classic_requested() -> bool {
    web_sys::window()
        .and_then(|w| w.location().search().ok())
        .map(|s| s.contains("classic=1"))
        .unwrap_or(false)
}

/// Console page for one VM.
#[component]
pub fn VmConsole() -> impl IntoView {
    let params = use_params_map();
    let vm_id = move || params.get().get("id").cloned().unwrap_or_default();

    let (console_type, set_console_type) = create_signal(ConsoleType::Vnc);
    let (vm, set_vm) = create_signal(None::<VmConfig>);
    // LXD/Incus VM: consoles come from the daemon (Serial + SPICE, no VNC,
    // no QEMU display settings).
    let instance_vm = move || {
        vm.get()
            .map(|v| v.hypervisor != horcrux_common::VmHypervisor::Qemu)
            .unwrap_or(false)
    };
    let (error_message, set_error_message) = create_signal(None::<String>);
    let (hxc, set_hxc) = create_signal(None::<HxcStatus>);
    let display_edit = create_rw_signal(horcrux_common::VmDisplay::default());
    let (display_notice, set_display_notice) = create_signal(None::<String>);
    let save_display = move |_| {
        let id = vm_id();
        let d = display_edit.get();
        spawn_local(async move {
            match api::set_vm_display(&id, &d).await {
                Ok(cfg) => {
                    set_vm.set(Some(cfg));
                    set_display_notice.set(Some("Saved: applies at the next start".to_string()));
                }
                Err(e) => set_display_notice.set(Some(format!("Not saved: {}", e.message))),
            }
        });
    };

    // Bumped to re-read the VM (after Start).
    let (reload, set_reload) = create_signal(0u32);
    let (start_note, set_start_note) = create_signal(None::<String>);
    let start_vm = move |_| {
        let id = vm_id();
        set_start_note.set(Some("Starting...".to_string()));
        spawn_local(async move {
            match api::start_vm(&urlencoding::encode(&id)).await {
                Ok(()) => {
                    set_start_note.set(None);
                    set_reload.update(|n| *n += 1);
                    set_timeout(
                        move || set_reload.update(|n| *n += 1),
                        std::time::Duration::from_secs(2),
                    );
                }
                Err(e) => set_start_note.set(Some(format!(
                    "Could not start the VM: {}",
                    friendly_console_error(&e.message)
                ))),
            }
        });
    };
    // Only a running VM has a console to connect to.
    let connects = move || {
        vm.get()
            .map(|v| console_connects(&v.status))
            .unwrap_or(false)
    };

    create_effect(move |_| {
        let id = vm_id();
        reload.get();
        if id.is_empty() {
            return;
        }
        spawn_local(async move {
            match api::fetch_json::<VmConfig>(&format!("/vms/{}", urlencoding::encode(&id))).await {
                Ok(config) => {
                    crate::titles::set_subject(&config.name);
                    // Open the console the VM is actually configured for.
                    set_console_type.set(
                        if config.hypervisor != horcrux_common::VmHypervisor::Qemu {
                            ConsoleType::Serial
                        } else {
                            match config.display.protocol {
                                horcrux_common::DisplayProtocol::Spice => ConsoleType::Spice,
                                horcrux_common::DisplayProtocol::None => ConsoleType::Serial,
                                horcrux_common::DisplayProtocol::Vnc => ConsoleType::Vnc,
                            }
                        },
                    );
                    display_edit.set(config.display.clone());
                    let qemu_vm = config.hypervisor == horcrux_common::VmHypervisor::Qemu;
                    set_vm.set(Some(config));
                    set_error_message.set(None);
                    // The Horcrux Console opens first when this VM has it
                    // (node setting prefer_classic / ?classic=1 keep the
                    // classic console).
                    if qemu_vm {
                        let st = api::fetch_json::<HxcStatus>(&format!(
                            "/console/{}/hxc/status",
                            urlencoding::encode(&id)
                        ))
                        .await
                        .unwrap_or_default();
                        if st.available && !st.prefer_classic && !classic_requested() {
                            set_console_type.set(ConsoleType::Horcrux);
                        }
                        set_hxc.set(Some(st));
                    }
                }
                Err(e) => {
                    // Not on this node: in a cluster the guest may run on
                    // another member, whose console this node serves (the
                    // session goes to that node). Open the full console page.
                    let st = api::fetch_json::<HxcStatus>(&format!(
                        "/console/{}/hxc/status",
                        urlencoding::encode(&id)
                    ))
                    .await
                    .ok();
                    if let Some(st) = st.filter(|st| st.available && st.node.is_some()) {
                        if let Some(w) = web_sys::window() {
                            let _ = w
                                .location()
                                .replace(&format!("/api/console/{}/hxc", urlencoding::encode(&id)));
                        }
                        set_hxc.set(Some(st));
                        return;
                    }
                    set_error_message.set(Some(format!("Failed to load VM: {}", e)))
                }
            }
        });
    });

    // Connection indicator of the embedded noVNC page (it posts its state to
    // this window; same origin only).
    let (pasting, set_pasting) = create_signal(false);
    let (paste_note, set_paste_note) = create_signal(String::new());
    let paste_mode = create_rw_signal(String::new());
    let (vnc_state, set_vnc_state) =
        create_signal(("connecting".to_string(), "Connecting...".to_string()));
    let on_message = Closure::wrap(Box::new(move |e: MessageEvent| {
        let own = web_sys::window().and_then(|w| w.location().origin().ok());
        if own.as_deref() != Some(e.origin().as_str()) {
            return;
        }
        let data = e.data();
        let get = |k: &str| {
            js_sys::Reflect::get(&data, &JsValue::from_str(k))
                .ok()
                .and_then(|v| v.as_string())
        };
        if get("horcruxConsole").as_deref() == Some("paste-state") {
            let typing = js_sys::Reflect::get(&data, &JsValue::from_str("typing"))
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            set_pasting.set(typing);
            set_paste_note.set(get("note").unwrap_or_default());
        } else if get("horcruxConsole").as_deref() == Some("status") {
            set_vnc_state.set((
                get("state").unwrap_or_default(),
                get("text").unwrap_or_default(),
            ));
        }
    }) as Box<dyn FnMut(MessageEvent)>);
    // The listener lives on `window`, which outlives this page: remove it (and only
    // then drop the closure) when the page is left. Leaking it let a stale listener
    // set a disposed signal and panic, after which wasm-bindgen reported every later
    // message as "closure invoked recursively or after being dropped".
    if let Some(w) = web_sys::window() {
        let _ = w.add_event_listener_with_callback("message", on_message.as_ref().unchecked_ref());
    }
    on_cleanup(move || {
        if let Some(w) = web_sys::window() {
            let _ = w.remove_event_listener_with_callback(
                "message",
                on_message.as_ref().unchecked_ref(),
            );
        }
        drop(on_message);
    });

    // The console buttons live in this page's toolbar; they drive the noVNC
    // iframe by message so nothing is drawn on top of the guest's screen.
    let frame_action = move |action: &str, text: Option<String>, mode: Option<String>| {
        let msg = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&msg, &"horcruxConsole".into(), &action.into());
        if let Some(t) = text {
            let _ = js_sys::Reflect::set(&msg, &"text".into(), &t.into());
        }
        if let Some(m) = mode.filter(|m| !m.is_empty()) {
            let _ = js_sys::Reflect::set(&msg, &"mode".into(), &m.into());
        }
        let win = web_sys::window();
        let frame = win
            .as_ref()
            .and_then(|w| w.document())
            .and_then(|d| d.get_element_by_id("console-frame"));
        if let (Some(w), Some(frame)) = (win, frame) {
            if let Ok(cw) = js_sys::Reflect::get(&frame, &"contentWindow".into()) {
                if let Ok(post) = js_sys::Reflect::get(&cw, &"postMessage".into())
                    .and_then(|f| f.dyn_into::<js_sys::Function>())
                {
                    let origin = w.location().origin().unwrap_or_default();
                    let _ = post.call2(&cw, &msg, &JsValue::from_str(&origin));
                }
            }
        }
    };
    let send_cad = move |_| frame_action("ctrl-alt-del", None, None);
    // Paste types the clipboard text into the guest as key presses (the noVNC
    // page does the typing: it works in BIOS menus, boot loaders, installers
    // and unlock prompts, which have no clipboard agent). A click while it is
    // typing cancels. The browser clipboard is read here, where the click
    // happened; a plain prompt is the fallback where reading is not allowed.
    let paste_text = move |_| {
        if pasting.get_untracked() {
            frame_action("paste-cancel", None, None);
            return;
        }
        let mode = paste_mode.get_untracked();
        spawn_local(async move {
            let mut text = String::new();
            if let Some(nav) = web_sys::window().map(|w| w.navigator()) {
                if let Ok(cb) = js_sys::Reflect::get(&nav, &"clipboard".into()) {
                    if let Ok(f) = js_sys::Reflect::get(&cb, &"readText".into())
                        .and_then(|f| f.dyn_into::<js_sys::Function>())
                    {
                        if let Ok(p) = f.call0(&cb) {
                            if let Ok(v) =
                                wasm_bindgen_futures::JsFuture::from(js_sys::Promise::from(p)).await
                            {
                                text = v.as_string().unwrap_or_default();
                            }
                        }
                    }
                }
            }
            if text.is_empty() {
                text = web_sys::window()
                    .and_then(|w| w.prompt_with_message("Text to type into the guest:").ok())
                    .flatten()
                    .unwrap_or_default();
            }
            if !text.is_empty() {
                frame_action("paste", Some(text), Some(mode));
            }
        });
    };
    // Fullscreen shows only the noVNC page: its own auto-hiding bar (pointer
    // at the top edge) takes over the toolbar's buttons there.
    let toggle_fullscreen = move |_| {
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
            return;
        };
        // Already fullscreen (e.g. F11 first, then this button): leave it.
        if doc.fullscreen_element().is_some() {
            doc.exit_fullscreen();
        } else if let Some(elem) = doc.get_element_by_id("console-frame") {
            let _ = elem.request_fullscreen();
        }
    };
    // Fullscreen can end by Esc, F11 or the browser UI as well as by a click on
    // our button: whatever changes the window or fullscreen state, tell the
    // noVNC page to re-fit the guest to its new size.
    let on_refit = Closure::wrap(Box::new(move |_: JsValue| {
        frame_action("refit", None, None);
    }) as Box<dyn FnMut(JsValue)>);
    if let Some(w) = web_sys::window() {
        let _ = w.add_event_listener_with_callback("resize", on_refit.as_ref().unchecked_ref());
        if let Some(d) = w.document() {
            let _ = d.add_event_listener_with_callback(
                "fullscreenchange",
                on_refit.as_ref().unchecked_ref(),
            );
        }
    }
    on_cleanup(move || {
        if let Some(w) = web_sys::window() {
            let _ =
                w.remove_event_listener_with_callback("resize", on_refit.as_ref().unchecked_ref());
            if let Some(d) = w.document() {
                let _ = d.remove_event_listener_with_callback(
                    "fullscreenchange",
                    on_refit.as_ref().unchecked_ref(),
                );
            }
        }
        drop(on_refit);
    });

    view! {
        // A stopped VM shows the start panel and its display settings instead of a
        // screen: that page grows with its content (a fixed viewport-high box let
        // the form overflow under the footer, which then took the clicks).
        <div class="console-page" class:console-page-stopped=move || {
            vm.get().is_some_and(|v| v.status != horcrux_common::VmStatus::Running)
        }>
            <div class="page-header console-header">
                <h1>
                    "Console: "
                    {move || vm.get().map(|v| v.name).unwrap_or_else(vm_id)}
                </h1>
                <div class="header-actions console-controls">
                    <A href="/vms" class="btn btn-secondary">"Back to VMs"</A>
                    <select id="console-type" on:change=move |ev| {
                        match event_target_value(&ev).as_str() {
                            "horcrux" => set_console_type.set(ConsoleType::Horcrux),
                            "serial" => set_console_type.set(ConsoleType::Serial),
                            "spice" => set_console_type.set(ConsoleType::Spice),
                            _ => set_console_type.set(ConsoleType::Vnc),
                        }
                    }>
                        {move || (!instance_vm()).then(|| view! {
                            <option value="horcrux" selected=move || console_type.get() == ConsoleType::Horcrux>
                                "Horcrux Console"
                            </option>
                        })}
                        {move || (!instance_vm()).then(|| view! {
                            <option value="vnc" selected=move || console_type.get() == ConsoleType::Vnc>
                                "VNC (graphical)"
                            </option>
                        })}
                        <option value="spice" selected=move || console_type.get() == ConsoleType::Spice>
                            {move || if instance_vm() { "SPICE (graphical, remote-viewer)" } else { "SPICE (remote-viewer)" }}
                        </option>
                        <option value="serial" selected=move || console_type.get() == ConsoleType::Serial>
                            "Serial"
                        </option>
                    </select>
                    {move || (console_type.get() == ConsoleType::Horcrux
                        && hxc.get().map(|st| st.available).unwrap_or(false)).then(|| view! {
                        <a
                            id="console-fullpage"
                            class="btn btn-secondary"
                            href=format!("/api/console/{}/hxc", urlencoding::encode(&vm_id()))
                            target="_top"
                            title="The console on its own page: the whole screen for the guest (on a phone: touch, keyboard bar, zoom, gamepad)"
                        >
                            "Full page"
                        </a>
                    })}
                    {move || (console_type.get() == ConsoleType::Horcrux
                        && hxc.get().map(|st| st.available).unwrap_or(false)
                        && client_platform() == ClientPlatform::Desktop).then(|| view! {
                        <a
                            id="console-desktop-app"
                            class="btn btn-secondary"
                            href=desktop_link(&vm_id())
                            title="Opens this console in the Horcrux Console desktop app (Linux, Windows, macOS); it asks for your password"
                        >
                            "Open in the desktop app"
                        </a>
                        <a
                            id="console-desktop-download"
                            class="btn btn-secondary"
                            href=crate::pages::system::about::CONSOLE_DOWNLOADS
                            target="_blank"
                            rel="noopener"
                            title="Download the Horcrux Console desktop app for Linux, Windows or macOS (signed packages), then use \"Open in the desktop app\""
                        >
                            "Get the desktop app"
                        </a>
                    })}
                    {move || (console_type.get() == ConsoleType::Horcrux
                        && hxc.get().map(|st| st.available).unwrap_or(false)
                        && client_platform() == ClientPlatform::Android).then(|| view! {
                        <a
                            id="console-android-app"
                            class="btn btn-secondary"
                            href=android_link(&vm_id())
                            title="Opens this console in the Horcrux Console Android app (it asks for your password); without the app, the console opens on its own page"
                        >
                            "Open in the Android app"
                        </a>
                    })}
                    {move || (console_type.get() == ConsoleType::Vnc && !instance_vm() && connects()).then(|| view! {
                        <button id="console-cad" class="btn btn-secondary" title="Send Ctrl+Alt+Del" on:click=send_cad>
                            "Ctrl+Alt+Del"
                        </button>
                        <button id="console-paste" class="btn btn-secondary"
                            title="Type the clipboard text into the guest as key presses (works in BIOS, boot loader, installer and unlock prompts)"
                            on:click=paste_text>
                            {move || if pasting.get() { "Cancel paste" } else { "Paste" }}
                        </button>
                        <select id="console-paste-mode" title="What Paste does"
                            on:change=move |ev| paste_mode.set(event_target_value(&ev))>
                            <option value="">"Paste: default"</option>
                            <option value="type">"Paste: type keys"</option>
                            <option value="clipboard">"Paste: guest clipboard"</option>
                            <option value="both">"Paste: both"</option>
                        </select>
                        {move || {
                            let n = paste_note.get();
                            (!n.is_empty()).then(|| view! {
                                <span id="console-paste-note" class="form-help">{n}</span>
                            })
                        }}
                        <button id="console-fullscreen" class="btn btn-secondary" on:click=toggle_fullscreen>
                            "Fullscreen"
                        </button>
                        <a
                            id="console-popout"
                            class="btn btn-secondary"
                            href=api::novnc_page_url(&vm_id())
                            target="_blank"
                            rel="noopener"
                        >
                            "Open in new window"
                        </a>
                        <span
                            id="console-status"
                            class=move || format!("console-status {}", vnc_state.get().0)
                            title=move || vnc_state.get().1
                        >
                            <span class="dot"></span>
                            {move || vnc_state.get().1}
                        </span>
                    })}
                </div>
            </div>

            {move || error_message.get().map(|msg| view! {
                <div class="error-banner">{msg}</div>
            })}

            {move || vm.get().and_then(|v| {
                let qemu = v.hypervisor == horcrux_common::VmHypervisor::Qemu;
                (v.status != horcrux_common::VmStatus::Running).then(|| view! {
                    <div class="console-stopped" id="console-stopped">
                        <p>
                            "This VM is " {v.status.to_string()}
                            " - start it to get a live console."
                        </p>
                        <button id="console-start" class="btn btn-primary" on:click=start_vm>"Start"</button>
                        {move || start_note.get().map(|n| view! { <p id="console-start-note">{n}</p> })}
                    </div>
                    {qemu.then(|| view! {
                    <details class="display-settings" open=true>
                        <summary>"Display settings"</summary>
                        <super::vm_display::DisplaySettingsFields display=display_edit/>
                        <button id="save-display" class="btn btn-primary" on:click=save_display>"Save display settings"</button>
                        {move || display_notice.get().map(|n| view! { <p id="display-notice">{n}</p> })}
                    </details>
                    })}
                })
            })}

            <div class="console-container console-stage">
                {move || {
                    let id = vm_id();
                    if id.is_empty() {
                        return view! { <p>"No VM selected"</p> }.into_view();
                    }
                    // Wait for the VM: which consoles exist depends on its
                    // hypervisor (an LXD/Incus VM has no VNC to load).
                    if vm.get().is_none() {
                        return view! { <p>"Loading..."</p> }.into_view();
                    }
                    // A VM that is not running has no console: no iframe, no
                    // websocket, no "Connecting...", no API error to echo.
                    if !connects() {
                        return view! { <div class="console-placeholder" id="console-placeholder"></div> }
                            .into_view();
                    }
                    match console_type.get() {
                        ConsoleType::Horcrux => {
                            let st = hxc.get().unwrap_or_default();
                            if !st.available {
                                return view! {
                                    <div class="error-banner" id="hxc-unavailable">
                                        "The Horcrux Console is not available for this VM: "
                                        {st.reason.unwrap_or_else(|| "checking...".into())}
                                        " Choose a classic console (VNC, SPICE or Serial) above."
                                    </div>
                                }
                                .into_view();
                            }
                            view! {
                                <GuestToolsBar vm_id=id.clone()/>
                                <iframe
                                    id="hxc-frame"
                                    class="console-iframe"
                                    src=format!("/api/console/{}/hxc", urlencoding::encode(&id))
                                    allow="fullscreen; autoplay"
                                    allowfullscreen=true
                                />
                            }
                            .into_view()
                        }
                        ConsoleType::Vnc if instance_vm() => view! {
                            <SpiceConsole vm_id=id instance=true/>
                        }
                        .into_view(),
                        ConsoleType::Vnc => view! {
                            <iframe
                                id="console-frame"
                                class="console-iframe"
                                src=format!("{}?embed=1", api::novnc_page_url(&id))
                                allowfullscreen=true
                            />
                        }
                        .into_view(),
                        ConsoleType::Serial => view! { <SerialConsole vm_id=id/> }.into_view(),
                        ConsoleType::Spice => view! { <SpiceConsole vm_id=id instance=instance_vm()/> }.into_view(),
                    }
                }}
            </div>
        </div>
    }
}

/// `GET /api/vms/:id/console/guest-tools` (the fields the bar shows).
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub(crate) struct GuestToolsStatus {
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub tools_cd: bool,
    #[serde(default)]
    pub in_use: Option<String>,
    #[serde(default)]
    pub blocked: Option<String>,
    #[serde(default)]
    pub last_install: Option<GuestToolsInstall>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
pub(crate) struct GuestToolsInstall {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub error: Option<String>,
}

/// What the guest tools bar says for a status, if anything. `None` = say
/// nothing (the tools are in use, the VM is not running, or the state is not
/// known yet). `slow` = the guest agent has been silent for several polls in a
/// row (a guest still booting answers within a few polls, so the first ones
/// stay quiet instead of claiming it is broken).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ToolsLine {
    pub text: String,
    /// Offer the install button (label).
    pub button: Option<&'static str>,
    /// Link to the Console settings (no tools image on the node).
    pub setup_link: bool,
}

pub(crate) fn tools_line(s: &GuestToolsStatus, silent_polls: u32) -> Option<ToolsLine> {
    // Working: say nothing.
    if s.in_use.is_some() || !s.running {
        return None;
    }
    let line = |text: String, button| {
        Some(ToolsLine {
            text,
            button,
            setup_link: false,
        })
    };
    if let Some(l) = &s.last_install {
        if !s.summary.is_empty() {
            return line(
                s.summary.clone(),
                matches!(l.state.as_str(), "waiting" | "failed").then_some("Try now"),
            );
        }
        match l.state.as_str() {
            "installing" => {
                return line(
                    format!("Installing the Horcrux guest tools ({})...", l.by),
                    None,
                )
            }
            "installed" => {
                return line(
                    "The guest tools are installed; waiting for them to start in the guest.".into(),
                    None,
                )
            }
            _ => {
                return line(
                    format!(
                        "The guest tools install failed: {}",
                        l.error.clone().unwrap_or_default()
                    ),
                    Some("Try again"),
                )
            }
        }
    }
    if !s.tools_cd {
        return Some(ToolsLine {
            text: "The guest tools (clipboard, resizing, sharper picture) need a guest tools image on this node.".into(),
            button: None,
            setup_link: true,
        });
    }
    match &s.blocked {
        None => line(
            "The guest tools are not running in this guest. Install them for clipboard, resizing and a sharper picture.".into(),
            Some("Install guest tools"),
        ),
        // the QEMU guest agent has not answered yet: a booting guest is
        // not a problem, so wait a few polls before saying anything
        Some(_) if silent_polls < 20 => None,
        Some(r) => line(r.clone(), None),
    }
}

/// Horcrux guest tools state of the VM and the "Install guest tools"
/// action (VM.Config; the node installs them through the QEMU guest agent).
/// The state follows the VM live (polled every few seconds, faster while an
/// install runs) and the bar is empty when everything works.
#[component]
fn GuestToolsBar(vm_id: String) -> impl IntoView {
    let (st, set_st) = create_signal(None::<GuestToolsStatus>);
    let (note, set_note) = create_signal(None::<String>);
    let (silent, set_silent) = create_signal(0u32);
    let path = format!("/vms/{}/console/guest-tools", urlencoding::encode(&vm_id));
    // Answers can arrive out of order: only the newest request may land.
    let seq = horcrux_ui_base::LoadSeq::default();
    let load = {
        let path = path.clone();
        move || {
            let path = path.clone();
            let mine = seq.start();
            spawn_local(async move {
                let r = api::fetch_json::<GuestToolsStatus>(&path).await;
                if !mine.is_current() {
                    return;
                }
                match r {
                    Ok(s) => {
                        set_silent.update(|n| {
                            *n = if s.blocked.is_some() && s.running {
                                *n + 1
                            } else {
                                0
                            }
                        });
                        set_st.set(Some(s));
                        set_note.set(None);
                    }
                    // a failed poll keeps what was shown: no scary text for one lost request
                    Err(e) if horcrux_ui_base::while_mounted!(st.try_get_untracked()).is_none() => {
                        set_note.set(Some(format!(
                            "Guest tools state unavailable: {}",
                            e.message
                        )))
                    }
                    Err(_) => {}
                }
            });
        }
    };
    load();
    let poll = load.clone();
    if let Ok(h) = set_interval_with_handle(poll, std::time::Duration::from_secs(3)) {
        on_cleanup(move || h.clear());
    }
    let install = {
        let path = path.clone();
        move |_| {
            let path = format!("{path}/install");
            set_note.set(Some("Installing the guest tools...".into()));
            spawn_local(async move {
                match api::post_json::<GuestToolsStatus, _>(&path, &serde_json::json!({})).await {
                    Ok(s) => {
                        set_st.set(Some(s));
                        set_note.set(None);
                    }
                    Err(e) => set_note.set(Some(format!("Not installed: {}", e.message))),
                }
            });
        }
    };
    let line = create_memo(move |_| st.get().and_then(|s| tools_line(&s, silent.get())));
    view! {
        {move || st.get().filter(|s|s.in_use.is_some()).map(|s|view!{<small class="muted">{s.summary}</small>})}
        {move || {
            let n = note.get();
            let install = install.clone();
            (line.get().is_some() || n.is_some()).then(move || view! {
                <div class="guest-tools-bar" id="guest-tools-bar" role="status">
                    {move || line.get().map(|l| view! {
                        <span id="guest-tools-state" class="guest-tools-text">{l.text}</span>
                        {l.setup_link.then(|| view! {
                            <A href="/system/console#guest-tools-iso-field" class="guest-tools-link">"Set it up in Console settings"</A>
                        })}
                        {l.button.map(|label| view! {
                            <button id="install-guest-tools" class="btn btn-sm btn-secondary" on:click=install.clone()>
                                {label}
                            </button>
                        })}
                    })}
                    {move || note.get().map(|n| view! { <span class="muted" id="guest-tools-note">{n}</span> })}
                </div>
            })
        }}
    }
}

/// `horcrux-console://HOST[:PORT]/VM`: the desktop app's link for this
/// node (the page's own host) and VM. The app fills in its connection
/// window from it and asks for the password; nothing secret is in the link.
fn desktop_link(vm_id: &str) -> String {
    let host = web_sys::window()
        .and_then(|w| w.location().host().ok())
        .unwrap_or_default();
    desktop_link_for(&host, vm_id)
}

fn desktop_link_for(host: &str, vm_id: &str) -> String {
    format!("horcrux-console://{host}/{}", urlencoding::encode(vm_id))
}

/// Application id of the Horcrux Console Android app.
const ANDROID_APP_ID: &str = "solutions.errant.horcrux";

/// The same `horcrux-console://` link as an Android intent link: Chrome
/// opens the Android app, and without the app installed it opens the
/// browser console of this VM on its own page instead (never a dead end).
fn android_link(vm_id: &str) -> String {
    let loc = web_sys::window().map(|w| w.location());
    let host = loc.as_ref().and_then(|l| l.host().ok()).unwrap_or_default();
    let origin = loc
        .as_ref()
        .and_then(|l| l.origin().ok())
        .unwrap_or_default();
    android_link_for(&origin, &host, vm_id)
}

fn android_link_for(origin: &str, host: &str, vm_id: &str) -> String {
    let vm = urlencoding::encode(vm_id);
    let fallback = format!("{origin}/api/console/{vm}/hxc");
    format!(
        "intent://{host}/{vm}#Intent;scheme=horcrux-console;package={ANDROID_APP_ID};S.browser_fallback_url={};end",
        urlencoding::encode(&fallback)
    )
}

/// Which Horcrux Console client fits the browser's device: the desktop
/// app (Linux, Windows, macOS) is offered only on desktops, the Android
/// app on Android; every device also has the browser client (touch, key
/// bar, zoom, gamepad) on the "Full page" link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClientPlatform {
    Desktop,
    Android,
    Ios,
}

fn client_platform() -> ClientPlatform {
    let Some(nav) = web_sys::window().map(|w| w.navigator()) else {
        return ClientPlatform::Desktop;
    };
    platform_for(
        &nav.user_agent().unwrap_or_default(),
        nav.max_touch_points(),
    )
}

/// iPadOS Safari reports a Mac user agent: a "Macintosh" with a touch
/// screen is an iPad (no Mac has one).
pub(crate) fn platform_for(user_agent: &str, max_touch_points: i32) -> ClientPlatform {
    if user_agent.contains("Android") {
        ClientPlatform::Android
    } else if user_agent.contains("iPhone")
        || user_agent.contains("iPad")
        || user_agent.contains("iPod")
        || (user_agent.contains("Macintosh") && max_touch_points > 1)
    {
        ClientPlatform::Ios
    } else {
        ClientPlatform::Desktop
    }
}

/// SPICE: connection details + `.vv` file for remote-viewer/virt-viewer.
///
/// There is no in-browser SPICE client here: the only one (spice-html5) is
/// unmaintained, has no audio-recording or USB-redirection support and
/// would have to be vendored; remote-viewer gives the full channel set
/// (display, audio playback/record, clipboard agent, USB redirection).
/// `instance`: an LXD/Incus VM, served by Horcrux's SPICE relay.
#[component]
fn SpiceConsole(vm_id: String, #[prop(optional)] instance: bool) -> impl IntoView {
    let (info, set_info) = create_signal(None::<api::ConsoleInfo>);
    let (err, set_err) = create_signal(None::<String>);
    let id = vm_id.clone();
    create_effect(move |_| {
        let id = id.clone();
        spawn_local(async move {
            match api::create_spice_console(&id).await {
                Ok(i) => set_info.set(Some(i)),
                Err(e) => set_err.set(Some(friendly_console_error(&e.message))),
            }
        });
    });
    let vv = api::spice_vv_url(&vm_id);
    view! {
        <div class="spice-console">
            {move || err.get().map(|e| view! { <div class="error-banner" id="spice-error">{e}</div> })}
            {move || info.get().map(|i| view! {
                <p id="spice-endpoint">"SPICE is listening on " <code>{format!("{}:{}", i.host, i.port)}</code>
                    {if instance {
                        " (Horcrux's SPICE relay to this VM's display; the password is in the .vv file and changes when the relay restarts)."
                    } else {
                        " (password changes at every VM start)."
                    }}</p>
            })}
            <a id="spice-vv" class="btn btn-primary" href=vv.clone() download="">"Download .vv for remote-viewer"</a>
            <p class="help">
                "Click the button and open the downloaded file: it starts remote-viewer / virt-viewer "
                "(virt-viewer package on Linux, virt-viewer MSI on Windows, which register .vv files). "
                "It carries display, audio (playback and microphone), clipboard sharing (install "
                "spice-vdagent in the guest) and USB redirection. SPICE listens on 127.0.0.1 unless "
                "the server sets HORCRUX_SPICE_LISTEN; for a localhost-only server use an SSH tunnel "
                "(ssh -L <port>:127.0.0.1:<port> <host>) and edit host= in the file to 127.0.0.1. "
                "A browser SPICE client is not offered: spice-html5 is unmaintained and lacks audio "
                "input and USB redirection. For text access in the browser, choose Serial."
            </p>
        </div>
    }
}

/// Serial console over the ticket-authenticated WebSocket bridge.
#[component]
fn SerialConsole(vm_id: String) -> impl IntoView {
    let (output, set_output) = create_signal(String::new());
    let (input, set_input) = create_signal(String::new());
    let (connected, set_connected) = create_signal(false);
    let (status, set_status) = create_signal("Connecting...".to_string());
    let (ws_handle, set_ws_handle) = create_signal(None::<WebSocket>);

    let connect = move |vm: String| {
        if let Some(old) = ws_handle.try_get_untracked().flatten() {
            let _ = old.close();
        }
        set_status.set("Connecting...".to_string());
        spawn_local(async move {
            let info = match api::create_serial_console(&vm).await {
                Ok(info) => info,
                Err(e) => {
                    set_status.set(friendly_console_error(&e.message));
                    return;
                }
            };
            let url = api::resolve_ws_url(&api::serial_console_ws_path(&info.ticket));
            let ws = match WebSocket::new(&url) {
                Ok(ws) => ws,
                Err(e) => {
                    set_status.set(format!("Failed to open WebSocket: {:?}", e));
                    return;
                }
            };
            // The bridge sends raw serial bytes as binary frames.
            ws.set_binary_type(BinaryType::Arraybuffer);

            let onopen = Closure::wrap(Box::new(move |_: JsValue| {
                set_connected.set(true);
                set_status.set("Connected".to_string());
            }) as Box<dyn FnMut(JsValue)>);
            ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
            onopen.forget();

            let onmessage = Closure::wrap(Box::new(move |e: MessageEvent| {
                let data = e.data();
                let chunk = if let Ok(buf) = data.clone().dyn_into::<js_sys::ArrayBuffer>() {
                    String::from_utf8_lossy(&js_sys::Uint8Array::new(&buf).to_vec()).into_owned()
                } else if let Some(text) = data.as_string() {
                    text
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
                set_status.set("Disconnected".to_string());
            }) as Box<dyn FnMut(JsValue)>);
            ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));
            onclose.forget();

            set_ws_handle.set(Some(ws));
        });
    };

    connect(vm_id.clone());

    let send_line = move || {
        if let Some(ws) = ws_handle.try_get_untracked().flatten() {
            let mut line = input.get_untracked();
            line.push('\r');
            let _ = ws.send_with_str(&line);
            set_input.set(String::new());
        }
    };

    on_cleanup(move || {
        if let Some(ws) = ws_handle.try_get_untracked().flatten() {
            let _ = ws.close();
        }
    });

    view! {
        <div class="serial-container">
            <div class="console-controls console-bar">
                <span
                    id="serial-status"
                    class=move || format!(
                        "console-status {}",
                        if connected.get() { "connected" } else { "connecting" }
                    )
                >
                    <span class="dot"></span>
                    {move || status.get()}
                </span>
                <button class="btn btn-sm btn-secondary" on:click=move |_| connect(vm_id.clone())>
                    "Reconnect"
                </button>
            </div>
            <pre id="serial-output" class="serial-output console-output">
                {move || output.get()}
            </pre>
            <div class="serial-input-container">
                <input
                    type="text"
                    class="serial-input"
                    style="width:80%"
                    prop:value=move || input.get()
                    on:input=move |ev| set_input.set(event_target_value(&ev))
                    on:keydown=move |ev| {
                        if ev.key() == "Enter" {
                            send_line();
                        }
                    }
                    disabled=move || !connected.get()
                    placeholder="Type a line and press Enter"
                />
                <button class="btn btn-sm btn-primary" on:click=move |_| send_line()>"Send"</button>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::{
        android_link_for, console_connects, desktop_link_for, friendly_console_error, platform_for,
        tools_line, ClientPlatform, GuestToolsInstall, GuestToolsStatus,
    };
    use horcrux_common::VmStatus;

    #[test]
    fn desktop_app_offer_only_on_desktops() {
        let android = "Mozilla/5.0 (Linux; Android 14; Pixel 7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Mobile Safari/537.36";
        let iphone = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";
        let ipad = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
        let linux = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";
        assert_eq!(platform_for(android, 5), ClientPlatform::Android);
        assert_eq!(platform_for(iphone, 5), ClientPlatform::Ios);
        assert_eq!(platform_for(ipad, 5), ClientPlatform::Ios);
        assert_eq!(platform_for(ipad, 0), ClientPlatform::Desktop, "a Mac");
        assert_eq!(platform_for(linux, 0), ClientPlatform::Desktop);
        assert_eq!(
            platform_for(linux, 10),
            ClientPlatform::Desktop,
            "a touch-screen laptop"
        );
    }

    #[test]
    fn stopped_vm_never_connects() {
        for s in [VmStatus::Stopped, VmStatus::Paused, VmStatus::Unknown] {
            assert!(!console_connects(&s), "{s} must not open a console");
        }
    }

    #[test]
    fn running_vm_still_connects() {
        assert!(console_connects(&VmStatus::Running));
    }

    #[test]
    fn raw_json_error_becomes_a_friendly_sentence() {
        let raw = r#"{"status":422,"error":"VALIDATION_ERROR","message":"VM is not running (no console state); start it first","timestamp":"2026-11-27T12:00:00Z"}"#;
        let msg = friendly_console_error(raw);
        assert!(
            !msg.contains('{') && !msg.contains("VALIDATION_ERROR") && !msg.contains("timestamp"),
            "{msg}"
        );
        assert!(
            msg.to_lowercase().contains("not running") || msg.to_lowercase().contains("start"),
            "{msg}"
        );
        // the formatted form the API client produces
        let msg = friendly_console_error("VM is not running (no console state); start it first");
        assert!(!msg.contains("no console state"), "{msg}");
        let msg = friendly_console_error("HTTP 422");
        assert!(!msg.contains("HTTP 422"), "{msg}");
    }

    #[test]
    fn unknown_error_is_never_raw_json() {
        let msg = friendly_console_error(r#"{"status":500,"error":"X","message":"boom"}"#);
        assert!(!msg.contains('{'), "{msg}");
        assert!(msg.contains("boom"), "{msg}");
    }

    #[test]
    fn desktop_app_link() {
        assert_eq!(
            desktop_link_for("node.example:8006", "web 1"),
            "horcrux-console://node.example:8006/web%201"
        );
    }

    fn status(running: bool, tools_cd: bool, blocked: Option<&str>) -> GuestToolsStatus {
        GuestToolsStatus {
            running,
            tools_cd,
            blocked: blocked.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn tools_bar_uses_node_wording() {
        for (state, text, retry) in [
            (
                "waiting",
                "Waiting for the guest · retrying automatically",
                true,
            ),
            (
                "installing",
                "Installing the Horcrux guest tools (auto)...",
                false,
            ),
            (
                "installed",
                "Guest tools installed · Windows (agent 1.2)",
                false,
            ),
            (
                "failed",
                "Guest tools install failed: no space. Try now",
                true,
            ),
        ] {
            let s: GuestToolsStatus = serde_json::from_value(serde_json::json!({
                "running":true,"tools_cd":true,"summary":text,"last_install":{"state":state}
            }))
            .unwrap();
            let line = tools_line(&s, 0).unwrap();
            assert_eq!(line.text, text);
            assert_eq!(line.button, retry.then_some("Try now"));
        }
    }

    #[test]
    fn tools_bar_is_silent_when_everything_works() {
        let mut s = status(true, true, None);
        s.in_use = Some("linux 0.1.5".into());
        // an old "installed" record and an agent that is not asked about
        // do not matter once a session uses the tools
        s.last_install = Some(GuestToolsInstall {
            state: "installed".into(),
            ..Default::default()
        });
        assert_eq!(tools_line(&s, 0), None);
        assert_eq!(
            tools_line(&status(false, true, Some("the VM is not running")), 0),
            None
        );
    }

    #[test]
    fn tools_bar_waits_for_a_booting_guest_before_blaming_the_agent() {
        let s = status(true, true, Some("the QEMU guest agent does not answer"));
        assert_eq!(tools_line(&s, 3), None);
        let l = tools_line(&s, 20).unwrap();
        assert!(l.text.contains("does not answer") && l.button.is_none());
    }

    #[test]
    fn tools_bar_offers_install_only_when_it_can_help() {
        let l = tools_line(&status(true, true, None), 0).unwrap();
        assert_eq!(l.button, Some("Install guest tools"));
        let l = tools_line(&status(true, false, None), 0).unwrap();
        assert!(l.button.is_none() && l.setup_link);
        let mut s = status(true, true, None);
        s.last_install = Some(GuestToolsInstall {
            state: "installed".into(),
            ..Default::default()
        });
        let l = tools_line(&s, 0).unwrap();
        assert!(l.button.is_none() && l.text.contains("waiting for them to start"));
    }

    #[test]
    fn android_app_link() {
        assert_eq!(
            android_link_for("https://node.example:8006", "node.example:8006", "web 1"),
            "intent://node.example:8006/web%201#Intent;scheme=horcrux-console;package=solutions.errant.horcrux;\
             S.browser_fallback_url=https%3A%2F%2Fnode.example%3A8006%2Fapi%2Fconsole%2Fweb%25201%2Fhxc;end"
        );
    }
}

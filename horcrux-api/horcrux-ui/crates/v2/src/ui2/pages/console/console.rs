//! Full-screen consoles. Nothing is drawn over the screen: the controls are the toolbar above it, details open as a
//! strip under the toolbar (they push the screen down, they never cover it). The guest screen is the same noVNC /
//! Horcrux Console page as before, in an iframe; the WebSocket paths and the postMessage protocol are unchanged.
//!
//! Also here: `Terminal`, the one terminal component for container logs, exec, system console and a VM's serial port.

use super::shared::{console_error, plain_error, strip_ansi};
use crate::api;
use crate::ui2::components::{Banner, Btn, MenuButton, Overlays, StatusChip, Tag};
use crate::ui2::icons::Icon;
use crate::ui2::live::{container_state, vm_state, GState};
use crate::ui2::routes::use_param;
use crate::ui2::ui::{use_ui, DialogSpec, MenuEntry, MenuItem};
use crate::ui2::{links, live::use_live};
use horcrux_common::{
    DisplayProtocol, SoundDevice, VideoDevice, VmConfig, VmDisplay, VmHypervisor, VmStatus,
};
use leptos::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{BinaryType, MessageEvent, WebSocket};

// ---------------------------------------------------------------------------------------------------------------
// Terminal
// ---------------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Live container logs (read only).
    Logs,
    /// Interactive command in a container.
    Exec,
    /// System console of an LXC/LXD/Incus container.
    Console,
    /// Serial port of a VM.
    Serial,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TermStatus {
    Connecting,
    Connected,
    Closed,
}

/// What a page needs to drive and show a terminal: bump `connect` to (re)connect.
#[derive(Clone, Copy)]
pub struct TermCtl {
    pub status: RwSignal<TermStatus>,
    pub note: RwSignal<Option<String>>,
    pub connect: RwSignal<u32>,
    pub follow: RwSignal<bool>,
    pub filter: RwSignal<String>,
    pub clear: RwSignal<u32>,
    pub lines: RwSignal<usize>,
}

impl TermCtl {
    pub fn new() -> Self {
        Self {
            status: create_rw_signal(TermStatus::Connecting),
            note: create_rw_signal(None),
            connect: create_rw_signal(1),
            follow: create_rw_signal(true),
            filter: create_rw_signal(String::new()),
            clear: create_rw_signal(0),
            lines: create_rw_signal(0),
        }
    }
    pub fn reconnect(&self) {
        self.connect.update(|n| *n += 1);
    }
}

const KEEP_CHARS: usize = 400_000;

/// Add a chunk of terminal output to the text shown: drops colours and cursor moves, honours backspace and a lone
/// carriage return (a progress line rewriting itself), keeps the last `KEEP_CHARS`.
pub fn apply_output(buf: &mut String, chunk: &str) {
    // the classic stripper drops carriage returns, which this one needs: carry them through as a private mark
    const CR: char = '\u{e000}';
    let clean = strip_ansi(&chunk.replace('\r', &CR.to_string()));
    let mut it = clean.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            CR => {
                if it.peek() == Some(&'\n') {
                    continue;
                }
                // back to the start of the current line
                if let Some(i) = buf.rfind('\n') {
                    buf.truncate(i + 1);
                } else {
                    buf.clear();
                }
            }
            '\u{8}' | '\u{7f}' => {
                if buf.chars().last().is_some_and(|l| l != '\n') {
                    buf.pop();
                }
            }
            '\u{7}' => {}
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => buf.push(c),
        }
    }
    if buf.len() > KEEP_CHARS {
        let cut = buf.len() - KEEP_CHARS * 3 / 4;
        let cut = (cut..buf.len())
            .find(|i| buf.is_char_boundary(*i))
            .unwrap_or(buf.len());
        let cut = buf[cut..].find('\n').map(|n| cut + n + 1).unwrap_or(cut);
        buf.drain(..cut);
    }
}

/// The bytes a key sends to a terminal, or `None` when the browser should handle the key itself.
pub fn key_bytes(key: &str, ctrl: bool, alt: bool, meta: bool) -> Option<String> {
    if meta {
        return None;
    }
    let named = match key {
        "Enter" => Some("\r"),
        "Backspace" => Some("\u{7f}"),
        "Tab" => Some("\t"),
        "Escape" => Some("\u{1b}"),
        "ArrowUp" => Some("\u{1b}[A"),
        "ArrowDown" => Some("\u{1b}[B"),
        "ArrowRight" => Some("\u{1b}[C"),
        "ArrowLeft" => Some("\u{1b}[D"),
        "Home" => Some("\u{1b}[H"),
        "End" => Some("\u{1b}[F"),
        "Delete" => Some("\u{1b}[3~"),
        "PageUp" => Some("\u{1b}[5~"),
        "PageDown" => Some("\u{1b}[6~"),
        _ => None,
    };
    if let Some(s) = named {
        return Some(s.to_string());
    }
    let mut chars = key.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    if ctrl {
        let lc = c.to_ascii_lowercase();
        return lc
            .is_ascii_lowercase()
            .then(|| ((lc as u8 - b'a' + 1) as char).to_string());
    }
    if alt {
        return Some(format!("\u{1b}{c}"));
    }
    Some(c.to_string())
}

fn lines_matching(text: &str, filter: &str) -> String {
    let f = filter.trim().to_lowercase();
    if f.is_empty() {
        return text.to_string();
    }
    text.lines()
        .filter(|l| l.to_lowercase().contains(&f))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The terminal: connects as soon as it is shown (no "Connect" button to find), types straight into the box, and says
/// in the toolbar of the page that owns it whether it is connected.
#[component]
pub fn Terminal(
    mode: Mode,
    #[prop(into)] id: Signal<String>,
    #[prop(into)] runtime: Signal<String>,
    #[prop(into)] command: Signal<String>,
    ctl: TermCtl,
    #[prop(optional)] tall: bool,
) -> impl IntoView {
    let output = create_rw_signal(String::new());
    let ws_handle = store_value(None::<WebSocket>);
    let screen = create_node_ref::<html::Div>();
    let input = create_node_ref::<html::Input>();

    let close = move || {
        if let Some(old) = ws_handle.try_get_value().flatten() {
            old.set_onclose(None);
            old.set_onmessage(None);
            old.set_onopen(None);
            let _ = old.close();
        }
        ws_handle.set_value(None);
    };

    create_effect(move |_| {
        let _ = ctl.connect.get();
        let (id, rt, cmd) = (
            id.get_untracked(),
            runtime.get_untracked(),
            command.get_untracked(),
        );
        if id.is_empty() {
            return;
        }
        close();
        output.set(String::new());
        ctl.status.set(TermStatus::Connecting);
        ctl.note.set(None);
        let focus_input = input.get_untracked();
        spawn_local(async move {
            let ticket = match mode {
                Mode::Logs => api::get_container_logs_ticket(&id, &rt).await,
                Mode::Exec => api::get_container_exec_ticket(&id, &cmd, &rt).await,
                Mode::Console => api::get_container_console_ticket(&id, &rt).await,
                Mode::Serial => {
                    api::create_serial_console(&id)
                        .await
                        .map(|i| api::WsTicketResponse {
                            ws_path: api::serial_console_ws_path(&i.ticket),
                            ticket: i.ticket,
                        })
                }
            };
            let ticket = match ticket {
                Ok(t) => t,
                Err(e) => {
                    let _ = ctl.note.try_set(Some(if mode == Mode::Serial {
                        console_error(&e.message)
                    } else {
                        format!("Could not connect: {}", plain_error(&e.message))
                    }));
                    let _ = ctl.status.try_set(TermStatus::Closed);
                    return;
                }
            };
            if ws_handle.try_get_value().is_none() {
                return;
            }
            let ws = match WebSocket::new(&api::resolve_ws_url(&ticket.ws_path)) {
                Ok(ws) => ws,
                Err(_) => {
                    let _ = ctl
                        .note
                        .try_set(Some("Could not open the connection to the node.".into()));
                    let _ = ctl.status.try_set(TermStatus::Closed);
                    return;
                }
            };
            ws.set_binary_type(BinaryType::Arraybuffer);
            let onopen = Closure::wrap(Box::new(move |_: JsValue| {
                let _ = ctl.status.try_set(TermStatus::Connected);
                if let Some(i) = &focus_input {
                    let _ = i.focus();
                }
            }) as Box<dyn FnMut(JsValue)>);
            ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
            onopen.forget();
            let onmessage = Closure::wrap(Box::new(move |e: MessageEvent| {
                let data = e.data();
                let chunk = if let Some(t) = data.as_string() {
                    t
                } else if let Ok(buf) = data.dyn_into::<js_sys::ArrayBuffer>() {
                    String::from_utf8_lossy(&js_sys::Uint8Array::new(&buf).to_vec()).into_owned()
                } else {
                    return;
                };
                let _ = output.try_update(|o| apply_output(o, &chunk));
            }) as Box<dyn FnMut(MessageEvent)>);
            ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
            onmessage.forget();
            let onclose = Closure::wrap(Box::new(move |_: JsValue| {
                let _ = ctl.status.try_set(TermStatus::Closed);
            }) as Box<dyn FnMut(JsValue)>);
            ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));
            onclose.forget();
            ws_handle.set_value(Some(ws));
        });
    });

    create_effect(move |_| {
        let _ = ctl.clear.get();
        output.set(String::new());
    });
    on_cleanup(close);

    let shown = create_memo(move |_| lines_matching(&output.get(), &ctl.filter.get()));
    create_effect(move |_| {
        let s = shown.get();
        ctl.lines.set(s.lines().count());
        if ctl.follow.get() {
            if let Some(el) = screen.get_untracked() {
                el.set_scroll_top(el.scroll_height());
            }
        }
    });

    let send = move |s: String| {
        let open = ws_handle
            .try_get_value()
            .flatten()
            .filter(|ws| ws.ready_state() == WebSocket::OPEN);
        match open {
            Some(ws) => {
                let _ = ws.send_with_str(&s);
            }
            None => ctl.note.set(Some(
                "Not connected: nothing was sent. Use Reconnect.".into(),
            )),
        }
    };
    let interactive = mode != Mode::Logs;
    let focus = move |_| {
        if interactive {
            if let Some(i) = input.get_untracked() {
                let _ = i.focus();
            }
        }
    };

    view! {
        <div class="termwrap">
            <div class=if tall { "term tall" } else { "term" } node_ref=screen tabindex="-1" data-testid="terminal" on:click=focus
                role="log" aria-label="Terminal output">
                <pre class="tout" data-testid="terminal-output">{move || shown.get()}</pre>
                {move || (interactive && ctl.status.get() == TermStatus::Connected).then(|| view! { <span class="cur"></span> })}
            </div>
            {interactive.then(|| view! {
                // a real input that is not drawn: it takes the keyboard (and a phone's soft keyboard) and sends every key
                <input class="termkeys" node_ref=input type="text" autocomplete="off" autocapitalize="off" spellcheck="false"
                    aria-label="Type into the terminal" data-testid="terminal-input"
                    on:keydown=move |e: web_sys::KeyboardEvent| {
                        if e.is_composing() || e.key() == "Process" { return; }
                        if e.ctrl_key() && e.shift_key() { return; } // browser shortcuts
                        if let Some(b) = key_bytes(&e.key(), e.ctrl_key(), e.alt_key(), e.meta_key()) {
                            e.prevent_default();
                            send(b);
                        }
                    }
                    on:input=move |e| {
                        // soft keyboards and paste arrive here
                        let t = event_target_value(&e);
                        if !t.is_empty() {
                            send(t.replace('\n', "\r"));
                        }
                        if let Some(i) = input.get_untracked() { i.set_value(""); }
                    }/>
            })}
        </div>
    }
}

/// The toolbar buttons every terminal page shows: state, reconnect, and for logs follow / filter / clear.
#[component]
pub fn TermBar(ctl: TermCtl, mode: Mode) -> impl IntoView {
    view! {
        <span class="row" data-testid="term-bar">
            {move || {
                let (state, label) = match ctl.status.get() {
                    TermStatus::Connected => ("running", if mode == Mode::Logs { "Following" } else { "Connected" }),
                    TermStatus::Connecting => ("paused", "Connecting"),
                    TermStatus::Closed => ("stopped", "Disconnected"),
                };
                view! { <span data-testid="term-state"><StatusChip state=state label=label/></span> }
            }}
            {(mode == Mode::Logs).then(|| view! {
                <input class="in" type="search" placeholder="Filter lines" aria-label="Filter log lines" data-testid="log-filter"
                    prop:value=move || ctl.filter.get() on:input=move |e| ctl.filter.set(event_target_value(&e))/>
                <label class="row muted"><input type="checkbox" class="cb" prop:checked=move || ctl.follow.get()
                    on:change=move |e| ctl.follow.set(event_target_checked(&e))/>" Follow"</label>
                <Btn sm=true label="Clear" testid="log-clear" on_click=Callback::new(move |_| ctl.clear.update(|n| *n += 1))>"Clear"</Btn>
                <span class="faint" data-testid="log-lines">{move || format!("{} lines", ctl.lines.get())}</span>
            })}
            <Btn sm=true icon="reboot" testid="term-reconnect" on_click=Callback::new(move |_| ctl.reconnect())>
                {move || if ctl.status.get() == TermStatus::Connected { "Reconnect" } else { "Connect again" }}
            </Btn>
        </span>
    }
}

// ---------------------------------------------------------------------------------------------------------------
// VM console
// ---------------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ConsoleKind {
    /// Horcrux Console: QEMU D-Bus display, host encode, WebRTC.
    Horcrux,
    Vnc,
    Spice,
    Serial,
}

impl ConsoleKind {
    fn label(self) -> &'static str {
        match self {
            ConsoleKind::Horcrux => "Horcrux Console",
            ConsoleKind::Vnc => "VNC in the browser",
            ConsoleKind::Spice => "SPICE (remote-viewer)",
            ConsoleKind::Serial => "Serial text console",
        }
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
struct HxcStatus {
    #[serde(default)]
    available: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    prefer_classic: bool,
    #[serde(default)]
    node: Option<String>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
struct GuestToolsStatus {
    #[serde(default)]
    summary: String,
    #[serde(default)]
    running: bool,
    #[serde(default)]
    tools_cd: bool,
    #[serde(default)]
    guest_os: Option<String>,
    #[serde(default)]
    in_use: Option<String>,
    #[serde(default)]
    blocked: Option<String>,
    #[serde(default)]
    last_install: Option<GuestToolsInstall>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
struct GuestToolsInstall {
    #[serde(default)]
    state: String,
    #[serde(default)]
    by: String,
    #[serde(default)]
    error: Option<String>,
}

fn classic_requested() -> bool {
    super::shared::query("classic").is_some()
}

fn instance_vm(v: &VmConfig) -> bool {
    v.hypervisor != VmHypervisor::Qemu
}

fn default_kind(v: &VmConfig) -> ConsoleKind {
    if instance_vm(v) {
        return ConsoleKind::Serial;
    }
    match v.display.protocol {
        DisplayProtocol::Spice => ConsoleKind::Spice,
        DisplayProtocol::None => ConsoleKind::Serial,
        DisplayProtocol::Vnc => ConsoleKind::Vnc,
    }
}

/// `horcrux-console://HOST/VM`: the desktop app's link (nothing secret in it).
fn desktop_link(vm_id: &str) -> String {
    let host = web_sys::window()
        .and_then(|w| w.location().host().ok())
        .unwrap_or_default();
    format!("horcrux-console://{}/{}", host, urlencoding::encode(vm_id))
}

fn post_to_frame(frame_id: &str, action: &str, text: Option<String>, mode: Option<String>) {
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
        .and_then(|d| d.get_element_by_id(frame_id));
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
}

fn set_body_console(on: bool) {
    if let Some(b) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.body())
    {
        let _ = if on {
            b.class_list().add_1("inconsole")
        } else {
            b.class_list().remove_1("inconsole")
        };
    }
}

fn set_title(text: &str) {
    if let Some(d) = web_sys::window().and_then(|w| w.document()) {
        d.set_title(text);
    }
}

#[component]
pub fn VmConsolePage() -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let id = Signal::derive(move || use_param("id").unwrap_or_default());
    let vm = create_rw_signal(None::<VmConfig>);
    let missing = create_rw_signal(None::<String>);
    let hxc = create_rw_signal(None::<HxcStatus>);
    let kind = create_rw_signal(ConsoleKind::Vnc);
    let details = create_rw_signal(false);
    let paste_mode = create_rw_signal(String::new());
    let pasting = create_rw_signal(false);
    let paste_note = create_rw_signal(String::new());
    let conn = create_rw_signal(("connecting".to_string(), "Connecting".to_string()));
    let busy = create_rw_signal(false);
    let reload = create_rw_signal(0u32);

    set_body_console(true);
    on_cleanup(|| set_body_console(false));

    // What the page shows follows the VM's state, not every poll: memos, so the iframe is not rebuilt each time.
    let running = create_memo(move |_| {
        vm.with(|v| v.as_ref().is_some_and(|v| v.status == VmStatus::Running))
    });
    let paused =
        create_memo(move |_| vm.with(|v| v.as_ref().is_some_and(|v| v.status == VmStatus::Paused)));
    let is_instance = create_memo(move |_| vm.with(|v| v.as_ref().is_some_and(instance_vm)));
    let name = create_memo(move |_| {
        vm.with(|v| v.as_ref().map(|v| v.name.clone()))
            .unwrap_or_else(|| id.get())
    });
    let state = create_memo(move |_| {
        vm.with(|v| v.as_ref().map(|v| vm_state(&v.status)))
            .unwrap_or(GState::Unknown)
    });
    let connects = create_memo(move |_| running.get() || paused.get());

    let load = move || {
        let Some(want) = id.try_get_untracked() else {
            return;
        };
        if want.is_empty() {
            return;
        }
        spawn_local(async move {
            match api::get_vm(&want).await {
                Ok(cfg) => {
                    let first =
                        horcrux_ui_base::while_mounted!(vm.try_with_untracked(|v| v.is_none()));
                    if first {
                        kind.set(default_kind(&cfg));
                        set_title(&format!("{} · Console · Horcrux", cfg.name));
                        crate::titles::set_subject(&cfg.name);
                        if !instance_vm(&cfg) {
                            let st = api::fetch_json::<HxcStatus>(&format!(
                                "/console/{}/hxc/status",
                                urlencoding::encode(&want)
                            ))
                            .await
                            .unwrap_or_default();
                            if st.available && !st.prefer_classic && !classic_requested() {
                                kind.set(ConsoleKind::Horcrux);
                            }
                            hxc.set(Some(st));
                        }
                    }
                    let _ = vm.try_set(Some(cfg));
                    let _ = missing.try_set(None);
                }
                Err(e) => {
                    // a guest of another cluster member: that node's console page serves it
                    let st = api::fetch_json::<HxcStatus>(&format!(
                        "/console/{}/hxc/status",
                        urlencoding::encode(&want)
                    ))
                    .await
                    .ok();
                    if let Some(st) = st.filter(|s| s.available && s.node.is_some()) {
                        if let Some(w) = web_sys::window() {
                            let _ = w.location().replace(&format!(
                                "/api/console/{}/hxc",
                                urlencoding::encode(&want)
                            ));
                        }
                        return;
                    }
                    if horcrux_ui_base::while_mounted!(vm.try_with_untracked(|v| v.is_none())) {
                        let _ = missing.try_set(Some(plain_error(&e.message)));
                    }
                }
            }
        });
    };
    create_effect(move |_| {
        let _ = reload.get();
        let _ = id.get();
        load();
    });
    if let Ok(h) = set_interval_with_handle(
        move || {
            let hidden = web_sys::window()
                .and_then(|w| w.document())
                .is_some_and(|d| d.hidden());
            if !hidden {
                load();
            }
        },
        std::time::Duration::from_secs(4),
    ) {
        on_cleanup(move || h.clear());
    }

    // The noVNC page tells this one its state and whether it is typing a paste.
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
        match get("horcruxConsole").as_deref() {
            Some("paste-state") => {
                let typing = js_sys::Reflect::get(&data, &JsValue::from_str("typing"))
                    .ok()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let _ = pasting.try_set(typing);
                let _ = paste_note.try_set(get("note").unwrap_or_default());
            }
            Some("status") => {
                let _ = conn.try_set((
                    get("state").unwrap_or_default(),
                    get("text").unwrap_or_default(),
                ));
            }
            _ => {}
        }
    }) as Box<dyn FnMut(MessageEvent)>);
    if let Some(w) = web_sys::window() {
        let _ = w.add_event_listener_with_callback("message", on_message.as_ref().unchecked_ref());
    }
    let on_refit = Closure::wrap(Box::new(move |_: JsValue| {
        post_to_frame("console-frame", "refit", None, None);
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
            let _ = w.remove_event_listener_with_callback(
                "message",
                on_message.as_ref().unchecked_ref(),
            );
            let _ =
                w.remove_event_listener_with_callback("resize", on_refit.as_ref().unchecked_ref());
            if let Some(d) = w.document() {
                let _ = d.remove_event_listener_with_callback(
                    "fullscreenchange",
                    on_refit.as_ref().unchecked_ref(),
                );
            }
        }
        drop(on_message);
        drop(on_refit);
    });

    // ---- power ----
    let power = move |what: &'static str| {
        let vm_id = id.get_untracked();
        busy.set(true);
        spawn_local(async move {
            let r: Result<(), api::ApiError> = match what {
                "start" => api::start_vm(&vm_id).await,
                "shutdown" => api::shutdown_vm(&vm_id, 120, false).await.map(|_| ()),
                "reboot" => api::reboot_vm(&vm_id).await.map(|_| ()),
                "stop" => api::stop_vm(&vm_id).await,
                "reset" => api::reset_vm(&vm_id).await.map(|_| ()),
                "pause" => api::pause_vm(&vm_id).await.map(|_| ()),
                _ => api::resume_vm(&vm_id).await.map(|_| ()),
            };
            match r {
                Ok(()) => ui.ok(match what {
                    "start" => "Starting",
                    "shutdown" => "Shutting down",
                    "reboot" => "Restarting",
                    "stop" => "Powered off",
                    "reset" => "Reset sent",
                    "pause" => "Paused",
                    _ => "Resumed",
                }),
                Err(e) => ui.bad(format!("Not done: {}", plain_error(&e.message))),
            }
            let _ = busy.try_set(false);
            let _ = reload.try_update(|n| *n += 1);
            live.refresh();
        });
    };
    let ask = move |what: &'static str,
                    title: &'static str,
                    body: &'static str,
                    ok: &'static str,
                    danger: bool| {
        ui.confirm(DialogSpec {
            title: title.into(),
            body: body.into(),
            confirm: ok.into(),
            danger,
            on_confirm: Callback::new(move |_| power(what)),
        });
    };
    let power_items = Callback::new(move |_: ()| {
        let mut v: Vec<MenuEntry> = Vec::new();
        if running.get_untracked() {
            v.push(MenuEntry::Item(MenuItem::new("Shut down", move || {
                ask("shutdown", "Shut down this VM?", "The guest gets a normal shutdown request, like pressing the power button. If it ignores it, it stays running; you can power it off from this menu.", "Shut down", true)
            }).icon("power")));
            v.push(MenuEntry::Item(
                MenuItem::new("Restart", move || {
                    ask(
                        "reboot",
                        "Restart this VM?",
                        "The guest is asked to restart. Unsaved work in it can be lost.",
                        "Restart",
                        true,
                    )
                })
                .icon("reboot"),
            ));
            v.push(MenuEntry::Item(
                MenuItem::new("Pause", move || power("pause")).icon("pause"),
            ));
            v.push(MenuEntry::Sep);
            v.push(MenuEntry::Item(MenuItem::new("Power off now", move || {
                ask("stop", "Power off now?", "Like pulling the plug: nothing in the guest gets time to save. Disks can need a repair on the next start.", "Power off", true)
            }).danger().icon("stop")));
            v.push(MenuEntry::Item(MenuItem::new("Hard reset", move || {
                ask("reset", "Hard reset?", "Like pressing the reset button: the guest restarts at once without closing anything.", "Reset", true)
            }).danger().icon("reboot")));
        } else if paused.get_untracked() {
            v.push(MenuEntry::Item(
                MenuItem::new("Resume", move || power("resume")).icon("play"),
            ));
            v.push(MenuEntry::Item(
                MenuItem::new("Power off now", move || {
                    ask(
                        "stop",
                        "Power off now?",
                        "Like pulling the plug: nothing in the guest gets time to save.",
                        "Power off",
                        true,
                    )
                })
                .danger()
                .icon("stop"),
            ));
        } else {
            v.push(MenuEntry::Item(
                MenuItem::new("Start", move || power("start")).icon("play"),
            ));
        }
        v
    });

    // ---- keys and paste (the noVNC page does the work) ----
    let vnc_active = move || kind.get() == ConsoleKind::Vnc && !is_instance.get() && connects.get();
    let paste_text = move || {
        if pasting.get_untracked() {
            post_to_frame("console-frame", "paste-cancel", None, None);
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
                post_to_frame("console-frame", "paste", Some(text), Some(mode));
            }
        });
    };
    let keys_items = Callback::new(move |_: ()| {
        let cur = paste_mode.get_untracked();
        let mk = |label: &'static str, val: &'static str, cur: String| {
            let mut it = MenuItem::new(label, move || paste_mode.set(val.to_string()));
            if cur == val {
                it = it.hint("selected");
            }
            MenuEntry::Item(it)
        };
        vec![
            MenuEntry::Item(
                MenuItem::new("Ctrl + Alt + Del", || {
                    post_to_frame("console-frame", "ctrl-alt-del", None, None)
                })
                .icon("kbd"),
            ),
            MenuEntry::Sep,
            MenuEntry::Label("Paste works by".into()),
            mk("Default", "", cur.clone()),
            mk("Typing the keys", "type", cur.clone()),
            mk("The guest's clipboard", "clipboard", cur.clone()),
            mk("Both", "both", cur),
        ]
    });
    let fullscreen = move || {
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
            return;
        };
        if doc.fullscreen_element().is_some() {
            doc.exit_fullscreen();
        } else if let Some(el) = doc.get_element_by_id("conwrap") {
            let _ = el.request_fullscreen();
        }
    };

    let more_items = Callback::new(move |_: ()| {
        let vm_id = id.get_untracked();
        let mut v: Vec<MenuEntry> = vec![MenuEntry::Label("Console type".into())];
        let kinds: Vec<ConsoleKind> = if is_instance.get_untracked() {
            vec![ConsoleKind::Spice, ConsoleKind::Serial]
        } else {
            let mut k = Vec::new();
            if hxc.with_untracked(|h| h.as_ref().is_some_and(|h| h.available)) {
                k.push(ConsoleKind::Horcrux);
            }
            k.extend([ConsoleKind::Vnc, ConsoleKind::Spice, ConsoleKind::Serial]);
            k
        };
        for k in kinds {
            let mut it = MenuItem::new(k.label(), move || kind.set(k));
            if kind.get_untracked() == k {
                it = it.hint("in use");
            }
            v.push(MenuEntry::Item(it));
        }
        v.push(MenuEntry::Sep);
        v.push(MenuEntry::Item(
            MenuItem::new("Connection details", move || details.update(|d| *d = !*d)).icon("info"),
        ));
        let vid = vm_id.clone();
        v.push(MenuEntry::Item(
            MenuItem::new("Open in its own window", move || {
                if let Some(w) = web_sys::window() {
                    let url = if kind.get_untracked() == ConsoleKind::Horcrux {
                        format!("/api/console/{}/hxc", urlencoding::encode(&vid))
                    } else {
                        api::novnc_page_url(&vid)
                    };
                    let _ = w.open_with_url_and_target(&url, "_blank");
                }
            })
            .icon("full"),
        ));
        if kind.get_untracked() == ConsoleKind::Horcrux {
            let vid = vm_id.clone();
            v.push(MenuEntry::Item(
                MenuItem::new("Open in the desktop app", move || {
                    if let Some(w) = web_sys::window() {
                        let _ = w.location().set_href(&desktop_link(&vid));
                    }
                })
                .icon("term"),
            ));
        }
        v.push(MenuEntry::Item(
            MenuItem::new("Console settings", || links::go("/system/console")).icon("gear"),
        ));
        v
    });

    let back = move || {
        vm.with(|v| v.as_ref().map(|v| format!("/vms/{}", v.id)))
            .unwrap_or_else(|| "/vms".into())
    };

    view! {
        <div id="conwrap" data-testid="console">
            <Overlays/>
            <div class="contop" data-testid="console-toolbar">
                <a class="btn icon ghost" href=back aria-label="Back to the VM" title="Back to the VM" data-testid="console-back">
                    <Icon name="back" class="sm"/>
                </a>
                <h2 data-testid="console-name">{move || name.get()}</h2>
                {move || missing.get().is_none().then(|| view! {
                    <span data-testid="console-state">
                        {move || view! { <StatusChip state=state.get().class() label=state.get().label()/> }}
                    </span>
                })}
                <span class="grow"></span>
                {move || (kind.get() == ConsoleKind::Vnc && !is_instance.get() && connects.get()).then(|| {
                    let c = conn.get();
                    view! { <span class="faint" data-testid="console-conn" title=c.1.clone()>{c.1.clone()}</span> }
                })}
                {move || missing.get().is_none().then(|| view! { <MenuButton items=power_items icon="power" label="Power" right=true testid="console-power"/> })}
                {move || vnc_active().then(|| view! {
                    <Btn icon="clip" testid="console-paste" title="Types the clipboard into the guest as key presses: works in BIOS, boot loader, installer and unlock prompts"
                        on_click=Callback::new(move |_| paste_text())>
                        {move || if pasting.get() { "Cancel paste" } else { "Paste" }}
                    </Btn>
                    <MenuButton items=keys_items icon="kbd" label="Send keys" right=true testid="console-sendkeys"/>
                })}
                {move || (!paste_note.get().is_empty() && vnc_active()).then(|| view! { <span class="faint" data-testid="console-paste-note">{paste_note.get()}</span> })}
                <Btn icon="full" icon_only=true title="Full screen" testid="console-fullscreen" on_click=Callback::new(move |_| fullscreen())/>
                <MenuButton items=more_items icon="dots" icon_only=true right=true label="More" testid="console-more"/>
            </div>
            {move || details.get().then(|| view! { <ConsoleDetails vm=vm kind=kind conn=conn hxc=hxc id=id/> })}
            <div class="conscr" data-testid="console-screen">
                {move || {
                    if let Some(msg) = missing.get() {
                        return view! {
                            <div class="empty err" data-testid="console-missing">
                                <h2>"There is no such VM on this node"</h2>
                                <p>{msg}</p>
                                <div class="row"><a class="btn pri" href="/vms" rel=links::rel("/vms")>"Show all VMs"</a></div>
                            </div>
                        }.into_view();
                    }
                    if vm.with(|v| v.is_none()) {
                        return view! { <p class="muted">"Loading"</p> }.into_view();
                    }
                    if !connects.get() {
                        return view! { <StoppedPanel vm=vm id=id busy=busy.into() on_start=Callback::new(move |_| power("start")) reload=reload/> }.into_view();
                    }
                    let vm_id = id.get();
                    match kind.get() {
                        ConsoleKind::Horcrux => {
                            let st = hxc.get().unwrap_or_default();
                            if !st.available {
                                return view! {
                                    <div class="empty" data-testid="hxc-unavailable">
                                        <h2>"The Horcrux Console is not available for this VM"</h2>
                                        <p>{st.reason.unwrap_or_else(|| "Checking.".into())}</p>
                                        <p class="muted">"Pick another console type in the More menu: VNC works everywhere."</p>
                                        <div class="row"><button class="btn pri" type="button" on:click=move |_| kind.set(ConsoleKind::Vnc)>"Use VNC"</button></div>
                                    </div>
                                }.into_view();
                            }
                            view! {
                                <iframe id="hxc-frame" class="conframe" style="border:0;width:100%;height:100%;flex:1" data-testid="console-frame" title="Guest screen"
                                    src=format!("/api/console/{}/hxc", urlencoding::encode(&vm_id))
                                    allow="fullscreen; autoplay" allowfullscreen=true/>
                            }.into_view()
                        }
                        ConsoleKind::Vnc if !is_instance.get() => view! {
                            <iframe id="console-frame" class="conframe" style="border:0;width:100%;height:100%;flex:1" data-testid="console-frame" title="Guest screen"
                                src=format!("{}?embed=1", api::novnc_page_url(&vm_id)) allowfullscreen=true/>
                        }.into_view(),
                        ConsoleKind::Vnc | ConsoleKind::Spice => view! { <SpicePanel vm_id=vm_id instance=is_instance.get()/> }.into_view(),
                        ConsoleKind::Serial => view! { <SerialPanel vm_id=vm_id/> }.into_view(),
                    }
                }}
            </div>
        </div>
    }
}

/// The numbers and facts behind the picture, as a strip under the toolbar (it moves the screen down, it never covers it).
#[component]
fn ConsoleDetails(
    vm: RwSignal<Option<VmConfig>>,
    kind: RwSignal<ConsoleKind>,
    conn: RwSignal<(String, String)>,
    hxc: RwSignal<Option<HxcStatus>>,
    id: Signal<String>,
) -> impl IntoView {
    view! {
        <div class="contop wrap" data-testid="console-details" role="region" aria-label="Connection details">
            <Tag text=move_text(move || format!("Console: {}", kind.get().label()))/>
            {move || (kind.get() == ConsoleKind::Vnc).then(|| view! { <Tag text=format!("Connection: {}", conn.get().1)/> })}
            {move || vm.get().map(|v| {
                let d = v.display.clone();
                view! {
                    <Tag text=format!("Display: {}", match d.protocol { DisplayProtocol::Vnc => "VNC", DisplayProtocol::Spice => "SPICE", DisplayProtocol::None => "none" })/>
                    <Tag text=format!("Keyboard: {}", d.keyboard_layout.clone().unwrap_or_else(|| "en-us".into()))/>
                    {d.record_console.then(|| view! { <Tag text="Sessions are recorded"/> })}
                }
            })}
            {move || hxc.get().and_then(|h| h.node).map(|n| view! { <Tag text=format!("Node: {n}")/> })}
            {move || (kind.get() == ConsoleKind::Horcrux).then(|| view! { <GuestTools vm_id=id.get()/> })}
        </div>
    }
}

fn move_text(f: impl Fn() -> String + 'static) -> String {
    f()
}

/// Horcrux guest tools state and the install action.
#[component]
fn GuestTools(vm_id: String) -> impl IntoView {
    let st = create_rw_signal(None::<GuestToolsStatus>);
    let note = create_rw_signal(None::<String>);
    let path = format!("/vms/{}/console/guest-tools", urlencoding::encode(&vm_id));
    let load = {
        let path = path.clone();
        move || {
            let path = path.clone();
            spawn_local(async move {
                match api::fetch_json::<GuestToolsStatus>(&path).await {
                    Ok(s) => {
                        let _ = st.try_set(Some(s));
                        let _ = note.try_set(None);
                    }
                    Err(e) => {
                        let _ = note.try_set(Some(format!(
                            "Guest tools state unavailable: {}",
                            plain_error(&e.message)
                        )));
                    }
                }
            });
        }
    };
    load();
    let poll = load.clone();
    if let Ok(h) = set_interval_with_handle(
        move || {
            let busy = st
                .try_get_untracked()
                .flatten()
                .and_then(|s| s.last_install)
                .is_some_and(|l| {
                    matches!(l.state.as_str(), "installing" | "waiting" | "installed")
                });
            if busy {
                poll();
            }
        },
        std::time::Duration::from_secs(3),
    ) {
        on_cleanup(move || h.clear());
    }
    let install = move |_| {
        let path = format!("{path}/install");
        note.set(Some("Installing the guest tools".into()));
        spawn_local(async move {
            match api::post_json::<GuestToolsStatus, _>(&path, &serde_json::json!({})).await {
                Ok(s) => {
                    let _ = st.try_set(Some(s));
                    let _ = note.try_set(None);
                }
                Err(e) => {
                    let _ =
                        note.try_set(Some(format!("Not installed: {}", plain_error(&e.message))));
                }
            }
        });
    };
    view! {
        <span class="row" data-testid="guest-tools">
            {move || {
                let Some(s) = st.get() else { return "Horcrux guest tools: checking".to_string() };
                if !s.summary.is_empty(){return s.summary;}
                let base = match (&s.in_use, &s.last_install) {
                    (Some(t), _) => format!("Horcrux guest tools: in use ({t})"),
                    (None, Some(l)) if l.state == "installing" => format!("Horcrux guest tools: installing ({})", l.by),
                    (None, Some(l)) if l.state == "installed" => "Horcrux guest tools: installed, starting in the guest".to_string(),
                    (None, Some(l)) => format!("Horcrux guest tools: install failed: {}", l.error.clone().unwrap_or_default()),
                    (None, None) if !s.running => "Horcrux guest tools: VM not running".to_string(),
                    (None, None) => "Horcrux guest tools: not in use".to_string(),
                };
                match &s.guest_os {
                    Some(o) => format!("{base} · guest: {o}"),
                    None => base,
                }
            }}
            {move || {
                let s = st.get().unwrap_or_default();
                let blocked = s.blocked.clone();
                let no_iso = s.running && !s.tools_cd;
                view! {
                    <button class="btn sm" type="button" data-testid="install-guest-tools" disabled=blocked.is_some()
                        title=blocked.clone().unwrap_or_else(|| "Installs the Horcrux guest tools through the QEMU guest agent (Windows MSI, Linux package)".into())
                        on:click=install.clone()>"Try now"</button>
                    {no_iso.then(|| view! {
                        <span class="muted">"No guest tools image is set up on this node. "
                            <a href="/system/console#guest-tools-iso-field" rel=links::rel("/system/console")>"Set it up in Console settings"</a></span>
                    })}
                    {(!no_iso).then(|| blocked.clone()).flatten().map(|r| view! { <span class="muted">{r}</span> })}
                }
            }}
            {move || note.get().map(|n| view! { <span class="muted">{n}</span> })}
        </span>
    }
}

#[component]
fn SpicePanel(vm_id: String, instance: bool) -> impl IntoView {
    let info = create_rw_signal(None::<api::ConsoleInfo>);
    let err = create_rw_signal(None::<String>);
    let id = vm_id.clone();
    spawn_local(async move {
        match api::create_spice_console(&id).await {
            Ok(i) => {
                let _ = info.try_set(Some(i));
            }
            Err(e) => {
                let _ = err.try_set(Some(console_error(&e.message)));
            }
        }
    });
    let vv = api::spice_vv_url(&vm_id);
    view! {
        <div class="card conpanel" data-testid="spice-panel">
            <div class="card-h">"SPICE console"</div>
            <div class="card-b">
                {move || err.get().map(|e| view! { <Banner kind="crit">{e}</Banner> })}
                {move || info.get().map(|i| view! {
                    <p data-testid="spice-endpoint">"SPICE is listening on " <code>{format!("{}:{}", i.host, i.port)}</code>
                        {if instance { " (Horcrux's SPICE relay to this VM's display; the password is in the .vv file and changes when the relay restarts)." }
                         else { " (the password changes at every VM start)." }}</p>
                })}
                <p><a class="btn pri" data-testid="spice-vv" href=vv download="">"Download .vv for remote-viewer"</a></p>
                <p class="muted">"Open the downloaded file: it starts remote-viewer / virt-viewer (the virt-viewer package on Linux, the virt-viewer MSI on Windows). It carries the display, audio in and out, clipboard sharing (install spice-vdagent in the guest) and USB redirection. SPICE listens on 127.0.0.1 unless the node sets HORCRUX_SPICE_LISTEN; for a node that listens only locally use an SSH tunnel (ssh -L port:127.0.0.1:port host) and edit host= in the file. A browser SPICE client is not offered: it lacks audio input and USB redirection. For text access in the browser, choose the serial console in the More menu."</p>
            </div>
        </div>
    }
}

#[component]
fn SerialPanel(vm_id: String) -> impl IntoView {
    let ctl = TermCtl::new();
    view! {
        <div class="conterm" data-testid="serial-panel">
            <div class="contop"><TermBar ctl=ctl mode=Mode::Serial/>
                {move || ctl.note.get().map(|n| view! { <span class="muted" data-testid="serial-note">{n}</span> })}</div>
            <Terminal mode=Mode::Serial id=Signal::derive(move || vm_id.clone()) runtime=Signal::derive(String::new) command=Signal::derive(String::new) ctl=ctl tall=true/>
        </div>
    }
}

/// A stopped VM: say so, offer Start, and keep the display settings (they apply at the next start).
#[component]
fn StoppedPanel(
    vm: RwSignal<Option<VmConfig>>,
    id: Signal<String>,
    busy: Signal<bool>,
    on_start: Callback<()>,
    reload: RwSignal<u32>,
) -> impl IntoView {
    let ui = use_ui();
    let display = create_rw_signal(VmDisplay::default());
    let loaded = store_value(false);
    create_effect(move |_| {
        if !loaded.get_value() {
            if let Some(v) = vm.get() {
                display.set(v.display.clone());
                loaded.set_value(true);
            }
        }
    });
    let qemu = move || vm.with(|v| v.as_ref().is_some_and(|v| !instance_vm(v)));
    let status = move || vm.with(|v| v.as_ref().map(|v| v.status.to_string()).unwrap_or_default());
    let save = move |_| {
        let vm_id = id.get_untracked();
        let d = display.get_untracked();
        spawn_local(async move {
            match api::set_vm_display(&vm_id, &d).await {
                Ok(cfg) => {
                    let _ = vm.try_set(Some(cfg));
                    ui.ok("Display settings saved. They apply at the next start.");
                    let _ = reload.try_update(|n| *n += 1);
                }
                Err(e) => ui.bad(format!("Not saved: {}", plain_error(&e.message))),
            }
        });
    };
    view! {
        <div class="conpanel" data-testid="console-stopped">
            <div class="empty">
                <h2>{move || format!("This VM is {}", status().to_lowercase())}</h2>
                <p>"It has no screen until it runs."</p>
                <div class="row">
                    <Btn kind="pri" icon="play" testid="console-start" disabled=busy on_click=Callback::new(move |_| on_start.call(()))>"Start it"</Btn>
                </div>
            </div>
            {move || qemu().then(|| view! {
                <div class="card" data-testid="display-settings">
                    <div class="card-h">"Display settings" <span class="sub">"apply at the next start"</span></div>
                    <div class="card-b"><DisplayForm display=display/>
                        <div class="row" style="margin-top:10px"><Btn testid="display-save" on_click=Callback::new(save)>"Save display settings"</Btn></div>
                    </div>
                </div>
            })}
        </div>
    }
}

fn parse<T: serde::de::DeserializeOwned>(v: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(v.to_string())).ok()
}

fn wire<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// Protocol, video card, sound card, mouse, keyboard layout, clipboard agent, recording: the VM's display settings.
#[component]
pub fn DisplayForm(display: RwSignal<VmDisplay>) -> impl IntoView {
    let protocols = [
        (DisplayProtocol::Vnc, "VNC (browser console)"),
        (
            DisplayProtocol::Spice,
            "SPICE (remote-viewer: audio, clipboard, USB)",
        ),
        (
            DisplayProtocol::None,
            "None (headless, serial console only)",
        ),
    ];
    let videos = [
        (VideoDevice::Std, "Standard VGA"),
        (VideoDevice::Virtio, "virtio-gpu"),
        (VideoDevice::Qxl, "QXL (best with SPICE, x86 only)"),
        (VideoDevice::None, "None"),
    ];
    let sounds = [
        (SoundDevice::None, "None"),
        (SoundDevice::IntelHda, "Intel HDA (ich6)"),
        (SoundDevice::Ich9IntelHda, "Intel HDA (ich9)"),
        (SoundDevice::Ac97, "AC97"),
    ];
    view! {
        <div class="frm">
            <label for="disp-protocol">"Display"</label>
            <select class="in" id="disp-protocol" data-testid="disp-protocol" on:change=move |ev| {
                if let Some(p) = parse::<DisplayProtocol>(&event_target_value(&ev)) {
                    display.update(|d| {
                        d.protocol = p;
                        if p == DisplayProtocol::None { d.video = VideoDevice::None; }
                        else if d.video == VideoDevice::None { d.video = VideoDevice::Std; }
                    });
                }
            }>
                {protocols.into_iter().map(|(p, l)| view! { <option value=wire(&p) selected=move || display.get().protocol == p>{l}</option> }).collect_view()}
            </select>
            <label for="disp-video">"Video card"</label>
            <select class="in" id="disp-video" on:change=move |ev| {
                if let Some(v) = parse::<VideoDevice>(&event_target_value(&ev)) { display.update(|d| d.video = v); }
            }>
                {videos.into_iter().map(|(v, l)| view! { <option value=wire(&v) selected=move || display.get().video == v>{l}</option> }).collect_view()}
            </select>
            <label for="disp-sound">"Sound card"</label>
            <select class="in" id="disp-sound" on:change=move |ev| {
                if let Some(s) = parse::<SoundDevice>(&event_target_value(&ev)) { display.update(|d| d.sound = s); }
            }>
                {sounds.into_iter().map(|(s, l)| view! { <option value=wire(&s) selected=move || display.get().sound == s>{l}</option> }).collect_view()}
            </select>
            {move || {
                let d = display.get();
                (d.sound != SoundDevice::None && d.protocol != DisplayProtocol::Spice).then(|| view! {
                    <div class="hintt">"Horcrux's console only carries audio over SPICE: with this display the guest has the sound card but you will not hear it in the console. Use SPICE, or RDP inside the guest."</div>
                })
            }}
            <label for="disp-keyboard-layout">"Keyboard layout"</label>
            <input class="in" id="disp-keyboard-layout" type="text" placeholder="en-us"
                prop:value=move || display.get().keyboard_layout.unwrap_or_default()
                on:input=move |ev| {
                    let v = event_target_value(&ev).trim().to_lowercase();
                    display.update(|d| d.keyboard_layout = if v.is_empty() { None } else { Some(v) });
                }/>
            <div class="hintt">"QEMU keymap (en-us, en-gb, de, de-ch, fr, es, it, sv). Match the layout inside the guest: Paste types keys and the VM turns each into the key of this layout."</div>
            <label>"Mouse"</label>
            <label class="row"><input type="checkbox" class="cb" id="disp-relative-mouse" prop:checked=move || display.get().relative_mouse
                on:change=move |ev| { let on = event_target_checked(&ev); display.update(|d| d.relative_mouse = on); }/>
                " Relative mouse only (no USB tablet, for old guests without USB support)"</label>
            {move || (display.get().protocol == DisplayProtocol::Vnc).then(|| view! {
                <label>"Clipboard"</label>
                <label class="row"><input type="checkbox" class="cb" id="disp-clipboard-agent" prop:checked=move || display.get().clipboard_agent
                    on:change=move |ev| { let on = event_target_checked(&ev); display.update(|d| d.clipboard_agent = on); }/>
                    " Clipboard agent channel (needs spice-vdagent or the virtio-win guest tools in the guest; Paste works without it)"</label>
            })}
            <label>"Recording"</label>
            <label class="row"><input type="checkbox" class="cb" id="disp-record-console" prop:checked=move || display.get().record_console
                on:change=move |ev| { let on = event_target_checked(&ev); display.update(|d| d.record_console = on); }/>
                " Record Horcrux Console sessions (viewers see a REC mark; recordings are audited and removed after the node's retention time)"</label>
        </div>
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Container system console (bare)
// ---------------------------------------------------------------------------------------------------------------

#[component]
pub fn CtConsolePage() -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let id = Signal::derive(move || use_param("id").unwrap_or_default());
    let ct = create_rw_signal(None::<api::Container>);
    let missing = create_rw_signal(false);
    let ctl = TermCtl::new();
    let reload = create_rw_signal(0u32);
    set_body_console(true);
    on_cleanup(|| set_body_console(false));
    let runtime = create_memo(move |_| {
        ct.with(|c| c.as_ref().map(|c| c.runtime.to_lowercase()))
            .or_else(|| super::shared::query("runtime"))
            .unwrap_or_default()
    });
    let running = create_memo(move |_| {
        ct.with(|c| {
            c.as_ref()
                .is_some_and(|c| container_state(&c.status) == GState::Running)
        })
    });
    let name = create_memo(move |_| {
        ct.with(|c| c.as_ref().map(|c| c.name.clone()))
            .unwrap_or_else(|| id.get())
    });
    let ready = create_memo(move |_| ct.with(|c| c.is_some()));
    let load = move || {
        let Some(want) = id.try_get_untracked() else {
            return;
        };
        spawn_local(async move {
            match super::shared::find_container(&want).await {
                Ok(Some(c)) => {
                    set_title(&format!("{} · Console · Horcrux", c.name));
                    let _ = ct.try_set(Some(c));
                    let _ = missing.try_set(false);
                }
                Ok(None) => {
                    let _ = missing.try_set(true);
                }
                Err(_) => {}
            }
        });
    };
    create_effect(move |_| {
        let _ = reload.get();
        load();
    });
    // connect once, when the container is known to run (and again when it starts)
    create_effect(move |prev: Option<bool>| {
        let now = running.get() && !runtime.get().is_empty();
        if now && prev != Some(true) {
            ctl.reconnect();
        }
        now
    });
    let start = move || {
        let Some(want) = id.try_get_untracked() else {
            return;
        };
        spawn_local(async move {
            match api::start_container(&want).await {
                Ok(()) => ui.ok("Starting"),
                Err(e) => ui.bad(format!("Did not start: {}", plain_error(&e.message))),
            }
            for _ in 0..30 {
                gloo_timers::future::TimeoutFuture::new(1000).await;
                if let Ok(Some(c)) = super::shared::find_container(&want).await {
                    let up = container_state(&c.status) == GState::Running;
                    let _ = ct.try_set(Some(c));
                    if up {
                        break;
                    }
                }
            }
            live.refresh();
        });
    };
    let back = move || format!("/containers/{}", id.get());
    let no_console =
        move || !runtime.get().is_empty() && !super::shared::has_system_console(&runtime.get());
    view! {
        <div id="conwrap" data-testid="console">
            <Overlays/>
            <div class="contop" data-testid="console-toolbar">
                <a class="btn icon ghost" href=back aria-label="Back to the container" data-testid="console-back"><Icon name="back" class="sm"/></a>
                <h2 data-testid="console-name">{move || name.get()}</h2>
                {move || ct.get().map(|c| { let s = container_state(&c.status); view! { <span data-testid="console-state"><StatusChip state=s.class() label=s.label()/></span> } })}
                <span class="grow"></span>
                {move || ready.get().then(|| view! { <TermBar ctl=ctl mode=Mode::Console/> })}
            </div>
            <div class="conscr conterm" data-testid="console-screen">
                {move || {
                    if missing.get() {
                        return view! {
                            <div class="empty err" data-testid="console-missing"><h2>"There is no such container on this node"</h2>
                                <p>"It may have been deleted or moved to another node."</p>
                                <div class="row"><a class="btn pri" href="/containers">"Show all containers"</a></div></div>
                        }.into_view();
                    }
                    if !ready.get() { return view! { <p class="muted">"Loading"</p> }.into_view(); }
                    if no_console() {
                        return view! {
                            <div class="empty" data-testid="console-none"><h2>"This runtime has a terminal, not a system console"</h2>
                                <p>"A Docker or Podman container has no console of its own; its terminal runs a shell inside it."</p>
                                <div class="row"><a class="btn pri" href=format!("/containers/{}/exec", id.get())>"Open the terminal"</a></div></div>
                        }.into_view();
                    }
                    if !running.get() {
                        return view! {
                            <div class="empty" data-testid="console-stopped"><h2>"This container is not running"</h2>
                                <p>"Start it to open its console."</p>
                                <div class="row"><Btn kind="pri" icon="play" testid="console-start" on_click=Callback::new(move |_| start())>"Start it"</Btn></div></div>
                        }.into_view();
                    }
                    view! {
                        <div class="conterm">
                            {move || ctl.note.get().map(|n| view! { <div class="contop"><span class="muted" data-testid="term-note">{n}</span></div> })}
                            <Terminal mode=Mode::Console id=id runtime=Signal::derive(move || runtime.get()) command=Signal::derive(String::new) ctl=ctl tall=true/>
                        </div>
                    }.into_view()
                }}
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_handles_backspace_and_carriage_return() {
        let mut b = String::new();
        apply_output(&mut b, "ls\r\nfile\r\n$ ab\u{8}c");
        assert_eq!(b, "ls\nfile\n$ ac");
        apply_output(&mut b, "\r$ x");
        assert_eq!(b, "ls\nfile\n$ x");
        let mut b = String::new();
        apply_output(&mut b, "\u{1b}[31mred\u{1b}[0m \u{1b}]0;title\u{7}ok");
        assert_eq!(b, "red ok");
    }

    #[test]
    fn output_is_bounded() {
        let mut b = String::new();
        for _ in 0..30_000 {
            apply_output(&mut b, "0123456789 0123456789\n");
        }
        assert!(b.len() <= KEEP_CHARS + 100);
        assert!(b.ends_with("9\n"));
        assert!(!b.starts_with(' '));
    }

    #[test]
    fn keys_become_terminal_bytes() {
        assert_eq!(key_bytes("a", false, false, false).as_deref(), Some("a"));
        assert_eq!(key_bytes("c", true, false, false).as_deref(), Some("\u{3}"));
        assert_eq!(key_bytes("d", true, false, false).as_deref(), Some("\u{4}"));
        assert_eq!(
            key_bytes("Enter", false, false, false).as_deref(),
            Some("\r")
        );
        assert_eq!(
            key_bytes("ArrowUp", false, false, false).as_deref(),
            Some("\u{1b}[A")
        );
        assert_eq!(
            key_bytes("x", false, true, false).as_deref(),
            Some("\u{1b}x")
        );
        assert_eq!(key_bytes("Shift", false, false, false), None);
        assert_eq!(key_bytes("c", false, false, true), None);
        assert_eq!(key_bytes("F5", false, false, false), None);
    }

    #[test]
    fn the_log_filter_keeps_matching_lines() {
        assert_eq!(lines_matching("a\nError x\nb", "error"), "Error x");
        assert_eq!(lines_matching("a\nb", ""), "a\nb");
    }

    #[test]
    fn a_vm_opens_the_console_it_is_set_up_for() {
        let mut v = VmConfig {
            id: "vm-1".into(),
            name: "a".into(),
            hypervisor: VmHypervisor::Qemu,
            memory: 1,
            cpus: 1,
            disk_size: 1,
            status: VmStatus::Stopped,
            architecture: Default::default(),
            disks: vec![],
            display: Default::default(),
            hardware: Default::default(),
        };
        assert_eq!(default_kind(&v), ConsoleKind::Vnc);
        v.display.protocol = DisplayProtocol::None;
        assert_eq!(default_kind(&v), ConsoleKind::Serial);
        v.hypervisor = VmHypervisor::Incus;
        assert_eq!(default_kind(&v), ConsoleKind::Serial);
    }
}

//! Node settings of the Horcrux Console (`[console]`, GET/PUT
//! /api/console/settings). Route: `/system/console`.
use crate::api;
use horcrux_common::console::{
    ConsoleProfile, ConsoleSettings, EncoderPreference, ProfileSettings,
};
use leptos::*;

fn num<T: std::str::FromStr + Copy>(ev: &leptos::ev::Event, old: T) -> T {
    event_target_value(ev).trim().parse().unwrap_or(old)
}

/// The relay as the node reports it (GET /api/console/relay).
#[derive(Debug, Clone, Default, serde::Deserialize)]
struct RelayStatus {
    #[serde(default)]
    running: bool,
    #[serde(default)]
    listen: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    allocations: u64,
    #[serde(default)]
    port_mapping: serde_json::Value,
}

/// The cluster console endpoint as the node reports it
/// (GET /api/cluster/console-endpoint).
#[derive(Debug, Clone, Default, serde::Deserialize)]
struct EndpointStatus {
    #[serde(default)]
    held_here: bool,
    #[serde(default)]
    holder: Option<String>,
    #[serde(default)]
    interface: Option<String>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    pushed: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    certificate_sha256: String,
}

/// Cluster console endpoint (C4): the floating address and how sessions
/// come back after a failover or migration. Saved here like the rest of
/// the page (this node), or applied to every member at once.
#[component]
fn ClusterFields(sig: RwSignal<ConsoleSettings>) -> impl IntoView {
    let (st, set_st) = create_signal(None::<EndpointStatus>);
    let (msg, set_msg) = create_signal(None::<String>);
    let share = create_rw_signal(false);
    let load = move || {
        spawn_local(async move {
            // a node built without clustering has no such route: no status
            if let Ok(r) = api::fetch_json::<EndpointStatus>("/cluster/console-endpoint").await {
                set_st.set(Some(r));
            }
        })
    };
    load();
    let c = move || sig.get().cluster;
    let set = move |f: &dyn Fn(&mut horcrux_common::console::ClusterConsoleSettings)| {
        sig.update(|s| f(&mut s.cluster))
    };
    let apply_all = move |_| {
        let mut body = serde_json::to_value(sig.get().cluster).unwrap_or_default();
        body["share_certificate"] = serde_json::json!(share.get());
        set_msg.set(Some("Applying to every node...".into()));
        spawn_local(async move {
            match api::put_json::<EndpointStatus, _>("/cluster/console-endpoint", &body).await {
                Ok(r) => {
                    let pushed = r
                        .pushed
                        .clone()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(n, v)| format!("{n}: {v}"))
                        .collect::<Vec<_>>();
                    set_msg.set(Some(if pushed.is_empty() {
                        "Saved on this node (no other cluster members).".to_string()
                    } else {
                        format!("Saved here and sent to {}", pushed.join(", "))
                    }));
                    set_st.set(Some(r));
                }
                Err(e) => set_msg.set(Some(format!("Not applied: {e}"))),
            }
        })
    };
    let status = move || {
        st.get().map(|s| {
            if c().vip.trim().is_empty() {
                "No floating address: clients use each node's own address.".to_string()
            } else if s.held_here {
                format!(
                    "This node holds the floating address now (on {}).",
                    s.interface.unwrap_or_default()
                )
            } else if let Some(h) = s.holder {
                format!("{h} holds the floating address now.")
                    + &if s.certificate_sha256.is_empty() {
                        String::new()
                    } else {
                        format!(" Certificate SHA-256 {}.", s.certificate_sha256)
                    }
            } else {
                s.note
                    .unwrap_or_else(|| "No node holds the floating address yet.".to_string())
            }
        })
    };
    view! {
        <fieldset class="hxc-cluster" id="hxc-cluster">
            <legend>"Cluster console endpoint"</legend>
            <p class="help">
                "One address for the console of every guest in the cluster. One node of the majority holds it; "
                "the node that answers sends each session to the node that runs the guest, and a session "
                "that loses its node (failure or migration) comes back by itself on the guest's new node."
            </p>
            <p id="hxc-cluster-status" class="notice">{status}</p>
            <label>"Floating address with prefix (e.g. 192.0.2.10/24; empty: none)"
                <input type="text" name="cluster-vip" prop:value=move || c().vip
                    on:change=move |ev| { let v = event_target_value(&ev).trim().to_string(); set(&|x| x.vip = v.clone()) }/>
            </label>
            <label>"Network interface (empty: the one whose subnet holds the address)"
                <input type="text" name="cluster-vip_interface" prop:value=move || c().vip_interface
                    on:change=move |ev| { let v = event_target_value(&ev).trim().to_string(); set(&|x| x.vip_interface = v.clone()) }/>
            </label>
            <label>"DNS name of the address (shown to users; the node certificates should include it)"
                <input type="text" name="cluster-name" prop:value=move || c().name
                    on:change=move |ev| { let v = event_target_value(&ev).trim().to_string(); set(&|x| x.name = v.clone()) }/>
            </label>
            <label>"Announcements when a node takes the address (gratuitous ARP)"
                <input type="number" min="0" max="20" name="cluster-announce_count" prop:value=move || c().announce_count.to_string()
                    on:change=move |ev| { let v = num(&ev, c().announce_count); set(&|x| x.announce_count = v) }/>
            </label>
            <label>"Check who holds the address every (s)"
                <input type="number" min="1" max="60" name="cluster-vip_check_secs" prop:value=move || c().vip_check_secs.to_string()
                    on:change=move |ev| { let v = num(&ev, c().vip_check_secs); set(&|x| x.vip_check_secs = v) }/>
            </label>
            <label>"A lost session may come back within (s)"
                <input type="number" min="30" max="86400" name="cluster-resume_window_secs" prop:value=move || c().resume_window_secs.to_string()
                    on:change=move |ev| { let v = num(&ev, c().resume_window_secs); set(&|x| x.resume_window_secs = v) }/>
            </label>
            <label>"Renew a live session's resume grant every (s)"
                <input type="number" min="5" max="3600" name="cluster-grant_renew_secs" prop:value=move || c().grant_renew_secs.to_string()
                    on:change=move |ev| { let v = num(&ev, c().grant_renew_secs); set(&|x| x.grant_renew_secs = v) }/>
            </label>
            <label class="checkbox">
                <input type="checkbox" name="cluster-share_certificate" prop:checked=move || share.get()
                    on:change=move |ev| share.set(event_target_checked(&ev))/>
                "Also give every node one certificate for this address and name (from this node's local CA), "
                "so clients trust whichever node holds it"
            </label>
            <button type="button" id="hxc-cluster-apply" on:click=apply_all>"Apply to every node"</button>
            {move || msg.get().map(|m| view! { <p id="hxc-cluster-msg" class="notice">{m}</p> })}
        </fieldset>
    }
}

/// File transfer, the guest printer and USB redirection (C5). The user
/// also needs VM.Console.Files / VM.Console.USB on the VM.
#[component]
fn RedirectFields(sig: RwSignal<ConsoleSettings>) -> impl IntoView {
    let f = move || sig.get().files;
    let set_f = move |g: &dyn Fn(&mut horcrux_common::console::FileSettings)| {
        sig.update(|s| g(&mut s.files))
    };
    let u = move || sig.get().usb;
    let set_u =
        move |g: &dyn Fn(&mut horcrux_common::console::UsbSettings)| sig.update(|s| g(&mut s.usb));
    view! {
        <fieldset class="hxc-redirect" id="hxc-redirect">
            <legend>"Files, printer and USB"</legend>
            <p class="help">
                "What viewers may move between their device and the guest. Users also need "
                "VM.Console.Files (files and printing) or VM.Console.USB on the VM; files and "
                "printing need the Horcrux guest tools in the guest."
            </p>
            <label class="checkbox">
                <input type="checkbox" name="files-enabled" prop:checked=move || f().enabled
                    on:change=move |ev| { let v = event_target_checked(&ev); set_f(&|x| x.enabled = v) }/>
                "File and drive transfer"
            </label>
            <label class="checkbox">
                <input type="checkbox" name="files-print" prop:checked=move || f().print
                    on:change=move |ev| { let v = event_target_checked(&ev); set_f(&|x| x.print = v) }/>
                "Guest printer (print jobs arrive at the viewer as PDF)"
            </label>
            <label>"Largest file (MiB, 0 = no limit)"
                <input type="number" min="0" name="files-max_file_mib" prop:value=move || f().max_file_mib.to_string()
                    on:change=move |ev| { let v = num(&ev, f().max_file_mib); set_f(&|x| x.max_file_mib = v) }/>
            </label>
            <label>"Transfer window (KiB in flight; larger is faster on long links)"
                <input type="number" min="64" max="65536" name="files-window_kib" prop:value=move || f().window_kib.to_string()
                    on:change=move |ev| { let v = num(&ev, f().window_kib); set_f(&|x| x.window_kib = v) }/>
            </label>
            <label>"Transfer message size (KiB, 16-60)"
                <input type="number" min="16" max="60" name="files-chunk_kib" prop:value=move || f().chunk_kib.to_string()
                    on:change=move |ev| { let v = num(&ev, f().chunk_kib); set_f(&|x| x.chunk_kib = v) }/>
            </label>
            <label class="checkbox">
                <input type="checkbox" name="files-audit" prop:checked=move || f().audit
                    on:change=move |ev| { let v = event_target_checked(&ev); set_f(&|x| x.audit = v) }/>
                "Audit every transfer (name, size, direction; never the content)"
            </label>
            <label class="checkbox">
                <input type="checkbox" name="usb-enabled" prop:checked=move || u().enabled
                    on:change=move |ev| { let v = event_target_checked(&ev); set_u(&|x| x.enabled = v) }/>
                "USB redirection (the viewer's USB devices in the guest)"
            </label>
            <label>"USB devices per session (1-16)"
                <input type="number" min="1" max="16" name="usb-max_devices" prop:value=move || u().max_devices.to_string()
                    on:change=move |ev| { let v = num(&ev, u().max_devices); set_u(&|x| x.max_devices = v) }/>
            </label>
            <label class="checkbox">
                <input type="checkbox" name="usb-audit" prop:checked=move || u().audit
                    on:change=move |ev| { let v = event_target_checked(&ev); set_u(&|x| x.audit = v) }/>
                "Audit every USB attach and detach"
            </label>
        </fieldset>
    }
}

/// System containers with a desktop (C6): how the node reaches the
/// desktop agent inside Incus/LXD containers.
#[component]
fn ContainerFields(sig: RwSignal<ConsoleSettings>) -> impl IntoView {
    let c = move || sig.get().containers;
    let set = move |g: &dyn Fn(&mut horcrux_common::console::ContainerConsoleSettings)| {
        sig.update(|s| g(&mut s.containers))
    };
    view! {
        <fieldset class="hxc-containers" id="hxc-containers">
            <legend>"Containers"</legend>
            <p class="help">
                "Incus and LXD system containers with a desktop: the Horcrux desktop agent "
                "(horcrux-guest-tools) runs inside them and the node reaches it through a proxy "
                "device it adds while someone views the desktop. Users need VM.Console on the "
                "container (VM.Console.Input, .Clipboard and .Files as for VMs)."
            </p>
            <label class="checkbox">
                <input type="checkbox" name="containers-enabled" prop:checked=move || c().enabled
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|x| x.enabled = v) }/>
                "Horcrux Console for system containers"
            </label>
            <label>"Node socket directory"
                <input type="text" name="containers-socket_dir" prop:value=move || c().socket_dir
                    on:change=move |ev| { let v = event_target_value(&ev); set(&|x| x.socket_dir = v.clone()) }/>
            </label>
            <label>"Agent socket in the container"
                <input type="text" name="containers-agent_socket" prop:value=move || c().agent_socket
                    on:change=move |ev| { let v = event_target_value(&ev); set(&|x| x.agent_socket = v.clone()) }/>
            </label>
            <label>"Proxy device name"
                <input type="text" name="containers-device_name" prop:value=move || c().device_name
                    on:change=move |ev| { let v = event_target_value(&ev); set(&|x| x.device_name = v.clone()) }/>
            </label>
            <label class="checkbox">
                <input type="checkbox" name="containers-keep_device" prop:checked=move || c().keep_device
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|x| x.keep_device = v) }/>
                "Keep the proxy device in the container between sessions"
            </label>
            <label>"Keep it after the last viewer for (s)"
                <input type="number" min="0" max="3600" name="containers-device_linger_secs" prop:value=move || c().device_linger_secs.to_string()
                    on:change=move |ev| { let v = num(&ev, c().device_linger_secs); set(&|x| x.device_linger_secs = v) }/>
            </label>
            <label>"Wait for the agent's answer (ms)"
                <input type="number" min="500" max="60000" name="containers-agent_wait_ms" prop:value=move || c().agent_wait_ms.to_string()
                    on:change=move |ev| { let v = num(&ev, c().agent_wait_ms); set(&|x| x.agent_wait_ms = v) }/>
            </label>
        </fieldset>
    }
}

/// This computer's own desktop (C6): who may view it and the headless
/// login session the node starts for a user signed in to no desktop.
#[component]
fn HostDesktopFields(sig: RwSignal<ConsoleSettings>) -> impl IntoView {
    let c = move || sig.get().host_desktop;
    let set = move |g: &dyn Fn(&mut horcrux_common::console::HostDesktopSettings)| {
        sig.update(|s| g(&mut s.host_desktop))
    };
    view! {
        <fieldset class="hxc-host-desktop" id="hxc-host-desktop">
            <legend>"This computer's desktop"</legend>
            <p class="help">
                "A signed-in computer account (name@pam) views its own desktop session; viewing "
                "another user's needs Sys.Console.Desktop on the node and that user's permission "
                "on the desktop (the desktop's screen sharing dialog). Each graphical session runs "
                "the Horcrux desktop agent (horcrux-guest-tools)."
            </p>
            <label class="checkbox">
                <input type="checkbox" name="host_desktop-enabled" prop:checked=move || c().enabled
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|x| x.enabled = v) }/>
                "Offer this computer's desktop in the Horcrux Console"
            </label>
            <label>"Agent socket in the user's runtime directory"
                <input type="text" name="host_desktop-agent_socket" prop:value=move || c().agent_socket
                    on:change=move |ev| { let v = event_target_value(&ev); set(&|x| x.agent_socket = v.clone()) }/>
            </label>
            <label>"Wait for the agent's answer (ms)"
                <input type="number" min="500" max="60000" name="host_desktop-agent_wait_ms" prop:value=move || c().agent_wait_ms.to_string()
                    on:change=move |ev| { let v = num(&ev, c().agent_wait_ms); set(&|x| x.agent_wait_ms = v) }/>
            </label>
            <label>"Wait for the desktop user's permission (s)"
                <input type="number" min="5" max="600" name="host_desktop-consent_wait_secs" prop:value=move || c().consent_wait_secs.to_string()
                    on:change=move |ev| { let v = num(&ev, c().consent_wait_secs); set(&|x| x.consent_wait_secs = v) }/>
            </label>
            <label class="checkbox">
                <input type="checkbox" name="host_desktop-headless" prop:checked=move || c().headless
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|x| x.headless = v) }/>
                "Start a headless desktop session for a user signed in to no desktop (their own account only)"
            </label>
            <label>"Headless desktop program"
                <input type="text" name="host_desktop-headless_command" prop:value=move || c().headless_command
                    on:change=move |ev| { let v = event_target_value(&ev); set(&|x| x.headless_command = v.clone()) }/>
            </label>
            <label>"Headless session PAM service"
                <input type="text" name="host_desktop-headless_pam_service" prop:value=move || c().headless_pam_service
                    on:change=move |ev| { let v = event_target_value(&ev); set(&|x| x.headless_pam_service = v.clone()) }/>
            </label>
            <label>"Headless session type"
                <select name="host_desktop-headless_session_type"
                    on:change=move |ev| { let v = event_target_value(&ev); set(&|x| x.headless_session_type = v.clone()) }>
                    <option value="wayland" selected=move || c().headless_session_type == "wayland">"Wayland (GNOME)"</option>
                    <option value="x11" selected=move || c().headless_session_type == "x11">"X11 (Xvfb desktops)"</option>
                </select>
            </label>
            <label>"Sign a headless session out after it is idle for (s)"
                <input type="number" min="60" max="86400" name="host_desktop-headless_idle_secs" prop:value=move || c().headless_idle_secs.to_string()
                    on:change=move |ev| { let v = num(&ev, c().headless_idle_secs); set(&|x| x.headless_idle_secs = v) }/>
            </label>
            <label>"A headless session must answer within (ms)"
                <input type="number" min="5000" max="300000" name="host_desktop-headless_start_ms" prop:value=move || c().headless_start_ms.to_string()
                    on:change=move |ev| { let v = num(&ev, c().headless_start_ms); set(&|x| x.headless_start_ms = v) }/>
            </label>
            <label>"Headless agent socket in the runtime directory"
                <input type="text" name="host_desktop-headless_socket" prop:value=move || c().headless_socket
                    on:change=move |ev| { let v = event_target_value(&ev); set(&|x| x.headless_socket = v.clone()) }/>
            </label>
            <p class="help"><a href="/system/desktop">"Open this computer's desktop"</a></p>
        </fieldset>
    }
}

/// One recording (GET /api/console/recordings).
#[derive(Debug, Clone, Default, serde::Deserialize)]
struct Recording {
    id: String,
    vm: String,
    user: String,
    started: String,
    #[serde(default)]
    ended: Option<String>,
    #[serde(default)]
    file_bytes: u64,
    #[serde(default)]
    active: bool,
}

/// Session recording (C5): where recordings go, how long they stay, and
/// the recordings themselves (watch = download, delete).
#[component]
fn RecordingFields(sig: RwSignal<ConsoleSettings>) -> impl IntoView {
    let (list, set_list) = create_signal(None::<Vec<Recording>>);
    let (msg, set_msg) = create_signal(None::<String>);
    let load = move || {
        spawn_local(async move {
            match api::fetch_json::<Vec<Recording>>("/console/recordings").await {
                Ok(v) => set_list.set(Some(v)),
                // no Sys.Audit: no list, no error banner
                Err(_) => set_list.set(None),
            }
        })
    };
    load();
    let r = move || sig.get().recording;
    let set = move |f: &dyn Fn(&mut horcrux_common::console::RecordingSettings)| {
        sig.update(|s| f(&mut s.recording))
    };
    let delete = move |id: String| {
        spawn_local(async move {
            match api::delete_json(&format!("/console/recordings/{}", urlencoding::encode(&id)))
                .await
            {
                Ok(_) => {
                    set_msg.set(Some(format!("Recording {id} deleted.")));
                    load();
                }
                Err(e) => set_msg.set(Some(format!("Not deleted: {e}"))),
            }
        })
    };
    view! {
        <fieldset class="hxc-recording" id="hxc-recording">
            <legend>"Session recording"</legend>
            <p class="help">
                "A VM records its Horcrux Console sessions only when its display settings say so. "
                "Viewers see a REC mark the whole time; every recording, download and deletion is audited."
            </p>
            <label>"Directory"
                <input type="text" name="recording-dir" prop:value=move || r().dir
                    on:change=move |ev| { let v = event_target_value(&ev).trim().to_string(); set(&|x| x.dir = v.clone()) }/>
            </label>
            <label>"Keep recordings (days)"
                <input type="number" min="1" max="3650" name="recording-retention_days" prop:value=move || r().retention_days.to_string()
                    on:change=move |ev| { let v = num(&ev, r().retention_days); set(&|x| x.retention_days = v) }/>
            </label>
            <label>"All recordings together at most (MiB; the oldest go first)"
                <input type="number" min="64" name="recording-max_total_mib" prop:value=move || r().max_total_mib.to_string()
                    on:change=move |ev| { let v = num(&ev, r().max_total_mib); set(&|x| x.max_total_mib = v) }/>
            </label>
            {move || msg.get().map(|m| view! { <p id="hxc-recording-msg" class="notice">{m}</p> })}
            {move || list.get().map(|v| if v.is_empty() {
                view! { <p class="empty-state" id="hxc-recordings-empty">"No recordings. Turn on \"Record Horcrux Console sessions\" in a VM's display settings to record its sessions."</p> }.into_view()
            } else {
                view! {
                    <table class="data-table" id="hxc-recordings">
                        <thead><tr><th>"VM"</th><th>"User"</th><th>"Started"</th><th>"Size"</th><th></th></tr></thead>
                        <tbody>
                            {v.into_iter().map(|rec| {
                                let id = rec.id.clone();
                                let href = format!("/api/console/recordings/{}", urlencoding::encode(&rec.id));
                                let vm_href = format!("/vms/{}", urlencoding::encode(&rec.vm));
                                view! {
                                    <tr>
                                        <td><a href=vm_href>{rec.vm.clone()}</a></td>
                                        <td>{rec.user.clone()}</td>
                                        <td>{rec.started.clone()}{rec.ended.is_none().then_some(" (recording now)")}</td>
                                        <td>{format!("{:.1} MiB", rec.file_bytes as f64 / 1048576.0)}</td>
                                        <td>
                                            <a href=href download="">"Download"</a>
                                            " "
                                            <button type="button" disabled=rec.active on:click=move |_| delete(id.clone())>"Delete"</button>
                                        </td>
                                    </tr>
                                }
                            }).collect_view()}
                        </tbody>
                    </table>
                }.into_view()
            })}
        </fieldset>
    }
}

/// WAN access: the node's relay, port mapping and link adaptation.
#[component]
fn WanFields(sig: RwSignal<ConsoleSettings>) -> impl IntoView {
    let (relay, set_relay) = create_signal(None::<RelayStatus>);
    let refresh = move || {
        spawn_local(async move {
            if let Ok(r) = api::fetch_json::<RelayStatus>("/console/relay").await {
                set_relay.set(Some(r));
            }
        })
    };
    refresh();
    let status = move || {
        relay.get().map(|r| {
            let map = &r.port_mapping;
            let mapping = match map.get("method").and_then(|m| m.as_str()) {
                Some(m) => format!(
                    "; router mapping via {m}: {}:{}",
                    map.get("external_address")
                        .and_then(|v| v.as_str())
                        .unwrap_or("?"),
                    map.get("external_port")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0)
                ),
                None => match map.get("error").and_then(|e| e.as_str()) {
                    Some(e) => format!("; router mapping failed: {e}"),
                    None => String::new(),
                },
            };
            if r.running {
                format!(
                    "Relay running on {} ({} client(s) relayed now){mapping}",
                    r.listen.unwrap_or_default(),
                    r.allocations
                )
            } else if let Some(e) = r.error {
                format!("Relay not running: {e}")
            } else {
                "Relay off: clients connect directly (LAN only).".to_string()
            }
        })
    };
    let w = move || sig.get().wan;
    let set =
        move |f: &dyn Fn(&mut horcrux_common::console::WanSettings)| sig.update(|s| f(&mut s.wan));
    view! {
        <fieldset class="hxc-wan" id="hxc-wan">
            <legend>"WAN access (from anywhere)"</legend>
            <p class="help">
                "Clients outside this network reach console sessions through this node's own relay "
                "(TURN, built into Horcrux; it only forwards encrypted media and never decrypts it). "
                "The router must forward the relay port to this node, or let Horcrux ask the router "
                "(UPnP / NAT-PMP). Remote quality is limited by this site's upload speed."
            </p>
            <p id="hxc-relay-status" class="notice">{status}</p>
            <label class="checkbox">
                <input type="checkbox" name="wan-enabled" prop:checked=move || w().enabled
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|x| x.enabled = v) }/>
                "Allow WAN access (run the relay)"
            </label>
            <label>"Relay port (UDP and TCP)"
                <input type="number" min="1" max="65535" name="wan-relay_port" prop:value=move || w().relay_port.to_string()
                    on:change=move |ev| { let v = num(&ev, w().relay_port); set(&|x| x.relay_port = v) }/>
            </label>
            <label class="checkbox">
                <input type="checkbox" name="wan-relay_tcp" prop:checked=move || w().relay_tcp
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|x| x.relay_tcp = v) }/>
                "Also accept the relay over TCP (networks that block UDP)"
            </label>
            <label class="checkbox">
                <input type="checkbox" name="wan-relay_reply_from_request_address" prop:checked=move || w().relay_reply_from_request_address
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|x| x.relay_reply_from_request_address = v) }/>
                "Answer relay requests from the address they reached (several network cards or bridges)"
            </label>
            <label>"Public address clients use (empty: the address used for this web UI)"
                <input type="text" name="wan-relay_public_address" prop:value=move || w().relay_public_address
                    on:change=move |ev| { let v = event_target_value(&ev).trim().to_string(); set(&|x| x.relay_public_address = v.clone()) }/>
            </label>
            <label>"Public port, when the router forwards a different one (0: same)"
                <input type="number" min="0" max="65535" name="wan-relay_public_port" prop:value=move || w().relay_public_port.to_string()
                    on:change=move |ev| { let v = num(&ev, w().relay_public_port); set(&|x| x.relay_public_port = v) }/>
            </label>
            <label>"Address relayed media is sent from (empty: automatic)"
                <input type="text" name="wan-relay_peer_address" prop:value=move || w().relay_peer_address
                    on:change=move |ev| { let v = event_target_value(&ev).trim().to_string(); set(&|x| x.relay_peer_address = v.clone()) }/>
            </label>
            <label>"Relayed client ports, first"
                <input type="number" min="1" max="65535" name="wan-relay_port_min" prop:value=move || w().relay_port_min.to_string()
                    on:change=move |ev| { let v = num(&ev, w().relay_port_min); set(&|x| x.relay_port_min = v) }/>
            </label>
            <label>"Relayed client ports, last"
                <input type="number" min="1" max="65535" name="wan-relay_port_max" prop:value=move || w().relay_port_max.to_string()
                    on:change=move |ev| { let v = num(&ev, w().relay_port_max); set(&|x| x.relay_port_max = v) }/>
            </label>
            <label>"Relay realm"
                <input type="text" name="wan-relay_realm" prop:value=move || w().relay_realm
                    on:change=move |ev| { let v = event_target_value(&ev); set(&|x| x.relay_realm = v.clone()) }/>
            </label>
            <label>"Session relay credentials valid for (s)"
                <input type="number" min="10" max="86400" name="wan-relay_credential_lifetime_secs" prop:value=move || w().relay_credential_lifetime_secs.to_string()
                    on:change=move |ev| { let v = num(&ev, w().relay_credential_lifetime_secs); set(&|x| x.relay_credential_lifetime_secs = v) }/>
            </label>
            <label>"Most relayed clients at once"
                <input type="number" min="1" max="4096" name="wan-relay_max_allocations" prop:value=move || w().relay_max_allocations.to_string()
                    on:change=move |ev| { let v = num(&ev, w().relay_max_allocations); set(&|x| x.relay_max_allocations = v) }/>
            </label>
            <label class="checkbox">
                <input type="checkbox" name="wan-force_relay" prop:checked=move || w().force_relay
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|x| x.force_relay = v) }/>
                "Always use the relay (clients never connect directly)"
            </label>
            <label class="checkbox">
                <input type="checkbox" name="wan-upnp" prop:checked=move || w().upnp
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|x| x.upnp = v) }/>
                "Ask the router to forward the relay port (UPnP / NAT-PMP)"
            </label>
            <label>"Router mapping lease (s)"
                <input type="number" min="120" max="86400" name="wan-upnp_lease_secs" prop:value=move || w().upnp_lease_secs.to_string()
                    on:change=move |ev| { let v = num(&ev, w().upnp_lease_secs); set(&|x| x.upnp_lease_secs = v) }/>
            </label>
            <label>"Router address (empty: the default gateway)"
                <input type="text" name="wan-upnp_gateway" prop:value=move || w().upnp_gateway
                    on:change=move |ev| { let v = event_target_value(&ev).trim().to_string(); set(&|x| x.upnp_gateway = v.clone()) }/>
            </label>
            <label>"UPnP discovery address"
                <input type="text" name="wan-upnp_ssdp_address" prop:value=move || w().upnp_ssdp_address
                    on:change=move |ev| { let v = event_target_value(&ev).trim().to_string(); set(&|x| x.upnp_ssdp_address = v.clone()) }/>
            </label>
            <label>"This site's upload speed (kbit/s, 0: unknown) - remote sessions never exceed it"
                <input type="number" min="0" name="wan-uplink_kbps" prop:value=move || w().uplink_kbps.to_string()
                    on:change=move |ev| { let v = num(&ev, w().uplink_kbps); set(&|x| x.uplink_kbps = v) }/>
            </label>
            <label class="checkbox">
                <input type="checkbox" name="wan-adaptive" prop:checked=move || w().adaptive
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|x| x.adaptive = v) }/>
                "Fit bitrate, resolution and frame rate to the measured link"
            </label>
            <label>"Lowest bitrate (kbit/s)"
                <input type="number" min="50" name="wan-min_kbps" prop:value=move || w().min_kbps.to_string()
                    on:change=move |ev| { let v = num(&ev, w().min_kbps); set(&|x| x.min_kbps = v) }/>
            </label>
            <label>"Link headroom kept for audio and retransmissions (%)"
                <input type="number" min="0" max="50" name="wan-headroom_pct" prop:value=move || w().headroom_pct.to_string()
                    on:change=move |ev| { let v = num(&ev, w().headroom_pct); set(&|x| x.headroom_pct = v) }/>
            </label>
            <label>"Quality floor (thousandths of a bit per pixel)"
                <input type="number" min="1" max="2000" name="wan-min_millibits_per_pixel" prop:value=move || w().min_millibits_per_pixel.to_string()
                    on:change=move |ev| { let v = num(&ev, w().min_millibits_per_pixel); set(&|x| x.min_millibits_per_pixel = v) }/>
            </label>
            <label>"Lowest frame rate (desktop and console profiles)"
                <input type="number" min="1" max="120" name="wan-min_fps" prop:value=move || w().min_fps.to_string()
                    on:change=move |ev| { let v = num(&ev, w().min_fps); set(&|x| x.min_fps = v) }/>
            </label>
            <label>"Step down at most every (ms)"
                <input type="number" min="100" name="wan-down_interval_ms" prop:value=move || w().down_interval_ms.to_string()
                    on:change=move |ev| { let v = num(&ev, w().down_interval_ms); set(&|x| x.down_interval_ms = v) }/>
            </label>
            <label>"Step up after a better link for (ms)"
                <input type="number" min="100" name="wan-up_interval_ms" prop:value=move || w().up_interval_ms.to_string()
                    on:change=move |ev| { let v = num(&ev, w().up_interval_ms); set(&|x| x.up_interval_ms = v) }/>
            </label>
            <label>"Video packets kept for retransmission"
                <input type="number" min="100" max="65536" name="wan-nack_history_packets" prop:value=move || w().nack_history_packets.to_string()
                    on:change=move |ev| { let v = num(&ev, w().nack_history_packets); set(&|x| x.nack_history_packets = v) }/>
            </label>
            <label class="checkbox">
                <input type="checkbox" name="wan-fec" prop:checked=move || w().fec
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|x| x.fec = v) }/>
                "Forward error correction (FlexFEC) when the client supports it"
            </label>
            <label>"FEC repair packets per 100 video packets"
                <input type="number" min="1" max="100" name="wan-fec_overhead_percent" prop:value=move || w().fec_overhead_percent.to_string()
                    on:change=move |ev| { let v = num(&ev, w().fec_overhead_percent); set(&|x| x.fec_overhead_percent = v) }/>
            </label>
            <label>"Use FEC from this round trip (ms, 0: always)"
                <input type="number" min="0" max="10000" name="wan-fec_min_rtt_ms" prop:value=move || w().fec_min_rtt_ms.to_string()
                    on:change=move |ev| { let v = num(&ev, w().fec_min_rtt_ms); set(&|x| x.fec_min_rtt_ms = v) }/>
            </label>
            <label class="checkbox">
                <input type="checkbox" name="wan-pace_video" prop:checked=move || w().pace_video
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|x| x.pace_video = v) }/>
                "Pace video packets at the link estimate (off: each frame is sent at once)"
            </label>
            <button type="button" class="btn" id="hxc-relay-refresh" on:click=move |_| refresh()>"Refresh relay status"</button>
        </fieldset>
    }
}

/// Phones and tablets: what the browser client (and the mobile apps)
/// start with on a touch device.
#[component]
fn MobileFields(sig: RwSignal<ConsoleSettings>) -> impl IntoView {
    use horcrux_common::console::{AutoSwitch, MobileSettings, TouchMode};
    let m = move || sig.get().mobile;
    let set = move |f: &dyn Fn(&mut MobileSettings)| sig.update(|s| f(&mut s.mobile));
    let sw = |v: &str| match v {
        "on" => AutoSwitch::On,
        "off" => AutoSwitch::Off,
        _ => AutoSwitch::Auto,
    };
    let sw_options = |cur: Box<dyn Fn() -> AutoSwitch>, auto_label: &'static str| {
        let cur = std::rc::Rc::new(cur);
        [
            ("auto", AutoSwitch::Auto, auto_label),
            ("on", AutoSwitch::On, "on"),
            ("off", AutoSwitch::Off, "off"),
        ]
        .into_iter()
        .map(|(n, v, label)| {
            let cur = cur.clone();
            view! { <option value=n selected=move || cur() == v>{label}</option> }
        })
        .collect_view()
    };
    view! {
        <fieldset class="hxc-mobile" id="hxc-mobile">
            <legend>"Phones and tablets"</legend>
            <p class="help">
                "The console page works on phones and tablets (Safari on iPhone and iPad, Chrome on Android): "
                "touch input, a key bar with Esc, Ctrl, Alt and the arrow keys above the on-screen keyboard, "
                "pinch zoom, an on-screen gamepad and a data saver. Users can switch the touch mode, the gamepad "
                "and the data saver on the console page; these are the values a session starts with."
            </p>
            <label>"Touch mode at the start"
                <select name="mobile-touch_mode" on:change=move |ev| {
                    let v = if event_target_value(&ev) == "trackpad" { TouchMode::Trackpad } else { TouchMode::Touch };
                    set(&|x| x.touch_mode = v)
                }>
                    <option value="touch" selected=move || m().touch_mode == TouchMode::Touch>"touch (tap where you point)"</option>
                    <option value="trackpad" selected=move || m().touch_mode == TouchMode::Trackpad>"trackpad (move a pointer, tap to click)"</option>
                </select>
            </label>
            <label>"Trackpad speed (%)"
                <input type="number" min="25" max="1000" name="mobile-trackpad_speed_pct" prop:value=move || m().trackpad_speed_pct.to_string()
                    on:change=move |ev| { let v = num(&ev, m().trackpad_speed_pct); set(&|x| x.trackpad_speed_pct = v) }/>
            </label>
            <label>"Longest tap (ms; longer touches drag)"
                <input type="number" min="50" max="2000" name="mobile-tap_max_ms" prop:value=move || m().tap_max_ms.to_string()
                    on:change=move |ev| { let v = num(&ev, m().tap_max_ms); set(&|x| x.tap_max_ms = v) }/>
            </label>
            <label>"Finger travel that still counts as a tap (px)"
                <input type="number" min="1" max="200" name="mobile-tap_slop_px" prop:value=move || m().tap_slop_px.to_string()
                    on:change=move |ev| { let v = num(&ev, m().tap_slop_px); set(&|x| x.tap_slop_px = v) }/>
            </label>
            <label>"Trackpad: tap, then touch and drag within (ms) to drag"
                <input type="number" min="50" max="2000" name="mobile-double_tap_ms" prop:value=move || m().double_tap_ms.to_string()
                    on:change=move |ev| { let v = num(&ev, m().double_tap_ms); set(&|x| x.double_tap_ms = v) }/>
            </label>
            <label>"Two-finger travel per scroll step (px)"
                <input type="number" min="5" max="500" name="mobile-scroll_step_px" prop:value=move || m().scroll_step_px.to_string()
                    on:change=move |ev| { let v = num(&ev, m().scroll_step_px); set(&|x| x.scroll_step_px = v) }/>
            </label>
            <label>"Largest pinch zoom (%)"
                <input type="number" min="100" max="1600" name="mobile-max_zoom_pct" prop:value=move || m().max_zoom_pct.to_string()
                    on:change=move |ev| { let v = num(&ev, m().max_zoom_pct); set(&|x| x.max_zoom_pct = v) }/>
            </label>
            <label class="checkbox">
                <input type="checkbox" name="mobile-key_bar" prop:checked=move || m().key_bar
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|x| x.key_bar = v) }/>
                "Key bar (Esc, Tab, Ctrl, Alt, Shift, Win, arrows, F-keys, Ctrl+Alt+Del) with the on-screen keyboard"
            </label>
            <label>"On-screen gamepad"
                <select name="mobile-virtual_gamepad" on:change=move |ev| { let v = sw(&event_target_value(&ev)); set(&|x| x.virtual_gamepad = v) }>
                    {sw_options(Box::new(move || m().virtual_gamepad), "automatic (gaming sessions without a physical gamepad)")}
                </select>
            </label>
            <label>"Data saver"
                <select name="mobile-data_saver" on:change=move |ev| { let v = sw(&event_target_value(&ev)); set(&|x| x.data_saver = v) }>
                    {sw_options(Box::new(move || m().data_saver), "automatic (mobile data, or the device asks to save data)")}
                </select>
            </label>
            <label>"Data saver: video bitrate at most (kbit/s)"
                <input type="number" min="100" max="100000" name="mobile-data_saver_max_kbps" prop:value=move || m().data_saver_max_kbps.to_string()
                    on:change=move |ev| { let v = num(&ev, m().data_saver_max_kbps); set(&|x| x.data_saver_max_kbps = v) }/>
            </label>
            <label>"Data saver: frames per second at most"
                <input type="number" min="1" max="240" name="mobile-data_saver_max_fps" prop:value=move || m().data_saver_max_fps.to_string()
                    on:change=move |ev| { let v = num(&ev, m().data_saver_max_fps); set(&|x| x.data_saver_max_fps = v) }/>
            </label>
        </fieldset>
    }
}

#[component]
fn ProfileFields(name: &'static str, sig: RwSignal<ConsoleSettings>) -> impl IntoView {
    let get = move || {
        let s = sig.get();
        match name {
            "gaming" => s.gaming,
            "console" => s.console,
            _ => s.desktop,
        }
    };
    let set = move |f: &dyn Fn(&mut ProfileSettings)| {
        sig.update(|s| {
            let p = match name {
                "gaming" => &mut s.gaming,
                "console" => &mut s.console,
                _ => &mut s.desktop,
            };
            f(p)
        })
    };
    view! {
        <fieldset class="hxc-profile" id=format!("hxc-profile-{name}")>
            <legend>{format!("Profile: {name}")}</legend>
            <label>"Max frames per second"
                <input type="number" min="1" max="360" name=format!("{name}-max_fps")
                    prop:value=move || get().max_fps.to_string()
                    on:change=move |ev| { let v = num(&ev, get().max_fps); set(&|p| p.max_fps = v) }/>
            </label>
            <label>"Bitrate (kbit/s)"
                <input type="number" min="100" name=format!("{name}-bitrate_kbps")
                    prop:value=move || get().bitrate_kbps.to_string()
                    on:change=move |ev| { let v = num(&ev, get().bitrate_kbps); set(&|p| p.bitrate_kbps = v) }/>
            </label>
            <label>"Max bitrate (kbit/s)"
                <input type="number" min="100" name=format!("{name}-max_bitrate_kbps")
                    prop:value=move || get().max_bitrate_kbps.to_string()
                    on:change=move |ev| { let v = num(&ev, get().max_bitrate_kbps); set(&|p| p.max_bitrate_kbps = v) }/>
            </label>
            <label>"Keyframe interval (s)"
                <input type="number" min="1" max="600" name=format!("{name}-keyframe_interval_secs")
                    prop:value=move || get().keyframe_interval_secs.to_string()
                    on:change=move |ev| { let v = num(&ev, get().keyframe_interval_secs); set(&|p| p.keyframe_interval_secs = v) }/>
            </label>
            <label>"Idle refresh (frames/s, 0 = off)"
                <input type="number" min="0" name=format!("{name}-idle_refresh_fps")
                    prop:value=move || get().idle_refresh_fps.to_string()
                    on:change=move |ev| { let v = num(&ev, get().idle_refresh_fps); set(&|p| p.idle_refresh_fps = v) }/>
            </label>
            <label title="How often QEMU checks display devices that do not report changes themselves (VGA). Higher = less delay between input and picture. Needs a QEMU with the D-Bus listener refresh-rate support.">
                "Display checks per second (0 = QEMU default, 33/s)"
                <input type="number" min="0" max=ProfileSettings::MAX_DISPLAY_POLL_HZ.to_string() name=format!("{name}-display_poll_hz")
                    prop:value=move || get().display_poll_hz.to_string()
                    on:change=move |ev| { let v = num(&ev, get().display_poll_hz); set(&|p| p.display_poll_hz = v) }/>
            </label>
            <label title="After a pause, this many frames may leave back to back (the frame rate cap holds on average). 2 sends the frame that completes a change at once; 1 = strict interval.">
                "Frames in a burst (1-8)"
                <input type="number" min="1" max="8" name=format!("{name}-frame_burst")
                    prop:value=move || get().frame_burst.to_string()
                    on:change=move |ev| { let v = num(&ev, get().frame_burst); set(&|p| p.frame_burst = v) }/>
            </label>
            <label class="checkbox" title="Browsers can hold a frame that arrives sooner than the stream's recent pace until the next one; this sends the picture once more one frame interval after it stops changing, so the change shows at once.">
                <input type="checkbox" name=format!("{name}-settle_frame") prop:checked=move || get().settle_frame
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|p| p.settle_frame = v) }/>
                "Repeat the picture once after it stops changing"
            </label>
            <label class="checkbox">
                <input type="checkbox" name=format!("{name}-fixed_rate") prop:checked=move || get().fixed_rate
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|p| p.fixed_rate = v) }/>
                "Fixed frame rate (send every frame, not only changes)"
            </label>
            <label>"Chroma"
                <select name=format!("{name}-chroma")
                    on:change=move |ev| { let v = event_target_value(&ev); set(&|p| p.chroma = v.clone()) }>
                    {["420", "444"].into_iter().map(|c| view! {
                        <option value=c selected=move || get().chroma == c>{if c == "444" { "4:4:4 (crisp text, needs client support)" } else { "4:2:0 (every client)" }}</option>
                    }).collect_view()}
                </select>
            </label>
            <label class="checkbox">
                <input type="checkbox" name=format!("{name}-intra_refresh") prop:checked=move || get().intra_refresh
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|p| p.intra_refresh = v) }/>
                "Intra refresh instead of large keyframes"
            </label>
            <label class="checkbox">
                <input type="checkbox" name=format!("{name}-hdr") prop:checked=move || get().hdr
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|p| p.hdr = v) }/>
                "HDR where the guest GPU and the client support it"
            </label>
            <label class="checkbox">
                <input type="checkbox" name=format!("{name}-guest_capture") prop:checked=move || get().guest_capture
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|p| p.guest_capture = v) }/>
                "Capture and encode inside the guest when Horcrux guest tools run"
            </label>
            <label class="checkbox">
                <input type="checkbox" name=format!("{name}-low_latency_playout") prop:checked=move || get().low_latency_playout
                    on:change=move |ev| { let v = event_target_checked(&ev); set(&|p| p.low_latency_playout = v) }/>
                "Show each frame as soon as it arrives (no playout smoothing)"
            </label>
        </fieldset>
    }
}

#[component]
pub fn ConsoleSettingsPage() -> impl IntoView {
    let sig = create_rw_signal(ConsoleSettings::default());
    let (loaded, set_loaded) = create_signal(false);
    let (notice, set_notice) = create_signal(None::<String>);
    create_effect(move |_| {
        spawn_local(async move {
            match api::fetch_json::<ConsoleSettings>("/console/settings").await {
                Ok(s) => {
                    sig.set(s);
                    set_loaded.set(true);
                }
                Err(e) => set_notice.set(Some(format!("Could not load: {}", e.message))),
            }
        });
    });
    let save = move |_| {
        let s = sig.get();
        spawn_local(async move {
            match api::put_json::<ConsoleSettings, _>("/console/settings", &s).await {
                Ok(saved) => {
                    sig.set(saved);
                    set_notice.set(Some(
                        "Saved. Encoder and session settings apply to new sessions; \
                         turning the console on or off applies at each VM's next start."
                            .into(),
                    ));
                }
                Err(e) => set_notice.set(Some(format!("Not saved: {}", e.message))),
            }
        });
    };
    let list = |v: &[String]| v.join(", ");
    let parse_list = |s: String| -> Vec<String> {
        s.split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect()
    };
    view! {
        <div class="page system-console-settings">
            <div class="page-header"><h1>"Horcrux Console"</h1></div>
            <p class="help">
                "One remote display for every VM: the node reads the guest's screen through QEMU's "
                "D-Bus display (no guest tools, works in firmware and installers), encodes it "
                "(hardware encoder when one works, otherwise software) and streams it to the browser "
                "over WebRTC. The classic consoles (VNC, SPICE, serial) stay available on every VM."
            </p>
            {move || notice.get().map(|n| view! { <p id="hxc-settings-notice" class="notice">{n}</p> })}
            {move || loaded.get().then(|| view! {
            <form class="settings-form" id="hxc-settings" on:submit=|ev| ev.prevent_default()>
                <label class="checkbox">
                    <input type="checkbox" name="enabled" prop:checked=move || sig.get().enabled
                        on:change=move |ev| { let v = event_target_checked(&ev); sig.update(|s| s.enabled = v) }/>
                    "Enabled (VMs start with the D-Bus display)"
                </label>
                <label class="checkbox">
                    <input type="checkbox" name="prefer_classic" prop:checked=move || sig.get().prefer_classic
                        on:change=move |ev| { let v = event_target_checked(&ev); sig.update(|s| s.prefer_classic = v) }/>
                    "Open the classic console first"
                </label>
                <label>"Default profile"
                    <select name="default_profile" on:change=move |ev| {
                        if let Some(p) = ConsoleProfile::parse(&event_target_value(&ev)) { sig.update(|s| s.default_profile = p) }
                    }>
                        {ConsoleProfile::ALL.into_iter().map(|p| view! {
                            <option value=p.name() selected=move || sig.get().default_profile == p>{p.name()}</option>
                        }).collect_view()}
                    </select>
                </label>
                <label>"Video codecs, in order of preference (h264, vp8)"
                    <input type="text" name="codecs" prop:value=move || list(&sig.get().codecs)
                        on:change=move |ev| { let v = parse_list(event_target_value(&ev)); sig.update(|s| s.codecs = v) }/>
                </label>
                <label>"Encoder"
                    <select name="encoder" on:change=move |ev| {
                        let e = match event_target_value(&ev).as_str() {
                            "software" => EncoderPreference::Software,
                            "vaapi" => EncoderPreference::Vaapi,
                            "nvenc" => EncoderPreference::Nvenc,
                            _ => EncoderPreference::Auto,
                        };
                        sig.update(|s| s.encoder = e)
                    }>
                        {[("auto", EncoderPreference::Auto), ("software", EncoderPreference::Software),
                          ("vaapi", EncoderPreference::Vaapi), ("nvenc", EncoderPreference::Nvenc)]
                            .into_iter().map(|(n, e)| view! {
                                <option value=n selected=move || sig.get().encoder == e>{n}</option>
                            }).collect_view()}
                    </select>
                </label>
                <label>"VA-API render node"
                    <input type="text" name="vaapi_device" prop:value=move || sig.get().vaapi_device
                        on:change=move |ev| { let v = event_target_value(&ev); sig.update(|s| s.vaapi_device = v) }/>
                </label>
                <label>"FFmpeg program"
                    <input type="text" name="ffmpeg_path" prop:value=move || sig.get().ffmpeg_path
                        on:change=move |ev| { let v = event_target_value(&ev); sig.update(|s| s.ffmpeg_path = v) }/>
                </label>
                <label>"x264 preset (software H.264)"
                    <input type="text" name="x264_preset" prop:value=move || sig.get().x264_preset
                        on:change=move |ev| { let v = event_target_value(&ev); sig.update(|s| s.x264_preset = v) }/>
                </label>
                <label class="checkbox">
                    <input type="checkbox" name="x264_in_process" prop:checked=move || sig.get().x264_in_process
                        on:change=move |ev| { let v = event_target_checked(&ev); sig.update(|s| s.x264_in_process = v) }/>
                    "Software H.264 in-process (libx264): rate changes without an encoder restart"
                </label>
                <label>"libx264 names or paths (comma-separated, tried in order)"
                    <input type="text" name="x264_library" prop:value=move || list(&sig.get().x264_library)
                        on:change=move |ev| { let v = parse_list(event_target_value(&ev)); sig.update(|s| s.x264_library = v) }/>
                </label>
                <label>"Ticket lifetime (s)"
                    <input type="number" name="ticket_lifetime_secs" prop:value=move || sig.get().ticket_lifetime_secs.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().ticket_lifetime_secs); sig.update(|s| s.ticket_lifetime_secs = v) }/>
                </label>
                <label>"Viewers per guest"
                    <input type="number" name="max_sessions_per_guest" prop:value=move || sig.get().max_sessions_per_guest.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().max_sessions_per_guest); sig.update(|s| s.max_sessions_per_guest = v) }/>
                </label>
                <label>"Media UDP ports (from)"
                    <input type="number" name="udp_port_min" prop:value=move || sig.get().udp_port_min.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().udp_port_min); sig.update(|s| s.udp_port_min = v) }/>
                </label>
                <label>"Media UDP ports (to)"
                    <input type="number" name="udp_port_max" prop:value=move || sig.get().udp_port_max.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().udp_port_max); sig.update(|s| s.udp_port_max = v) }/>
                </label>
                <label>"Addresses offered to clients (empty: automatic)"
                    <input type="text" name="candidate_addresses" prop:value=move || list(&sig.get().candidate_addresses)
                        on:change=move |ev| { let v = parse_list(event_target_value(&ev)); sig.update(|s| s.candidate_addresses = v) }/>
                </label>
                <label>"Largest encoded size (width x height)"
                    <span class="inline">
                        <input type="number" name="max_width" prop:value=move || sig.get().max_width.to_string()
                            on:change=move |ev| { let v = num(&ev, sig.get().max_width); sig.update(|s| s.max_width = v) }/>
                        <input type="number" name="max_height" prop:value=move || sig.get().max_height.to_string()
                            on:change=move |ev| { let v = num(&ev, sig.get().max_height); sig.update(|s| s.max_height = v) }/>
                    </span>
                </label>
                <label>"End a session after this many silent seconds"
                    <input type="number" name="session_idle_timeout_secs" prop:value=move || sig.get().session_idle_timeout_secs.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().session_idle_timeout_secs); sig.update(|s| s.session_idle_timeout_secs = v) }/>
                </label>
                <label class="checkbox">
                    <input type="checkbox" name="audit_sessions" prop:checked=move || sig.get().audit_sessions
                        on:change=move |ev| { let v = event_target_checked(&ev); sig.update(|s| s.audit_sessions = v) }/>
                    "Audit session start/stop and refused tickets"
                </label>
                <label class="checkbox">
                    <input type="checkbox" name="guest_tools" prop:checked=move || sig.get().guest_tools
                        on:change=move |ev| { let v = event_target_checked(&ev); sig.update(|s| s.guest_tools = v) }/>
                    "Horcrux guest tools port on console VMs (applies at the next VM start)"
                </label>
                <label class="checkbox">
                    <input type="checkbox" name="input_via_guest_tools" prop:checked=move || sig.get().input_via_guest_tools
                        on:change=move |ev| { let v = event_target_checked(&ev); sig.update(|s| s.input_via_guest_tools = v) }/>
                    "Keyboard and pointer through the guest tools while they run (QEMU's input before they start)"
                </label>
                <label>"Guest tools port name"
                    <input type="text" name="guest_tools_port" prop:value=move || sig.get().guest_tools_port
                        on:change=move |ev| { let v = event_target_value(&ev); sig.update(|s| s.guest_tools_port = v) }/>
                </label>
                <label>"Wait for the guest tools (ms)"
                    <input type="number" min="0" max="30000" name="guest_tools_wait_ms" prop:value=move || sig.get().guest_tools_wait_ms.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().guest_tools_wait_ms); sig.update(|s| s.guest_tools_wait_ms = v) }/>
                </label>
                <label>"Check again for the guest tools during a session (s, 0 = off)"
                    <input type="number" min="0" max="3600" name="guest_tools_retry_secs" prop:value=move || sig.get().guest_tools_retry_secs.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().guest_tools_retry_secs); sig.update(|s| s.guest_tools_retry_secs = v) }/>
                </label>
                <label>"Longest wait for a guest tools install (s)"
                    <input type="number" min="30" max="7200" name="guest_tools_install_timeout_secs" prop:value=move || sig.get().guest_tools_install_timeout_secs.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().guest_tools_install_timeout_secs); sig.update(|s| s.guest_tools_install_timeout_secs = v) }/>
                </label>
                <label>"Wait before another automatic install attempt on the same VM (s)"
                    <input type="number" min="0" max="86400" name="guest_tools_auto_install_retry_secs" prop:value=move || sig.get().guest_tools_auto_install_retry_secs.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().guest_tools_auto_install_retry_secs); sig.update(|s| s.guest_tools_auto_install_retry_secs = v) }/>
                </label>
                <label>"Guest tools CD image"
                    <input type="text" name="guest_tools_iso" prop:value=move || sig.get().guest_tools_iso
                        on:change=move |ev| { let v = event_target_value(&ev); sig.update(|s| s.guest_tools_iso = v) }/>
                </label>
                <label class="checkbox">
                    <input type="checkbox" name="guest_tools_auto_install" prop:checked=move || sig.get().guest_tools_auto_install
                        on:change=move |ev| { let v = event_target_checked(&ev); sig.update(|s| s.guest_tools_auto_install = v) }/>
                    "Install the guest tools automatically through the QEMU guest agent (Windows MSI; Linux .deb/.rpm/.apk)"
                </label>
                <label>"Virtual display (Windows guests)"
                    <select name="virtual_display" prop:value=move || sig.get().virtual_display
                        on:change=move |ev| { let v = event_target_value(&ev); sig.update(|s| s.virtual_display = v) }>
                        <option value="auto">"Automatic: when the passed-through GPU has no monitor or no outputs"</option>
                        <option value="always">"Always"</option>
                        <option value="never">"Never"</option>
                    </select>
                </label>
                <label>"Clipboard limit (bytes)"
                    <input type="number" min="1" name="clipboard_max_bytes" prop:value=move || sig.get().clipboard_max_bytes.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().clipboard_max_bytes); sig.update(|s| s.clipboard_max_bytes = v) }/>
                </label>
                <label>"Classic console Paste (key presses work at BIOS, installer and unlock prompts; the guest clipboard needs an agent in the guest)"
                    <select name="paste_mode" on:change=move |ev| { let v = event_target_value(&ev); sig.update(|s| s.paste_mode = v) }>
                        <option value="type" selected=move || sig.get().paste_mode == "type">"type as key presses"</option>
                        <option value="clipboard" selected=move || sig.get().paste_mode == "clipboard">"guest clipboard"</option>
                        <option value="both" selected=move || sig.get().paste_mode == "both">"both"</option>
                    </select>
                </label>
                <label>"Paste: pause after each key (ms)"
                    <input type="number" min="0" max="1000" name="paste_delay_ms" prop:value=move || sig.get().paste_delay_ms.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().paste_delay_ms); sig.update(|s| s.paste_delay_ms = v) }/>
                </label>
                <label>"Paste: extra pause after each line (ms)"
                    <input type="number" min="0" max="5000" name="paste_line_delay_ms" prop:value=move || sig.get().paste_line_delay_ms.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().paste_line_delay_ms); sig.update(|s| s.paste_line_delay_ms = v) }/>
                </label>
                <label>"Paste: longest text (characters)"
                    <input type="number" min="1" max="1000000" name="paste_max_chars" prop:value=move || sig.get().paste_max_chars.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().paste_max_chars); sig.update(|s| s.paste_max_chars = v) }/>
                </label>
                <label>"Paste: ask before typing more than (characters; 0 = never ask)"
                    <input type="number" min="0" name="paste_confirm_chars" prop:value=move || sig.get().paste_confirm_chars.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().paste_confirm_chars); sig.update(|s| s.paste_confirm_chars = v) }/>
                </label>
                <label class="checkbox">
                    <input type="checkbox" name="paste_unicode_keysyms" prop:checked=move || sig.get().paste_unicode_keysyms
                        on:change=move |ev| { let v = event_target_checked(&ev); sig.update(|s| s.paste_unicode_keysyms = v) }/>
                    "Paste: try characters outside Latin-1 as Unicode keysyms (typed only when the VM's keyboard layout has them)"
                </label>
                <label>"Audio bitrate (kbit/s, Opus)"
                    <input type="number" min="6" max="510" name="audio_bitrate_kbps" prop:value=move || sig.get().audio_bitrate_kbps.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().audio_bitrate_kbps); sig.update(|s| s.audio_bitrate_kbps = v) }/>
                </label>
                <WanFields sig=sig/>
                <MobileFields sig=sig/>
                <ClusterFields sig=sig/>
                <RecordingFields sig=sig/>
                <RedirectFields sig=sig/>
                <ContainerFields sig=sig/>
                <HostDesktopFields sig=sig/>
                <label>"Audio frame length (ms; 5, 10, 20, 40 or 60)"
                    <input type="number" min="5" max="60" name="audio_frame_ms" prop:value=move || sig.get().audio_frame_ms.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().audio_frame_ms); sig.update(|s| s.audio_frame_ms = v) }/>
                </label>
                <label class="checkbox">
                    <input type="checkbox" name="shm_frames" prop:checked=move || sig.get().shm_frames
                        on:change=move |ev| { let v = event_target_checked(&ev); sig.update(|s| s.shm_frames = v) }/>
                    "Frame ring for the native viewer on this node (raw frames, no encode; applies at the next VM start)"
                </label>
                <label>"Frame ring directory (tmpfs or hugetlbfs)"
                    <input type="text" name="shm_frames_dir" prop:value=move || sig.get().shm_frames_dir
                        on:change=move |ev| { let v = event_target_value(&ev); sig.update(|s| s.shm_frames_dir = v) }/>
                </label>
                <label>"Frame ring size (MiB, power of two; 128 fits three 4K frames)"
                    <input type="number" min="4" max="1024" name="shm_frames_size_mib" prop:value=move || sig.get().shm_frames_size_mib.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().shm_frames_size_mib); sig.update(|s| s.shm_frames_size_mib = v) }/>
                </label>
                <label>"Frame ring slots"
                    <input type="number" min="2" max="8" name="shm_frames_slots" prop:value=move || sig.get().shm_frames_slots.to_string()
                        on:change=move |ev| { let v = num(&ev, sig.get().shm_frames_slots); sig.update(|s| s.shm_frames_slots = v) }/>
                </label>
                <label>"Native viewer socket"
                    <input type="text" name="local_socket" prop:value=move || sig.get().local_socket
                        on:change=move |ev| { let v = event_target_value(&ev); sig.update(|s| s.local_socket = v) }/>
                </label>
                <ProfileFields name="desktop" sig=sig/>
                <ProfileFields name="console" sig=sig/>
                <ProfileFields name="gaming" sig=sig/>
                <button id="hxc-settings-save" class="btn btn-primary" on:click=save>"Save"</button>
            </form>
            })}
        </div>
    }
}

//! Gaming VM: a five-step wizard (GPU, size, install media, Windows account, games and remote play) with a plan
//! preview. The host check, the anti-cheat table and the node defaults all come from the API.

use super::shared::plain_error;
use crate::api;
use crate::api::passthrough as pt;
use crate::ui2::components::{Banner, Btn, LinkBtn, PageHead};
use crate::ui2::links;
use leptos::*;

fn opt_u64(s: &str) -> Option<u64> {
    s.trim().parse().ok()
}

/// Which of the wizard's required inputs are still empty, in the order the steps show them.
pub fn missing_inputs(
    name: &str,
    windows_iso: &str,
    virtio_iso: &str,
    username: &str,
    password: &str,
) -> Vec<&'static str> {
    let mut m = Vec::new();
    if name.trim().is_empty() {
        m.push("a name");
    }
    if windows_iso.is_empty() {
        m.push("the Windows 11 ISO");
    }
    if virtio_iso.is_empty() {
        m.push("the virtio-win ISO");
    }
    if username.trim().is_empty() {
        m.push("a Windows account name");
    }
    if password.is_empty() {
        m.push("a Windows password");
    }
    m
}

fn games_list(s: &str) -> Vec<String> {
    s.split([',', '\n'])
        .map(|g| g.trim().to_string())
        .filter(|g| !g.is_empty())
        .collect()
}

#[component]
fn Step(n: &'static str, title: &'static str, children: Children) -> impl IntoView {
    view! { <section class="card"><div class="card-h"><span class="step act">{n}</span>{title}</div><div class="card-b">{children()}</div></section> }
}

#[component]
pub fn GamingVmPage() -> impl IntoView {
    let report = create_rw_signal(None::<pt::GamingReport>);
    let opts = create_rw_signal(None::<api::VmHostOptions>);
    let settings = create_rw_signal(None::<pt::GamingSettings>);
    let compat = create_rw_signal(Vec::<pt::CompatEntry>::new());
    let error = create_rw_signal(None::<String>);
    let notice = create_rw_signal(None::<String>);
    let plan = create_rw_signal(None::<pt::GamingPlan>);
    let busy = create_rw_signal(false);
    let name = create_rw_signal("windows-gaming".to_string());
    let gpu = create_rw_signal(String::new());
    let allow_display_loss = create_rw_signal(false);
    let vcpus = create_rw_signal(String::new());
    let memory = create_rw_signal(String::new());
    let disk = create_rw_signal(String::new());
    let storage = create_rw_signal(String::new());
    let windows_iso = create_rw_signal(String::new());
    let virtio_iso = create_rw_signal(String::new());
    let windows_url = create_rw_signal(String::new());
    let username = create_rw_signal(String::new());
    let password = create_rw_signal(String::new());
    let product_key = create_rw_signal(String::new());
    let edition = create_rw_signal(String::new());
    let timezone = create_rw_signal(String::new());
    let games = create_rw_signal(String::new());
    let vbs = create_rw_signal(true);
    let hugepages = create_rw_signal(true);
    let start = create_rw_signal(true);
    let remote_steam = create_rw_signal(false);
    let remote_moonlight = create_rw_signal(false);
    let edit_settings = create_rw_signal(pt::GamingSettings::default());

    let reload_isos = move || {
        spawn_local(async move {
            if let Ok(o) = api::get_vm_host_options().await {
                let find = |needle: &str| {
                    o.isos
                        .iter()
                        .find(|i| !i.downloading && i.name.to_lowercase().contains(needle))
                        .map(|i| i.path.clone())
                };
                if horcrux_ui_base::while_mounted!(virtio_iso.try_get_untracked()).is_empty() {
                    if let Some(p) = find("virtio") {
                        let _ = virtio_iso.try_set(p);
                    }
                }
                if horcrux_ui_base::while_mounted!(windows_iso.try_get_untracked()).is_empty() {
                    if let Some(p) = find("win").filter(|p| !p.to_lowercase().contains("virtio")) {
                        let _ = windows_iso.try_set(p);
                    }
                }
                let _ = opts.try_set(Some(o));
            }
        });
    };

    spawn_local(async move {
        match pt::gaming_check().await {
            Ok(g) => {
                if let Some(best) = g
                    .gpus
                    .iter()
                    .find(|c| c.verdict == "ready")
                    .or_else(|| g.gpus.iter().find(|c| c.verdict == "ready-with-warnings"))
                {
                    let _ = gpu.try_set(best.address.clone());
                }
                let _ = vcpus.try_set(g.suggested_vcpus.to_string());
                let _ = vbs.try_set(g.nested_virt);
                let _ = report.try_set(Some(g));
            }
            Err(e) => {
                let _ = error.try_set(Some(format!(
                    "The host check failed: {}",
                    plain_error(&e.message)
                )));
            }
        }
        match pt::gaming_settings().await {
            Ok(s) => {
                let _ = disk.try_set(s.default_disk_gb.to_string());
                let _ = hugepages.try_set(s.hugepages_kb != 0);
                let _ = timezone.try_set(s.timezone.clone());
                if let Some(g) = horcrux_ui_base::while_mounted!(report.try_get_untracked()) {
                    let _ = vbs.try_set(
                        g.nested_virt && s.vbs && (!g.host_is_vm || s.vbs_on_virtual_host),
                    );
                }
                let _ = edit_settings.try_set(s.clone());
                let _ = settings.try_set(Some(s));
            }
            Err(e) => {
                let _ = error.try_set(Some(format!(
                    "Could not read the wizard defaults: {}",
                    plain_error(&e.message)
                )));
            }
        }
        if let Ok(c) = pt::gaming_compat().await {
            let _ = compat.try_set(c.games);
        }
    });
    reload_isos();

    let request = move |dry_run: bool| pt::GamingVmRequest {
        name: name.get_untracked().trim().to_string(),
        gpu: Some(gpu.get_untracked()).filter(|g| !g.is_empty()),
        allow_display_loss: allow_display_loss.get_untracked(),
        vcpus: vcpus.get_untracked().trim().parse().ok(),
        memory_mb: opt_u64(&memory.get_untracked()).map(|gb| gb * 1024),
        disk_gb: opt_u64(&disk.get_untracked()),
        storage: Some(storage.get_untracked()).filter(|s| !s.is_empty()),
        bridge: None,
        windows_iso: windows_iso.get_untracked(),
        virtio_iso: virtio_iso.get_untracked(),
        username: username.get_untracked().trim().to_string(),
        password: password.get_untracked(),
        product_key: Some(product_key.get_untracked().trim().to_string()).filter(|k| !k.is_empty()),
        image_name: Some(edition.get_untracked().trim().to_string()).filter(|k| !k.is_empty()),
        ui_language: None,
        input_locale: None,
        timezone: Some(timezone.get_untracked().trim().to_string()).filter(|k| !k.is_empty()),
        evdev: vec![],
        hugepages: Some(hugepages.get_untracked()),
        vbs: Some(vbs.get_untracked()),
        games: games_list(&games.get_untracked()),
        remote_play: {
            use horcrux_common::remote_play::{RemotePlayClient, VmRemotePlay};
            let mut clients = Vec::new();
            if remote_steam.get_untracked() {
                clients.push(RemotePlayClient::Steam);
            }
            if remote_moonlight.get_untracked() {
                clients.push(RemotePlayClient::Moonlight);
            }
            (!clients.is_empty()).then(|| VmRemotePlay {
                enabled: true,
                clients,
                ..Default::default()
            })
        },
        start: start.get_untracked(),
        dry_run,
    };

    let submit = move |dry_run: bool| {
        error.set(None);
        notice.set(None);
        let m = missing_inputs(
            &name.get_untracked(),
            &windows_iso.get_untracked(),
            &virtio_iso.get_untracked(),
            &username.get_untracked(),
            &password.get_untracked(),
        );
        if !m.is_empty() && !dry_run {
            error.set(Some(format!("Still needed: {}.", m.join(", "))));
            return;
        }
        let req = request(dry_run);
        busy.set(true);
        spawn_local(async move {
            match pt::create_gaming_vm(&req).await {
                Ok(p) if p.created => {
                    links::go(&format!("/vms/{}", urlencoding::encode(&p.config.id)));
                }
                Ok(p) => {
                    let _ = plan.try_set(Some(p));
                    let _ = busy.try_set(false);
                }
                Err(e) => {
                    let _ = error.try_set(Some(plain_error(&e.message)));
                    let _ = busy.try_set(false);
                }
            }
        });
    };

    let download = move |url: String| {
        error.set(None);
        spawn_local(async move {
            match api::download_iso(&url, None, "", None).await {
                Ok(f) => {
                    let _ = notice.try_set(Some(format!(
                        "Downloading {} into the ISO library; pick it when it is complete.",
                        f.name
                    )));
                    reload_isos();
                }
                Err(e) => {
                    let _ = error.try_set(Some(format!("Download: {}", plain_error(&e.message))));
                }
            }
        });
    };
    let save_settings = move |_| {
        let s = edit_settings.get_untracked();
        spawn_local(async move {
            match pt::save_gaming_settings(&s).await {
                Ok(s) => {
                    let _ = settings.try_set(Some(s));
                    let _ = notice.try_set(Some("Wizard defaults saved.".into()));
                }
                Err(e) => {
                    let _ = error.try_set(Some(format!("Defaults: {}", plain_error(&e.message))));
                }
            }
        });
    };

    let iso_options = move |selected: RwSignal<String>| {
        opts.get()
            .map(|o| {
                o.isos
                    .into_iter()
                    .map(|i| {
                        let p = i.path.clone();
                        let p2 = p.clone();
                        let label = if i.downloading { format!("{} (downloading…)", i.name) } else { i.name.clone() };
                        view! { <option value=p selected=move || selected.get() == p2 disabled=i.downloading>{label}</option> }
                    })
                    .collect_view()
            })
            .unwrap_or_default()
    };

    let text_setting = move |id: &'static str,
                             label: &'static str,
                             get: fn(&pt::GamingSettings) -> String,
                             set: fn(&mut pt::GamingSettings, String)| {
        view! {
            <label for=id>{label}</label>
            <input id=id class="in" type="text" prop:value=move || get(&edit_settings.get()) on:input=move |ev| edit_settings.update(|s| set(s, event_target_value(&ev)))/>
        }
    };
    let num_setting = move |id: &'static str,
                            label: &'static str,
                            get: fn(&pt::GamingSettings) -> u64,
                            set: fn(&mut pt::GamingSettings, u64)| {
        view! {
            <label for=id>{label}</label>
            <input id=id class="in" type="number" prop:value=move || get(&edit_settings.get()).to_string() on:input=move |ev| { if let Ok(v) = event_target_value(&ev).parse() { edit_settings.update(|s| set(s, v)) } }/>
        }
    };

    view! {
        <div class="page" id="gaming-wizard" data-testid="gaming-wizard">
            <div class="faint" style="margin-bottom:4px"><a href="/vms" rel=links::rel("/vms")>"Virtual machines"</a>" › New gaming VM"</div>
            <PageHead title="Create a gaming VM" sub="Windows 11 with the chosen GPU handed to it while it runs, pinned vCPUs, Secure Boot, TPM 2.0 and VBS, and an unattended install. The hypervisor is not hidden: games whose anti-cheat refuses VMs keep refusing (table below)."/>
            {move || error.get().map(|e| view! { <div style="margin-bottom:10px" id="gaming-error" data-testid="gaming-error"><Banner kind="crit">{e}</Banner></div> })}
            {move || notice.get().map(|n| view! { <div style="margin-bottom:10px" id="gaming-notice"><Banner kind="info">{n}</Banner></div> })}
            <div style="display:grid;gap:12px;max-width:980px">
            <Step n="1" title="GPU">
                {move || report.get().map(|g| {
                    let missing: Vec<&str> = [
                        (!g.kvm).then_some("KVM (enable VT-x / AMD-V in the firmware)"),
                        (!g.secure_boot_firmware).then_some("Secure Boot UEFI firmware (OVMF)"),
                        (!g.swtpm).then_some("swtpm (TPM 2.0)"),
                        g.iso_tool.is_empty().then_some("an ISO builder (xorriso)"),
                    ].into_iter().flatten().collect();
                    let g2 = g.clone();
                    view! {
                        {(!missing.is_empty()).then(|| view! { <div id="gaming-missing" style="margin-bottom:8px"><Banner kind="crit">{format!("This host is missing: {}.", missing.join(", "))}</Banner></div> })}
                        {(!g.nested_virt).then(|| view! { <div id="gaming-nested" style="margin-bottom:8px"><Banner kind="warn">{format!("VBS / Memory Integrity is unavailable: {}", g.nested_virt_problem)}</Banner></div> })}
                        {(g.nested_virt && g.host_is_vm).then(|| view! { <div id="gaming-host-vm" style="margin-bottom:8px"><Banner kind="warn">"This Horcrux host is itself a virtual machine: with VBS, Windows' hypervisor would run a third level deep, and on many clouds and CPUs Windows then restarts in a loop at boot. VBS stays off unless you turn it on."</Banner></div> })}
                        <div style="display:grid;gap:8px" id="gaming-gpu-pick" role="radiogroup" aria-label="GPU">
                            {g.gpus.iter().map(|c| {
                                let a = c.address.clone();
                                let a2 = a.clone();
                                let usable = c.verdict != "blocked";
                                let verdict = match c.verdict.as_str() {
                                    "ready" => "ready",
                                    "ready-with-warnings" => "usable, see notes",
                                    "single-gpu" => "the host's only screen (single-GPU passthrough)",
                                    _ => "not usable",
                                };
                                let label = format!("{} {} {}:{}", c.address, c.vendor_name, c.vendor_id, c.device_id);
                                let outputs = if c.has_outputs == Some(false) { ", no display outputs" } else { "" };
                                view! {
                                    <label class="row" data-addr=a.clone()>
                                        <input type="radio" class="cb" name="gaming-gpu" value=a.clone() disabled=!usable prop:checked=move || gpu.get() == a on:change=move |_| gpu.set(a2.clone())/>
                                        <span><b>{label}</b>{format!(" · {verdict}{outputs}")}
                                            <span class="faint">{c.reasons.iter().map(|r| format!(" — {r}")).collect::<String>()}</span></span>
                                    </label>
                                }
                            }).collect_view()}
                            <label class="row"><input type="radio" class="cb" name="gaming-gpu" id="gaming-gpu-none" prop:checked=move || gpu.get().is_empty() on:change=move |_| gpu.set(String::new())/>
                                "No GPU yet (install Windows first, add the GPU on the VM's Hardware tab later)"</label>
                        </div>
                        {move || {
                            let single = g2.gpus.iter().any(|c| c.address == gpu.get() && c.verdict == "single-gpu");
                            single.then(|| view! {
                                <label class="row" id="gaming-single-gpu" style="margin-top:8px"><input type="checkbox" class="cb" prop:checked=move || allow_display_loss.get() on:change=move |e| allow_display_loss.set(event_target_checked(&e))/>
                                    "Single-GPU passthrough: this machine's screen and desktop stop while the VM runs and come back when Windows shuts down."</label>
                            })
                        }}
                    }
                })}
                {move || report.get().is_none().then(|| view! { <p class="muted">"Checking this node's GPUs…"</p> })}
            </Step>
            <Step n="2" title="Size">
                <div class="frm">
                    <label for="gaming-name">"Name"</label><input id="gaming-name" class="in" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                    <label for="gaming-vcpus">"vCPUs (pinned)"</label>
                    <div><input id="gaming-vcpus" class="in" style="width:100%" type="number" min="2" prop:value=move || vcpus.get() on:input=move |e| vcpus.set(event_target_value(&e))/>
                        <div class="hintt" style="margin-top:4px">{move || report.get().map(|g| format!("Suggested: {} on host CPUs {} (performance cores / one CCD).", g.suggested_vcpus, g.suggested_pinning))}</div></div>
                    <label for="gaming-memory">"Memory (GiB)"</label>
                    <div><input id="gaming-memory" class="in" style="width:100%" type="number" min="4" placeholder="auto" prop:value=move || memory.get() on:input=move |e| memory.set(event_target_value(&e))/><div class="hintt" style="margin-top:4px">"Empty = automatic: half the host's memory, capped."</div></div>
                    <label for="gaming-disk">"System disk (GiB)"</label><input id="gaming-disk" class="in" type="number" min="64" prop:value=move || disk.get() on:input=move |e| disk.set(event_target_value(&e))/>
                    <label for="gaming-storage">"Disk storage"</label>
                    <select id="gaming-storage" class="in" on:change=move |e| storage.set(event_target_value(&e))>
                        <option value="">"VM storage directory"</option>
                        {move || opts.get().map(|o| o.storage_pools.into_iter().map(|p| view! { <option value=p.id.clone()>{format!("{} ({}, {} GiB free)", p.name, p.storage_type, p.available)}</option> }).collect_view())}
                    </select>
                    <label>"Options"</label>
                    <div style="display:grid;gap:6px">
                        <label class="row"><input type="checkbox" class="cb" id="gaming-hugepages" prop:checked=move || hugepages.get() on:change=move |e| hugepages.set(event_target_checked(&e))/>"Huge pages for guest memory"</label>
                        <label class="row"><input type="checkbox" class="cb" id="gaming-vbs" prop:checked=move || vbs.get() on:change=move |e| vbs.set(event_target_checked(&e))/>"VBS / Memory Integrity (needs nested virtualisation; some anti-cheats ask for it)"</label>
                    </div>
                </div>
            </Step>
            <Step n="3" title="Installation media">
                <div class="frm">
                    <label for="gaming-windows-iso">"Windows 11 ISO"</label>
                    <div>
                        <select id="gaming-windows-iso" class="in" style="width:100%" on:change=move |e| windows_iso.set(event_target_value(&e))>
                            <option value="">"pick from the ISO library…"</option>
                            {move || iso_options(windows_iso)}
                        </select>
                        <div class="hintt" style="margin-top:4px">"Get it from Microsoft: open "
                            {move || settings.get().map(|s| view! { <a id="gaming-ms-page" href=s.windows_download_page.clone() target="_blank" rel="noopener">"the Windows 11 download page"</a> })}
                            " (or the "
                            {move || settings.get().map(|s| view! { <a id="gaming-eval-page" href=s.windows_eval_page.clone() target="_blank" rel="noopener">"90-day evaluation"</a> })}
                            "), choose the 64-bit ISO and paste its download link below; it goes straight into the ISO library. Or upload your own ISO."</div>
                    </div>
                    <label for="gaming-windows-url">"Download link"</label>
                    <div class="row" style="flex-wrap:wrap">
                        <input id="gaming-windows-url" class="in grow" type="url" prop:value=move || windows_url.get() on:input=move |e| windows_url.set(event_target_value(&e))/>
                        <Btn on_click=Callback::new(move |_| { let u = windows_url.get_untracked().trim().to_string(); if u.is_empty() { error.set(Some("Paste the download link Microsoft's page gave you first.".into())) } else { download(u) } })>"Download to the library"</Btn>
                        <Btn on_click=Callback::new(move |_| { if let Some(s) = settings.get_untracked() { download(s.windows_eval_iso_url) } })>"Get the 90-day evaluation ISO"</Btn>
                        <LinkBtn href="/storage/isos".to_string()>"ISO library"</LinkBtn>
                    </div>
                    <label for="gaming-virtio-iso">"virtio-win drivers ISO"</label>
                    <div class="row" style="flex-wrap:wrap">
                        <select id="gaming-virtio-iso" class="in grow" on:change=move |e| virtio_iso.set(event_target_value(&e))>
                            <option value="">"pick from the ISO library…"</option>
                            {move || iso_options(virtio_iso)}
                        </select>
                        <Btn on_click=Callback::new(move |_| { if let Some(s) = settings.get_untracked() { download(s.virtio_win_url) } })>"Download the stable virtio-win ISO"</Btn>
                        <Btn on_click=Callback::new(move |_| reload_isos())>"Refresh list"</Btn>
                    </div>
                </div>
            </Step>
            <Step n="4" title="Windows">
                <div class="frm">
                    <label for="gaming-user">"Account name"</label><input id="gaming-user" class="in" autocomplete="off" prop:value=move || username.get() on:input=move |e| username.set(event_target_value(&e))/>
                    <label for="gaming-password">"Password"</label>
                    <div><input id="gaming-password" class="in" style="width:100%" type="password" autocomplete="new-password" prop:value=move || password.get() on:input=move |e| password.set(event_target_value(&e))/><div class="hintt" style="margin-top:4px">"Only written to the one-time answer disc, which is deleted once Windows is installed."</div></div>
                    <label for="gaming-key">"Product key (optional)"</label>
                    <div><input id="gaming-key" class="in" style="width:100%" prop:value=move || product_key.get() on:input=move |e| product_key.set(event_target_value(&e))/><div class="hintt" style="margin-top:4px">"25 characters. Empty = no key now; activate later in Windows."</div></div>
                    <label for="gaming-edition">"Edition (optional)"</label><input id="gaming-edition" class="in" placeholder="Windows 11 Pro" prop:value=move || edition.get() on:input=move |e| edition.set(event_target_value(&e))/>
                    <label for="gaming-tz">"Time zone"</label><input id="gaming-tz" class="in" placeholder="Pacific Standard Time" prop:value=move || timezone.get() on:input=move |e| timezone.set(event_target_value(&e))/>
                </div>
            </Step>
            <Step n="5" title="Games and remote play">
                <div class="frm">
                    <label for="gaming-games">"Games you plan to play"</label>
                    <div><textarea id="gaming-games" class="in" rows="2" style="width:100%" placeholder="Counter-Strike 2, Valorant" prop:value=move || games.get() on:input=move |e| games.set(event_target_value(&e))></textarea><div class="hintt" style="margin-top:4px">"Comma separated; checked against the anti-cheat table below before anything is created."</div></div>
                    <label>"Remote play"</label>
                    <div style="display:grid;gap:6px">
                        <label class="row"><input type="checkbox" class="cb" id="gaming-remote-steam" prop:checked=move || remote_steam.get() on:change=move |e| remote_steam.set(event_target_checked(&e))/>"Steam Remote Play ready (network card on the LAN, Wake-on-LAN, guest set up for it)"</label>
                        <label class="row"><input type="checkbox" class="cb" id="gaming-remote-moonlight" prop:checked=move || remote_moonlight.get() on:change=move |e| remote_moonlight.set(event_target_checked(&e))/>"Also Moonlight clients (install Sunshine in Windows yourself; Horcrux opens the network for it)"</label>
                    </div>
                    <label>"When"</label>
                    <label class="row"><input type="checkbox" class="cb" id="gaming-start" prop:checked=move || start.get() on:change=move |e| start.set(event_target_checked(&e))/>"Start the VM and install Windows right away"</label>
                </div>
                <div class="row" style="margin-top:12px;justify-content:flex-end">
                    <LinkBtn href="/vms".to_string()>"Cancel"</LinkBtn>
                    <Btn testid="gaming-preview" disabled=busy on_click=Callback::new(move |_| submit(true))>"Check plan"</Btn>
                    <Btn kind="pri" testid="gaming-create" disabled=busy on_click=Callback::new(move |_| submit(false))>{move || if busy.get() { "Working…" } else { "Create gaming VM" }}</Btn>
                </div>
            </Step>
            {move || plan.get().map(|p| view! {
                <section class="card" id="gaming-plan" data-testid="gaming-plan"><div class="card-h">"Plan"</div><div class="card-b">
                    <div class="kv" id="gaming-plan-summary">
                        <div class="k">"Size"</div><div>{format!("{} vCPUs, {} GiB memory, {} GiB disk", p.config.cpus, p.config.memory / 1024, p.config.disk_size)}</div>
                        <div class="k">"Windows"</div><div>{format!("computer name {}, account {}", p.unattend.computer_name, p.unattend.username)}</div>
                        <div class="k">"GPU"</div><div>{p.config.hardware.hostpci.first().map(|h| h.device.clone()).unwrap_or_else(|| "none".into())}</div>
                        <div class="k">"Security"</div><div>{format!("Secure Boot {}, TPM 2.0 {}, VBS {}", p.config.hardware.secure_boot, p.config.hardware.tpm, p.config.hardware.adv.nested_virt)}</div>
                    </div>
                    {(!p.warnings.is_empty()).then(|| view! { <div id="gaming-plan-warnings" style="margin-top:8px"><Banner kind="warn">{p.warnings.join(" ")}</Banner></div> })}
                    <ul id="gaming-plan-notes">{p.notes.iter().map(|n| view! { <li>{n.clone()}</li> }).collect_view()}</ul>
                </div></section>
            })}
            <details class="card"><summary class="card-h" style="cursor:pointer">"Online games and anti-cheat in a VM"</summary>
                <div class="card-b" style="overflow-x:auto">
                <table class="tbl" id="gaming-compat">
                    <thead><tr><th>"Game"</th><th>"Anti-cheat"</th><th>"In this VM"</th><th>"On the host (Steam)"</th><th>"Note"</th><th>"Source, checked"</th></tr></thead>
                    <tbody>
                        {move || compat.get().into_iter().map(|g| view! {
                            <tr>
                                <td>{g.title.clone()}</td><td>{g.anti_cheat.clone()}</td>
                                <td>{match g.vm_status.as_str() {
                                    "works" => "works".to_string(),
                                    "works-if" => format!("works with {}", g.requires.join(", ")),
                                    "blocked-by-publisher" => "blocked by the publisher".to_string(),
                                    _ => "unknown".to_string(),
                                }}</td>
                                <td>{g.host_status.clone()}</td><td>{g.note.clone()}</td>
                                <td><a href=g.source_url.clone() target="_blank" rel="noopener">{g.source.clone()}</a>{format!(" ({})", g.checked_on)}</td>
                            </tr>
                        }).collect_view()}
                    </tbody>
                </table></div>
            </details>
            <details class="card" id="gaming-settings"><summary class="card-h" style="cursor:pointer">"Wizard defaults for this node"</summary>
                <div class="card-b"><div class="frm">
                    {text_setting("gs-ms-page", "Windows download page", |s| s.windows_download_page.clone(), |s, v| s.windows_download_page = v)}
                    {text_setting("gs-eval-page", "Windows evaluation page", |s| s.windows_eval_page.clone(), |s, v| s.windows_eval_page = v)}
                    {text_setting("gs-eval-iso", "Evaluation ISO link", |s| s.windows_eval_iso_url.clone(), |s, v| s.windows_eval_iso_url = v)}
                    {text_setting("gs-virtio-url", "virtio-win ISO URL", |s| s.virtio_win_url.clone(), |s, v| s.virtio_win_url = v)}
                    {num_setting("gs-mem-cap", "Default memory cap (MB)", |s| s.default_memory_cap_mb, |s, v| s.default_memory_cap_mb = v)}
                    {num_setting("gs-mem-min", "Minimum memory (MB)", |s| s.min_memory_mb, |s, v| s.min_memory_mb = v)}
                    {num_setting("gs-disk", "Default disk (GiB)", |s| s.default_disk_gb, |s, v| s.default_disk_gb = v)}
                    {num_setting("gs-disk-min", "Minimum disk (GiB)", |s| s.min_disk_gb, |s, v| s.min_disk_gb = v)}
                    {num_setting("gs-huge", "Huge page size (KiB, 0 = off)", |s| s.hugepages_kb, |s, v| s.hugepages_kb = v)}
                    {text_setting("gs-smbios-mfr", "SMBIOS manufacturer", |s| s.smbios_manufacturer.clone(), |s, v| s.smbios_manufacturer = v)}
                    {text_setting("gs-smbios-product", "SMBIOS product", |s| s.smbios_product.clone(), |s, v| s.smbios_product = v)}
                    {text_setting("gs-smbios-family", "SMBIOS family", |s| s.smbios_family.clone(), |s, v| s.smbios_family = v)}
                    {text_setting("gs-smbios-version", "SMBIOS version", |s| s.smbios_version.clone(), |s, v| s.smbios_version = v)}
                    {text_setting("gs-lang", "Windows language", |s| s.ui_language.clone(), |s, v| s.ui_language = v)}
                    {text_setting("gs-input", "Keyboard layout", |s| s.input_locale.clone(), |s, v| s.input_locale = v)}
                    {text_setting("gs-tz", "Time zone", |s| s.timezone.clone(), |s, v| s.timezone = v)}
                    {num_setting("gs-index", "install.wim image index", |s| s.image_index as u64, |s, v| s.image_index = v as u32)}
                    {text_setting("gs-letters", "Driver disc letters", |s| s.driver_search_letters.clone(), |s, v| s.driver_search_letters = v)}
                    {num_setting("gs-bootkey", "Boot key seconds", |s| s.boot_key_secs as u64, |s, v| s.boot_key_secs = v as u32)}
                    {num_setting("gs-poll", "Answer disc check interval (s)", |s| s.unattend_poll_secs, |s, v| s.unattend_poll_secs = v)}
                    <label>"VBS"</label>
                    <div style="display:grid;gap:6px">
                        <label class="row"><input type="checkbox" class="cb" id="gs-vbs" prop:checked=move || edit_settings.get().vbs on:change=move |e| { let c = event_target_checked(&e); edit_settings.update(|s| s.vbs = c) }/>"VBS on by default"</label>
                        <label class="row"><input type="checkbox" class="cb" id="gs-vbs-vhost" prop:checked=move || edit_settings.get().vbs_on_virtual_host on:change=move |e| { let c = event_target_checked(&e); edit_settings.update(|s| s.vbs_on_virtual_host = c) }/>"…even when this host is itself a VM"</label>
                    </div>
                </div>
                <div class="row" style="margin-top:10px"><Btn kind="pri" testid="gs-save" on_click=Callback::new(save_settings)>"Save defaults"</Btn></div></div>
            </details>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_inputs_lists_in_step_order() {
        assert_eq!(
            missing_inputs("x", "", "", "", ""),
            vec![
                "the Windows 11 ISO",
                "the virtio-win ISO",
                "a Windows account name",
                "a Windows password"
            ]
        );
        assert!(missing_inputs("x", "/a.iso", "/v.iso", "me", "pw").is_empty());
        assert_eq!(missing_inputs(" ", "/a", "/v", "u", "p"), vec!["a name"]);
    }

    #[test]
    fn games_split_on_commas_and_lines() {
        assert_eq!(
            games_list("Valorant, Counter-Strike 2\n Fortnite ,,"),
            vec!["Valorant", "Counter-Strike 2", "Fortnite"]
        );
    }
}

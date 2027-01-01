//! Create a container: what runs it and from which image, how big, when. Docker, Podman, LXC, LXD and Incus on one
//! page; only runtimes that work on this node are offered, and the page says what to do when none does. The request
//! building and the LXC options are the classic page's tested functions.

use super::shared::plain_error;
use crate::api;
use crate::pages::container_create::{build_request, choose_runtime, LxcForm};
use crate::ui2::components::{Banner, Btn, LinkBtn, PageHead};
use crate::ui2::icons::Icon;
use crate::ui2::live::use_live;
use crate::ui2::ui::use_ui;
use crate::ui2::{fmt, links};
use leptos::*;

/// An image that exits at once unless it is given a command.
pub fn exits_without_command(image: &str, runtime: &str) -> bool {
    if !matches!(runtime, "docker" | "podman") {
        return false;
    }
    let base = image.rsplit('/').next().unwrap_or(image);
    let name = base.split([':', '@']).next().unwrap_or(base).to_lowercase();
    matches!(
        name.as_str(),
        "alpine"
            | "busybox"
            | "ubuntu"
            | "debian"
            | "fedora"
            | "archlinux"
            | "rockylinux"
            | "almalinux"
            | "centos"
            | "amazonlinux"
            | "scratch"
    )
}

#[component]
fn Num(
    label: &'static str,
    id: &'static str,
    value: RwSignal<u64>,
    #[prop(into)] steps: Signal<Vec<u64>>,
    unit: &'static str,
    #[prop(default = 1.0)] scale: f64,
    #[prop(into)] shown: Signal<String>,
) -> impl IntoView {
    let _ = shown; // the number box carries the value; the prop stays for callers
    view! {
        <label for=id>{label}</label>
        <div class="row nw">
            <input type="range" class="grow" id=id min="0" prop:max=move || steps.with(|s| s.len().saturating_sub(1)).to_string() step="1" data-testid=id aria-label=label
                prop:value=move || steps.with(|s| s.iter().enumerate().min_by_key(|(_, x)| (**x as i64 - value.get() as i64).abs()).map(|(i, _)| i).unwrap_or(0)).to_string()
                on:input=move |e| { let i: usize = event_target_value(&e).parse().unwrap_or(0); if let Some(v) = steps.with(|s| s.get(i).copied()) { value.set(v) } }/>
            <input type="number" class="in" style="width:84px" min="0" step={if scale > 1.0 { "0.5" } else { "1" }} data-testid=format!("{id}-num") aria-label=format!("{label} in {unit}")
                prop:value=move || { let v = value.get() as f64 / scale; if v.fract().abs() < 0.001 { format!("{}", v as u64) } else { format!("{v:.1}") } }
                on:change=move |e| { if let Ok(x) = event_target_value(&e).trim().parse::<f64>() { value.set((x * scale).round().max(1.0) as u64) } }/>
            <span class="muted" style="min-width:34px">{unit}</span>
        </div>
    }
}

#[component]
pub fn CreateContainerPage() -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let name = create_rw_signal(String::new());
    let name_touched = create_rw_signal(false);
    let runtime = create_rw_signal(String::new());
    let image = create_rw_signal(super::shared::query("template").unwrap_or_default());
    let cpus = create_rw_signal(1u64);
    let memory = create_rw_signal(512u64);
    let disk_gb = create_rw_signal(8u64);
    let disk_limit = create_rw_signal(false);
    let env = create_rw_signal(String::new());
    let ports = create_rw_signal(String::new());
    let volumes = create_rw_signal(String::new());
    let command = create_rw_signal(String::new());
    let start_after = create_rw_signal(true);
    let creating = create_rw_signal(false);
    let error = create_rw_signal(None::<String>);
    let rt_info = create_rw_signal(None::<api::ContainerRuntimes>);
    let rt_error = create_rw_signal(None::<String>);
    let checking = create_rw_signal(true);
    let lxc_form = create_rw_signal(LxcForm {
        unprivileged: true,
        ip_mode: "dhcp".into(),
        ip6_mode: "none".into(),
        swap_mb: "0".into(),
        ..Default::default()
    });
    let lxc_host = create_rw_signal(None::<api::LxcHostInfo>);
    let lxc_templates = create_rw_signal(Vec::<api::LxcTemplate>::new());
    let lxc_catalog = create_rw_signal(Vec::<api::LxcCatalogEntry>::new());
    let local_images = create_rw_signal(Vec::<String>::new());
    let lxc_loaded = create_rw_signal(false);
    let wanted = store_value(super::shared::query("runtime"));

    let load_runtimes = move |refresh: bool| {
        checking.set(true);
        let wanted = horcrux_ui_base::while_mounted!(wanted.try_get_value());
        spawn_local(async move {
            match api::get_container_runtimes(refresh).await {
                Ok(r) => {
                    let host = r.host.clone();
                    let _ = cpus.try_update(|c| *c = (*c).clamp(1, host.cpus.max(1) as u64));
                    let pick = choose_runtime(&r.runtimes, wanted.as_deref(), r.default.as_deref());
                    let _ = runtime.try_set(pick.unwrap_or_default());
                    let _ = rt_error.try_set(None);
                    let _ = rt_info.try_set(Some(r));
                }
                Err(e) => {
                    let _ = rt_error.try_set(Some(plain_error(&e.message)));
                }
            }
            let _ = checking.try_set(false);
        });
    };
    load_runtimes(false);

    // LXC facts load once, when LXC is chosen; local OCI images are offered as suggestions
    create_effect(move |_| {
        let rt = runtime.get();
        if rt == "lxc" && !lxc_loaded.get_untracked() {
            lxc_loaded.set(true);
            spawn_local(async move {
                if let Ok(h) = api::get_lxc_host().await {
                    let preferred = api::get_vm_host_options().await.ok().and_then(|o| {
                        o.default_networks
                            .override_network
                            .or(o.default_networks.qemu)
                    });
                    let pick = preferred
                        .filter(|p| h.bridges.iter().any(|b| &b.name == p))
                        .or_else(|| h.bridges.first().map(|b| b.name.clone()));
                    if let Some(b) = pick {
                        let _ = lxc_form.try_update(|f| {
                            if f.bridge.is_empty() {
                                f.bridge = b;
                            }
                        });
                    }
                    let _ = lxc_host.try_set(Some(h));
                }
                if let Ok(t) = api::get_lxc_templates().await {
                    let _ = lxc_templates.try_set(t);
                }
                if let Ok(c) = api::get_lxc_catalog(None, false).await {
                    let _ = lxc_catalog
                        .try_set(c.into_iter().filter(|e| e.variant == "default").collect());
                }
            });
        }
        if matches!(rt.as_str(), "docker" | "podman") {
            spawn_local(async move {
                if let Ok(i) = api::get_images(&rt).await {
                    let _ = local_images.try_set(
                        i.into_iter()
                            .flat_map(|x| x.repo_tags)
                            .filter(|t| !t.contains("<none>"))
                            .collect(),
                    );
                }
            });
        }
    });

    let available = Signal::derive(move || {
        rt_info
            .get()
            .map(|r| {
                r.runtimes
                    .into_iter()
                    .filter(|p| p.available)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    });
    let unavailable = Signal::derive(move || {
        rt_info
            .get()
            .map(|r| {
                r.runtimes
                    .into_iter()
                    .filter(|p| p.compiled && !p.available)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    });
    let none_available =
        Signal::derive(move || rt_info.with(|r| r.is_some()) && available.get().is_empty());
    let oci = Signal::derive(move || matches!(runtime.get().as_str(), "docker" | "podman"));
    let host = Signal::derive(move || rt_info.get().map(|r| r.host));
    let cpu_steps = Signal::derive(move || {
        crate::components::cpu_steps(host.get().map(|h| h.cpus).unwrap_or(4))
    });
    let mem_steps = Signal::derive(move || {
        crate::components::memory_steps(host.get().map(|h| h.max_vm_memory_mb).unwrap_or(8192))
    });
    let disk_steps = Signal::derive(move || {
        crate::components::disk_steps(
            rt_info
                .get()
                .map(|r| r.lxc_disk_available_gb)
                .filter(|g| *g > 0)
                .unwrap_or(64),
        )
    });
    let name_problem = move || {
        let n = name.get();
        let n = n.trim();
        if n.is_empty() {
            Some("Give it a name".to_string())
        } else if !n
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            Some("Use letters, digits, - _ and . in the name (no spaces)".to_string())
        } else {
            None
        }
    };

    let submit = move || {
        name_touched.set(true);
        error.set(None);
        if let Some(p) = name_problem() {
            error.set(Some(p));
            return;
        }
        let mut req = match build_request(
            &name.get_untracked(),
            &runtime.get_untracked(),
            &image.get_untracked(),
            &memory.get_untracked().to_string(),
            &cpus.get_untracked().to_string(),
            &env.get_untracked(),
            &ports.get_untracked(),
            &volumes.get_untracked(),
            &command.get_untracked(),
        ) {
            Ok(r) => r,
            Err(e) => {
                error.set(Some(e));
                return;
            }
        };
        if runtime.get_untracked() == "lxc" {
            let mut f = lxc_form.get_untracked();
            f.disk_gb = if disk_limit.get_untracked() {
                disk_gb.get_untracked().to_string()
            } else {
                String::new()
            };
            match f.to_options() {
                Ok(o) => req.lxc = Some(o),
                Err(e) => {
                    error.set(Some(e));
                    return;
                }
            }
        }
        creating.set(true);
        let start = start_after.get_untracked();
        spawn_local(async move {
            match api::create_container(&req).await {
                Ok(created) => {
                    live.refresh();
                    if start {
                        if let Err(e) = api::start_container(&created.id).await {
                            let _ = creating.try_set(false);
                            let _ = error.try_set(Some(format!(
                                "The container was created, but starting it failed: {}",
                                plain_error(&e.message)
                            )));
                            return;
                        }
                        ui.ok(format!("{} is starting", created.name));
                    }
                    links::go(&format!("/containers/{}", urlencoding::encode(&created.id)));
                }
                Err(e) => {
                    let _ = creating.try_set(false);
                    let _ = error.try_set(Some(plain_error(&e.message)));
                }
            }
        });
    };

    let lxc = move |f: fn(&mut LxcForm, String), v: String| lxc_form.update(|x| f(x, v));
    let lxc_flag = move |f: fn(&mut LxcForm, bool), v: bool| lxc_form.update(|x| f(x, v));

    view! {
        <div class="page" data-testid="create-ct">
            <div class="faint" style="margin-bottom:4px"><a href="/containers" rel=links::rel("/containers")>"Containers"</a>" › New"</div>
            <PageHead title="Create a container" sub=""/>
            {move || rt_error.get().map(|e| view! { <Banner kind="crit">{format!("Could not ask the node which runtimes work: {e}")}</Banner> })}
            {move || none_available.get().then(|| view! {
                <div class="empty err" data-testid="ct-no-runtime">
                    <h2>"No container runtime is working on this node"</h2>
                    <p>"Install and start one of Docker, Podman, LXC, LXD or Incus on the node, then check again."</p>
                    <ul style="text-align:left">{unavailable.get().into_iter().map(|p| view! { <li><b>{p.label.clone()}</b>": "{p.message.clone().unwrap_or_default()}{p.hint.clone().map(|h| format!(" ({h})")).unwrap_or_default()}</li> }).collect_view()}</ul>
                    <div class="row"><Btn kind="pri" icon="reboot" on_click=Callback::new(move |_| load_runtimes(true))>"Check again"</Btn></div>
                </div>
            })}
            {move || (!none_available.get()).then(|| view! {
            <div class="cols">
                <div style="display:grid;gap:12px">
                    <section class="card"><div class="card-h"><span class="step act">"1"</span>"What is it?"</div><div class="card-b"><div class="frm">
                        <label for="ct-name">"Name"</label>
                        <div>
                            <input class="in" style="width:100%" id="ct-name" data-testid="ct-name" placeholder="e.g. web-01" autofocus prop:value=move || name.get()
                                on:input=move |e| name.set(event_target_value(&e)) on:blur=move |_| name_touched.set(true)/>
                            {move || name_touched.get().then(name_problem).flatten().map(|p| view! { <div class="hintt" style="margin-top:4px;color:var(--crit-text)">{p}</div> })}
                        </div>
                        <label>"Runs on"</label>
                        <div style="display:grid;grid-template-columns:repeat(auto-fit,minmax(140px,1fr));gap:8px" role="radiogroup" aria-label="Runtime">
                            {move || available.get().into_iter().map(|p| { let r = p.runtime.clone(); let r2 = r.clone(); let r3 = r.clone();
                                view! { <button type="button" class="opt" style="text-align:left" class:on=move || runtime.get() == r2 role="radio" aria-checked=move || (runtime.get() == r3).to_string() data-testid=format!("ct-rt-{r}") on:click=move |_| runtime.set(r.clone())>
                                    <div><b style="font-weight:650;color:var(--text)">{p.label.clone()}</b><span>{p.version.clone().map(|v| format!("version {v}")).unwrap_or_default()}</span></div></button> } }).collect_view()}
                        </div>
                        <label for="ct-image">{move || if oci.get() { "Image" } else { "Template" }}</label>
                        <div>
                            <input class="in mono" style="width:100%" id="ct-image" data-testid="ct-image" list="ct-image-list"
                                placeholder=move || if runtime.get() == "lxc" { "gentoo/current/openrc (default) or alpine/3.22" } else { "nginx:alpine" }
                                prop:value=move || image.get() on:input=move |e| image.set(event_target_value(&e))/>
                            <datalist id="ct-image-list">
                                {move || if runtime.get() == "lxc" {
                                    let mut ids: Vec<String> = lxc_templates.get().into_iter().map(|t| format!("{}/{}/{}/{}", t.distro, t.release, t.arch, t.variant)).collect();
                                    ids.extend(lxc_catalog.get().into_iter().map(|e| format!("{}/{}", e.distro, e.release)));
                                    ids.dedup();
                                    ids.into_iter().map(|i| view! { <option value=i.clone()></option> }).collect_view()
                                } else {
                                    local_images.get().into_iter().map(|i| view! { <option value=i.clone()></option> }).collect_view()
                                }}
                            </datalist>
                            {move || (runtime.get() == "lxc").then(|| view! { <div class="faint" style="margin-top:4px">"Downloaded templates are used directly; any other catalog entry is downloaded (SHA-256 verified) when you create. "<a href="/containers/lxc/templates" rel="external">"Manage templates"</a></div> })}
                            {move || (oci.get() && image.get().trim().is_empty()).then(|| view! { <div class="faint" style="margin-top:4px">"A name from a registry (nginx:alpine, docker.io/library/alpine:3.22) or an image already on this node."</div> })}
                        </div>
                    </div>
                    {move || (exits_without_command(&image.get(), &runtime.get()) && command.get().trim().is_empty()).then(|| view! {
                        <div style="margin-top:10px" data-testid="ct-exits-hint"><Banner kind="warn" actions=std::rc::Rc::new(move || Fragment::new(vec![view! { <Btn sm=true testid="ct-keep-running" on_click=Callback::new(move |_| command.set("sleep infinity".into()))>"Keep it running"</Btn> }.into_view()])) as ChildrenFn>
                            "This image stops at once unless it is given a command. Add one under Settings, or keep it running with sleep infinity."</Banner></div>
                    })}
                    </div></section>
                    <section class="card"><div class="card-h"><span class="step act">"2"</span>"Size"</div><div class="card-b"><div class="frm">
                        <Num label="Processor" id="ct-cpus" value=cpus steps=cpu_steps unit="cores" shown=Signal::derive(move || fmt::plural(cpus.get() as usize, "core"))/>
                        <Num label="Memory" id="ct-memory" value=memory steps=mem_steps unit="GiB" scale=1024.0 shown=Signal::derive(move || fmt::mib(memory.get()))/>
                        {move || (runtime.get() == "lxc").then(|| view! {
                            <label>"Root disk"</label>
                            <div><label class="row"><input type="checkbox" class="cb" data-testid="ct-disk-limit" prop:checked=move || disk_limit.get() on:change=move |e| disk_limit.set(event_target_checked(&e))/>" Limit its size (otherwise a plain directory with no limit)"</label></div>
                            {move || disk_limit.get().then(|| view! { <Num label="Disk" id="ct-disk" value=disk_gb steps=disk_steps unit="GiB" shown=Signal::derive(move || format!("{} GiB", disk_gb.get()))/> })}
                        })}
                    </div>
                    {move || (runtime.get() != "lxc").then(|| view! { <p class="faint" style="margin-top:6px">{if oci.get() { "The container's files live in the runtime's image storage; there is no per-container size limit." } else { "The root filesystem lives in the runtime's default storage pool." }}</p> })}
                    </div></section>
                    <details class="card" data-testid="ct-settings"><summary class="card-h" style="cursor:pointer">"Settings"<span class="sub">{move || if oci.get() { "ports, environment, volumes, command" } else if runtime.get() == "lxc" { "network, mounts, features, keys" } else { "" }}</span></summary>
                        <div class="card-b">
                            {move || oci.get().then(|| view! { <div class="frm">
                                <label for="ct-ports">"Published ports"</label><div><textarea class="in mono" id="ct-ports" rows="2" style="width:100%" placeholder="8080:80" data-testid="ct-ports" prop:value=move || ports.get() on:input=move |e| ports.set(event_target_value(&e))></textarea><div class="faint">"One per line, host:container."</div></div>
                                <label for="ct-env">"Environment"</label><div><textarea class="in mono" id="ct-env" rows="2" style="width:100%" placeholder="KEY=value" prop:value=move || env.get() on:input=move |e| env.set(event_target_value(&e))></textarea><div class="faint">"One KEY=value per line."</div></div>
                                <label for="ct-volumes">"Volumes"</label><div><textarea class="in mono" id="ct-volumes" rows="2" style="width:100%" placeholder="data:/var/lib/app" prop:value=move || volumes.get() on:input=move |e| volumes.set(event_target_value(&e))></textarea><div class="faint">"One source:/target per line."</div></div>
                                <label for="ct-command">"Command"</label><div><input class="in mono" id="ct-command" style="width:100%" placeholder="sleep infinity" data-testid="ct-command" prop:value=move || command.get() on:input=move |e| command.set(event_target_value(&e))/><div class="faint">"Optional. Replaces the image's own command."</div></div>
                            </div> })}
                            {move || (runtime.get() == "lxc").then(|| view! { <div class="frm" data-testid="ct-lxc">
                                <label for="lxc-hostname">"Hostname"</label><input class="in" id="lxc-hostname" prop:value=move || lxc_form.get().hostname on:input=move |e| lxc(|f, v| f.hostname = v, event_target_value(&e))/>
                                <label for="lxc-swap">"Swap (MB)"</label><input class="in" id="lxc-swap" type="number" min="0" prop:value=move || lxc_form.get().swap_mb on:input=move |e| lxc(|f, v| f.swap_mb = v, event_target_value(&e))/>
                                <label for="lxc-cpu-limit">"CPU limit (cores)"</label><input class="in" id="lxc-cpu-limit" type="number" min="0" step="0.5" placeholder="no limit" prop:value=move || lxc_form.get().cpu_limit on:input=move |e| lxc(|f, v| f.cpu_limit = v, event_target_value(&e))/>
                                <label for="lxc-bridge">"Bridge"</label>
                                <select class="in" id="lxc-bridge" on:change=move |e| lxc(|f, v| f.bridge = v, event_target_value(&e))>
                                    <option value="" selected=move || lxc_form.get().bridge.is_empty()>"(no network)"</option>
                                    {move || lxc_host.get().map(|h| h.bridges).unwrap_or_default().into_iter().map(|b| { let n = b.name.clone(); let label = if b.vlan_aware { format!("{} (VLAN-aware)", b.name) } else { b.name.clone() };
                                        view! { <option value=n.clone() selected=move || lxc_form.get().bridge == n>{label}</option> } }).collect_view()}
                                </select>
                                <label for="lxc-vlan">"VLAN tag"</label><input class="in" id="lxc-vlan" type="number" min="1" max="4094" prop:value=move || lxc_form.get().vlan on:input=move |e| lxc(|f, v| f.vlan = v, event_target_value(&e))/>
                                <label for="lxc-ip-mode">"IPv4"</label>
                                <select class="in" id="lxc-ip-mode" on:change=move |e| lxc(|f, v| f.ip_mode = v, event_target_value(&e))>
                                    <option value="dhcp" selected=move || lxc_form.get().ip_mode == "dhcp">"DHCP"</option><option value="static" selected=move || lxc_form.get().ip_mode == "static">"Static"</option><option value="none" selected=move || lxc_form.get().ip_mode == "none">"None"</option>
                                </select>
                                {move || (lxc_form.get().ip_mode == "static").then(|| view! {
                                    <label for="lxc-ip">"Address/prefix"</label><input class="in" id="lxc-ip" placeholder="10.0.0.5/24" prop:value=move || lxc_form.get().ip on:input=move |e| lxc(|f, v| f.ip = v, event_target_value(&e))/>
                                    <label for="lxc-gw">"Gateway"</label><input class="in" id="lxc-gw" placeholder="10.0.0.1" prop:value=move || lxc_form.get().gateway on:input=move |e| lxc(|f, v| f.gateway = v, event_target_value(&e))/>
                                })}
                                <label for="lxc-ip6-mode">"IPv6"</label>
                                <select class="in" id="lxc-ip6-mode" on:change=move |e| lxc(|f, v| f.ip6_mode = v, event_target_value(&e))>
                                    <option value="none" selected=move || lxc_form.get().ip6_mode == "none">"None"</option><option value="auto" selected=move || lxc_form.get().ip6_mode == "auto">"SLAAC"</option><option value="dhcp" selected=move || lxc_form.get().ip6_mode == "dhcp">"DHCPv6"</option><option value="static" selected=move || lxc_form.get().ip6_mode == "static">"Static"</option>
                                </select>
                                {move || (lxc_form.get().ip6_mode == "static").then(|| view! {
                                    <label for="lxc-ip6">"IPv6 address/prefix"</label><input class="in" id="lxc-ip6" placeholder="fd00::5/64" prop:value=move || lxc_form.get().ip6 on:input=move |e| lxc(|f, v| f.ip6 = v, event_target_value(&e))/>
                                    <label for="lxc-gw6">"IPv6 gateway"</label><input class="in" id="lxc-gw6" prop:value=move || lxc_form.get().gateway6 on:input=move |e| lxc(|f, v| f.gateway6 = v, event_target_value(&e))/>
                                })}
                                <label for="lxc-mounts">"Mount points"</label><div><textarea class="in mono" id="lxc-mounts" rows="2" style="width:100%" prop:value=move || lxc_form.get().mounts on:input=move |e| lxc(|f, v| f.mounts = v, event_target_value(&e))></textarea><div class="faint">"One per line: mp=/srv/data,source=/host/dir[,ro=1] or mp=/var/lib/app for a managed volume."</div></div>
                                <label>"Features"</label>
                                <div class="row" style="flex-wrap:wrap">
                                    <label class="row"><input type="checkbox" class="cb" id="lxc-unprivileged" prop:checked=move || lxc_form.get().unprivileged on:change=move |e| lxc_flag(|f, v| f.unprivileged = v, event_target_checked(&e))/>" Unprivileged"</label>
                                    <label class="row"><input type="checkbox" class="cb" id="lxc-nesting" prop:checked=move || lxc_form.get().nesting on:change=move |e| lxc_flag(|f, v| f.nesting = v, event_target_checked(&e))/>" Nesting"</label>
                                    <label class="row"><input type="checkbox" class="cb" id="lxc-keyctl" prop:checked=move || lxc_form.get().keyctl on:change=move |e| lxc_flag(|f, v| f.keyctl = v, event_target_checked(&e))/>" keyctl"</label>
                                    <label class="row"><input type="checkbox" class="cb" id="lxc-fuse" prop:checked=move || lxc_form.get().fuse on:change=move |e| lxc_flag(|f, v| f.fuse = v, event_target_checked(&e))/>" FUSE"</label>
                                    <label class="row"><input type="checkbox" class="cb" id="lxc-onboot" prop:checked=move || lxc_form.get().onboot on:change=move |e| lxc_flag(|f, v| f.onboot = v, event_target_checked(&e))/>" Start at host boot"</label>
                                </div>
                                <label for="lxc-nameserver">"DNS servers"</label><input class="in" id="lxc-nameserver" placeholder="1.1.1.1 9.9.9.9" prop:value=move || lxc_form.get().nameserver on:input=move |e| lxc(|f, v| f.nameserver = v, event_target_value(&e))/>
                                <label for="lxc-ssh">"SSH public keys (root)"</label><textarea class="in mono" id="lxc-ssh" rows="2" style="width:100%" placeholder="one key per line" prop:value=move || lxc_form.get().ssh_keys on:input=move |e| lxc(|f, v| f.ssh_keys = v, event_target_value(&e))></textarea>
                            </div> })}
                            {move || (!oci.get() && runtime.get() != "lxc").then(|| view! { <p class="muted">"LXD and Incus keep their own profiles; nothing more to set here."</p> })}
                        </div>
                    </details>
                    <section class="card"><div class="card-h"><span class="step act">"3"</span>"When"</div><div class="card-b">
                        <label class="row"><input type="checkbox" class="cb" data-testid="ct-start" prop:checked=move || start_after.get() on:change=move |e| start_after.set(event_target_checked(&e))/>" Start it as soon as it is created"</label>
                    </div></section>
                </div>
                <aside class="card" data-testid="ct-summary" style="position:sticky;top:8px"><div class="card-h">"This will…"</div><div class="card-b">
                    <div class="kv">
                        <div class="k">"Create"</div><div data-testid="ct-sum-create">{move || format!("{} · {}", if name.get().trim().is_empty() { "(no name yet)".to_string() } else { name.get().trim().to_string() }, runtime.get())}</div>
                        <div class="k">"From"</div><div data-testid="ct-sum-image">{move || if image.get().trim().is_empty() { if runtime.get() == "lxc" { "gentoo/current/openrc (default)".to_string() } else { "(no image yet)".to_string() } } else { image.get().trim().to_string() }}</div>
                        <div class="k">"Limits"</div><div data-testid="ct-sum-use">{move || format!("{} · {} RAM", fmt::plural(cpus.get() as usize, "core"), fmt::mib(memory.get()))}</div>
                        <div class="k">"Then"</div><div>{move || if start_after.get() { "starts, and its page opens" } else { "stays stopped; its page opens" }}</div>
                    </div>
                    {move || error.get().map(|e| view! { <div class="formerr show" role="alert" style="margin-top:10px" data-testid="ct-error"><Icon name="err" class="sm"/><div><b>"It could not be created"</b>{e}</div></div> })}
                    <div class="row" style="margin-top:12px;justify-content:space-between">
                        <LinkBtn href="/containers".to_string()>"Cancel"</LinkBtn>
                        <Btn kind="pri" testid="ct-create" disabled=Signal::derive(move || creating.get() || checking.get()) on_click=Callback::new(move |_| submit())>
                            {move || if creating.get() { "Creating…" } else if start_after.get() { "Create and start" } else { "Create" }}
                        </Btn>
                    </div>
                </div></aside>
            </div>
            })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_distro_images_exit_at_once() {
        assert!(exits_without_command(
            "docker.io/library/alpine:3.22",
            "podman"
        ));
        assert!(exits_without_command("ubuntu", "docker"));
        assert!(exits_without_command("debian:12", "docker"));
        assert!(!exits_without_command("nginx:alpine", "podman"));
        assert!(!exits_without_command("alpine/3.22", "lxc"));
        assert!(!exits_without_command(
            "myregistry.io/team/alpine-tools:1",
            "podman"
        ));
    }
}

//! Host devices / PCI passthrough page: IOMMU status, every PCI device with
//! its IOMMU group (bind to / release from vfio-pci) and mediated devices
//! (vGPU profiles: create, delete). VMs get a device on their Hardware page.
use crate::api::passthrough as pt;
use leptos::*;
use leptos_router::A;

fn is_blocked(d: &pt::PciDevice) -> bool {
    d.class_name == "bridge"
}

#[component]
pub fn GpuManagement() -> impl IntoView {
    let (status, set_status) = create_signal(None::<pt::PciStatus>);
    let (gaming, set_gaming) = create_signal(None::<pt::GamingReport>);
    let (protected, set_protected) = create_signal(None::<pt::ProtectedReport>);
    let (devices, set_devices) = create_signal(Vec::<pt::PciDevice>::new());
    let (types, set_types) = create_signal(Vec::<pt::MdevType>::new());
    let (mdevs, set_mdevs) = create_signal(Vec::<pt::MdevDevice>::new());
    let (loading, set_loading) = create_signal(true);
    let (error, set_error) = create_signal(None::<String>);
    let (notice, set_notice) = create_signal(None::<String>);
    let class = create_rw_signal("all".to_string());
    let mdev_pick = create_rw_signal(String::new());

    let reload = move || {
        spawn_local(async move {
            match pt::status().await {
                Ok(s) => set_status.set(Some(s)),
                Err(e) => set_error.set(Some(format!("IOMMU status: {}", e.message))),
            }
            match pt::list_pci().await {
                Ok(d) => set_devices.set(d),
                Err(e) => set_error.set(Some(format!("PCI devices: {}", e.message))),
            }
            match pt::gaming_check().await {
                Ok(g) => set_gaming.set(Some(g)),
                Err(e) => set_error.set(Some(format!("Gaming VM check: {}", e.message))),
            }
            if let Ok(p) = pt::protected_check().await {
                set_protected.set(Some(p));
            }
            if let Ok(t) = pt::mdev_types().await {
                set_types.set(t);
            }
            if let Ok(m) = pt::mdev_devices().await {
                set_mdevs.set(m);
            }
            set_loading.set(false);
        });
    };
    reload();

    let bind = move |addr: String, on: bool| {
        spawn_local(async move {
            set_error.set(None);
            set_notice.set(None);
            let r = if on {
                pt::bind_vfio(&addr).await
            } else {
                pt::unbind_vfio(&addr).await
            };
            match r {
                Ok(_) => set_notice.set(Some(if on {
                    format!("{addr} is bound to vfio-pci")
                } else {
                    format!("{addr} was given back to its host driver")
                })),
                Err(e) => set_error.set(Some(e.message)),
            }
            reload();
        });
    };

    let create_mdev = move |_| {
        let pick = mdev_pick.get_untracked();
        let Some((parent, ty)) = pick.split_once('|') else {
            set_error.set(Some("Pick a mediated device type first".into()));
            return;
        };
        let (parent, ty) = (parent.to_string(), ty.to_string());
        spawn_local(async move {
            set_error.set(None);
            match pt::create_mdev(&parent, &ty).await {
                Ok(v) => set_notice.set(Some(format!(
                    "Created mediated device {}",
                    v["uuid"].as_str().unwrap_or("")
                ))),
                Err(e) => set_error.set(Some(e.message)),
            }
            reload();
        });
    };
    let delete_mdev = move |uuid: String| {
        spawn_local(async move {
            set_error.set(None);
            match pt::delete_mdev(&uuid).await {
                Ok(()) => set_notice.set(Some(format!("Removed mediated device {uuid}"))),
                Err(e) => set_error.set(Some(e.message)),
            }
            reload();
        });
    };

    let shown = move || {
        let c = class.get();
        devices
            .get()
            .into_iter()
            // bridges and virtual functions' parents are noise unless asked for
            .filter(|d| c == "all" && !is_blocked(d) || c == d.class_name)
            .collect::<Vec<_>>()
    };

    view! {
        <div class="page gpu-management">
            <header class="page-header">
                <h2>"Host Devices (PCI passthrough)"</h2>
                <button class="btn btn-primary" id="pci-refresh" on:click=move |_| reload()>"Refresh"</button>
            </header>

            <div class="status-card" id="pci-status">
                {move || match status.get() {
                    Some(s) => view! {
                        <div class={format!("iommu-status {}", if s.iommu_enabled { "enabled" } else { "disabled" })}>
                            <span class="icon">{if s.iommu_enabled { "✓" } else { "✗" }}</span>
                            <span class="message">{s.message}</span>
                        </div>
                    }.into_view(),
                    None => view! { <span>"Checking IOMMU..."</span> }.into_view(),
                }}
            </div>

            {move || error.get().map(|e| view! {
                <div class="alert alert-error" id="pci-error">
                    <span>{e}</span>
                    <button class="btn-close" on:click=move |_| set_error.set(None)>"x"</button>
                </div>
            })}
            {move || notice.get().map(|n| view! { <div class="alert alert-success" id="pci-notice">{n}</div> })}

            <h3>"PCI devices"</h3>
            <div class="form-row">
                <label for="pci-class">"Show "</label>
                <select id="pci-class" prop:value=class on:change=move |ev| class.set(event_target_value(&ev))>
                    <option value="all">"all (except bridges)"</option>
                    <option value="gpu">"GPUs"</option>
                    <option value="network">"Network"</option>
                    <option value="storage">"Storage / NVMe"</option>
                    <option value="usb">"USB controllers"</option>
                    <option value="accelerator">"Accelerators"</option>
                    <option value="bridge">"Bridges"</option>
                </select>
            </div>
            {move || loading.get().then(|| view! { <p>"Loading PCI devices..."</p> })}
            <table class="data-table" id="pci-table">
                <thead><tr>
                    <th>"Address"</th><th>"Class"</th><th>"Device"</th><th>"Driver"</th>
                    <th>"IOMMU group"</th><th>"Used by"</th><th>"Actions"</th>
                </tr></thead>
                <tbody>
                    {move || shown().into_iter().map(|d| {
                        let a1 = d.address.clone();
                        let a2 = d.address.clone();
                        let used = d.vms.join(", ");
                        let busy = !d.vms.is_empty();
                        let blockers = d.group_blockers.clone();
                        let sriov = (d.sriov_max_vfs > 0).then(|| format!(" SR-IOV {}/{} VFs", d.sriov_vfs, d.sriov_max_vfs));
                        view! {
                            <tr class="pci-row" data-addr=d.address.clone()>
                                <td><code>{d.address.clone()}</code></td>
                                <td>{d.class_name.clone()}</td>
                                <td>{format!("{} {}:{}", d.vendor_name, d.vendor_id, d.device_id)}{sriov}</td>
                                <td class="pci-driver">{d.driver.clone().unwrap_or_else(|| "none".into())}</td>
                                <td>
                                    {d.iommu_group.clone().unwrap_or_else(|| "none".into())}
                                    {(!blockers.is_empty() && d.iommu_group.is_some()).then(|| view! {
                                        <small class="form-help pci-blockers">{format!(" group also holds {} still on a host driver", blockers.join(", "))}</small>
                                    })}
                                </td>
                                <td class="pci-used">{used}</td>
                                <td>
                                    {if is_blocked(&d) {
                                        view! { <span class="text-muted">"bridge"</span> }.into_view()
                                    } else if busy {
                                        view! { <span class="text-muted">"assigned to a VM"</span> }.into_view()
                                    } else if d.vfio {
                                        view! { <button class="btn btn-sm btn-warning pci-unbind" on:click=move |_| bind(a1.clone(), false)>"Release from vfio-pci"</button> }.into_view()
                                    } else if d.iommu_group.is_none() {
                                        view! { <span class="text-muted">"no IOMMU group"</span> }.into_view()
                                    } else {
                                        view! { <button class="btn btn-sm btn-success pci-bind" on:click=move |_| bind(a2.clone(), true)>"Bind to vfio-pci"</button> }.into_view()
                                    }}
                                </td>
                            </tr>
                        }
                    }).collect_view()}
                </tbody>
            </table>
            {move || (!loading.get() && shown().is_empty()).then(|| view! {
                <p id="pci-empty" class="form-help">"No PCI devices of this class on this node."</p>
            })}

            <h3>"Gaming VM readiness"</h3>
            <div id="gaming-check">
                {move || match gaming.get() {
                    None => view! { <p class="form-help">"Checking..."</p> }.into_view(),
                    Some(g) => {
                        let cpus = if g.cpus.performance.is_empty() {
                            format!("{} CPUs", g.cpus.online.len())
                        } else {
                            format!("{} performance cores + {} efficiency cores", g.cpus.performance.len(), g.cpus.efficiency.len())
                        };
                        let pages = g.hugepages.iter()
                            .map(|(kb, total, free)| format!("{} MiB pages: {free} free of {total}", kb / 1024))
                            .collect::<Vec<_>>().join("; ");
                        view! {
                            <ul class="gaming-host" id="gaming-host">
                                <li id="gaming-kvm">{if g.kvm { "KVM: available" } else { "KVM: missing (no /dev/kvm)" }}</li>
                                <li id="gaming-iommu">{format!("IOMMU groups: {}{}", g.iommu_groups, if g.vfio_pci_loaded { "" } else { " (vfio-pci driver not loaded)" })}</li>
                                <li id="gaming-cpus">{format!("{cpus}; a gaming VM gets {} vCPUs pinned to host CPUs {}", g.suggested_vcpus, g.suggested_pinning)}</li>
                                <li id="gaming-hugepages">{if pages.is_empty() { "Huge pages: not offered by this kernel".to_string() } else { format!("Huge pages: {pages} (grown at VM start)") }}</li>
                            </ul>
                            <table class="data-table" id="gaming-gpus">
                                <thead><tr><th>"GPU"</th><th>"Verdict"</th><th>"Moves with it"</th><th>"Monitors"</th><th>"Details"</th></tr></thead>
                                <tbody>
                                    {g.gpus.into_iter().map(|c| view! {
                                        <tr class="gaming-gpu" data-addr=c.address.clone() data-verdict=c.verdict.clone()>
                                            <td><code>{c.address.clone()}</code>{format!(" {} {}:{} ({})", c.vendor_name, c.vendor_id, c.device_id, c.driver.clone().unwrap_or_else(|| "no driver".into()))}</td>
                                            <td class={format!("gaming-verdict verdict-{}", c.verdict)}>{match c.verdict.as_str() {
                                                "ready" => "Ready for a gaming VM",
                                                "ready-with-warnings" => "Usable, see notes",
                                                "single-gpu" => "Host's only screen (single-GPU passthrough)",
                                                _ => "Not usable",
                                            }}</td>
                                            <td>{c.functions.join(", ")}</td>
                                            <td>{if c.displays.is_empty() { "none".to_string() } else { c.displays.join(", ") }}</td>
                                            <td>
                                                <ul class="gaming-reasons">
                                                    {c.reasons.iter().map(|r| view! { <li>{r.clone()}</li> }).collect_view()}
                                                </ul>
                                                {c.quirks.iter().flat_map(|q| q.links.clone()).map(|l| view! {
                                                    <a class="gaming-quirk-link" href=l.clone() target="_blank" rel="noopener">{l.clone()}</a>
                                                }).collect_view()}
                                            </td>
                                        </tr>
                                    }).collect_view()}
                                </tbody>
                            </table>
                            <p class="form-help">
                                "Add a usable GPU to a VM on its Hardware page and tick \"hand over at start\": the GPU moves to the VM when it starts and comes back when it shuts down. Some online games refuse to run in any VM; see the Gaming VM guide."
                            </p>
                            <A href="/vms/gaming/new" class="btn btn-primary" id="gaming-wizard-link">"New Gaming VM..."</A>
                        }.into_view()
                    }
                }}
            </div>

            <h3>"Protected / confidential VM tier"</h3>
            <div id="protected-check">
                {move || match protected.get() {
                    None => view! { <p class="form-help">"Checking..."</p> }.into_view(),
                    Some(p) => {
                        let tier_label = match p.tier.as_str() {
                            "confidential" => "Confidential VM (hardware-encrypted memory: SEV-SNP / TDX)",
                            "protected" => "Protected VM (host userspace cannot read guest RAM)",
                            _ => "Not available on this host (ordinary VM only)",
                        };
                        let proven = p.layers.host_read_refused == Some(true);
                        view! {
                            <ul class="protected-host" id="protected-host">
                                <li id="protected-tier" class={format!("protected-tier tier-{}", p.tier)}>{tier_label}</li>
                                <li id="protected-memfd">{format!(
                                    "Private guest memory (guest_memfd): {}",
                                    if p.layers.guest_memfd {
                                        if proven { "yes - verified: host userspace mapping refused" }
                                        else { "yes (kernel supports it)" }
                                    } else { "no (needs Linux 6.8+ KVM guest_memfd)" }
                                )}</li>
                                <li id="protected-lockdown">{format!(
                                    "Kernel lockdown: {}{}",
                                    p.layers.lockdown,
                                    if p.layers.lockdown_ok { " (meets the protected-tier requirement)" } else { " (below requirement)" }
                                )}</li>
                                <li id="protected-hw">{format!(
                                    "CPU confidential computing: {}",
                                    if p.hardware.sev_snp { "AMD SEV-SNP".to_string() }
                                    else if p.hardware.tdx { "Intel TDX".to_string() }
                                    else if p.hardware.memory_encryption { format!("memory encryption only ({}), not VM isolation", p.hardware.vendor) }
                                    else { "none".to_string() }
                                )}</li>
                                {(!p.confidential_gpu_passthrough).then(|| view! {
                                    <li id="protected-gpu" class="form-help">"GPU passthrough into a confidential (encrypted-memory) VM is not possible on gaming GPUs today (needs PCIe TDISP/IDE or a vendor confidential-GPU mode: datacenter only)."</li>
                                })}
                            </ul>
                            <ul class="protected-reasons">
                                {p.reasons.iter().map(|r| view! { <li>{r.clone()}</li> }).collect_view()}
                            </ul>
                            <p class="form-help">
                                "The protected tier keeps the host's own userspace from reading game memory and attests the host's locked-down boot state - the honest basis for asking anti-cheat vendors to allow-list Horcrux VMs. It does not evade or hide anything."
                            </p>
                        }.into_view()
                    }
                }}
            </div>

            <h3>"Mediated devices (vGPU)"</h3>
            <div id="mdev-section">
                {move || types.get().is_empty().then(|| view! {
                    <p id="mdev-none" class="form-help">"This node's hardware offers no mediated device types (NVIDIA vGPU host driver or Intel GVT-g needed)."</p>
                })}
                <div class="form-row" style:display=move || if types.get().is_empty() { "none" } else { "flex" }>
                    <select id="mdev-type" prop:value=mdev_pick on:change=move |ev| mdev_pick.set(event_target_value(&ev))>
                        <option value="">"type to create..."</option>
                        {move || types.get().into_iter().map(|t| view! {
                            <option value=format!("{}|{}", t.parent, t.id)>
                                {format!("{} {} ({}) - {} left", t.parent, t.id, t.name, t.available_instances)}
                            </option>
                        }).collect_view()}
                    </select>
                    <button class="btn btn-primary" id="mdev-create" on:click=create_mdev>"Create"</button>
                </div>
                <table class="data-table" id="mdev-table">
                    <thead><tr><th>"UUID"</th><th>"Parent"</th><th>"Type"</th><th>"Used by"</th><th>"Actions"</th></tr></thead>
                    <tbody>
                        {move || mdevs.get().into_iter().map(|m| {
                            let u = m.uuid.clone();
                            view! {
                                <tr class="mdev-row">
                                    <td><code>{m.uuid.clone()}</code></td>
                                    <td>{m.parent.clone()}</td>
                                    <td>{m.mdev_type.clone()}</td>
                                    <td>{m.vm.clone().unwrap_or_default()}</td>
                                    <td>
                                        {if m.vm.is_some() {
                                            view! { <span class="text-muted">"assigned to a VM"</span> }.into_view()
                                        } else {
                                            view! { <button class="btn btn-sm btn-danger mdev-delete" on:click=move |_| delete_mdev(u.clone())>"Delete"</button> }.into_view()
                                        }}
                                    </td>
                                </tr>
                            }
                        }).collect_view()}
                    </tbody>
                </table>
                {move || mdevs.get().is_empty().then(|| view! { <p id="mdev-empty" class="form-help">"No mediated devices created."</p> })}
            </div>

            <div class="info-box">
                <h4>"Passthrough in short"</h4>
                <ol>
                    <li>"Enable the IOMMU in the BIOS (Intel VT-d / AMD-Vi) and on the kernel command line (" <code>"intel_iommu=on"</code> " / " <code>"amd_iommu=on"</code> "), reboot."</li>
                    <li>"Bind the device (and every other non-bridge device of its IOMMU group) to vfio-pci above."</li>
                    <li>"Add it on the VM's Hardware page under \"Host PCI devices\"."</li>
                    <li>"A running VM with such a device cannot be live-migrated or have its state saved; HA only restarts it on a node that has the same device bound to vfio-pci."</li>
                </ol>
            </div>
        </div>
    }
}

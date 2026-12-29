//! Entry point shared by both guest lists.
use crate::api;
use horcrux_common::import_schema as schema;
use leptos::*;
use leptos_router::A;
use serde_json::{json, Value};

#[component]
pub fn ImportPage() -> impl IntoView {
    let source = create_rw_signal(String::new());
    let id = create_rw_signal(String::new());
    let hyperv = create_rw_signal(schema::HYPERV_DEFAULT);
    let busy = create_rw_signal(false);
    let ready = create_rw_signal(false);
    let message = create_rw_signal(String::new());
    let submit = move |run: bool| {
        if busy.get_untracked() || (run && !ready.get_untracked()) {
            return;
        }
        let src = source.get_untracked();
        let target = id.get_untracked();
        let body = json!({"source":src.trim(),"hyperv":hyperv.get_untracked()});
        busy.set(true);
        ready.set(false);
        message.set(String::new());
        spawn_local(async move {
            let result: Result<Value, _> = if run {
                api::post_json(
                    &format!("/vms/{}/import-disk", urlencoding::encode(target.trim())),
                    &body,
                )
                .await
            } else {
                api::post_json("/vms/import/image/preview", &body).await
            };
            busy.set(false);
            match result {
                Err(e) => message.set(e.message),
                Ok(_) if run => message.set(format!("Replaced disk zero on {target}.")),
                Ok(v) => {
                    message.set(format!(
                        "{} · {} · {} bytes. Replacing disk zero on {} erases its contents.",
                        v["source"], v["format"], v["virtual_size"], target
                    ));
                    ready.set(true);
                }
            }
        });
    };
    view! {
        <div class="page">
            <h1>"Import"</h1>
            <div class="card">
                <h2>"Create guests from a source"</h2>
                <div class="actions">
                    <A class="btn" href="/vms/import-proxmox" attr:id="vm-import-proxmox">"Proxmox VE"</A>
                    <A class="btn" href="/vms/import-ovf">"OVA / OVF"</A>
                    <A class="btn" href="/vms/import-esxi">"VMware ESXi"</A>
                    <A class="btn" href="/vms/import-libvirt">"libvirt / KVM"</A>
                </div>
            </div>
            <div class="card">
                <h2>"Replace a stopped VM’s first disk"</h2>
                <p>"Choose a file under the node’s image directory or a storage pool. For a Hyper-V export, select the directory containing Virtual Machines and Virtual Hard Disks. Only the disk is copied. Set memory, CPUs, firmware and networking on the target VM."</p>
                <fieldset disabled=move || busy.get()>
                    <label>"Source type"
                        <select on:change=move |e| {hyperv.set(event_target_value(&e)=="hyperv");ready.set(false);message.set(String::new());}>
                            <option value="image">{schema::IMAGE_LABEL}</option>
                            <option value="hyperv">{schema::HYPERV_DESCRIPTION}</option>
                        </select>
                    </label>
                    <label>{schema::SOURCE_DESCRIPTION}<input on:input=move |e| {source.set(event_target_value(&e));ready.set(false);message.set(String::new());}/></label>
                    <label>"Target VM ID"<input on:input=move |e| {id.set(event_target_value(&e));ready.set(false);message.set(String::new());}/></label>
                    <button class="btn" disabled=move || source.get().trim().is_empty() || id.get().trim().is_empty() on:click=move |_| submit(false)>"Preview"</button>
                    <p role="status">{move || message.get()}</p>
                    <button class="btn btn-danger" disabled=move || !ready.get() on:click=move |_| submit(true)>"Replace disk zero"</button>
                </fieldset>
            </div>
        </div>
    }
}

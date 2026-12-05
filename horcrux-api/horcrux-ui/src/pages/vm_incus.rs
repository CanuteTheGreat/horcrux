//! VMs > Incus instances: instances created straight in Incus/LXD on this
//! host. Containers are tracked automatically; a VM is adopted with one
//! click. Adopting only records it in Horcrux: the instance's settings
//! (stateful stop, host-shutdown action, state disk size) are not touched.
use crate::api;
use leptos::*;
use leptos_router::A;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct IncusInstance {
    pub runtime: String,
    pub name: String,
    pub kind: String,
    pub status: String,
    pub cpus: u32,
    pub memory_mb: u64,
    pub disk_gb: u64,
    pub managed: bool,
    pub id: Option<String>,
    pub stateful: bool,
    pub host_shutdown_action: Option<String>,
    pub size_state: Option<String>,
}

#[derive(Serialize)]
struct AdoptBody<'a> {
    name: &'a str,
    runtime: &'a str,
}

#[component]
pub fn VmIncusPage() -> impl IntoView {
    let (list, set_list) = create_signal(None::<Vec<IncusInstance>>);
    let (error, set_error) = create_signal(None::<String>);
    let (busy, set_busy) = create_signal(false);
    let reload = move || {
        spawn_local(async move {
            match api::fetch_json::<Vec<IncusInstance>>("/vms/incus").await {
                Ok(l) => set_list.set(Some(l)),
                Err(e) => set_error.set(Some(e.message)),
            }
        });
    };
    reload();
    let adopt = move |runtime: String, name: String| {
        set_busy.set(true);
        set_error.set(None);
        spawn_local(async move {
            let body = AdoptBody {
                name: &name,
                runtime: &runtime,
            };
            let r: Result<horcrux_common::VmConfig, _> =
                api::post_json("/vms/incus/adopt", &body).await;
            if let Err(e) = r {
                set_error.set(Some(e.message));
            }
            set_busy.set(false);
            reload();
        });
    };
    view! {
        <div class="vm-list" id="incus-instances">
            <div class="page-header">
                <h1>"Incus instances"</h1>
                <A href="/vms" class="btn">"Virtual Machines"</A>
            </div>
            <p class="hint">
                "Instances created directly in Incus or LXD on this host. Containers are tracked "
                "automatically; adopt a VM to manage it here (start/stop, console, and saved "
                "state with the other guests). Adopting does not change or restart the instance."
            </p>
            {move || error.get().map(|e| view! { <div class="alert alert-error" id="incus-error">{e}</div> })}
            {move || match list.get() {
                None => view! { <p>"Loading..."</p> }.into_view(),
                Some(l) if l.is_empty() => view! {
                    <p class="no-data">"No Incus or LXD instances on this host."</p>
                }.into_view(),
                Some(l) => view! {
                    <table class="table" id="incus-table">
                        <thead><tr>
                            <th>"Name"</th><th>"Runtime"</th><th>"Type"</th><th>"Status"</th>
                            <th>"CPU"</th><th>"Memory"</th><th>"Stateful stop"</th><th>"Managed"</th>
                        </tr></thead>
                        <tbody>
                        {l.into_iter().map(|i| {
                            let (id, kind) = (i.id.clone(), i.kind.clone());
                            let managed = match (id, i.managed, kind.as_str()) {
                                (Some(id), true, "virtual-machine") => view! {
                                    <A href=format!("/vms/{id}")>{id.clone()}</A>
                                }.into_view(),
                                (Some(id), true, _) => view! {
                                    <A href=format!("/containers/{id}")>{id.clone()}</A>
                                }.into_view(),
                                (_, _, "virtual-machine") => {
                                    let (rt, n) = (i.runtime.clone(), i.name.clone());
                                    view! {
                                        <button class="btn btn-primary btn-sm"
                                            id=format!("adopt-{}", i.name)
                                            prop:disabled=move || busy.get()
                                            on:click=move |_| adopt(rt.clone(), n.clone())>
                                            "Adopt"
                                        </button>
                                    }.into_view()
                                }
                                _ => view! { <span>"pending"</span> }.into_view(),
                            };
                            let stateful = if i.stateful {
                                format!(
                                    "yes ({}, state {})",
                                    i.host_shutdown_action.clone().unwrap_or_else(|| "-".into()),
                                    i.size_state.clone().unwrap_or_else(|| "-".into())
                                )
                            } else {
                                "no".to_string()
                            };
                            view! {
                                <tr>
                                    <td>{i.name.clone()}</td>
                                    <td>{i.runtime.clone()}</td>
                                    <td>{i.kind.clone()}</td>
                                    <td>{i.status.clone()}</td>
                                    <td>{i.cpus}</td>
                                    <td>{format!("{} MB", i.memory_mb)}</td>
                                    <td>{stateful}</td>
                                    <td>{managed}</td>
                                </tr>
                            }
                        }).collect_view()}
                        </tbody>
                    </table>
                }.into_view(),
            }}
        </div>
    }
}

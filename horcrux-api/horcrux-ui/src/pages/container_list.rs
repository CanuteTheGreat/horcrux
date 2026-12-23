use crate::api;
use crate::features::IfFeature;
use leptos::*;

#[component]
pub fn ContainerList() -> impl IntoView {
    let (containers, set_containers) = create_signal(Vec::<api::Container>::new());
    let (loading, set_loading) = create_signal(true);
    let (error, set_error) = create_signal(None::<String>);

    let (action_error, set_action_error) = create_signal(None::<String>);
    // Saved states (CRIU "Save state") and why a container can't save, by id.
    let (saved, set_saved) =
        create_signal(std::collections::HashMap::<String, api::SavedState>::new());
    let (blockers, set_blockers) =
        create_signal(std::collections::HashMap::<String, (String, String)>::new());

    // Load (and, after every action, re-load) the container list so the
    // table always shows the real post-action state.
    let reload = move || {
        // The container list is what the table shows, so it must never wait
        // on the (slower) power overview that only adds the save-state
        // hints: a stalled overview used to leave a just-stopped container
        // showing "running" (UI E2E flake on main).
        //
        // Chromium aborts in-flight fetches with net::ERR_NETWORK_CHANGED when
        // a container's veth appears/disappears, and the reload that follows a
        // Stop lands exactly then. A GET is safe to repeat, so retry transport
        // errors instead of leaving the old (stale \"running\") list on screen.
        spawn_local(async move {
            let mut attempt = 0;
            loop {
                match api::get_containers().await {
                    Ok(container_list) => {
                        set_containers.set(container_list);
                        set_error.set(None);
                        break;
                    }
                    Err(e) if api::is_transport_error(&e.message) && attempt < 10 => {
                        attempt += 1;
                        gloo_timers::future::TimeoutFuture::new(500).await;
                    }
                    Err(e) => {
                        set_error.set(Some(e.message));
                        break;
                    }
                }
            }
            set_loading.set(false);
        });
        spawn_local(async move {
            if let Ok(o) = api::power_overview().await {
                set_saved.set(
                    o.guests
                        .iter()
                        .filter(|g| g.kind == "container")
                        .filter_map(|g| g.saved.clone().map(|s| (g.id.clone(), s)))
                        .collect(),
                );
                set_blockers.set(
                    o.guests
                        .iter()
                        .filter(|g| g.kind == "container" && !g.can_save)
                        .filter_map(|g| {
                            g.save_blocker
                                .clone()
                                .map(|b| (g.id.clone(), (b, crate::pages::blocker_summary_of(g))))
                        })
                        .collect(),
                );
            }
        });
    };

    create_effect(move |_| reload());

    // Start/Stop can take longer than the browser keeps the request: Chromium
    // aborts it with net::ERR_NETWORK_CHANGED the moment the container's veth
    // appears or disappears. The server finishes the action on its own task, so
    // on a transport error wait for the list to show the wanted state instead of
    // reloading once (a stale row) or reporting a failure for an action that works.
    let settle = move |container_id: String, want: &'static str| {
        spawn_local(async move {
            for _ in 0..60 {
                if let Ok(list) = api::get_containers().await {
                    if list
                        .iter()
                        .any(|c| c.id == container_id && c.status == want)
                    {
                        break;
                    }
                }
                gloo_timers::future::TimeoutFuture::new(1_000).await;
            }
            reload();
        });
    };

    // Delete: wait until the list no longer has the row (see settle).
    let settle_gone = move |container_id: String| {
        spawn_local(async move {
            for _ in 0..60 {
                if let Ok(list) = api::get_containers().await {
                    if !list.iter().any(|c| c.id == container_id) {
                        break;
                    }
                }
                gloo_timers::future::TimeoutFuture::new(1_000).await;
            }
            reload();
        });
    };

    let start_container = move |container_id: String| {
        spawn_local(async move {
            match api::start_container(&container_id).await {
                // A list that was already being served while the action ran
                // (docker's listing blocks on a container that is mid-stop) can
                // come back with the old status after the 200: keep polling
                // until the row shows the wanted state.
                Ok(()) => {
                    set_action_error.set(None);
                    settle(container_id, "running");
                    return;
                }
                Err(e) if api::is_transport_error(&e.message) => {
                    set_action_error.set(None);
                    settle(container_id, "running");
                    return;
                }
                Err(e) => {
                    set_action_error.set(Some(format!("Start {container_id}: {}", e.message)))
                }
            }
            reload();
        });
    };

    let stop_container = move |container_id: String| {
        spawn_local(async move {
            match api::stop_container(&container_id).await {
                // See start_container: the first list after the 200 can be stale.
                Ok(()) => {
                    set_action_error.set(None);
                    settle(container_id, "stopped");
                    return;
                }
                Err(e) if api::is_transport_error(&e.message) => {
                    set_action_error.set(None);
                    settle(container_id, "stopped");
                    return;
                }
                Err(e) => set_action_error.set(Some(format!("Stop {container_id}: {}", e.message))),
            }
            reload();
        });
    };

    // Save state / Resume / Discard (container side of Hyper-V-style saved state).
    let state_action = move |what: &'static str, container_id: String| {
        spawn_local(async move {
            let r = match what {
                "Save state of" => api::save_guest_state("container", &container_id)
                    .await
                    .map(|_| ()),
                "Resume" => api::resume_guest_state("container", &container_id)
                    .await
                    .map(|_| ()),
                _ => api::discard_guest_state("container", &container_id).await,
            };
            match r {
                Ok(()) => set_action_error.set(None),
                Err(e) => {
                    set_action_error.set(Some(format!("{what} {container_id}: {}", e.message)))
                }
            }
            reload();
        });
    };

    let delete_container = move |container_id: String| {
        if web_sys::window()
            .and_then(|w| {
                w.confirm_with_message(&format!("Delete container {}?", container_id))
                    .ok()
            })
            .unwrap_or(false)
        {
            spawn_local(async move {
                match api::delete_container(&container_id).await {
                    // Same race as Start/Stop: the veth going away aborts the
                    // request (transport error) and a list served while docker
                    // was removing it can still carry the row. Poll until the
                    // row is gone instead of reloading once and leaving a
                    // deleted container on screen.
                    Ok(()) => {
                        set_action_error.set(None);
                        settle_gone(container_id);
                        return;
                    }
                    Err(e) if api::is_transport_error(&e.message) => {
                        set_action_error.set(None);
                        settle_gone(container_id);
                        return;
                    }
                    Err(e) => {
                        set_action_error.set(Some(format!("Delete {container_id}: {}", e.message)))
                    }
                }
                reload();
            });
        }
    };

    view! {
        <div class="container-list">
            <div class="page-header">
                <h1>"Containers"</h1>
                <div class="header-actions">
                    <a href="/containers/create" class="btn btn-primary" id="create-container-btn">"Create Container"</a>
                    <IfFeature feature="lxc">
                        <a href="/containers/lxc/templates" class="btn" id="lxc-templates-btn">"LXC Templates"</a>
                    </IfFeature>
                </div>
            </div>

            {move || action_error.get().map(|e| view! { <div class="alert alert-error">{e}</div> })}

            {move || {
                if loading.get() {
                    view! { <p class="loading">"Loading containers..."</p> }.into_view()
                } else if let Some(err) = error.get() {
                    view! { <p class="error">"Error: " {err}</p> }.into_view()
                } else {
                    let container_list = containers.get();
                    if container_list.is_empty() {
                        view! {
                            <div class="no-data">
                                <p>"No containers found."</p>
                                <p>"Create a container to get started with lightweight virtualization!"</p>
                            </div>
                        }.into_view()
                    } else {
                        view! {
                            <table class="container-table">
                                <thead>
                                    <tr>
                                        <th>"ID"</th>
                                        <th>"Name"</th>
                                        <th>"Runtime"</th>
                                        <th>"Image"</th>
                                        <th>"Status"</th>
                                        <th>"Created"</th>
                                        <th>"Actions"</th>
                                    </tr>
                                </thead>
                                <tbody>
                                    {container_list.into_iter().map(|container| {
                                        let container_id_start = container.id.clone();
                                        let container_id_stop = container.id.clone();
                                        let container_id_delete = container.id.clone();
                                        let cid_save = container.id.clone();
                                        let mig_href = format!("/ha/migration?guest={}&type=container", urlencoding::encode(&container.id));
                                        let cid_resume = container.id.clone();
                                        let cid_discard = container.id.clone();
                                        let saved_state = saved.get().get(&container.id).cloned();
                                        let blocker = blockers.get().get(&container.id).cloned();
                                        let running = matches!(container.status.as_str(), "running" | "paused");
                                        let status_class = match container.status.as_str() {
                                            "running" => "status-running",
                                            "stopped" => "status-stopped",
                                            "paused" => "status-paused",
                                            _ => "status-unknown",
                                        };

                                        view! {
                                            <tr data-container-id=container.id.clone()>
                                                <td>{&container.id}</td>
                                                <td>{if container.runtime == "lxc" {
                                                    view! { <a class="ct-name-link" href=format!("/containers/{}/lxc", container.id)><strong>{container.name.clone()}</strong></a> }.into_view()
                                                } else {
                                                    view! { <a class="ct-name-link" href=format!("/containers/{}", container.id)><strong>{container.name.clone()}</strong></a> }.into_view()
                                                }}</td>
                                                <td>
                                                    <span class="runtime-badge">{&container.runtime}</span>
                                                </td>
                                                <td><code>{&container.image}</code></td>
                                                <td><span class={status_class}>{&container.status}</span>
                                                    {saved_state.clone().map(|s| view! {
                                                        <span class="badge badge-info saved-badge" title=s.mechanism.clone()>{crate::pages::saved_label(&s)}</span>
                                                    })}
                                                    {blocker.map(|(full, short)| view! { <small class="save-blocker" title=full>" ⚠ "{short}" "<a href="/system/power">"Details"</a></small> })}
                                                </td>
                                                <td>
                                                    {container.created_at.as_deref().map(crate::utils::format_rfc3339).unwrap_or_else(|| "N/A".to_string())}
                                                </td>
                                                <td class="actions">
                                                    <button
                                                        class="btn btn-sm btn-success ct-start"
                                                        disabled=running
                                                        title=if running { "Already running" } else { "" }
                                                        on:click=move |_| start_container(container_id_start.clone())
                                                    >{if saved_state.is_some() { "Start (resume)" } else { "Start" }}</button>
                                                    {saved_state.is_some().then(|| view! {
                                                        <button class="btn btn-sm btn-success ct-resume-state"
                                                            on:click=move |_| state_action("Resume", cid_resume.clone())>"Resume"</button>
                                                        <button class="btn btn-sm btn-secondary ct-discard-state"
                                                            title="Delete the saved state; the container then starts normally"
                                                            on:click=move |_| state_action("Discard state of", cid_discard.clone())>"Discard state"</button>
                                                    })}
                                                    {(running && saved_state.is_none()).then(|| view! {
                                                        <button class="btn btn-sm btn-warning ct-save-state"
                                                            title="Checkpoint the running processes (CRIU) and stop; Resume continues them"
                                                            on:click=move |_| state_action("Save state of", cid_save.clone())>"Save state"</button>
                                                    })}
                                                    <button
                                                        class="btn btn-sm btn-warning ct-stop"
                                                        disabled=!running
                                                        title=if running { "" } else { "Not running" }
                                                        on:click=move |_| stop_container(container_id_stop.clone())
                                                    >"Stop"</button>
                                                    {(container.runtime == "lxc").then(|| view! {
                                                        <a class="btn btn-sm btn-primary lxc-manage" href=format!("/containers/{}/lxc", container.id)>"Manage"</a>
                                                    })}
                                                    <a class="btn btn-sm" href=format!("/containers/{}/logs?runtime={}", container.id, container.runtime)>"Logs"</a>
                                                    {if running {
                                                        view! { <a class="btn btn-sm ct-terminal" href=format!("/containers/{}/exec?runtime={}", container.id, container.runtime)>"Terminal"</a> }.into_view()
                                                    } else {
                                                        view! { <button class="btn btn-sm ct-terminal" disabled=true title="Start the container to open a terminal in it">"Terminal"</button> }.into_view()
                                                    }}
                                                    <crate::features::IfMigrate>
                                                        <a class="btn btn-sm ct-migrate" title="Move this container to another node of the cluster"
                                                            href=mig_href.clone()>"Migrate"</a>
                                                    </crate::features::IfMigrate>
                                                    <a class="btn btn-sm container-firewall" href=format!("/containers/{}/firewall", container.id)>"Firewall"</a>
                                                    {matches!(container.runtime.as_str(), "lxc" | "lxd" | "incus").then(|| view! {
                                                        <a class="btn btn-sm container-console" href=format!("/containers/{}/console?runtime={}", container.id, container.runtime)>"Console"</a>
                                                    })}
                                                    <button
                                                        class="btn btn-sm btn-danger"
                                                        on:click=move |_| delete_container(container_id_delete.clone())
                                                    >"Delete"</button>
                                                </td>
                                            </tr>
                                        }
                                    }).collect_view()}
                                </tbody>
                            </table>
                        }.into_view()
                    }
                }
            }}
        </div>
    }
}

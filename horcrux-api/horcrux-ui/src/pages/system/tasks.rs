//! Task log: every long-running host operation (package installs, syncs,
//! service and configuration changes) with its status and log; a running
//! task can be stopped.
use crate::api::*;
use leptos::*;
use leptos_router::use_query_map;

fn fmt_time(t: i64) -> String {
    let d = web_sys::js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(t as f64 * 1000.0));
    let iso: String = d.to_iso_string().into();
    iso.replace('T', " ")
        .trim_end_matches('Z')
        .split('.')
        .next()
        .unwrap_or("")
        .to_string()
}

fn status_class(s: &str) -> &'static str {
    match s {
        "ok" => "text-green-600",
        "running" => "text-blue-600",
        "stopped" | "interrupted" => "text-yellow-600",
        _ => "text-red-600",
    }
}

/// The selected task as the 3 s poll sees it, or `None` when the page is already gone.
///
/// A request can answer after the user left the page (or the app sent them to the login page): its signals are
/// disposed by then, and reading one panics, which aborts the whole wasm module ("unreachable executed": every page
/// is dead until a reload). Seen in CI under load as `Attempted to get a signal after it was disposed` at this read.
fn selected_if_alive(selected: ReadSignal<Option<String>>) -> Option<Option<String>> {
    selected.try_get_untracked()
}

#[component]
pub fn TasksPage() -> impl IntoView {
    let (tasks, set_tasks) = create_signal(Vec::<TaskRecord>::new());
    let (error, set_error) = create_signal(None::<String>);
    // `?status=running` / `?upid=...`: the dashboard links to a filtered list
    // and to one task's log.
    let query = use_query_map();
    let init_status = query
        .get_untracked()
        .get("status")
        .cloned()
        .filter(|s| matches!(s.as_str(), "running" | "ok" | "error" | "stopped"))
        .unwrap_or_default();
    let (filter, set_filter) = create_signal(init_status);
    let (selected, set_selected) = create_signal(query.get_untracked().get("upid").cloned());
    let (log, set_log) = create_signal(Vec::<String>::new());

    let reload = move || {
        spawn_local(async move {
            let Some(status) = filter.try_get_untracked() else {
                return; // the page is already gone
            };
            match list_tasks(&status).await {
                Ok(t) => {
                    set_error.set(None);
                    set_tasks.set(t);
                }
                Err(e) => set_error.set(Some(format!("Failed to load tasks: {}", e))),
            }
            if let Some(Some(u)) = selected_if_alive(selected) {
                if let Ok(l) = get_task_log(&u).await {
                    set_log.set(l.lines);
                }
            }
        });
    };
    create_effect(move |_| {
        filter.track();
        reload();
    });
    let interval = set_interval_with_handle(reload, std::time::Duration::from_secs(3)).ok();
    on_cleanup(move || {
        if let Some(h) = interval {
            h.clear();
        }
    });

    let stop = move |upid: String| {
        spawn_local(async move {
            if let Err(e) = stop_task(&upid).await {
                set_error.set(Some(format!("Cannot stop task: {}", e)));
            }
            reload();
        });
    };

    view! {
        <div class="tasks-page">
            <div class="page-header">
                <h1>"Tasks"</h1>
                <div class="header-actions">
                    <select
                        aria-label="Filter by state"
                        prop:value=filter
                        on:change=move |ev| set_filter.set(event_target_value(&ev))
                    >
                        <option value="" selected=move || filter.get() == "">"All"</option>
                        <option value="running" selected=move || filter.get() == "running">"Running"</option>
                        <option value="ok" selected=move || filter.get() == "ok">"Succeeded"</option>
                        <option value="error" selected=move || filter.get() == "error">"Failed"</option>
                        <option value="stopped" selected=move || filter.get() == "stopped">"Stopped"</option>
                    </select>
                    <button class="btn btn-secondary" on:click=move |_| reload()>"Refresh"</button>
                </div>
            </div>
            {move || error.get().map(|m| view! { <div class="alert alert-error">{m}</div> })}
            <table class="table">
                <thead>
                    <tr>
                        <th>"Started"</th><th>"Type"</th><th>"Target"</th>
                        <th>"User"</th><th>"Status"</th><th>"Duration"</th><th></th>
                    </tr>
                </thead>
                <tbody>
                    {move || {
                        let rows = tasks.get();
                        if rows.is_empty() {
                            // Empty state with the way forward: tasks are created by guest and storage
                            // operations; a filtered empty list offers to show every task instead.
                            return if filter.get().is_empty() {
                                view! { <tr class="empty-tasks"><td colspan="7">
                                    "No tasks yet. Starting, stopping, migrating or backing up a guest records a task here. "
                                    <a href="/vms">"Go to Virtual Machines"</a>
                                </td></tr> }.into_view()
                            } else {
                                view! { <tr class="empty-tasks"><td colspan="7">
                                    "No tasks with this status. "
                                    <a href="/tasks" on:click=move |_| { set_filter.set(String::new()); reload(); }>"Show all tasks"</a>
                                </td></tr> }.into_view()
                            };
                        }
                        rows.into_iter().map(|t| {
                            let upid = t.upid.clone();
                            let upid2 = t.upid.clone();
                            let upid3 = t.upid.clone();
                            let running = t.status == "running";
                            let dur = t.end_time.map(|e| format!("{} s", e - t.start_time)).unwrap_or_else(|| "-".into());
                            view! {
                                <tr class="task-row" id=upid.clone()>
                                    <td>{fmt_time(t.start_time)}</td>
                                    <td>{t.task_type.clone()}</td>
                                    <td>{t.target.clone().unwrap_or_default()}</td>
                                    <td>{t.user.clone()}</td>
                                    <td class=status_class(&t.status)>{t.status.clone()}</td>
                                    <td>{dur}</td>
                                    <td>
                                        <button class="btn btn-small" on:click=move |_| {
                                            set_selected.set(Some(upid2.clone()));
                                            set_log.set(vec![]);
                                            reload();
                                        }>"Log"</button>
                                        {running.then(|| view! {
                                            <button class="btn btn-small btn-danger" on:click=move |_| stop(upid3.clone())>"Stop"</button>
                                        })}
                                    </td>
                                </tr>
                            }
                        }).collect_view()
                    }}
                </tbody>
            </table>
            {move || selected.get().map(|u| view! {
                <div class="task-log">
                    <h3>"Log of " {u.clone()}</h3>
                    <pre class="log-output" style="max-height: 24em; overflow: auto">{move || log.get().join("\n")}</pre>
                    <button class="btn btn-secondary" on:click=move |_| set_selected.set(None)>"Close"</button>
                </div>
            })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use leptos::SignalDispose;

    #[test]
    fn a_poll_that_answers_after_the_page_is_gone_does_not_read_a_dead_signal() {
        let runtime = create_runtime();
        let (selected, _set) = create_signal(Some("UPID:n:1".to_string()));
        assert_eq!(
            selected_if_alive(selected),
            Some(Some("UPID:n:1".to_string()))
        );
        // what leaving the page does to the signals its component created
        selected.dispose();
        assert_eq!(selected_if_alive(selected), None);
        runtime.dispose();
    }
}

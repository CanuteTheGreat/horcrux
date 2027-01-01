//! Task log: every long-running host operation (package installs, syncs,
//! service and configuration changes) with its status and log; a running
//! task can be stopped.
use crate::api::*;
use leptos::*;
use leptos_router::use_query_map;

/// "1 h 02 min", "3 min 05 s", "12 s"
fn fmt_duration(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    if h > 0 {
        format!("{h} h {m:02} min")
    } else if m > 0 {
        format!("{m} min {s:02} s")
    } else {
        format!("{s} s")
    }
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
    // `?target=<guest id>`: only that guest's tasks, with the log of its newest failed task
    // (or newest task) open: the "Task log" link next to a failed start lands here.
    let target = query
        .get_untracked()
        .get("target")
        .cloned()
        .filter(|t| !t.is_empty());
    let target = store_value(target);
    let (selected, set_selected) = create_signal(query.get_untracked().get("upid").cloned());
    let (log, set_log) = create_signal(Vec::<String>::new());

    let reload = move || {
        let Some(target) = target.try_get_value() else {
            return;
        };
        spawn_local(async move {
            let Some(status) = filter.try_get_untracked() else {
                return; // the page is already gone
            };
            match list_tasks(&status).await {
                Ok(mut t) => {
                    set_error.set(None);
                    if let Some(tg) = &target {
                        t.retain(|x| x.target.as_deref() == Some(tg.as_str()));
                        if selected.try_get_untracked().is_some_and(|u| u.is_none()) {
                            let newest = |failed: bool| {
                                t.iter()
                                    .filter(|x| !failed || x.status == "error")
                                    .max_by_key(|x| x.start_time)
                                    .map(|x| x.upid.clone())
                            };
                            if let Some(u) = newest(true).or_else(|| newest(false)) {
                                set_selected.set(Some(u));
                            }
                        }
                    }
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
                {let t = query.get_untracked().get("target").cloned().filter(|t| !t.is_empty());
                    t.map(|t| view! { <p class="form-help" id="tasks-target">"Tasks of " <strong>{t}</strong>" "<a href="/tasks">"Show all tasks"</a></p> })}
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
            <div class="table-container">
            <table class="table">
                <thead>
                    <tr>
                        <th>"Started"</th><th>"Type"</th><th>"Target"</th>
                        <th>"User"</th><th>"Status and result"</th><th>"Duration"</th><th></th>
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
                            let dur = t.duration_secs
                                .or_else(|| t.end_time.map(|e| e - t.start_time))
                                .map(fmt_duration)
                                .unwrap_or_else(|| "-".into());
                            // "running 42 %" while a task knows how far it is
                            let status = match (running, t.progress) {
                                (true, Some(p)) => format!("running {p} %"),
                                _ => t.status.clone(),
                            };
                            let result = t.result.clone().unwrap_or_default();
                            view! {
                                <tr class="task-row" id=upid.clone()>
                                    <td><crate::utils::Time secs=t.start_time/></td>
                                    <td>{t.task_type.clone()}</td>
                                    <td>{t.target.clone().unwrap_or_default()}</td>
                                    <td>{t.user.clone()}</td>
                                    <td>
                                        <span class=status_class(&t.status)>{status}</span>
                                        {(!result.is_empty()).then(|| view! {
                                            <div class="task-result" style="max-width: 32em; overflow-wrap: anywhere; white-space: normal; opacity: .8">{result.clone()}</div>
                                        })}
                                    </td>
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
            </div>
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

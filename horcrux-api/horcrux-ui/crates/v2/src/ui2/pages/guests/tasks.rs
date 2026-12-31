//! Tasks tab: what was done to this guest, newest first, with who did it, how long it took, how it ended, and the node's
//! own log of each one. A failed task says why in the node's words.

use super::super::super::components::{Banner, Btn, EmptyState, Skeleton, StatusChip};
use super::super::super::live::use_live;
use super::super::super::tasks::{self, TStatus, Task};
use super::super::super::{clock, fmt};
use super::common::*;
use crate::api;
use leptos::*;

/// Tasks about `id` or `name` (the node writes either).
pub fn for_guest(all: Vec<Task>, id: &str, name: &str) -> Vec<Task> {
    all.into_iter()
        .filter(|t| t.target.as_deref().is_some_and(|x| x == id || x == name))
        .collect()
}

#[component]
pub fn GuestTasks(id: String) -> impl IntoView {
    let live = use_live();
    let gid = store_value(id);
    let guest = use_guest(move || gid.get_value());
    let all = create_rw_signal(None::<Result<Vec<Task>, String>>);
    let load = move || {
        spawn_local(async move {
            match api::fetch_json::<serde_json::Value>("/tasks?limit=200").await {
                Ok(v) => all.put(Some(Ok(tasks::parse_list(&v)))),
                Err(e) => all.put(Some(Err(err_text(&e)))),
            }
        });
    };
    load();
    create_effect(move |_| {
        live.kick.get();
        load();
    });
    let open = create_rw_signal(None::<String>);
    let log = create_rw_signal(String::new());
    let show = move |t: Task| {
        if open.get_untracked().as_deref() == Some(t.id.as_str()) {
            open.set(None);
            return;
        }
        open.set(Some(t.id.clone()));
        log.set("Loading…".into());
        spawn_local(async move {
            match api::get_task_log(&t.id).await {
                Ok(l) if l.lines.is_empty() => {
                    log.put("The node kept no log lines for this task.".into())
                }
                Ok(l) => log.put(l.lines.join("\n")),
                Err(e) => log.put(format!("The log could not be read: {}", err_text(&e))),
            }
        });
    };
    // the newest task's log is already open when the tab appears: reading what happened is zero extra clicks
    create_effect(move |_| {
        if let Some(Ok(l)) = all.get() {
            if open.get_untracked().is_none() {
                let name = guest.get_untracked().map(|g| g.name).unwrap_or_default();
                if let Some(t) = for_guest(l, &gid.get_value(), &name).into_iter().next() {
                    show(t);
                }
            }
        }
    });
    view! {
        <div data-testid="guest-tasks">
            {move || match all.get() {
                None => view! { <Skeleton lines=4/> }.into_view(),
                Some(Err(e)) => view! { <Banner kind="crit"><b>"Tasks could not be read. "</b>{e}</Banner> }.into_view(),
                Some(Ok(l)) => {
                    let name = guest.get().map(|g| g.name).unwrap_or_default();
                    let mine = for_guest(l, &gid.get_value(), &name);
                    if mine.is_empty() {
                        view! { <EmptyState icon="task" title="Nothing recorded for this guest yet" text="Starts, stops, backups and snapshots of this VM appear here with their result."/> }.into_view()
                    } else {
                        view! {
                            <div class="tw"><table class="tbl cards" data-testid="tasks-table"><thead><tr><th>"Started"</th><th>"Task"</th><th>"By"</th><th>"Result"</th><th class="right">"Took"</th><th></th></tr></thead><tbody>
                                {mine.into_iter().map(|t| {
                                    let t2 = t.clone();
                                    let tid = t.id.clone();
                                    let st = match t.status { TStatus::Running => "info", TStatus::Ok => "ok", TStatus::Failed => "failed", TStatus::Cancelled => "stopped" };
                                    let took = t.finished.map(|f| fmt::uptime((f - t.started).max(0) as u64)).unwrap_or_else(|| "running".into());
                                    view! {
                                        <tr data-testid="task-row">
                                            <td>{clock::date_time(t.started)}</td>
                                            <td>{t.title.clone()}</td>
                                            <td class="muted">{t.user.clone().unwrap_or_default()}</td>
                                            <td><StatusChip state=st label=t.status.label()/>{t.error.clone().map(|e| view! { <div class="small crit-t">{e}</div> })}</td>
                                            <td class="right mono">{took}</td>
                                            <td class="act"><Btn sm=true testid="task-log" on_click=Callback::new(move |_| show(t2.clone()))>"Log"</Btn></td>
                                        </tr>
                                        {move || (open.get().as_deref() == Some(tid.as_str())).then(|| view! { <tr><td colspan="6"><pre class="mono small" style="white-space:pre-wrap;max-height:240px;overflow:auto" data-testid="task-log-text">{log.get()}</pre></td></tr> })}
                                    }
                                }).collect_view()}
                            </tbody></table></div>
                        }.into_view()
                    }
                }
            }}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn t(target: Option<&str>) -> Task {
        Task {
            id: "u".into(),
            title: "x".into(),
            target: target.map(str::to_string),
            user: None,
            status: TStatus::Ok,
            started: 0,
            finished: None,
            progress: None,
            error: None,
        }
    }
    #[test]
    fn only_this_guests_tasks() {
        let l = for_guest(
            vec![t(Some("web")), t(Some("101")), t(Some("db")), t(None)],
            "101",
            "web",
        );
        assert_eq!(l.len(), 2);
    }
}

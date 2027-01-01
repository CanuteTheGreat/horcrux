//! NAS snapshot policies and replication tasks: what runs on its schedule, and the last result.

use leptos::*;
use std::time::Duration;

fn focus_field(id: &str) {
    use wasm_bindgen::JsCast;
    if let Some(el) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id(id))
        .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
    {
        let _ = el.focus();
    }
}

#[derive(Clone, Debug, serde::Deserialize, PartialEq)]
pub struct Retention {
    pub count: Option<i64>,
    pub hourly: Option<i64>,
    pub daily: Option<i64>,
    pub weekly: Option<i64>,
    pub monthly: Option<i64>,
}

#[derive(Clone, Debug, serde::Deserialize, PartialEq)]
pub struct Policy {
    pub id: String,
    pub name: String,
    pub dataset: String,
    pub recursive: bool,
    pub schedule: String,
    pub prefix: String,
    pub retention: Retention,
    pub enabled: bool,
    pub last_run: Option<i64>,
    pub last_status: Option<String>,
    pub last_message: Option<String>,
    pub next_run: Option<i64>,
    pub running: bool,
}

#[derive(Clone, Debug, serde::Deserialize, PartialEq)]
pub struct Task {
    pub id: String,
    pub name: String,
    pub source_dataset: String,
    pub target_host: Option<String>,
    pub target_dataset: String,
    pub schedule: Option<String>,
    pub enabled: bool,
    pub last_run: Option<i64>,
    pub last_status: Option<String>,
    pub last_message: Option<String>,
    pub last_bytes: Option<i64>,
    pub next_run: Option<i64>,
    pub running: bool,
}

fn when(ts: Option<i64>) -> String {
    match ts {
        None => "-".to_string(),
        Some(t) => {
            let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(t as f64 * 1000.0));
            String::from(d.to_locale_string("en-GB", &wasm_bindgen::JsValue::UNDEFINED))
        }
    }
}

fn retention_text(r: &Retention) -> String {
    let mut v = Vec::new();
    for (n, label) in [
        (r.count, "last"),
        (r.hourly, "hourly"),
        (r.daily, "daily"),
        (r.weekly, "weekly"),
        (r.monthly, "monthly"),
    ] {
        if let Some(n) = n.filter(|n| *n > 0) {
            v.push(format!("{} {}", n, label));
        }
    }
    if v.is_empty() {
        "keep all".to_string()
    } else {
        v.join(", ")
    }
}

fn status_cell(status: &Option<String>, running: bool) -> View {
    let s = if running {
        "running".to_string()
    } else {
        status.clone().unwrap_or_else(|| "never run".to_string())
    };
    let class = match s.as_str() {
        "success" => "status-running",
        "running" => "status-active",
        "failed" | "interrupted" => "status-stopped",
        _ => "",
    };
    view! { <span class=class>{s}</span> }.into_view()
}

fn num(s: &str) -> Option<i64> {
    s.trim().parse::<i64>().ok()
}

async fn send_json(method: &str, url: &str, body: serde_json::Value) -> Result<(), String> {
    let req = match method {
        "PUT" => crate::api::authed::put(url),
        _ => crate::api::authed::post(url),
    };
    let resp = req
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| format!("Network error: {}", e))?;
    if resp.ok() {
        Ok(())
    } else {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        Err(crate::api::error_text(status, &text))
    }
}

async fn call(method: &str, url: &str) -> Result<(), String> {
    let req = match method {
        "DELETE" => crate::api::authed::delete(url),
        _ => crate::api::authed::post(url),
    };
    let resp = req
        .send()
        .await
        .map_err(|e| format!("Network error: {}", e))?;
    if resp.ok() {
        Ok(())
    } else {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        Err(crate::api::error_text(status, &text))
    }
}

#[component]
pub fn ProtectionPage() -> impl IntoView {
    let (policies, set_policies) = create_signal(Vec::<Policy>::new());
    let (tasks, set_tasks) = create_signal(Vec::<Task>::new());
    let (error, set_error) = create_signal(None::<String>);
    let (loaded, set_loaded) = create_signal(false);
    // two quick actions put two list requests in flight: only the newest answer counts
    let load_seq = horcrux_ui_base::LoadSeq::default();

    let reload = move || {
        let mine = load_seq.start();
        spawn_local(async move {
            let mut err = None;
            let p = crate::api::authed::get("/api/nas/snapshot-policies")
                .send()
                .await;
            let t = crate::api::authed::get("/api/nas/replication/tasks")
                .send()
                .await;
            if !mine.is_current() {
                return;
            }
            match p {
                Ok(r) if r.ok() => {
                    if let Ok(v) = r.json::<Vec<Policy>>().await {
                        if !mine.is_current() {
                            return;
                        }
                        set_policies.set(v);
                    }
                }
                Ok(r) => {
                    let st = r.status();
                    let tx = r.text().await.unwrap_or_default();
                    err = Some(format!(
                        "Snapshot policies: {}",
                        crate::api::error_text(st, &tx)
                    ));
                }
                Err(e) => err = Some(format!("Network error: {}", e)),
            }
            match t {
                Ok(r) if r.ok() => {
                    if let Ok(v) = r.json::<Vec<Task>>().await {
                        if !mine.is_current() {
                            return;
                        }
                        set_tasks.set(v);
                    }
                }
                Ok(r) => {
                    let st = r.status();
                    let tx = r.text().await.unwrap_or_default();
                    err = Some(format!(
                        "Replication tasks: {}",
                        crate::api::error_text(st, &tx)
                    ));
                }
                Err(e) => err = Some(format!("Network error: {}", e)),
            }
            if mine.is_current() {
                set_error.set(err);
                set_loaded.set(true);
            }
        });
    };
    reload();
    // runs finish in the background: look again every few seconds
    crate::poll::poll_every(Duration::from_secs(5), reload);

    // an action: do it, show a refusal, reload
    let act = move |method: &'static str, url: String| {
        spawn_local(async move {
            match call(method, &url).await {
                Ok(()) => set_error.set(None),
                Err(e) => set_error.set(Some(e)),
            }
            reload();
        });
    };
    let confirm = |what: String| {
        web_sys::window()
            .and_then(|w| w.confirm_with_message(&what).ok())
            .unwrap_or(false)
    };

    // --- policy form
    let (p_name, set_p_name) = create_signal(String::new());
    let (p_dataset, set_p_dataset) = create_signal(String::new());
    let (p_schedule, set_p_schedule) = create_signal("0 * * * *".to_string());
    let (p_recursive, set_p_recursive) = create_signal(true);
    let (p_count, set_p_count) = create_signal(String::new());
    let (p_hourly, set_p_hourly) = create_signal("24".to_string());
    let (p_daily, set_p_daily) = create_signal("7".to_string());
    let (p_weekly, set_p_weekly) = create_signal("4".to_string());
    let (p_monthly, set_p_monthly) = create_signal(String::new());
    let add_policy = move |_| {
        let body = serde_json::json!({
            "name": p_name.get(),
            "dataset": p_dataset.get(),
            "schedule": p_schedule.get(),
            "recursive": p_recursive.get(),
            "retention": {
                "count": num(&p_count.get()),
                "hourly": num(&p_hourly.get()),
                "daily": num(&p_daily.get()),
                "weekly": num(&p_weekly.get()),
                "monthly": num(&p_monthly.get()),
            },
        });
        spawn_local(async move {
            match send_json("POST", "/api/nas/snapshot-policies", body).await {
                Ok(()) => {
                    set_error.set(None);
                    set_p_name.set(String::new());
                    set_p_dataset.set(String::new());
                }
                Err(e) => set_error.set(Some(e)),
            }
            reload();
        });
    };

    // --- task form
    let (t_name, set_t_name) = create_signal(String::new());
    let (t_source, set_t_source) = create_signal(String::new());
    let (t_host, set_t_host) = create_signal(String::new());
    let (t_target, set_t_target) = create_signal(String::new());
    let (t_schedule, set_t_schedule) = create_signal("0 0 * * *".to_string());
    let add_task = move |_| {
        let body = serde_json::json!({
            "name": t_name.get(),
            "source_dataset": t_source.get(),
            "target_host": t_host.get(),
            "target_dataset": t_target.get(),
            "schedule": t_schedule.get(),
        });
        spawn_local(async move {
            match send_json("POST", "/api/nas/replication/tasks", body).await {
                Ok(()) => {
                    set_error.set(None);
                    set_t_name.set(String::new());
                    set_t_source.set(String::new());
                    set_t_target.set(String::new());
                }
                Err(e) => set_error.set(Some(e)),
            }
            reload();
        });
    };

    let toggle = move |url: String, enabled: bool| {
        spawn_local(async move {
            match send_json("PUT", &url, serde_json::json!({ "enabled": enabled })).await {
                Ok(()) => set_error.set(None),
                Err(e) => set_error.set(Some(e)),
            }
            reload();
        });
    };

    view! {
        <div class="protection-page">
            <div class="page-header">
                <h1>"Snapshots & Replication"</h1>
                <p class="subtitle">"ZFS snapshot policies with retention, and replication to a second pool or node"</p>
            </div>

            {move || error.get().map(|e| view! { <p class="error" id="protection-error">{e}</p> })}

            <h2>"Snapshot policies"</h2>
            <table class="table" id="policy-table">
                <thead><tr>
                    <th>"Name"</th><th>"Dataset"</th><th>"Schedule"</th><th>"Keep"</th>
                    <th>"Last run"</th><th>"Result"</th><th>"Next run"</th><th>"Actions"</th>
                </tr></thead>
                <tbody>
                    {move || {
                        let rows = policies.get();
                        if rows.is_empty() && loaded.get() {
                            view! { <tr><td colspan="8">"No snapshot policies yet. "
                                <button class="btn btn-sm btn-primary" on:click=move |_| focus_field("pol-name")>"Add a snapshot policy"</button></td></tr> }.into_view()
                        } else {
                            rows.into_iter().map(|p| {
                                let id_run = p.id.clone();
                                let id_del = p.id.clone();
                                let id_tog = p.id.clone();
                                let name_del = p.name.clone();
                                let enabled = p.enabled;
                                view! {
                                    <tr class="policy-row" data-name=p.name.clone()>
                                        <td>{p.name.clone()}{if p.enabled { "" } else { " (paused)" }}</td>
                                        <td>{p.dataset.clone()}{if p.recursive { " (recursive)" } else { "" }}</td>
                                        <td><code>{p.schedule.clone()}</code></td>
                                        <td>{retention_text(&p.retention)}</td>
                                        <td class="last-run">{when(p.last_run)}</td>
                                        <td class="last-result">
                                            {status_cell(&p.last_status, p.running)}
                                            " "{p.last_message.clone().unwrap_or_default()}
                                        </td>
                                        <td>{if p.enabled { when(p.next_run) } else { "-".to_string() }}</td>
                                        <td>
                                            <button class="btn btn-sm" disabled=p.running
                                                on:click=move |_| act("POST", format!("/api/nas/snapshot-policies/{}/run", id_run))>"Run now"</button>
                                            <button class="btn btn-sm"
                                                on:click=move |_| toggle(format!("/api/nas/snapshot-policies/{}", id_tog), !enabled)>
                                                {if enabled { "Pause" } else { "Resume" }}</button>
                                            <button class="btn btn-sm btn-danger"
                                                on:click=move |_| {
                                                    if confirm(format!("Delete snapshot policy '{}'? Its snapshots stay.", name_del)) {
                                                        act("DELETE", format!("/api/nas/snapshot-policies/{}", id_del.clone()));
                                                    }
                                                }>"Delete"</button>
                                        </td>
                                    </tr>
                                }
                            }).collect_view()
                        }
                    }}
                </tbody>
            </table>

            <h3 style="margin-top: 1.5rem">"New snapshot policy"</h3>
            <div class="form-row fields">
                <div class="form-group"><label for="pol-name">"Name"</label><input id="pol-name" placeholder="nightly" prop:value=p_name on:input=move |e| set_p_name.set(event_target_value(&e))/></div>
                <div class="form-group"><label for="pol-dataset">"Dataset or pattern"</label><input id="pol-dataset" placeholder="tank/data" prop:value=p_dataset on:input=move |e| set_p_dataset.set(event_target_value(&e))/></div>
                <div class="form-group"><label for="pol-schedule">"Schedule (cron)"</label><input id="pol-schedule" placeholder="0 * * * *" prop:value=p_schedule on:input=move |e| set_p_schedule.set(event_target_value(&e))/></div>
                <div class="form-group"><label for="pol-recursive">"Include child datasets"</label><input id="pol-recursive" type="checkbox" prop:checked=p_recursive on:change=move |e| set_p_recursive.set(event_target_checked(&e))/></div>
            </div>
            <p class="help-text" style="margin: 0.75rem 0 1rem">"A dataset name, or a pattern such as tank/* to cover several. Cron has five fields: minute hour day month weekday."</p>
            <div class="form-row fields" style="margin-top: 0.5rem">
                <div class="form-group"><label for="pol-count">"Keep last"</label><input id="pol-count" size="3" prop:value=p_count on:input=move |e| set_p_count.set(event_target_value(&e))/></div><div class="form-group"><label for="pol-hourly">"Hourly"</label><input id="pol-hourly" size="3" prop:value=p_hourly on:input=move |e| set_p_hourly.set(event_target_value(&e))/></div><div class="form-group"><label for="pol-daily">"Daily"</label><input id="pol-daily" size="3" prop:value=p_daily on:input=move |e| set_p_daily.set(event_target_value(&e))/></div><div class="form-group"><label for="pol-weekly">"Weekly"</label><input id="pol-weekly" size="3" prop:value=p_weekly on:input=move |e| set_p_weekly.set(event_target_value(&e))/></div><div class="form-group"><label for="pol-monthly">"Monthly"</label><input id="pol-monthly" size="3" prop:value=p_monthly on:input=move |e| set_p_monthly.set(event_target_value(&e))/></div>
                <button id="pol-add" class="btn btn-primary" on:click=add_policy>"Add policy"</button>
            </div>

            <h2 style="margin-top: 2rem">"Replication tasks"</h2>
            <table class="table" id="task-table">
                <thead><tr>
                    <th>"Name"</th><th>"Source"</th><th>"Destination"</th><th>"Schedule"</th>
                    <th>"Last run"</th><th>"Result"</th><th>"Next run"</th><th>"Actions"</th>
                </tr></thead>
                <tbody>
                    {move || {
                        let rows = tasks.get();
                        if rows.is_empty() && loaded.get() {
                            view! { <tr><td colspan="8">"No replication tasks yet. "
                                <button class="btn btn-sm btn-primary" on:click=move |_| focus_field("task-name")>"Add a replication task"</button></td></tr> }.into_view()
                        } else {
                            rows.into_iter().map(|t| {
                                let id_run = t.id.clone();
                                let id_del = t.id.clone();
                                let id_tog = t.id.clone();
                                let name_del = t.name.clone();
                                let enabled = t.enabled;
                                let dest = match &t.target_host {
                                    Some(h) => format!("{}:{}", h, t.target_dataset),
                                    None => format!("{} (this node)", t.target_dataset),
                                };
                                view! {
                                    <tr class="task-row" data-name=t.name.clone()>
                                        <td>{t.name.clone()}{if t.enabled { "" } else { " (paused)" }}</td>
                                        <td>{t.source_dataset.clone()}</td>
                                        <td>{dest}</td>
                                        <td><code>{t.schedule.clone().unwrap_or_else(|| "manual".to_string())}</code></td>
                                        <td class="last-run">{when(t.last_run)}</td>
                                        <td class="last-result">
                                            {status_cell(&t.last_status, t.running)}
                                            " "{t.last_message.clone().unwrap_or_default()}
                                        </td>
                                        <td>{if t.enabled { when(t.next_run) } else { "-".to_string() }}</td>
                                        <td>
                                            <button class="btn btn-sm" disabled=t.running
                                                on:click=move |_| act("POST", format!("/api/nas/replication/tasks/{}/run", id_run))>"Run now"</button>
                                            <button class="btn btn-sm"
                                                on:click=move |_| toggle(format!("/api/nas/replication/tasks/{}", id_tog), !enabled)>
                                                {if enabled { "Pause" } else { "Resume" }}</button>
                                            <button class="btn btn-sm btn-danger"
                                                on:click=move |_| {
                                                    if confirm(format!("Delete replication task '{}'? The copies stay.", name_del)) {
                                                        act("DELETE", format!("/api/nas/replication/tasks/{}", id_del.clone()));
                                                    }
                                                }>"Delete"</button>
                                        </td>
                                    </tr>
                                }
                            }).collect_view()
                        }
                    }}
                </tbody>
            </table>

            <h3 style="margin-top: 1.5rem">"New replication task"</h3>
            <div class="form-row fields">
                <div class="form-group"><label for="task-name">"Name"</label><input id="task-name" placeholder="to-backup" prop:value=t_name on:input=move |e| set_t_name.set(event_target_value(&e))/></div>
                <div class="form-group"><label for="task-source">"Source dataset"</label><input id="task-source" placeholder="tank/data" prop:value=t_source on:input=move |e| set_t_source.set(event_target_value(&e))/></div>
                <div class="form-group"><label for="task-host">"Target node"</label><input id="task-host" placeholder="this node" prop:value=t_host on:input=move |e| set_t_host.set(event_target_value(&e))/></div>
                <div class="form-group"><label for="task-target">"Target dataset"</label><input id="task-target" placeholder="backup/data" prop:value=t_target on:input=move |e| set_t_target.set(event_target_value(&e))/></div>
                <div class="form-group"><label for="task-schedule">"Schedule (cron)"</label><input id="task-schedule" placeholder="manual" prop:value=t_schedule on:input=move |e| set_t_schedule.set(event_target_value(&e))/></div>
                <button id="task-add" class="btn btn-primary" on:click=add_task>"Add task"</button>
            </div>
            <p class="help-text" style="margin: 0.75rem 0 1rem">"Leave the target node empty to replicate to another pool on this node; a host name replicates over ssh. Leave the schedule empty to run it by hand."</p>
        </div>
    }
}

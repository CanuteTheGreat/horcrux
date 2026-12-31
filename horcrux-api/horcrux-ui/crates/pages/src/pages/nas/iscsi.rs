//! iSCSI Target Management Page: list, create and delete targets, add and remove
//! LUNs and the initiators that may log in.

use leptos::*;

#[derive(Clone, Debug, serde::Deserialize)]
pub struct IscsiTarget {
    pub iqn: String,
    pub alias: Option<String>,
    #[serde(default)]
    pub luns: Vec<IscsiLun>,
    #[serde(default)]
    pub acls: Vec<String>,
    #[serde(default)]
    pub sessions: u32,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct IscsiLun {
    pub lun_id: u32,
    pub path: String,
    pub size_bytes: u64,
}

/// One request; Ok(()) or the text to show the user (the server's own sentence).
async fn send(req: reqwasm::http::Request, json: Option<serde_json::Value>) -> Result<(), String> {
    let req = match json {
        Some(b) => req
            .header("Content-Type", "application/json")
            .body(b.to_string()),
        None => req,
    };
    match req.send().await {
        Ok(r) if r.ok() => Ok(()),
        Ok(r) => {
            let status = r.status();
            let body = r.text().await.unwrap_or_default();
            Err(crate::api::error_text(status, &body))
        }
        Err(e) => Err(format!(
            "Could not reach the server: {e}. Check the connection and try again."
        )),
    }
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

#[component]
pub fn IscsiPage() -> impl IntoView {
    let (targets, set_targets) = create_signal(Vec::<IscsiTarget>::new());
    let (loading, set_loading) = create_signal(true);
    let (error, set_error) = create_signal(None::<String>);
    let (load_error, set_load_error) = create_signal(None::<String>);
    let (notice, set_notice) = create_signal(None::<String>);
    // 424: the node has no iSCSI target framework (tgtadm); shown as an empty state, not an error.
    let (unavailable, set_unavailable) = create_signal(None::<crate::api::Unavailable>);
    let (reload, set_reload) = create_signal(0u32);
    let load_gen = store_value(0u32);
    let (new_name, set_new_name) = create_signal(String::new());

    // Load targets; an older answer that lands after a newer request is dropped.
    create_effect(move |_| {
        reload.get();
        load_gen.update_value(|g| *g += 1);
        let my_gen = load_gen.get_value();
        spawn_local(async move {
            match crate::api::authed::get("/api/nas/iscsi/targets")
                .send()
                .await
            {
                Ok(resp) => {
                    let status = resp.status();
                    let ok = resp.ok();
                    let body = resp.text().await.unwrap_or_default();
                    if load_gen.get_value() != my_gen {
                        return;
                    }
                    if ok {
                        match serde_json::from_str::<Vec<IscsiTarget>>(&body) {
                            Ok(data) => {
                                set_targets.set(data);
                                set_load_error.set(None);
                                set_unavailable.set(None);
                            }
                            Err(_) => set_load_error.set(Some(
                                "The server answered with a list this page cannot read. Reload the page; if it persists, update Horcrux.".into(),
                            )),
                        }
                    } else if status == 424 {
                        set_unavailable.set(crate::api::parse_unavailable(
                            &crate::api::error_text(status, &body),
                        ));
                    } else {
                        set_load_error.set(Some(crate::api::error_text(status, &body)));
                    }
                }
                Err(e) => {
                    if load_gen.get_value() == my_gen {
                        set_load_error.set(Some(format!(
                            "Could not reach the server: {e}. Check the connection and reload."
                        )));
                    }
                }
            }
            set_loading.set(false);
        });
    });

    // Run one change, show its result, then refresh the list.
    let run = move |req: reqwasm::http::Request, json: Option<serde_json::Value>, done: String| {
        spawn_local(async move {
            match send(req, json).await {
                Ok(()) => {
                    set_error.set(None);
                    set_notice.set(Some(done));
                }
                Err(e) => {
                    set_notice.set(None);
                    set_error.set(Some(e));
                }
            }
            set_reload.update(|n| *n += 1);
        });
    };

    let create_target = move |_| {
        let name = new_name.get().trim().to_string();
        if name.is_empty() {
            set_error.set(Some("Type a name for the new target first.".into()));
            return;
        }
        set_new_name.set(String::new());
        run(
            crate::api::authed::post("/api/nas/iscsi/targets"),
            Some(serde_json::json!({ "name": name })),
            format!("Target {name} created."),
        );
    };

    let delete_target = move |iqn: String| {
        if web_sys::window()
            .and_then(|w| {
                w.confirm_with_message(&format!(
                    "Delete the iSCSI target {iqn}? Connected initiators lose their disks."
                ))
                .ok()
            })
            .unwrap_or(false)
        {
            run(
                crate::api::authed::delete(&format!("/api/nas/iscsi/targets/{}", enc(&iqn))),
                None,
                format!("Target {iqn} deleted."),
            );
        }
    };

    view! {
        <div class="iscsi-page" data-testid="iscsi-page">
            <div class="page-header">
                <h1>"iSCSI Targets"</h1>
            </div>

            {move || notice.get().map(|n| view! { <p class="success" data-testid="iscsi-notice">{n}</p> })}
            {move || error.get().or_else(|| load_error.get()).map(|e| view! { <p class="error" data-testid="iscsi-error">{e}</p> })}

            {move || {
                if let Some(u) = unavailable.get() {
                    view! { <crate::components::UnavailableState info=u on_retry=Callback::new(move |_: ()| set_reload.update(|n| *n += 1))/> }.into_view()
                } else {
                    view! {
                        <div class="form-row">
                            <input type="text" placeholder="name, e.g. backups" data-testid="iscsi-new-name"
                                prop:value=move || new_name.get()
                                on:input=move |ev| set_new_name.set(event_target_value(&ev)) />
                            <button class="btn btn-primary" data-testid="iscsi-create" on:click=create_target>"Create target"</button>
                        </div>
                        {move || if loading.get() {
                            view! { <p class="loading">"Loading iSCSI targets..."</p> }.into_view()
                        } else if targets.get().is_empty() {
                            view! {
                                <div class="no-data">
                                    <p>"No iSCSI targets yet."</p>
                                    <p>"Type a name above and press Create target, then add a LUN (a file or volume) to share."</p>
                                </div>
                            }.into_view()
                        } else {
                            view! {
                                <div class="target-list">
                                    <For each=move || targets.get() key=|t| t.iqn.clone()
                                        children=move |t| view! { <TargetCard target=t run=Callback::new(move |(r, j, d): (reqwasm::http::Request, Option<serde_json::Value>, String)| run(r, j, d)) on_delete=Callback::new(delete_target) /> } />
                                </div>
                            }.into_view()
                        }}
                    }.into_view()
                }
            }}
        </div>
    }
}

#[component]
fn TargetCard(
    target: IscsiTarget,
    run: Callback<(reqwasm::http::Request, Option<serde_json::Value>, String)>,
    on_delete: Callback<String>,
) -> impl IntoView {
    let (lun_id, set_lun_id) = create_signal(String::new());
    let (lun_path, set_lun_path) = create_signal(String::new());
    let (initiator, set_initiator) = create_signal(String::new());
    let iqn = target.iqn.clone();
    let total_size: u64 = target.luns.iter().map(|l| l.size_bytes).sum();
    let next_lun = target.luns.iter().map(|l| l.lun_id).max().unwrap_or(0) + 1;
    set_lun_id.set(next_lun.to_string());

    let add_lun = {
        let iqn = iqn.clone();
        move |_| {
            let id: u32 = lun_id.get().trim().parse().unwrap_or(0);
            let path = lun_path.get().trim().to_string();
            run.call((
                crate::api::authed::post(&format!("/api/nas/iscsi/targets/{}/luns", enc(&iqn))),
                Some(serde_json::json!({ "lun_id": id, "path": path })),
                format!("LUN {id} added to {iqn}."),
            ));
        }
    };
    let add_acl = {
        let iqn = iqn.clone();
        move |_| {
            let who = initiator.get().trim().to_string();
            set_initiator.set(String::new());
            run.call((
                crate::api::authed::post(&format!("/api/nas/iscsi/targets/{}/acls", enc(&iqn))),
                Some(serde_json::json!({ "initiator_pattern": who })),
                format!("{who} may now connect to {iqn}."),
            ));
        }
    };

    let luns = target.luns.clone();
    let acls = target.acls.clone();
    let iqn_for_luns = iqn.clone();
    let iqn_for_acls = iqn.clone();
    let iqn_del = iqn.clone();
    let tid = iqn.clone();

    view! {
        <div class="target-card" data-testid=format!("iscsi-target-{tid}")>
            <div class="target-header">
                <div class="target-iqn">
                    <h3>{iqn.clone()}</h3>
                    {target.alias.clone().map(|a| view! { <span class="alias">"(" {a} ")"</span> })}
                </div>
                <span class="value">{format!("{} session(s)", target.sessions)}</span>
            </div>
            <div class="target-info">
                <div class="info-item"><span class="label">"LUNs:"</span> <span class="value">{luns.len()}</span></div>
                <div class="info-item"><span class="label">"Total size:"</span> <span class="value">{format_bytes(total_size)}</span></div>
            </div>

            <h4>"LUNs"</h4>
            {if luns.is_empty() {
                view! { <p class="hint">"No LUN yet. Add one below: give it a number and the file or block device it is stored on."</p> }.into_view()
            } else {
                view! {
                    <table class="lun-table">
                        <thead><tr><th>"LUN"</th><th>"Stored on"</th><th>"Size"</th><th></th></tr></thead>
                        <tbody>
                            {luns.into_iter().map(|lun| {
                                let url = format!("/api/nas/iscsi/targets/{}/luns/{}", enc(&iqn_for_luns), lun.lun_id);
                                let id = lun.lun_id;
                                let iq = iqn_for_luns.clone();
                                view! {
                                    <tr data-testid=format!("iscsi-lun-{id}")>
                                        <td>{id}</td>
                                        <td><code>{lun.path.clone()}</code></td>
                                        <td>{format_bytes(lun.size_bytes)}</td>
                                        <td><button class="btn btn-sm btn-danger" data-testid=format!("iscsi-lun-delete-{id}")
                                            on:click=move |_| {
                                                if web_sys::window().and_then(|w| w.confirm_with_message(&format!("Remove LUN {id} from {iq}? The file or volume it is stored on is not deleted.")).ok()).unwrap_or(false) {
                                                    run.call((crate::api::authed::delete(&url), None, format!("LUN {id} removed.")));
                                                }
                                            }>"Remove"</button></td>
                                    </tr>
                                }
                            }).collect_view()}
                        </tbody>
                    </table>
                }.into_view()
            }}
            <div class="form-row">
                <input type="number" min="1" style="width:5em" placeholder="LUN" data-testid="iscsi-lun-id"
                    prop:value=move || lun_id.get() on:input=move |ev| set_lun_id.set(event_target_value(&ev)) />
                <input type="text" placeholder="/var/lib/iscsi/disk1.img or /dev/zvol/..." data-testid="iscsi-lun-path"
                    prop:value=move || lun_path.get() on:input=move |ev| set_lun_path.set(event_target_value(&ev)) />
                <button class="btn btn-sm" data-testid="iscsi-lun-add" on:click=add_lun>"Add LUN"</button>
            </div>

            <h4>"Who may connect"</h4>
            {if acls.is_empty() {
                view! { <p class="hint">"Nobody is allowed yet. Add an initiator name (iqn...), an address, or ALL for any initiator."</p> }.into_view()
            } else {
                view! {
                    <ul class="acl-list">
                        {acls.into_iter().map(|a| {
                            let url = format!("/api/nas/iscsi/targets/{}/acls/{}", enc(&iqn_for_acls), enc(&a));
                            let label = if a == "ALL" { "ALL (any initiator)".to_string() } else { a.clone() };
                            let done = format!("{a} removed from the access list.");
                            view! {
                                <li data-testid=format!("iscsi-acl-{a}")>
                                    <code>{label}</code>" "
                                    <button class="btn btn-sm btn-danger" data-testid=format!("iscsi-acl-delete-{a}")
                                        on:click=move |_| run.call((crate::api::authed::delete(&url), None, done.clone()))>"Remove"</button>
                                </li>
                            }
                        }).collect_view()}
                    </ul>
                }.into_view()
            }}
            <div class="form-row">
                <input type="text" placeholder="iqn.1993-08.org.debian:01:abc, 10.0.0.5 or ALL" data-testid="iscsi-acl-input"
                    prop:value=move || initiator.get() on:input=move |ev| set_initiator.set(event_target_value(&ev)) />
                <button class="btn btn-sm" data-testid="iscsi-acl-add" on:click=add_acl>"Allow"</button>
            </div>

            <div class="target-actions">
                <button class="btn btn-sm btn-danger" data-testid="iscsi-target-delete"
                    on:click=move |_| on_delete.call(iqn_del.clone())>"Delete target"</button>
            </div>
        </div>
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    const TB: u64 = GB * 1024;

    if bytes >= TB {
        format!("{:.2} TB", bytes as f64 / TB as f64)
    } else if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.2} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.2} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

//! System > Node Configuration: the result of the last configuration merge.
//! An update merges the shipped default of /etc/horcrux/config.toml into the
//! live file instead of replacing it; this card says what happened
//! ("configuration updated: N keys added, M kept, K conflicts"), shows the
//! diff and can restore the backup the merge took.
use crate::api::{fetch_json, post_json, ApiError};
use leptos::*;
use serde_json::{json, Value};

/// "configuration updated: 2 keys added, 5 kept, 1 conflicts" for one report.
pub fn summary_text(last: &Value) -> Option<String> {
    let r = last.get("report")?;
    let n = |k: &str| {
        r.get(k)
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0)
    };
    if last.get("reverted").and_then(Value::as_bool) == Some(true) {
        return Some("configuration merge reverted: the previous file is back".into());
    }
    let status = last.get("status").and_then(Value::as_str).unwrap_or("");
    if status == "rejected" {
        return Some(format!(
            "configuration NOT updated: {}",
            last.get("message")
                .and_then(Value::as_str)
                .unwrap_or("the merged result was invalid")
        ));
    }
    Some(format!(
        "configuration updated: {} keys added, {} kept, {} conflicts",
        n("added"),
        n("kept"),
        n("conflicts")
    ))
}

/// Can the last merge be reverted (it wrote a file and was not reverted yet)?
pub fn can_revert(last: &Value) -> bool {
    last.get("backup").map(|b| !b.is_null()).unwrap_or(false)
        && last.get("reverted").and_then(Value::as_bool) != Some(true)
        && last.get("status").and_then(Value::as_str) == Some("merged")
}

#[component]
pub fn ConfigMergeCard() -> impl IntoView {
    let (files, set_files) = create_signal(Vec::<Value>::new());
    let (msg, set_msg) = create_signal(None::<(bool, String)>);
    let load = move || {
        spawn_local(async move {
            match fetch_json::<Value>("/system/config-merge").await {
                Ok(v) => set_files.set(v["files"].as_array().cloned().unwrap_or_default()),
                Err(e) => set_msg.set(Some((false, e.message))),
            }
        })
    };
    create_effect(move |_| load());
    let revert = move |_| {
        if let Some(w) = web_sys::window() {
            if !w
                .confirm_with_message("Restore the configuration file from the backup the last merge took? Changes made since then are kept in a .pre-revert backup.")
                .unwrap_or(false)
            {
                return;
            }
        }
        spawn_local(async move {
            let r: Result<Value, ApiError> =
                post_json("/system/config-merge/revert", &json!({})).await;
            match r {
                Ok(_) => {
                    set_msg.set(Some((
                        true,
                        "Configuration restored from the backup.".into(),
                    )));
                    load();
                }
                Err(e) => set_msg.set(Some((false, e.message))),
            }
        })
    };
    view! {
        <div class="card" id="config-merge">
            <h2>"Configuration updates"</h2>
            <p class="help-text">"An update merges the new shipped defaults into your configuration file: your values are kept, new settings are added, settings that no longer exist are commented out. A backup is taken first."</p>
            {move || msg.get().map(|(ok, m)| view! { <div class=if ok { "alert alert-success" } else { "alert alert-error" } id="config-merge-msg">{m}</div> })}
            {move || {
                let fs = files.get();
                let any = fs.iter().any(|f| !f["last"].is_null());
                if !any {
                    return view! { <p id="config-merge-none">"Your configuration has not needed any merge since this node was installed."</p> }.into_view();
                }
                fs.into_iter().filter(|f| !f["last"].is_null()).map(|f| {
                    let last = f["last"].clone();
                    let file = f["file"].as_str().unwrap_or("").to_string();
                    let text = summary_text(&last).unwrap_or_default();
                    let at = last["at"].as_str().unwrap_or("").to_string();
                    let diff = last["diff"].as_str().unwrap_or("").to_string();
                    let conflicts: Vec<String> = last["report"]["conflicts"].as_array().cloned().unwrap_or_default().iter()
                        .map(|c| format!("{}: your value {} kept (new default {})", c["key"].as_str().unwrap_or(""), c["ours"].as_str().unwrap_or(""), c["theirs"].as_str().unwrap_or("")))
                        .collect();
                    let removed: Vec<String> = last["report"]["removed"].as_array().cloned().unwrap_or_default().iter()
                        .map(|c| format!("{} commented out (no longer used)", c["key"].as_str().unwrap_or("")))
                        .collect();
                    let revertable = can_revert(&last);
                    view! {
                        <div class="config-merge-file">
                            <p><strong id="config-merge-summary">{text}</strong>" "<code>{file}</code>" "<small>{at}</small></p>
                            {(!conflicts.is_empty()).then(|| view! { <ul id="config-merge-conflicts">{conflicts.into_iter().map(|c| view! { <li>{c}</li> }).collect_view()}</ul> })}
                            {(!removed.is_empty()).then(|| view! { <ul id="config-merge-removed">{removed.into_iter().map(|c| view! { <li>{c}</li> }).collect_view()}</ul> })}
                            {(!diff.is_empty()).then(|| view! {
                                <details id="config-merge-diff"><summary>"Show changes (diff)"</summary><pre class="mono">{diff}</pre></details>
                            })}
                            {revertable.then(|| view! {
                                <button id="config-merge-revert" class="btn btn-secondary btn-sm" type="button" on:click=revert>"Revert (restore backup)"</button>
                            })}
                        </div>
                    }
                }).collect_view()
            }}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_counts_the_report() {
        let last = json!({"status":"merged","backup":"/x","report":{"added":["a","b"],"kept":["c"],"conflicts":[]}});
        assert_eq!(
            summary_text(&last).unwrap(),
            "configuration updated: 2 keys added, 1 kept, 0 conflicts"
        );
        assert!(can_revert(&last));
    }

    #[test]
    fn rejected_and_reverted_say_so_and_cannot_be_reverted_again() {
        let rej = json!({"status":"rejected","message":"f left unchanged: invalid","report":{}});
        assert!(summary_text(&rej)
            .unwrap()
            .starts_with("configuration NOT updated"));
        assert!(!can_revert(&rej));
        let rv = json!({"status":"reverted","reverted":true,"backup":"/x","report":{}});
        assert!(summary_text(&rv).unwrap().contains("reverted"));
        assert!(!can_revert(&rv));
    }
}

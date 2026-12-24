//! The settings page: one row per key, edited in place, with Undo and Back to default.

use super::super::super::clock;
use super::super::super::components::{Banner, Btn, Card, ErrorState, PageHead, Toggle};
use crate::api;
use leptos::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Entry {
    key: String,
    help: String,
    value: Value,
    default: Value,
    source: String,
    updated_by: Option<String>,
    updated_at: Option<i64>,
}

#[derive(Deserialize)]
struct List {
    settings: Vec<Entry>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Hist {
    id: i64,
    key: String,
    old_value: Option<Value>,
}

#[derive(Deserialize)]
struct HistList {
    history: Vec<Hist>,
}

pub fn view() -> View {
    view! { <SettingsPage/> }.into_view()
}

/// Text shown in a field: a list is comma separated, a string has no quotes.
fn show(v: &Value) -> String {
    match v {
        Value::Array(a) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(String::from)
                    .unwrap_or_else(|| x.to_string())
            })
            .collect::<Vec<_>>()
            .join(", "),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Text typed in a field back to the JSON kind the key has (`like` is its current value).
fn parse(like: &Value, text: &str) -> Value {
    match like {
        Value::Array(_) => Value::Array(
            text.split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| json!(s))
                .collect(),
        ),
        Value::Number(_) => text
            .trim()
            .parse::<i64>()
            .map(|n| json!(n))
            .unwrap_or(json!(text)),
        _ => json!(text),
    }
}

#[component]
fn SettingsPage() -> impl IntoView {
    let reload = create_rw_signal(0u32);
    let data = create_resource(
        move || reload.get(),
        |_| async {
            let list = api::fetch_json::<List>("/api/system/settings").await?;
            let hist = api::fetch_json::<HistList>("/api/system/settings/history?limit=200")
                .await
                .map(|h| h.history)
                .unwrap_or_default();
            Ok::<_, api::ApiError>((list.settings, hist))
        },
    );
    let msg = create_rw_signal(None::<(&'static str, String)>);
    view! {
        <div class="page" data-testid="settings-page">
            <PageHead title="Settings" sub="what a person may change while the node runs; start-up values stay in config.toml".to_string()/>
            {move || msg.get().map(|(k, m)| view! { <Banner kind=k>{m}</Banner> })}
            {move || match data.get() {
                None => view! { <p class="muted">"Loading…"</p> }.into_view(),
                Some(Err(e)) => view! {
                    <ErrorState title="Settings could not be loaded" what=e.message.clone()
                        next="Check that you may view system settings, then try again."/>
                }.into_view(),
                Some(Ok((entries, hist))) => view! {
                    <Card title="Run-time settings" icon="gear">
                        <div class="stack">
                            {entries.into_iter().map(|e| {
                                let last = hist.iter().find(|h| h.key == e.key).cloned();
                                view! { <Row e=e last=last reload=reload msg=msg/> }
                            }).collect_view()}
                        </div>
                    </Card>
                }.into_view(),
            }}
            <Card title="Updates" icon="gear">
                <p class="muted">"Which release track this machine follows and which updates it installs by itself (None, In-series, All) are kept in the database like the settings above."</p>
                <a class="btn" href="/system/updates" data-testid="settings-updates-link">"Open the update settings"</a>
            </Card>
        </div>
    }
}

#[component]
fn Row(
    e: Entry,
    last: Option<Hist>,
    reload: RwSignal<u32>,
    msg: RwSignal<Option<(&'static str, String)>>,
) -> impl IntoView {
    let is_bool = e.value.is_boolean();
    let flag = create_rw_signal(e.value.as_bool().unwrap_or(false));
    let text = create_rw_signal(show(&e.value));
    let busy = create_rw_signal(false);
    let key = e.key.clone();
    let like = e.value.clone();
    let changed = {
        let like = like.clone();
        move || {
            if is_bool {
                flag.get() != like.as_bool().unwrap_or(false)
            } else {
                parse(&like, &text.get()) != like
            }
        }
    };
    let send = move |req: std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Value, api::ApiError>>>,
    >,
                     done: String| {
        busy.set(true);
        spawn_local(async move {
            match req.await {
                Ok(_) => msg.set(Some(("ok", done))),
                Err(err) => msg.set(Some(("crit", err.message))),
            }
            busy.set(false);
            reload.update(|n| *n += 1);
        });
    };
    let save = {
        let key = key.clone();
        let like = like.clone();
        move |_| {
            let v = if is_bool {
                json!(flag.get_untracked())
            } else {
                parse(&like, &text.get_untracked())
            };
            let path = format!("/api/system/settings/{key}");
            send(
                Box::pin(
                    async move { api::put_json::<Value, _>(&path, &json!({ "value": v })).await },
                ),
                format!("Saved {key}."),
            );
        }
    };
    let reset = {
        let key = key.clone();
        move |_| {
            let path = format!("/api/system/settings/{key}");
            send(
                Box::pin(async move { api::delete_json(&path).await.map(|_| Value::Null) }),
                format!("{key} is back to its default."),
            );
        }
    };
    let undo = {
        let key = key.clone();
        let id = last.as_ref().map(|h| h.id);
        move |_| {
            if let Some(id) = id {
                let path = format!("/api/system/settings/{key}/revert");
                send(
                    Box::pin(async move {
                        api::post_json::<Value, _>(&path, &json!({ "id": id })).await
                    }),
                    format!("Undid the last change to {key}."),
                );
            }
        }
    };
    let who = match (&e.updated_by, e.updated_at) {
        (Some(b), Some(t)) => format!("Changed by {b}, {}", clock::date_time(t)),
        _ if e.source == "last-good" => {
            "The database could not be read: showing the last good value".to_string()
        }
        _ => "Never changed: the default applies".to_string(),
    };
    let is_default = e.value == e.default;
    view! {
        <div class="row" data-testid=format!("setting-{}", e.key)>
            <div class="grow">
                <b class="mono">{e.key.clone()}</b>
                <div class="muted">{e.help.clone()}</div>
                <div class="faint">{who}{(!is_default).then(|| format!(" · default: {}", show(&e.default)))}</div>
            </div>
            {if is_bool {
                view! { <Toggle on=flag label=e.key.clone()/> }.into_view()
            } else {
                view! { <input class="in" aria-label=e.key.clone() prop:value=move || text.get()
                    on:input=move |ev| text.set(event_target_value(&ev))/> }.into_view()
            }}
            <Btn kind="pri" sm=true disabled=Signal::derive(move || busy.get() || !changed()) on_click=Callback::new(save)>"Save"</Btn>
            <Btn sm=true disabled=Signal::derive(move || busy.get() || last.is_none()) on_click=Callback::new(undo)>"Undo last change"</Btn>
            <Btn sm=true disabled=Signal::derive(move || busy.get() || is_default) on_click=Callback::new(reset)>"Back to default"</Btn>
        </div>
    }
}

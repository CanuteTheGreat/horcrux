//! System > Updates: the update track and the update policy of this node (docs/UPDATE-POLICY.md, SPEC update-policy-20261223).
//!
//! Two settings, same names and order as Patronus and the CLI (`horcrux host update-policy`):
//!   Track:   Stable (releases) / Testing (release candidates) / Daily (main). Only tracks that really have a build are offered, each with its
//!            newest version and date. Choosing one that is older than what is installed never downgrades; the page says so.
//!   Updates: None / In-series / All.
//! Also shown: the installed build and series, last check, last result, next run, reboot needed.
//! This file is its own module so lane G (settings) can take the page over without touching anything else: it owns `/system/updates`.

use super::super::super::components::{Banner, Btn, Card, ErrorState, PageHead, StatusChip};
use super::super::super::{clock, links};
use crate::api;
use leptos::*;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub track: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub available: bool,
    pub version: Option<String>,
    pub date: Option<String>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Policy {
    #[serde(default)]
    pub track: String,
    #[serde(default)]
    pub updates: String,
    #[serde(default)]
    pub updated_by: String,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
pub struct NewerSeries {
    pub series: String,
    pub version: Option<String>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Change {
    pub at: i64,
    pub by: String,
    pub from: String,
    pub to: String,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Status {
    #[serde(default)]
    pub policy: Policy,
    #[serde(default)]
    pub effective_track: String,
    #[serde(default)]
    pub tracks: Vec<Track>,
    pub installed: Option<String>,
    pub series: Option<String>,
    pub newer_series: Option<NewerSeries>,
    pub next_version: Option<String>,
    #[serde(default)]
    pub notes: Vec<String>,
    pub last_check_epoch: Option<i64>,
    pub last_result: Option<String>,
    pub last_error: Option<String>,
    pub next_run_epoch: Option<i64>,
    #[serde(default)]
    pub reboot_required: bool,
    #[serde(default)]
    pub reboot_reasons: Vec<String>,
    #[serde(default)]
    pub history: Vec<Change>,
}

/// A build date as the browser shows it: a daily's time in the browser's zone, a release's plain day as published.
pub fn show_date(d: &Option<String>) -> String {
    match d {
        None => "date unknown".into(),
        Some(s) if s.contains('T') => clock::parse_iso(s)
            .map(clock::date_time)
            .unwrap_or_else(|| s.clone()),
        Some(s) => s.clone(),
    }
}

pub const UPDATES: [(&str, &str, &str); 3] = [
    (
        "none",
        "None",
        "Nothing is installed and nothing is checked automatically. Check and Update still work when you press them. Security fixes will not arrive.",
    ),
    (
        "in-series",
        "In-series",
        "Only updates inside the installed series (1.2 to 1.5, never 2.0; before 1.0: 0.3.1 to 0.3.4, never 0.4.0). A newer series is shown, never installed.",
    ),
    ("all", "All", "Also moves to a new series."),
];

fn result_chip(r: &Option<String>) -> (&'static str, String) {
    match r.as_deref() {
        Some("ok") => ("ok", "Last update succeeded".into()),
        Some("failed") => ("bad", "Last update failed".into()),
        Some("running") => ("info", "Updating now".into()),
        Some("disabled") => ("info", "Automatic updates are off".into()),
        Some(o) => ("info", o.to_string()),
        None => ("info", "No update has run yet".into()),
    }
}

#[component]
pub fn UpdatePolicyPage() -> impl IntoView {
    let status = create_rw_signal(None::<Result<Status, String>>);
    let busy = create_rw_signal(false);
    let msg = create_rw_signal(None::<(&'static str, String)>);
    let load = move || {
        spawn_local(async move {
            let r = api::fetch_json::<Status>("/system/updates/status").await;
            status.set(Some(r.map_err(|e| e.message)));
        })
    };
    load();
    let save = move |body: serde_json::Value| {
        busy.set(true);
        msg.set(None);
        spawn_local(async move {
            match api::put_json::<serde_json::Value, _>("/system/updates/policy", &body).await {
                Ok(_) => msg.set(Some(("ok", "Saved.".into()))),
                Err(e) => msg.set(Some(("crit", e.message))),
            }
            busy.set(false);
            load();
        });
    };
    view! {
        <div class="page" data-testid="updates-page">
            <PageHead title="Updates" sub="which builds this machine follows, and what may be installed".to_string()>
                <a class="btn" href=links::updates() rel="external" data-testid="updates-packages-link">"Packages"</a>
            </PageHead>
            {move || msg.get().map(|(k, m)| view! { <Banner kind=k><span data-testid="updates-msg">{m}</span></Banner> })}
            {move || match status.get() {
                None => view! { <p class="muted" data-testid="updates-loading">"Loading…"</p> }.into_view(),
                Some(Err(e)) => view! {
                    <ErrorState title="Update settings are not available"
                        what="The node did not return its update settings."
                        why="The update tool is missing (this node may not use Portage) or the node does not answer."
                        next="Reload the page. On a Gentoo-based node, check that sys-apps/horcrux-autoupdate is installed."
                        detail=e/>
                }.into_view(),
                Some(Ok(s)) => body(s, save, busy).into_view(),
            }}
        </div>
    }
}

fn body(
    s: Status,
    save: impl Fn(serde_json::Value) + Copy + 'static,
    busy: RwSignal<bool>,
) -> impl IntoView {
    let cur_track = s.policy.track.clone();
    let cur_updates = s.policy.updates.clone();
    let (chip, chip_text) = result_chip(&s.last_result);
    let none = cur_updates == "none";
    let is_all = cur_updates == "all";
    let notes: Vec<String> = s
        .notes
        .iter()
        .filter(|n| !n.starts_with("Nothing is installed"))
        .cloned()
        .collect();
    let tracks = s.tracks.clone();
    let installed = s.installed.clone().unwrap_or_else(|| "unknown".into());
    let eff = s.effective_track.clone();
    view! {
        {none.then(|| view! {
            <Banner kind="warn"><span data-testid="updates-none-warning">
                "Automatic updates are off. Security fixes will not arrive until you press Update or choose In-series or All."
            </span></Banner>
        })}
        {notes.into_iter().map(|n| view! {
            <Banner kind="info"><span data-testid="updates-note">{n}</span></Banner>
        }).collect_view()}
        <div class="grid g2">
            <Card title="Track" sub="which builds are offered".to_string()>
                <div role="radiogroup" aria-label="Track" class="col" data-testid="track-group">
                    {tracks.into_iter().map(|t| {
                        let id = t.track.clone();
                        let on = cur_track == id;
                        let followed = eff == id && cur_track != id;
                        let available = t.available;
                        view! {
                            <label class="row" data-testid=format!("track-{id}") class:muted=!available>
                                <input type="radio" name="track" value=id.clone() checked=on disabled=move || !available || busy.get()
                                    data-testid=format!("track-{id}-input")
                                    on:change={let id = id.clone(); move |_| save(json!({"track": id}))}/>
                                <b>{t.label.clone()}</b>
                                <span class="grow"></span>
                                {if available {
                                    view! { <span data-testid=format!("track-{id}-newest")>
                                        {t.version.clone().unwrap_or_default()}" · "{show_date(&t.date)}</span> }.into_view()
                                } else {
                                    view! { <span data-testid=format!("track-{id}-none")>"Not available: no build yet"</span> }.into_view()
                                }}
                                {followed.then(|| view! { <span class="tag">"following"</span> })}
                            </label>
                        }
                    }).collect_view()}
                </div>
                <p class="muted">"Choosing a track that is older than what is installed never downgrades: the machine stays on its build until that track passes it."</p>
            </Card>
            <Card title="Updates" sub="what may be installed".to_string()>
                <div role="radiogroup" aria-label="Updates" class="col" data-testid="updates-group">
                    {UPDATES.iter().map(|(v, l, d)| {
                        let on = cur_updates.as_str() == *v;
                        let v = *v;
                        view! {
                            <label class="col" data-testid=format!("updates-{v}")>
                                <span class="row"><input type="radio" name="updates" value=v checked=on disabled=move || busy.get()
                                    data-testid=format!("updates-{v}-input")
                                    on:change=move |_| save(json!({"updates": v}))/><b>{*l}</b></span>
                                <span class="muted">{*d}</span>
                            </label>
                        }
                    }).collect_view()}
                </div>
            </Card>
        </div>
        <Card title="This machine">
            <dl class="kv" data-testid="updates-facts">
                <dt>"Installed"</dt><dd data-testid="updates-installed">{installed}{s.series.clone().map(|x| format!(" · series {x}"))}</dd>
                <dt>"Next version"</dt><dd data-testid="updates-next">{match (&s.next_version, none) {
                    (Some(v), false) => v.clone(),
                    (_, true) => "Nothing is installed automatically".into(),
                    _ => "Up to date".into(),
                }}</dd>
                {s.newer_series.clone().map(|n| view! {
                    <dt>"Newer series"</dt>
                    <dd data-testid="updates-newer-series">{n.series.clone()}{n.version.clone().map(|v| format!(" ({v})"))}
                        {if is_all { " · will be installed".to_string() } else { " · shown, not installed".to_string() }}</dd>
                })}
                <dt>"Last check"</dt><dd data-testid="updates-last-check">{s.last_check_epoch.map(clock::date_time).unwrap_or_else(|| "Never".into())}</dd>
                <dt>"Last result"</dt><dd data-testid="updates-last-result"><StatusChip state=chip label=chip_text/>
                    {s.last_error.clone().map(|e| view! { <span class="muted">" "{e}</span> })}</dd>
                <dt>"Next run"</dt><dd data-testid="updates-next-run">{match (none, s.next_run_epoch) {
                    (true, _) => "None: automatic updates are off".into(),
                    (_, Some(t)) => clock::date_time(t),
                    _ => "Soon".into(),
                }}</dd>
                <dt>"Reboot needed"</dt><dd data-testid="updates-reboot">{if s.reboot_required {
                    format!("Yes: {}", s.reboot_reasons.join("; "))
                } else { "No".into() }}</dd>
            </dl>
        </Card>
        {(!s.history.is_empty()).then(|| view! {
            <Card title="Changes" sub="who changed the setting".to_string()>
                <ul class="col" data-testid="updates-history">
                    {s.history.iter().map(|c| view! { <li>{clock::date_time(c.at)}" · "{c.by.clone()}" · "{c.from.clone()}" → "{c.to.clone()}</li> }).collect_view()}
                </ul>
            </Card>
        })}
        <Btn kind="" on_click=Callback::new(move |_| {
            if let Some(w) = web_sys::window() { let _ = w.location().reload(); }
        }) testid="updates-reload">"Refresh"</Btn>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_day_is_shown_as_published_and_unknown_dates_say_so() {
        assert_eq!(show_date(&Some("2026-12-29".into())), "2026-12-29");
        assert_eq!(show_date(&None), "date unknown");
    }

    #[test]
    fn status_reads_the_engine_answer() {
        let s: Status = serde_json::from_str(
            r#"{"policy":{"track":"stable","updates":"in-series","updated_by":"root","updated_at":1},"effective_track":"daily",
            "tracks":[{"track":"stable","label":"Stable (releases)","available":false,"version":null,"date":null},
                      {"track":"daily","label":"Daily (main)","available":true,"version":"0.2.0_pre202612230000","date":"2026-12-23T00:00:00Z"}],
            "installed":"0.2.0_pre202612230000","series":"0.2","newer_series":null,"next_version":null,"notes":["x"],
            "last_check_epoch":null,"last_result":null,"next_run_epoch":5,"reboot_required":false}"#,
        )
        .unwrap();
        assert_eq!(s.tracks.iter().filter(|t| t.available).count(), 1);
        assert_eq!(s.policy.updates, "in-series");
    }

    #[test]
    fn the_three_words_and_their_order() {
        let names: Vec<&str> = UPDATES.iter().map(|u| u.1).collect();
        assert_eq!(names, ["None", "In-series", "All"]);
    }
}

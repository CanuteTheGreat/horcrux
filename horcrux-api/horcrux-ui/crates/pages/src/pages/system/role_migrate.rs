//! System > Security role > Move guests to domains (GET /api/system/role/migrate, POST .../start, POST .../back). Route: `/system/role/migrate`.
//! The owner chooses here (or with `horcrux secure role migrate` on the console); a normal update never does. Plain words, no jargon first.
use crate::api;
use leptos::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize)]
struct Item {
    what: String,
    why: String,
    fix: String,
    #[serde(default)]
    blocks: bool,
    #[serde(default)]
    later: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct GuestPlan {
    id: String,
    name: String,
    becomes: String,
    #[serde(default)]
    notes: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Space {
    need_bytes: u64,
    #[serde(default)]
    have_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Hardening {
    text: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Report {
    verdict: String,
    headline: String,
    #[serde(default)]
    will_change: Vec<String>,
    #[serde(default)]
    stays: Vec<String>,
    #[serde(default)]
    will_not_work: Vec<Item>,
    #[serde(default)]
    guests: Vec<GuestPlan>,
    #[serde(default)]
    downtime: Vec<String>,
    #[serde(default)]
    downtime_basis: String,
    space: Space,
    hardening: Hardening,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct MGuest {
    id: String,
    text: String,
    adopted: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct View {
    report: Report,
    phase: String,
    #[serde(default)]
    guests: Vec<MGuest>,
    #[serde(default)]
    active: Option<String>,
}

#[derive(Serialize)]
struct Label {
    guest: String,
    class: String,
}

#[derive(Serialize)]
struct StartBody {
    labels: Vec<Label>,
    keep_server: Vec<String>,
}

fn gib(b: u64) -> String {
    format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64)
}

fn badge(v: &str) -> &'static str {
    match v {
        "GO" => "hx-badge hx-badge-ok",
        "GO-WITH-WARNINGS" => "hx-badge hx-badge-warn",
        _ => "hx-badge hx-badge-error",
    }
}

#[component]
pub fn RoleMigratePage() -> impl IntoView {
    let (v, set_v) = create_signal(None::<View>);
    let (err, set_err) = create_signal(None::<String>);
    let (msg, set_msg) = create_signal(None::<String>);
    // guest id -> choice: "untrusted" (default) | work | personal | vault | server
    // the poll redraws the report: what the user opened or picked is kept here, not in the redrawn elements
    let (later_open, set_later_open) = create_signal(false);
    let (choice, set_choice) = create_signal(std::collections::BTreeMap::<String, String>::new());
    let load = move || {
        spawn_local(async move {
            match api::fetch_json::<View>("/system/role/migrate").await {
                Ok(x) => {
                    set_err.set(None);
                    set_v.set(Some(x));
                }
                Err(e) => set_err.set(Some(e.message)),
            }
        });
    };
    create_effect(move |_| load());
    // a run in progress: look again every few seconds
    crate::poll::poll_every(std::time::Duration::from_secs(4), move || {
        if v.try_get_untracked()
            .flatten()
            .is_some_and(|x| x.active.is_some())
        {
            load();
        }
    });
    let start = move |_| {
        let c = choice.get();
        let guests = v.get().map(|x| x.report.guests).unwrap_or_default();
        let mut labels = vec![];
        let mut keep = vec![];
        for g in guests {
            match c.get(&g.id).map(String::as_str) {
                Some("server") => keep.push(g.id.clone()),
                Some(cl) if cl != "untrusted" => labels.push(Label {
                    guest: g.id.clone(),
                    class: cl.to_string(),
                }),
                _ => {}
            }
        }
        spawn_local(async move {
            match api::post_json::<serde_json::Value, _>(
                "/system/role/migrate/start",
                &StartBody {
                    labels,
                    keep_server: keep,
                },
            )
            .await
            {
                Ok(_) => {
                    set_msg.set(Some(
                        "Started. Guests keep running; this page follows the run.".into(),
                    ));
                    load();
                }
                Err(e) => set_err.set(Some(e.message)),
            }
        });
    };
    let back = move |_| {
        spawn_local(async move {
            match api::post_empty("/system/role/migrate/back").await {
                Ok(_) => {
                    set_msg.set(Some(
                        "Going back. Guests keep running; changes made to them since are kept."
                            .into(),
                    ));
                    load();
                }
                Err(e) => set_err.set(Some(e.message)),
            }
        });
    };
    view! {
        <div class="page system-role-migrate">
            <div class="page-header"><h1>"Move guests to domains"</h1></div>
            <p class="help">
                "Every virtual machine keeps its disks, snapshots, networks, firewall rules, users, rights and backup jobs. Each one gets a label "
                "(UNTRUSTED unless you pick another) and becomes a domain. Nothing happens until you press Start; a normal update never does this. "
                "You can always go back: the guests become ordinary guests again."
            </p>
            {move || err.get().map(|m| view! { <div class="alert alert-error" id="migrate-error">{m}</div> })}
            {move || msg.get().map(|m| view! { <div class="notice" id="migrate-msg">{m}</div> })}
            {move || v.get().map(|x| {
                let r = x.report.clone();
                let phase = x.phase.clone();
                let adopted = phase == "adopted";
                let blocked = r.verdict == "NO-GO";
                let busy = x.active.is_some();
                let now_items: Vec<Item> = r.will_not_work.iter().filter(|i| !i.later).cloned().collect();
                let later_items: Vec<Item> = r.will_not_work.iter().filter(|i| i.later).cloned().collect();
                let guests = r.guests.clone();
                view! {
                    <section class="card" id="migrate-verdict">
                        <h2><span class=badge(&r.verdict)>{r.verdict.clone()}</span>" "{r.headline.clone()}</h2>
                        <p class="help">"This check changes nothing."</p>
                    </section>
                    <section class="card" id="migrate-change">
                        <h2>"What will be different"</h2>
                        <ul>{r.will_change.iter().map(|l| view! { <li>{l.clone()}</li> }).collect_view()}</ul>
                        <h3>"What stays as it is"</h3>
                        <ul>{r.stays.iter().map(|l| view! { <li>{l.clone()}</li> }).collect_view()}</ul>
                    </section>
                    <section class="card" id="migrate-wontwork">
                        <h2>"What will not work the same afterwards"</h2>
                        {if now_items.is_empty() { view! { <p class="empty">"Nothing found."</p> }.into_view() } else {
                            view! { <ul>{now_items.into_iter().map(|i| view! {
                                <li class=if i.blocks { "blocked" } else { "" }>
                                    <strong>{if i.blocks { "Not possible: " } else { "" }}{i.what.clone()}</strong>
                                    <div>"Because: "{i.why.clone()}</div>
                                    <div>"What to do: "{i.fix.clone()}</div>
                                </li>
                            }).collect_view()}</ul> }.into_view()
                        }}
                        {(!later_items.is_empty()).then(|| view! {
                            <details prop:open=move || later_open.get() on:toggle=move |ev| set_later_open.set(event_target::<web_sys::Element>(&ev).has_attribute("open"))>
                                <summary>"What will not work once the host hardening step arrives (nothing of this happens now)"</summary>
                                <ul>{later_items.into_iter().map(|i| view! {
                                    <li><strong>{i.what.clone()}</strong><div>"Because: "{i.why.clone()}</div><div>"What to do: "{i.fix.clone()}</div></li>
                                }).collect_view()}</ul>
                            </details>
                        })}
                        <p class="help" id="migrate-hardening">{r.hardening.text.clone()}</p>
                    </section>
                    <section class="card" id="migrate-guests">
                        <h2>"Your guests"</h2>
                        <table class="table">
                            <thead><tr><th>"Guest"</th><th>"Becomes"</th><th>"Label"</th></tr></thead>
                            <tbody>
                            {guests.into_iter().map(|g| {
                                let id = g.id.clone();
                                let id2 = g.id.clone();
                                let id3 = g.id.clone();
                                let domain = g.becomes == "domain";
                                let state = x.guests.iter().find(|m| m.id == g.id).cloned();
                                view! {
                                    <tr>
                                        <td>{g.name.clone()}<span class="help">" ("{g.id.clone()}")"</span></td>
                                        <td>{if domain { "a domain" } else { "a normal server workload (stays on a server)" }}
                                            {g.notes.iter().map(|n| view! { <div class="help">{n.clone()}</div> }).collect_view()}</td>
                                        <td>{match state {
                                            Some(s) if s.adopted => view! { <strong>{s.text}</strong>" (adopted)" }.into_view(),
                                            _ => if domain { view! {
                                                <select id=format!("label-{id}") disabled=busy || adopted
                                                    prop:value=move || choice.get().get(&id3).cloned().unwrap_or_else(|| "untrusted".to_string())
                                                    on:change=move |ev| { let val = event_target_value(&ev); set_choice.update(|m| { m.insert(id2.clone(), val); }); }>
                                                    <option value="untrusted">"UNTRUSTED (default)"</option>
                                                    <option value="work">"WORK"</option>
                                                    <option value="personal">"PERSONAL"</option>
                                                    <option value="vault">"VAULT (no network)"</option>
                                                    <option value="server">"keep as server workload"</option>
                                                </select>
                                            }.into_view() } else { "-".into_view() }
                                        }}</td>
                                    </tr>
                                }
                            }).collect_view()}
                            </tbody>
                        </table>
                    </section>
                    <section class="card" id="migrate-cost">
                        <h2>"How long, and how much space"</h2>
                        <ul>{r.downtime.iter().map(|l| view! { <li>{l.clone()}</li> }).collect_view()}</ul>
                        <p class="help">{r.downtime_basis.clone()}</p>
                        <p>"Space needed: "<strong>{gib(r.space.need_bytes)}</strong>
                            {r.space.have_bytes.map(|h| format!(" (free: {})", gib(h)))}</p>
                    </section>
                    <section class="card" id="migrate-actions">
                        <h2>{format!("State: {}", match phase.as_str() { "adopted" => "moved", "back" => "moved back", "prepared" => "prepared", _ => "not moved" })}</h2>
                        {busy.then(|| view! { <p class="notice" id="migrate-busy">"A run is in progress. If the machine lost power, run `horcrux secure role migrate resume` on the console."</p> })}
                        <button class="btn btn-primary" id="migrate-start" disabled=blocked || busy || adopted on:click=start>"Start: move my guests"</button>
                        " "
                        <button class="btn" id="migrate-back" disabled=!adopted || busy on:click=back>"Go back to ordinary guests"</button>
                    </section>
                }
            })}
        </div>
    }
}

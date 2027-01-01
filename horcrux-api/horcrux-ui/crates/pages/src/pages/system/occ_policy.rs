//! System > Domain policy (`/api/occlumency/policy`). Route: `/system/domain-policy`.
//! Draws the pending "ask" prompts from the HOST's records (domain id and trust label); the text a guest sent is shown
//! only in its own box. Loosening a red domain cannot be confirmed here: it needs the host console.
use crate::api;
use leptos::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize)]
struct DomainRow {
    id: String,
    label: String,
    #[serde(default)]
    has_nic: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Status {
    #[serde(default)]
    text: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    version: Option<u64>,
    #[serde(default)]
    kernel_table_present: bool,
    #[serde(default)]
    domains: Vec<DomainRow>,
    #[serde(default)]
    net_vm_up: bool,
    #[serde(default)]
    warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Party {
    id: String,
    label: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Ask {
    id: String,
    from: Party,
    to: Party,
    kind: String,
    summary: String,
    preview: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Asks {
    #[serde(default)]
    asks: Vec<Ask>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Change {
    what: String,
    from: String,
    to: String,
    detail: String,
    loosens: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Preview {
    #[serde(default)]
    changes: Vec<Change>,
    #[serde(default)]
    warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Event {
    seq: u64,
    kind: String,
    from: String,
    to: String,
    service: String,
    decision: String,
    via: String,
    detail: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Audit {
    #[serde(default)]
    events: Vec<Event>,
    #[serde(default)]
    chain_ok: bool,
    /// what is wrong with the log right now (cut-off end, missing file, edited anchor, lines that cannot be read)
    #[serde(default)]
    problems: Vec<String>,
    #[serde(default)]
    unreadable_lines: u64,
    /// earlier times the log itself recorded that it had been cut or replaced
    #[serde(default)]
    integrity_events: u64,
}

#[derive(Serialize)]
struct Body<'a> {
    text: &'a str,
    expect_sha256: Option<&'a str>,
}

#[derive(Serialize)]
struct Answer<'a> {
    answer: &'a str,
}

/// Colour name + the word, never colour alone.
fn label_style(l: &str) -> &'static str {
    match l {
        "red" => "background:#b3261e;color:#fff",
        "orange" => "background:#c25e00;color:#fff",
        "yellow" => "background:#f2c200;color:#000",
        "green" => "background:#1e7a34;color:#fff",
        "blue" => "background:#1a56b8;color:#fff",
        "black" => "background:#111;color:#fff",
        _ => "background:#666;color:#fff",
    }
}

fn chip(party: Party) -> impl IntoView {
    view! { <span class="hx-badge" style=label_style(&party.label)>{party.id.clone()}" ("{party.label.clone()}")"</span> }
}

#[component]
pub fn DomainPolicyPage() -> impl IntoView {
    let (st, set_st) = create_signal(None::<Status>);
    let (unavail, set_unavail) = create_signal(None::<api::Unavailable>);
    let (err, set_err) = create_signal(None::<String>);
    let (note, set_note) = create_signal(None::<String>);
    let (text, set_text) = create_signal(String::new());
    let (prev, set_prev) = create_signal(None::<Preview>);
    let (asks, set_asks) = create_signal(Vec::<Ask>::new());
    let (audit, set_audit) = create_signal(Audit::default());
    let load = move || {
        spawn_local(async move {
            match api::fetch_json::<Status>("/occlumency/policy").await {
                Ok(x) => {
                    set_unavail.set(None);
                    if horcrux_ui_base::while_mounted!(text.try_get_untracked()).is_empty() {
                        set_text.set(x.text.clone());
                    }
                    set_st.set(Some(x));
                }
                Err(e) => match e.unavailable() {
                    Some(u) => set_unavail.set(Some(u)),
                    None => set_err.set(Some(e.message)),
                },
            }
            if let Ok(a) = api::fetch_json::<Audit>("/occlumency/policy/audit?limit=30").await {
                set_audit.set(a);
            }
        });
    };
    let load_asks = move || {
        spawn_local(async move {
            if let Ok(a) = api::fetch_json::<Asks>("/occlumency/policy/asks").await {
                set_asks.set(a.asks);
            }
        });
    };
    create_effect(move |_| {
        load();
        load_asks();
    });
    crate::poll::poll_every(std::time::Duration::from_secs(3), load_asks);

    let preview = move |_| {
        set_err.set(None);
        set_note.set(None);
        let t = text.get_untracked();
        spawn_local(async move {
            match api::post_json::<Preview, _>(
                "/occlumency/policy/preview",
                &Body {
                    text: &t,
                    expect_sha256: None,
                },
            )
            .await
            {
                Ok(p) => set_prev.set(Some(p)),
                Err(e) => {
                    set_prev.set(None);
                    set_err.set(Some(e.message));
                }
            }
        });
    };
    let apply = move |_| {
        set_err.set(None);
        set_note.set(None);
        let t = text.get_untracked();
        let sha = st.get_untracked().map(|s| s.sha256).unwrap_or_default();
        spawn_local(async move {
            match api::post_json::<Preview, _>(
                "/occlumency/policy/apply",
                &Body {
                    text: &t,
                    expect_sha256: Some(&sha),
                },
            )
            .await
            {
                Ok(p) => {
                    set_note.set(Some(format!("Applied: {} change(s).", p.changes.len())));
                    set_prev.set(None);
                    set_text.set(String::new());
                    load();
                }
                Err(e) => set_err.set(Some(e.message)),
            }
        });
    };
    let undo = move |_| {
        set_err.set(None);
        spawn_local(async move {
            match api::post_json::<Preview, _>("/occlumency/policy/undo", &serde_json::json!({}))
                .await
            {
                Ok(_) => {
                    set_note.set(Some("Went back to the previous version.".into()));
                    set_text.set(String::new());
                    load();
                }
                Err(e) => set_err.set(Some(e.message)),
            }
        });
    };
    let answer = move |id: String, a: &'static str| {
        spawn_local(async move {
            let r = api::post_json::<serde_json::Value, _>(
                &format!("/occlumency/policy/asks/{id}"),
                &Answer { answer: a },
            )
            .await;
            if let Err(e) = r {
                set_err.set(Some(e.message));
            }
            load_asks();
            load();
        });
    };
    view! {
        <div class="page system-domain-policy">
            <div class="page-header"><h1>"Domain policy"</h1></div>
            <p class="help">
                "What a domain may reach. Everything not named in the policy is denied. Network rules are enforced by the host's firewall on the domain bridges; "
                "copy, file and link requests go through the host, which asks you when the policy says ask. "
                "The test status of this feature is in "<code>"docs/OCCLUMENCY-POLICY.md"</code>": it was tested with simulated guests on a real bridge, not on real hardware."
            </p>
            {move || err.get().map(|m| view! { <div class="alert alert-error" id="policy-error"><pre style="white-space:pre-wrap;margin:0">{m}</pre></div> })}
            {move || note.get().map(|m| view! { <div class="alert alert-ok" id="policy-note">{m}</div> })}
            {move || unavail.get().map(|u| view! { <crate::components::UnavailableState info=u on_retry=Callback::new(move |_| load())/> })}
            <section class="card" id="policy-asks">
                <h2>"Requests waiting for you"</h2>
                {move || asks.get().is_empty().then(|| view! { <p class="empty">"None."</p> })}
                <For each=move || asks.get() key=|k| k.id.clone() children=move |k| {
                    let (i1, i2) = (k.id.clone(), k.id.clone());
                    view! {
                        <div class="notice policy-ask" style="margin:.5rem 0;padding:.5rem;border:1px solid #888">
                            <p><strong>{k.kind.clone()}</strong>" from "{chip(k.from.clone())}" to "{chip(k.to.clone())}": "{k.summary.clone()}</p>
                            <p class="help">"What the sending domain says it is (not verified): "<code>{k.preview.clone()}</code></p>
                            <button class="btn btn-primary" on:click=move |_| answer(i1.clone(), "allow")>"Allow once"</button>" "
                            <button class="btn" on:click=move |_| answer(i2.clone(), "deny")>"Deny"</button>
                        </div>
                    }
                }/>
            </section>
            {move || st.get().map(|s| {
                let doms = s.domains.clone();
                view! {
                    <section class="card" id="policy-state">
                        <h2>"State"</h2>
                        <p>"Version "{s.version.map(|v| v.to_string()).unwrap_or_else(|| "none (everything denied)".into())}", "
                            {if s.kernel_table_present { "firewall rules loaded" } else { "no firewall rules loaded yet" }}", network VM "{if s.net_vm_up { "up" } else { "not up" }}"."</p>
                        {s.warnings.iter().map(|w| view! { <p class="notice">{w.clone()}</p> }).collect_view()}
                        <table class="table"><thead><tr><th>"Domain"</th><th>"Label"</th><th>"Network"</th></tr></thead><tbody>
                        {doms.into_iter().map(|d| view! { <tr><td>{d.id.clone()}</td><td>{chip(Party{id: d.label.clone(), label: d.label.clone()})}</td><td>{if d.has_nic {"yes"} else {"none"}}</td></tr> }).collect_view()}
                        </tbody></table>
                    </section>
                }
            })}
            <section class="card" id="policy-editor">
                <h2>"Policy file"</h2>
                <div class="form-group"><label for="policy-text">"Policy file (TOML; everything not named is denied)"</label>
                <textarea id="policy-text" rows="18" style="width:100%;font-family:monospace" prop:value=move || text.get() on:input=move |e| set_text.set(event_target_value(&e))></textarea></div>
                <p>
                    <button class="btn" id="policy-preview" on:click=preview>"What changes?"</button>" "
                    <button class="btn btn-primary" id="policy-apply" on:click=apply>"Apply"</button>" "
                    <button class="btn" id="policy-undo" on:click=undo>"Undo last change"</button>
                </p>
                <p class="help">"A wrong file is refused and the old policy stays. Loosening something for a red (untrusted) domain is confirmed on the host console with "<code>"horcrux secure policy apply --confirm-loosening"</code>"."</p>
                {move || prev.get().map(|p| view! {
                    <div id="policy-preview-out">
                        <h3>"What would change"</h3>
                        {if p.changes.is_empty() { view! { <p>"Nothing changes in what is allowed."</p> }.into_view() } else {
                            p.changes.iter().map(|c| view! { <p>{if c.loosens { "allows more: " } else { "allows less: " }}{c.what.clone()}" "{c.from.clone()}" to "{c.to.clone()}": "{c.detail.clone()}</p> }).collect_view()
                        }}
                        {p.warnings.iter().map(|w| view! { <p class="notice">{w.clone()}</p> }).collect_view()}
                    </div>
                })}
            </section>
            <section class="card" id="policy-audit">
                <h2>"Decisions"</h2>
                <p class="help">{move || if audit.get().chain_ok { "The log is complete: its hash chain is intact and its end matches the signed anchor (this detects edits, cut-off lines and a deleted file; it cannot stop root from rewriting everything, key included)." } else { "The log is NOT intact:" }}</p>
                {move || audit.get().problems.into_iter().map(|p| view! { <p class="notice">{p}</p> }).collect_view()}
                {move || { let a = audit.get(); (a.unreadable_lines > 0).then(|| view! { <p class="notice">{format!("{} line(s) of the log cannot be read.", a.unreadable_lines)}</p> }) }}
                {move || { let a = audit.get(); (a.integrity_events > 0).then(|| view! { <p class="notice">{format!("The log recorded {} time(s) that lines were cut off or it was replaced: look for the kind audit-integrity below.", a.integrity_events)}</p> }) }}
                <table class="table"><thead><tr><th>"#"</th><th>"Kind"</th><th>"From"</th><th>"To"</th><th>"Service"</th><th>"Decision"</th><th>"By"</th><th>"Detail"</th></tr></thead><tbody>
                {move || audit.get().events.into_iter().rev().map(|e| view! { <tr><td>{e.seq}</td><td>{e.kind.clone()}</td><td>{e.from.clone()}</td><td>{e.to.clone()}</td><td>{e.service.clone()}</td><td>{e.decision.clone()}</td><td>{e.via.clone()}</td><td>{e.detail.clone()}</td></tr> }).collect_view()}
                </tbody></table>
            </section>
        </div>
    }
}

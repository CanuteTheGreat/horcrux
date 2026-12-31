//! System > Measured boot (`/api/occlumency/attestation`, `/api/occlumency/measured`). Route: `/system/measured-boot`.
//! Shows a fresh TPM quote verified on the host, which PCRs changed since the baseline, and whether the disk unlock still works. The words say what a
//! change MEANS (a normal update moves the boot-loader and kernel PCRs and keeps the unlock; a changed Secure Boot PCR does not), and what the page does not prove.
use crate::api;
use leptos::*;
use serde::Deserialize;

#[derive(Clone, Debug, Default, Deserialize)]
struct Sb {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    why: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Row {
    pcr: u8,
    value: String,
    meaning: String,
    #[serde(default)]
    baseline: Option<String>,
    #[serde(default)]
    changed: bool,
    #[serde(default)]
    in_policy: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Report {
    #[serde(default)]
    verdict: String,
    #[serde(default)]
    headline: String,
    #[serde(default)]
    kernel: String,
    #[serde(default)]
    ak_pub: String,
    #[serde(default)]
    secureboot: Sb,
    #[serde(default)]
    pcrs: Vec<Row>,
    #[serde(default)]
    notes: Vec<String>,
    #[serde(default)]
    proves: Vec<String>,
    #[serde(default)]
    does_not_prove: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Seal {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    dataset: String,
    #[serde(default)]
    pcr: String,
    #[serde(default)]
    mounted: bool,
    #[serde(default)]
    keystatus: String,
    #[serde(default)]
    secureboot_bound: bool,
    #[serde(default)]
    weak_reason: String,
    #[serde(default)]
    reseals: u32,
    #[serde(default)]
    unseals_now: Option<bool>,
}

/// the verdict in words and a style; never colour alone
fn verdict_style(v: &str) -> (&'static str, &'static str) {
    match v {
        "ok" => ("OK", "background:#1e7a34;color:#fff"),
        "no-baseline" => ("NO BASELINE YET", "background:#1a56b8;color:#fff"),
        "boot-chain-changed" => ("BOOT CHAIN CHANGED", "background:#f2c200;color:#000"),
        "unlock-policy-changed" => ("UNLOCK WILL FAIL", "background:#b3261e;color:#fff"),
        _ => ("NOT VERIFIED", "background:#b3261e;color:#fff"),
    }
}

#[component]
pub fn MeasuredBootPage() -> impl IntoView {
    let (rep, set_rep) = create_signal(None::<Report>);
    let (seal, set_seal) = create_signal(None::<Seal>);
    let (unavail, set_unavail) = create_signal(None::<api::Unavailable>);
    let (err, set_err) = create_signal(None::<String>);
    let gen = store_value(0u64);
    let load = move || {
        gen.update_value(|g| *g += 1);
        let mine = gen.get_value();
        spawn_local(async move {
            let a = api::fetch_json::<Report>("/occlumency/attestation").await;
            let s = api::fetch_json::<Seal>("/occlumency/measured?check=1").await;
            if gen.get_value() != mine {
                return; // a newer load is in flight: drop this answer
            }
            match a {
                Ok(x) => {
                    set_unavail.set(None);
                    set_err.set(None);
                    set_rep.set(Some(x));
                }
                Err(e) => match e.unavailable() {
                    Some(u) => set_unavail.set(Some(u)),
                    None => set_err.set(Some(e.message)),
                },
            }
            if let Ok(s) = s {
                set_seal.set(Some(s));
            }
        });
    };
    create_effect(move |_| load());
    view! {
        <div class="page system-measured-boot">
            <div class="page-header"><h1>"Measured boot"</h1></div>
            <p class="help">
                "The machine's TPM records what started at boot. This page asks it for a signed statement with a fresh random number, checks the signature here, and compares "
                "it with what was recorded when you turned this on. The disk unlock is tied only to the Secure Boot state, so a normal update (new kernel, boot loader) keeps it. "
                "Tested with a software TPM and in nested virtual machines, not on real hardware: see "<code>"docs/OCCLUMENCY-MEASURED.md"</code>"."
            </p>
            {move || err.get().map(|m| view! { <div class="alert alert-error" id="measured-error"><pre style="white-space:pre-wrap;margin:0">{m}</pre></div> })}
            {move || unavail.get().map(|u| view! { <crate::components::UnavailableState info=u on_retry=Callback::new(move |_| load())/> })}
            {move || rep.get().map(|r| {
                let (word, style) = verdict_style(&r.verdict);
                view! {
                    <section class="card" id="attest-verdict">
                        <h2>"Attestation "<span class="hx-badge" id="attest-verdict-word" style=style>{word}</span></h2>
                        <p id="attest-headline">{r.headline.clone()}</p>
                        <p class="help">"Kernel "<code>{r.kernel.clone()}</code>", Secure Boot "{if r.secureboot.ok { "active and measured".to_string() } else { format!("NOT fully active ({})", r.secureboot.why) }}"."</p>
                        {r.notes.iter().map(|n| view! { <p class="notice">{n.clone()}</p> }).collect_view()}
                        <p><button class="btn" id="attest-refresh" on:click=move |_| load()>"Ask the TPM again"</button></p>
                    </section>
                    <section class="card" id="attest-pcrs">
                        <h2>"Measurements (PCRs)"</h2>
                        <table class="table"><thead><tr><th>"PCR"</th><th>"What it covers"</th><th>"Value"</th><th>"Against baseline"</th><th>"Unlock depends on it"</th></tr></thead><tbody>
                        {r.pcrs.iter().map(|p| view! {
                            <tr class=if p.changed { "pcr-changed" } else { "" }>
                                <td>{p.pcr}</td><td>{p.meaning.clone()}</td>
                                <td><code>{p.value.chars().take(16).collect::<String>()}"..."</code></td>
                                <td>{if p.baseline.is_none() { "no baseline" } else if p.changed { "CHANGED" } else { "same" }}</td>
                                <td>{if p.in_policy { "yes" } else { "no" }}</td>
                            </tr>
                        }).collect_view()}
                        </tbody></table>
                        <p class="help">"The baseline is taken when you enable the sealed unlock; after an update you made, accept the new one with "<code>"horcrux secure measured attest accept"</code>" on the host."</p>
                    </section>
                    <section class="card" id="attest-limits">
                        <h2>"What this shows, and what it does not"</h2>
                        <h3>"Shows"</h3><ul>{r.proves.iter().map(|x| view! { <li>{x.clone()}</li> }).collect_view()}</ul>
                        <h3>"Does not show"</h3><ul>{r.does_not_prove.iter().map(|x| view! { <li>{x.clone()}</li> }).collect_view()}</ul>
                        <p class="help">"Attestation key (pinned at enrolment): "<code>{r.ak_pub.chars().take(24).collect::<String>()}"..."</code></p>
                    </section>
                }
            })}
            {move || seal.get().map(|s| view! {
                <section class="card" id="seal-state">
                    <h2>"Disk unlock"</h2>
                    {if !s.enabled { view! { <p>"Not enabled. Nothing was changed by installing the package. On the host console: "<code>"horcrux secure measured seal enable --dataset POOL/NAME"</code></p> }.into_view() } else {
                        view! {
                            <p>"Vault "<code>{s.dataset.clone()}</code>" is "<strong>{if s.mounted { "open" } else { "LOCKED" }}</strong>" (key "{s.keystatus.clone()}"). Sealed to "<code>{s.pcr.clone()}</code>", sealed again "{s.reseals}" times."</p>
                            <p id="seal-unseals">{match s.unseals_now { Some(true) => "The TPM would release the key right now: the next boot unlocks by itself.", Some(false) => "The TPM would NOT release the key now: the next boot leaves the vault locked until you give the recovery key.", None => "Not checked." }}</p>
                            {if !s.secureboot_bound { view! { <p class="notice">"Disk-theft protection only: "{s.weak_reason.clone()}</p> }.into_view() } else { ().into_view() }}
                        }.into_view()
                    }}
                </section>
            })}
        </div>
    }
}

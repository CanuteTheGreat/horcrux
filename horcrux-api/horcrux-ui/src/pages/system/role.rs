//! System > Security role (GET /api/system/role, read only). Route: `/system/role`.
//! The role is applied at install time or with `horcrux secure role` on the console: there is deliberately no apply button here.
use crate::api;
use leptos::*;
use serde::Deserialize;

#[derive(Clone, Debug, Default, Deserialize)]
struct Claim {
    addr: String,
    id: String,
    class: String,
    service: String,
    #[serde(default)]
    driver: Option<String>,
    claimed: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Status {
    configured: String,
    state: String,
    #[serde(default)]
    claims: Vec<Claim>,
    #[serde(default)]
    isolation: String,
    #[serde(default)]
    notes: Vec<String>,
    #[serde(default)]
    conversion: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Check {
    id: String,
    status: String,
    evidence: String,
    #[serde(default)]
    fix_hint: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct View {
    status: Status,
    verdict: String,
    #[serde(default)]
    checks: Vec<Check>,
    #[serde(default)]
    preview: bool,
}

fn state_label(s: &Status) -> String {
    if s.configured != "occlumency" {
        return "Server (default)".into();
    }
    match s.state.as_str() {
        "active" => "Occlumency: active".into(),
        "awaiting-reboot" => "Occlumency: applied, waiting for a reboot".into(),
        "pending-apply" => "Occlumency: requested, not applied yet".into(),
        "blocked" => "Occlumency: blocked".into(),
        o => format!("Occlumency: {o}"),
    }
}

fn badge(status: &str) -> &'static str {
    match status {
        "ok" | "GO" => "hx-badge hx-badge-ok",
        "warn" | "GO-WITH-WARNINGS" => "hx-badge hx-badge-warn",
        _ => "hx-badge hx-badge-error",
    }
}

#[component]
pub fn RolePage() -> impl IntoView {
    let (v, set_v) = create_signal(None::<View>);
    let (unavail, set_unavail) = create_signal(None::<api::Unavailable>);
    let (err, set_err) = create_signal(None::<String>);
    let load = move || {
        spawn_local(async move {
            match api::fetch_json::<View>("/system/role").await {
                Ok(x) => {
                    set_unavail.set(None);
                    set_v.set(Some(x));
                }
                Err(e) => match e.unavailable() {
                    Some(u) => set_unavail.set(Some(u)),
                    None => set_err.set(Some(e.message)),
                },
            }
        });
    };
    create_effect(move |_| load());
    view! {
        <div class="page system-role">
            <div class="page-header"><h1>"Security role"</h1></div>
            <p class="help">
                "The host role decides what runs on the host itself. Server is the default. The Occlumency role gives the host no network, "
                "no login and no apps: network, USB and audio devices are claimed by vfio-pci at boot and handed to service VMs behind the IOMMU. "
                "It is chosen at install time or with "<code>"horcrux secure role"</code>" on the console. A machine that already runs guests can move them to domains, and back, "
                <a href="/system/role/migrate">"on this page"</a>"; a normal update never does it."
            </p>
            {move || err.get().map(|m| view! { <div class="alert alert-error" id="role-error">{m}</div> })}
            {move || unavail.get().map(|u| view! {
                <crate::components::UnavailableState info=u on_retry=Callback::new(move |_| load())/>
            })}
            {move || v.get().map(|x| {
                let st = x.status.clone();
                let occ = st.configured == "occlumency";
                let claims = st.claims.clone();
                let checks = x.checks.clone();
                let n_checks = checks.len();
                view! {
                    <section class="card" id="role-current">
                        <h2>{state_label(&st)}</h2>
                        {occ.then(|| view! { <p id="role-isolation"><strong>{st.isolation.clone()}</strong></p> })}
                        {(!occ).then(|| view! {
                            <p>"This host runs as a normal Horcrux server. Nothing of the Occlumency role is installed or loaded."</p>
                        })}
                        {st.conversion.clone().map(|c| view! { <p class="help">"Conversion: "{c}</p> })}
                        {st.notes.iter().map(|n| view! { <p class="notice">{n.clone()}</p> }).collect_view()}
                    </section>
                    {occ.then(|| view! {
                        <section class="card" id="role-claims">
                            <h2>"Claimed devices"</h2>
                            {if claims.is_empty() {
                                view! { <p class="empty">"No devices are claimed yet. Run "<code>"horcrux secure role apply"</code>" on the console."</p> }.into_view()
                            } else {
                                view! {
                                    <table class="table">
                                        <thead><tr><th>"Address"</th><th>"ID"</th><th>"Class"</th><th>"Service VM"</th><th>"Bound driver"</th><th>"Claimed"</th></tr></thead>
                                        <tbody>
                                        {claims.into_iter().map(|c| view! {
                                            <tr>
                                                <td><code>{c.addr}</code></td>
                                                <td>{c.id}</td>
                                                <td>{c.class}</td>
                                                <td>{c.service}</td>
                                                <td>{c.driver.unwrap_or_else(|| "none".into())}</td>
                                                <td>{if c.claimed { "yes" } else { "not yet (after reboot)" }}</td>
                                            </tr>
                                        }).collect_view()}
                                        </tbody>
                                    </table>
                                }.into_view()
                            }}
                        </section>
                    })}
                    <section class="card" id="role-preflight">
                        <details>
                            <summary>
                                {if x.preview { "Check this machine for the Occlumency role".to_string() } else { "Preflight".to_string() }}
                                " "<span class=badge(&x.verdict) id="role-verdict">{x.verdict.clone()}</span>
                                " "<span class="help">{format!("({n_checks} checks)")}</span>
                            </summary>
                            {x.preview.then(|| view! {
                                <p class="help">"Read-only preview of what the role would need and change on this machine. Nothing is applied."</p>
                            })}
                            <table class="table" id="role-checks">
                                <thead><tr><th>"Check"</th><th>"Result"</th><th>"Evidence"</th><th>"Fix"</th></tr></thead>
                                <tbody>
                                {checks.into_iter().map(|c| view! {
                                    <tr>
                                        <td><code>{c.id}</code></td>
                                        <td><span class=badge(&c.status)>{c.status.clone()}</span></td>
                                        <td>{c.evidence}</td>
                                        <td>{c.fix_hint}</td>
                                    </tr>
                                }).collect_view()}
                                </tbody>
                            </table>
                        </details>
                    </section>
                }
            })}
        </div>
    }
}

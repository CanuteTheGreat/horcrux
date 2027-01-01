//! System > Domain rules (`/system/domain-rules`): the same policy as the "Domain policy" page, but the way an owner
//! thinks about it: pick a domain, read "what may WORK do?". One plain sentence per rule, built from what the host
//! itself answers (`/api/occlumency/policy/explain`), never from a copy of the policy text.
//! Nothing is changed here; the policy file is edited on the Domain policy page.
use crate::api;
use leptos::*;
use serde::Deserialize;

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
    domains: Vec<DomainRow>,
    #[serde(default)]
    rules_active: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct NetRule {
    pub service: String,
    #[serde(default)]
    pub rule_line: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct SvcRule {
    pub service: String,
    pub decision: String,
    #[serde(default)]
    pub rule_line: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Explain {
    #[serde(default)]
    pub network: Vec<NetRule>,
    #[serde(default)]
    pub services: Vec<SvcRule>,
}

fn upper(s: &str) -> String {
    s.to_uppercase()
}

fn service_name(s: &str) -> &'static str {
    match s {
        "dns" => "look up names (DNS)",
        "http" => "browse plain web pages (HTTP)",
        "https" => "browse secure web pages (HTTPS)",
        "ssh" => "connect with SSH",
        "ntp" => "ask for the time (NTP)",
        "icmp" => "ping",
        _ => "",
    }
}

/// "dns" -> "look up names (DNS)"; "tcp:8081" -> "open TCP port 8081".
fn net_words(s: &str) -> String {
    if let Some(p) = s.strip_prefix("tcp:") {
        return format!("open TCP port {p}");
    }
    if let Some(p) = s.strip_prefix("udp:") {
        return format!("send UDP to port {p}");
    }
    match service_name(s) {
        "" => s.to_string(),
        w => w.to_string(),
    }
}

fn join_and(items: &[String]) -> String {
    match items.len() {
        0 => String::new(),
        1 => items[0].clone(),
        n => format!("{} and {}", items[..n - 1].join(", "), items[n - 1]),
    }
}

/// The plain sentences for one pair of domains. `from` and `to` are the domains' names; `to == "net"` is the network VM.
pub fn sentences(from: &str, to: &str, e: &Explain) -> Vec<String> {
    let (f, t) = (upper(from), upper(to));
    let mut out = Vec::new();
    if to == "net" {
        if e.network.is_empty() {
            out.push(format!("{f} has no network access."));
        } else {
            let w: Vec<String> = e.network.iter().map(|n| net_words(&n.service)).collect();
            out.push(format!("{f} may use the network to {}.", join_and(&w)));
        }
        return out;
    }
    if e.network.is_empty() {
        out.push(format!("{f} may not open any connection to {t}."));
    } else {
        let w: Vec<String> = e.network.iter().map(|n| net_words(&n.service)).collect();
        out.push(format!("{f} may {} on {t}, and only that.", join_and(&w)));
    }
    for s in &e.services {
        let (thing, what) = match s.service.as_str() {
            "clipboard" => ("copied text", "send copied text"),
            "file" => ("a file", "send a file"),
            "url" => ("a link", "send a link"),
            _ => continue,
        };
        out.push(match s.decision.as_str() {
            "allow" => match s.service.as_str() {
                "url" => format!("{f} may {what} to {t} without asking; the guest tools in {t} open it in the browser (Linux guests), or copy it to the clipboard."),
                "file" => format!("{f} may {what} to {t} without asking; it lands in the Incoming folder of {t}."),
                _ => format!("{f} may {what} to {t} without asking."),
            },
            "ask" => format!("{f} may {what} to {t} only after you answer a question on this host: nothing is passed on before you allow it."),
            _ => format!("{f} may not pass {thing} to {t}."),
        });
    }
    out
}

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

#[derive(Clone, Debug, Default)]
struct Block {
    to: String,
    lines: Vec<String>,
}

#[component]
pub fn DomainRulesPage() -> impl IntoView {
    let (st, set_st) = create_signal(None::<Status>);
    let (unavail, set_unavail) = create_signal(None::<api::Unavailable>);
    let (err, set_err) = create_signal(None::<String>);
    let (sel, set_sel) = create_signal(String::new());
    let (blocks, set_blocks) = create_signal(Vec::<Block>::new());
    let load = move || {
        spawn_local(async move {
            match api::fetch_json::<Status>("/occlumency/policy").await {
                Ok(x) => {
                    set_unavail.set(None);
                    if horcrux_ui_base::while_mounted!(sel.try_get_untracked()).is_empty() {
                        if let Some(d) = x.domains.first() {
                            set_sel.set(d.id.clone());
                        }
                    }
                    set_st.set(Some(x));
                }
                Err(e) => match e.unavailable() {
                    Some(u) => set_unavail.set(Some(u)),
                    None => set_err.set(Some(e.message)),
                },
            }
        });
    };
    create_effect(move |_| load());
    // what may the selected domain do, towards every other domain and the network VM
    create_effect(move |_| {
        let from = sel.get();
        let Some(s) = st.get() else { return };
        if from.is_empty() {
            return;
        }
        let mut targets: Vec<String> = s
            .domains
            .iter()
            .map(|d| d.id.clone())
            .filter(|d| *d != from)
            .collect();
        targets.push("net".into());
        spawn_local(async move {
            let mut out = Vec::new();
            for to in targets {
                let path = format!("/occlumency/policy/explain?from={from}&to={to}");
                match api::fetch_json::<Explain>(&path).await {
                    Ok(e) => out.push(Block {
                        lines: sentences(&from, &to, &e),
                        to,
                    }),
                    Err(e) => {
                        set_err.set(Some(e.message));
                        return;
                    }
                }
            }
            if horcrux_ui_base::while_mounted!(sel.try_get_untracked()) == from {
                set_blocks.set(out);
            }
        });
    });
    view! {
        <div class="page system-domain-rules">
            <h1>"Domain rules"</h1>
            <p class="hx-muted">"What each domain may do, in plain words. Everything not listed here is refused. To change a rule, edit the policy on the "
                <a href="/system/domain-policy">"Domain policy"</a>" page."</p>
            {move || unavail.get().map(|u| view! { <div class="hx-note">{u.what.clone()}</div> })}
            {move || err.get().map(|e| view! { <div class="hx-error">{e}</div> })}
            {move || st.get().filter(|s| !s.rules_active && unavail.get().is_none()).map(|_| view! {
                <div class="hx-error">"The rules are not loaded in the kernel right now. Domains do not start until they are."</div> })}
            <label>"Domain "
                <select on:change=move |ev| { set_blocks.set(Vec::new()); set_sel.set(event_target_value(&ev)) } prop:value=move || sel.get()>
                    {move || st.get().map(|s| s.domains.into_iter().map(|d| view! { <option value=d.id.clone()>{d.id.clone()}</option> }).collect_view())}
                </select>
            </label>
            {move || {
                let id = sel.get();
                st.get().and_then(|s| s.domains.into_iter().find(|d| d.id == id)).map(|d| view! {
                    <h2>"What may "{upper(&d.id)}" do? "
                        <span class="hx-badge" style=label_style(&d.label)>{d.label.clone()}</span></h2>
                    {(!d.has_nic).then(|| view! { <p>{upper(&d.id)}" has no network card at all."</p> })}
                })
            }}
            <For each=move || blocks.get() key=|b| b.to.clone() children=move |b| view! {
                <section class="hx-card">
                    <h3>{if b.to == "net" { "The network".to_string() } else { format!("Towards {}", upper(&b.to)) }}</h3>
                    <ul>{b.lines.iter().map(|l| view! { <li>{l.clone()}</li> }).collect_view()}</ul>
                </section>
            }/>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ex(net: &[&str], svc: &[(&str, &str)]) -> Explain {
        Explain {
            network: net
                .iter()
                .map(|s| NetRule {
                    service: s.to_string(),
                    rule_line: None,
                })
                .collect(),
            services: svc
                .iter()
                .map(|(s, d)| SvcRule {
                    service: s.to_string(),
                    decision: d.to_string(),
                    rule_line: None,
                })
                .collect(),
        }
    }

    #[test]
    fn network_sentences() {
        assert_eq!(
            sentences("work", "net", &ex(&[], &[])),
            vec!["WORK has no network access."]
        );
        assert_eq!(
            sentences("work", "net", &ex(&["dns", "https"], &[])),
            vec!["WORK may use the network to look up names (DNS) and browse secure web pages (HTTPS)."]
        );
    }

    #[test]
    fn one_sentence_per_rule_and_the_default_is_no() {
        let l = sentences(
            "work",
            "personal",
            &ex(
                &["tcp:8081"],
                &[("clipboard", "ask"), ("file", "allow"), ("url", "deny")],
            ),
        );
        assert_eq!(l.len(), 4);
        assert!(l[0] == "WORK may open TCP port 8081 on PERSONAL, and only that.");
        assert!(l[1].contains("only after you answer a question"));
        assert!(l[2].contains("without asking") && l[2].contains("Incoming"));
        assert_eq!(l[3], "WORK may not pass a link to PERSONAL.");
        let none = sentences(
            "a",
            "b",
            &ex(
                &[],
                &[("clipboard", "deny"), ("file", "deny"), ("url", "deny")],
            ),
        );
        assert!(none.iter().all(|s| s.contains("may not")), "{none:?}");
    }
}

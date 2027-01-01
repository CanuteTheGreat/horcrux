//! Firewall tab: this VM's own rules as an editable table, a one-line form to add one, and the plain statement of what
//! happens to traffic no rule matches. Rules apply at once.

use super::super::super::components::{Banner, Btn, Card, EmptyState, Skeleton};
use super::super::super::ui::use_ui;
use super::common::*;
use crate::api::{self, GuestFirewallRule};
use leptos::*;

#[component]
pub fn Firewall(id: String) -> impl IntoView {
    let ui = use_ui();
    let gid = store_value(id);
    let rules = create_rw_signal(None::<Result<Vec<GuestFirewallRule>, String>>);
    let load = move || {
        let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
        spawn_local(async move {
            rules.put(Some(
                api::list_vm_firewall(&id_now.clone())
                    .await
                    .map_err(|e| err_text(&e)),
            ));
        });
    };
    load();
    let direction = create_rw_signal("in".to_string());
    let action = create_rw_signal("DROP".to_string());
    let protocol = create_rw_signal("tcp".to_string());
    let dport = create_rw_signal(String::new());
    let source = create_rw_signal(String::new());
    let comment = create_rw_signal(String::new());
    let problem = create_rw_signal(None::<String>);
    let add = move |_| {
        let opt = |s: String| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        let proto = protocol.get_untracked();
        let port = opt(dport.get_untracked());
        if (proto == "tcp" || proto == "udp") && port.as_deref().is_some_and(|p| !port_ok(p)) {
            problem.set(Some(
                "The port is a number, a range like 8000-8100, or a list separated by commas."
                    .into(),
            ));
            return;
        }
        let n = rules
            .get_untracked()
            .and_then(|r| r.ok())
            .map(|r| r.len())
            .unwrap_or(0);
        let rule = GuestFirewallRule {
            id: String::new(),
            enabled: true,
            action: action.get_untracked(),
            direction: direction.get_untracked(),
            protocol: (proto != "any").then_some(proto.clone()),
            source: opt(source.get_untracked()),
            dest: None,
            sport: None,
            dport: if proto == "tcp" || proto == "udp" {
                port
            } else {
                None
            },
            comment: opt(comment.get_untracked()),
            log: false,
            position: n as u32,
        };
        let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
        spawn_local(async move {
            match api::add_vm_firewall(&id_now.clone(), &rule).await {
                Ok(_) => {
                    problem.put(None);
                    dport.put(String::new());
                    comment.put(String::new());
                    ui.ok("Rule added. It is active now.");
                }
                Err(e) => problem.put(Some(err_text(&e))),
            }
            load();
        });
    };
    let remove = move |rid: String| {
        let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
        spawn_local(async move {
            match api::delete_vm_firewall(&id_now.clone(), &rid).await {
                Ok(()) => ui.ok("Rule removed"),
                Err(e) => ui.bad(format!("Not removed: {}", err_text(&e))),
            }
            load();
        });
    };
    view! {
        <div data-testid="firewall">
            <Card title="Rules for this VM" icon="fw" sub="applied at once to this VM's network cards only">
                {move || match rules.get() {
                    None => view! { <Skeleton lines=2/> }.into_view(),
                    Some(Err(e)) => view! { <Banner kind="crit"><b>"Rules could not be read. "</b>{e}</Banner> }.into_view(),
                    Some(Ok(l)) if l.is_empty() => view! { <EmptyState icon="fw" title="No rules: all traffic is allowed" text="Add the first rule below, for example drop everything coming in on port 22 except from your network."/> }.into_view(),
                    Some(Ok(l)) => view! {
                        <div class="tw"><table class="tbl cards" data-testid="fw-table"><thead><tr><th>"Direction"</th><th>"Action"</th><th>"Protocol"</th><th>"Port"</th><th>"Source"</th><th>"Comment"</th><th></th></tr></thead><tbody>
                            {l.into_iter().map(|r| { let rid = r.id.clone(); view! {
                                <tr data-testid="fw-row">
                                    <td>{if r.direction == "in" { "In (to the VM)" } else { "Out (from the VM)" }}</td>
                                    <td><span class=format!("tag {}", if r.action == "ACCEPT" { "" } else { "warn" })>{r.action.clone()}</span></td>
                                    <td>{r.protocol.clone().unwrap_or_else(|| "any".into())}</td>
                                    <td class="mono">{r.dport.clone().unwrap_or_default()}</td>
                                    <td class="mono">{r.source.clone().unwrap_or_else(|| "anywhere".into())}</td>
                                    <td class="muted">{r.comment.clone().unwrap_or_default()}</td>
                                    <td class="act"><Btn sm=true icon_only=true icon="trash" title="Delete rule" testid="fw-delete" on_click=Callback::new(move |_| remove(rid.clone()))/></td>
                                </tr> } }).collect_view()}
                        </tbody></table></div>
                    }.into_view(),
                }}
                <p class="muted small" data-testid="fw-default">"Traffic that no rule matches is allowed."</p>
            </Card>
            <Card title="Add a rule" icon="plus">
                <div class="row" style="flex-wrap:wrap" data-testid="fw-form">
                    <select class="in" aria-label="Direction" data-testid="fw-direction" on:change=move |e| direction.set(event_target_value(&e))>
                        <option value="in">"In (to the VM)"</option><option value="out">"Out (from the VM)"</option></select>
                    <select class="in" aria-label="Action" data-testid="fw-action" on:change=move |e| action.set(event_target_value(&e))>
                        <option value="DROP">"Drop"</option><option value="REJECT">"Reject"</option><option value="ACCEPT">"Accept"</option></select>
                    <select class="in" aria-label="Protocol" data-testid="fw-protocol" on:change=move |e| protocol.set(event_target_value(&e))>
                        <option value="tcp">"TCP"</option><option value="udp">"UDP"</option><option value="icmp">"ICMP"</option><option value="any">"Any"</option></select>
                    <input class="in" style="width:140px" aria-label="Port" placeholder="port (22, 80-90)" data-testid="fw-port" prop:value=move || dport.get() on:input=move |e| dport.set(event_target_value(&e))/>
                    <input class="in" style="width:170px" aria-label="Source" placeholder="from (IP or network)" data-testid="fw-source" prop:value=move || source.get() on:input=move |e| source.set(event_target_value(&e))/>
                    <input class="in" style="width:170px" aria-label="Comment" placeholder="comment" prop:value=move || comment.get() on:input=move |e| comment.set(event_target_value(&e))/>
                    <Btn kind="pri" testid="fw-add" on_click=Callback::new(add)>"Add rule"</Btn>
                </div>
                {move || problem.get().map(|p| view! { <div class="fielderr" role="alert" data-testid="fw-problem">{p}</div> })}
            </Card>
        </div>
    }
}

/// `22`, `80-90`, `22,80,443-445`: what the node accepts for a port.
pub fn port_ok(p: &str) -> bool {
    !p.is_empty()
        && p.split(',').all(|part| {
            let mut it = part.split('-');
            let a = it.next().and_then(|x| x.trim().parse::<u32>().ok());
            let b = it.next().map(|x| x.trim().parse::<u32>().ok());
            it.next().is_none()
                && a.is_some_and(|a| (1..=65535).contains(&a))
                && b.is_none_or(|b| b.is_some_and(|b| (1..=65535).contains(&b)))
        })
}

#[cfg(test)]
mod tests {
    #[test]
    fn ports() {
        for ok in ["22", "80-90", "22,80,443-445", " 8080 "] {
            assert!(super::port_ok(ok.trim()), "{ok}");
        }
        for bad in ["", "0", "70000", "a", "1-", "1-2-3", "22,,80"] {
            assert!(!super::port_ok(bad), "{bad}");
        }
    }
}

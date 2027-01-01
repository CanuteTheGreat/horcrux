//! Firewall: the host's default policy and rules, plus the objects rules are written with (IP sets, aliases, macros)
//! and the log of what matched. Rules for one guest live on that guest's Firewall tab. Every change is installed on
//! the host as part of the same click; the page then reads the rules back, so what it shows is what the node has.

use super::super::super::components::table::RowActions;
use super::super::super::components::*;
use super::super::super::icons::Icon;
use super::super::super::ui::{use_ui, DialogSpec};
use super::netapi::{self, HostRule};
use super::shared::*;
use crate::api::{self, FwAlias, FwIpSet, FwLogEntry, FwMacro, FwOptions};
use leptos::*;
use std::rc::Rc;

/// One line saying what a rule does, in words: "Drop incoming TCP port 22 from 10.0.0.0/8".
pub fn rule_words(r: &HostRule) -> String {
    let up = r.action.to_ascii_uppercase();
    let act = match up.as_str() {
        "ACCEPT" => "Allow",
        "DROP" => "Drop",
        "REJECT" => "Reject",
        o => o,
    };
    let dir = if r.direction == "out" {
        "outgoing"
    } else {
        "incoming"
    };
    let proto = r
        .protocol
        .clone()
        .filter(|p| !p.is_empty())
        .map(|p| p.to_uppercase())
        .unwrap_or_else(|| "any protocol".into());
    let port = r
        .dport
        .clone()
        .filter(|p| !p.is_empty())
        .map(|p| format!(" port {p}"))
        .unwrap_or_default();
    let src = r
        .source
        .clone()
        .filter(|p| !p.is_empty())
        .map(|p| format!(" from {p}"))
        .unwrap_or_default();
    format!("{act} {dir} {proto}{port}{src}")
}

fn policy_label(p: &str) -> &'static str {
    match p {
        "accept" => "Allow",
        "drop" => "Drop",
        _ => "Other",
    }
}

#[component]
pub fn Firewall() -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let part = create_rw_signal("rules");
    let rules = create_rw_signal(Load::<Vec<HostRule>>::Loading);
    let opts = create_rw_signal(Load::<FwOptions>::Loading);
    let sets = create_rw_signal(Load::<Vec<FwIpSet>>::Loading);
    let aliases = create_rw_signal(Load::<Vec<FwAlias>>::Loading);
    let macros = create_rw_signal(Load::<Vec<FwMacro>>::Loading);
    let log = create_rw_signal(Load::<Vec<FwLogEntry>>::Loading);
    let want_in = create_rw_signal(None::<String>);
    let want_out = create_rw_signal(None::<String>);
    let busy = create_rw_signal(false);
    let rsort = create_rw_signal(("pos", true));
    let ssort = create_rw_signal(("name", true));
    let asort = create_rw_signal(("name", true));
    let msort = create_rw_signal(("name", true));
    let lsort = create_rw_signal(("time", false));
    // new rule
    let r_dir = create_rw_signal("in".to_string());
    let r_act = create_rw_signal("DROP".to_string());
    let r_proto = create_rw_signal("tcp".to_string());
    let r_port = create_rw_signal(String::new());
    let r_src = create_rw_signal(String::new());
    let r_note = create_rw_signal(String::new());
    // new ip set / alias / entry
    let s_name = create_rw_signal(String::new());
    let s_note = create_rw_signal(String::new());
    let s_entries = create_rw_signal(String::new());
    let a_name = create_rw_signal(String::new());
    let a_cidr = create_rw_signal(String::new());
    let a_note = create_rw_signal(String::new());
    let open_set = create_rw_signal(None::<String>);
    let entry = create_rw_signal(String::new());

    let load = move || {
        spawn_local(async move {
            rules.set(Load::from(netapi::host_rules().await));
            opts.set(Load::from(api::get_fw_options().await));
            sets.set(Load::from(api::list_fw_ipsets().await));
            aliases.set(Load::from(api::list_fw_aliases().await));
            macros.set(Load::from(api::list_fw_macros().await));
            if horcrux_ui_base::while_mounted!(part.try_get_untracked()) == "log" {
                log.set(Load::from(api::get_fw_log(200).await));
            }
        });
    };
    let refresh = poll(10, load);
    create_effect(move |_| {
        if part.get() == "log" {
            spawn_local(async move { log.set(Load::from(api::get_fw_log(200).await)) });
        }
    });

    // memoised row lists: a poll that changes nothing does not rebuild the tables
    let rule_rows: Signal<Vec<HostRule>> =
        create_memo(move |_| rules.with(|r| r.ready().cloned().unwrap_or_default())).into();
    let set_rows: Signal<Vec<FwIpSet>> =
        create_memo(move |_| sets.with(|r| r.ready().cloned().unwrap_or_default())).into();
    let alias_rows: Signal<Vec<FwAlias>> =
        create_memo(move |_| aliases.with(|r| r.ready().cloned().unwrap_or_default())).into();
    let macro_rows: Signal<Vec<FwMacro>> =
        create_memo(move |_| macros.with(|r| r.ready().cloned().unwrap_or_default())).into();
    let log_rows: Signal<Vec<FwLogEntry>> =
        create_memo(move |_| log.with(|r| r.ready().cloned().unwrap_or_default())).into();

    // After a change: install on the host, then read back.
    let install = move |what: String| {
        spawn_local(async move {
            match api::apply_datacenter_firewall().await {
                Ok(()) => ui.ok(format!("{what} Installed on the host.")),
                Err(e) => ui.bad(format!(
                    "{what} It is saved but could not be installed: {}",
                    e.message
                )),
            }
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };

    let cur_in = move || opts.with(|o| o.ready().map(|o| o.policy_in.clone()));
    let cur_out = move || opts.with(|o| o.ready().map(|o| o.policy_out.clone()));
    let items = Signal::derive(move || {
        let mut v = Vec::new();
        if let (Some(w), Some(c)) = (want_in.get(), cur_in()) {
            if w != c {
                v.push(PendingItem {
                    what: format!(
                        "Incoming by default: {} → {}",
                        policy_label(&c),
                        policy_label(&w)
                    ),
                    when: "installed on the host",
                });
            }
        }
        if let (Some(w), Some(c)) = (want_out.get(), cur_out()) {
            if w != c {
                v.push(PendingItem {
                    what: format!(
                        "Outgoing by default: {} → {}",
                        policy_label(&c),
                        policy_label(&w)
                    ),
                    when: "installed on the host",
                });
            }
        }
        v
    });
    let apply_policy = Callback::new(move |_| {
        let Some(c) = opts.with_untracked(|o| o.ready().cloned()) else {
            return;
        };
        let o = FwOptions {
            policy_in: want_in.get_untracked().unwrap_or(c.policy_in),
            policy_out: want_out.get_untracked().unwrap_or(c.policy_out),
        };
        busy.set(true);
        spawn_local(async move {
            match api::set_fw_options(&o).await {
                Ok(_) => {
                    want_in.set(None);
                    want_out.set(None);
                    install("Default policy saved.".into());
                }
                Err(e) => ui.bad(format!("The policy was not changed: {}", e.message)),
            }
            busy.set(false);
        });
    });
    let drop_policy = Callback::new(move |_| {
        want_in.set(None);
        want_out.set(None);
    });

    let add_rule = move |_| {
        let port = r_port.get_untracked().trim().to_string();
        let proto = r_proto.get_untracked();
        if !port.is_empty() && proto.is_empty() {
            ui.bad("A port needs a protocol: choose TCP or UDP.");
            return;
        }
        if !port.is_empty()
            && !port
                .split([',', ':', '-'])
                .all(|p| p.trim().parse::<u16>().is_ok())
        {
            ui.bad("A port is a number from 1 to 65535, or a range like 8000:8100.");
            return;
        }
        let nonempty = |s: String| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        let rule = HostRule {
            id: String::new(),
            enabled: true,
            action: r_act.get_untracked(),
            direction: r_dir.get_untracked(),
            protocol: Some(proto).filter(|p| !p.is_empty()),
            source: nonempty(r_src.get_untracked()),
            dest: None,
            sport: None,
            dport: Some(port).filter(|p| !p.is_empty()),
            comment: nonempty(r_note.get_untracked()),
            log: false,
            position: rules.with_untracked(|r| r.ready().map(|r| r.len() as i32 + 1).unwrap_or(1)),
        };
        let words = rule_words(&rule);
        busy.set(true);
        spawn_local(async move {
            match netapi::add_host_rule(&rule).await {
                Ok(()) => {
                    r_port.set(String::new());
                    r_src.set(String::new());
                    r_note.set(String::new());
                    install(format!("Rule added: {words}."));
                }
                Err(e) => ui.bad(format!("The rule was not added: {}", e.message)),
            }
            busy.set(false);
        });
    };
    let del_rule = move |r: HostRule| {
        let words = rule_words(&r);
        ui.confirm(DialogSpec {
            title: "Delete this rule?".into(),
            body: format!("“{words}” is removed from the host firewall now."),
            confirm: "Delete rule".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let id = r.id.clone();
                spawn_local(async move {
                    match netapi::delete_host_rule(&id).await {
                        Ok(()) => install("Rule deleted.".into()),
                        Err(e) => ui.bad(format!("The rule was not deleted: {}", e.message)),
                    }
                });
            }),
        });
    };
    let add_set = move |_| {
        let name = s_name.get_untracked().trim().to_string();
        if name.is_empty() {
            ui.bad("Give the IP set a name.");
            return;
        }
        let set = FwIpSet {
            name: name.clone(),
            comment: s_note.get_untracked(),
            entries: split_list(&s_entries.get_untracked()),
        };
        spawn_local(async move {
            match api::create_fw_ipset(&set).await {
                Ok(_) => {
                    ui.ok(format!("IP set {name} created."));
                    s_name.set(String::new());
                    s_note.set(String::new());
                    s_entries.set(String::new());
                    open_set.set(Some(name));
                }
                Err(e) => ui.bad(format!("The IP set was not created: {}", e.message)),
            }
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };
    let add_entry = move |set: String| {
        let c = entry.get_untracked().trim().to_string();
        if c.is_empty() {
            return;
        }
        spawn_local(async move {
            match api::add_fw_ipset_entry(&set, &c).await {
                Ok(_) => {
                    entry.set(String::new());
                    ui.ok(format!("{c} added to {set}."));
                }
                Err(e) => ui.bad(format!("{c} was not added: {}", e.message)),
            }
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };
    let del_entry = move |set: String, c: String| {
        spawn_local(async move {
            match api::remove_fw_ipset_entry(&set, &c).await {
                Ok(()) => ui.ok(format!("{c} removed from {set}.")),
                Err(e) => ui.bad(format!("{c} was not removed: {}", e.message)),
            }
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };
    let del_set = move |n: String| {
        ui.confirm(DialogSpec {
            title: format!("Delete IP set {n}?"),
            body: "Rules that name this set stop matching it.".into(),
            confirm: "Delete".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let n = n.clone();
                spawn_local(async move {
                    match api::delete_fw_ipset(&n).await {
                        Ok(()) => ui.ok(format!("IP set {n} deleted.")),
                        Err(e) => ui.bad(format!("{n} was not deleted: {}", e.message)),
                    }
                    if mounted.try_get_value().is_some() {
                        refresh.call(())
                    };
                });
            }),
        });
    };
    let add_alias = move |_| {
        let (n, c) = (
            a_name.get_untracked().trim().to_string(),
            a_cidr.get_untracked().trim().to_string(),
        );
        if n.is_empty() || c.is_empty() {
            ui.bad("An alias needs a name and an address (e.g. 10.0.0.0/24).");
            return;
        }
        let a = FwAlias {
            name: n.clone(),
            cidr: c,
            comment: a_note.get_untracked(),
        };
        spawn_local(async move {
            match api::create_fw_alias(&a).await {
                Ok(_) => {
                    ui.ok(format!("Alias {n} created."));
                    a_name.set(String::new());
                    a_cidr.set(String::new());
                    a_note.set(String::new());
                }
                Err(e) => ui.bad(format!("The alias was not created: {}", e.message)),
            }
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };
    let del_alias = move |n: String| {
        spawn_local(async move {
            match api::delete_fw_alias(&n).await {
                Ok(()) => ui.ok(format!("Alias {n} deleted.")),
                Err(e) => ui.bad(format!("{n} was not deleted: {}", e.message)),
            }
            if mounted.try_get_value().is_some() {
                refresh.call(())
            };
        });
    };

    let rule_cols = vec![
        Col::new("pos", "#", |r: &HostRule| {
            view! { <span class="muted">{r.position}</span> }.into_view()
        })
        .sort(|a, b| a.position.cmp(&b.position))
        .right(),
        Col::new("what", "What it does", |r: &HostRule| {
            view! { <span data-testid="fw-rule-words"><b>{rule_words(r)}</b>{(!r.enabled).then(|| view! { <span class="tag">"off"</span> })}</span> }.into_view()
        }),
        Col::new("note", "Comment", |r: &HostRule| {
            view! { <span class="muted">{r.comment.clone().unwrap_or_default()}</span> }.into_view()
        })
        .hide_phone(),
    ];
    let rule_actions: RowActions<HostRule> = Rc::new(move |r: &HostRule| {
        let r2 = r.clone();
        view! { <button class="btn sm ghost danger" type="button" aria-label="Delete rule" data-testid="fw-rule-delete" on:click=move |_| del_rule(r2.clone())><Icon name="trash" class="sm"/></button> }.into_view()
    });
    let set_cols = vec![
        Col::new("name", "IP set", move |s: &FwIpSet| {
            let n = s.name.clone();
            let n2 = n.clone();
            view! { <button class="btn sm ghost" type="button" on:click=move |_| open_set.update(|o| *o = if o.as_deref() == Some(n2.as_str()) { None } else { Some(n2.clone()) })><b class="mono">{n}</b></button> }.into_view()
        }).sort(|a, b| a.name.cmp(&b.name)),
        Col::new("n", "Entries", move |s: &FwIpSet| {
            let n = s.name.clone();
            let ents = s.entries.clone();
            view! {
                <div>
                    <span class="muted">{format!("{}", ents.len())}</span>
                    {move || (open_set.get().as_deref() == Some(n.as_str())).then(|| {
                        let n1 = n.clone();
                        let n2 = n.clone();
                        view! { <div class="row wrap" style="margin-top:6px">
                            {ents.iter().map(|c| { let (n, c2) = (n1.clone(), c.clone()); view! { <span class="chip on mono">{c.clone()}<button class="btn sm ghost" type="button" aria-label=format!("Remove {c}") on:click=move |_| del_entry(n.clone(), c2.clone())><Icon name="x" class="sm"/></button></span> } }).collect_view()}
                            <input class="in mono" style="width:180px" aria-label="Add an address" placeholder="10.0.0.0/24" prop:value=move || entry.get() on:input=move |e| entry.set(event_target_value(&e))
                                on:keydown=move |e| if e.key() == "Enter" { add_entry(n2.clone()) }/>
                        </div> }
                    })}
                </div>
            }.into_view()
        }).sort(|a, b| a.entries.len().cmp(&b.entries.len())).right(),
        Col::new("note", "Comment", |s: &FwIpSet| view! { <span class="muted">{s.comment.clone()}</span> }.into_view()).hide_phone(),
    ];
    let set_actions: RowActions<FwIpSet> = Rc::new(move |s: &FwIpSet| {
        let n = s.name.clone();
        view! { <button class="btn sm ghost danger" type="button" aria-label=format!("Delete {n}") on:click=move |_| del_set(n.clone())><Icon name="trash" class="sm"/></button> }.into_view()
    });
    let alias_cols = vec![
        Col::new("name", "Alias", |a: &FwAlias| {
            view! { <b class="mono">{a.name.clone()}</b> }.into_view()
        })
        .sort(|a, b| a.name.cmp(&b.name)),
        Col::new("cidr", "Address", |a: &FwAlias| {
            view! { <span class="mono">{a.cidr.clone()}</span> }.into_view()
        }),
        Col::new("note", "Comment", |a: &FwAlias| {
            view! { <span class="muted">{a.comment.clone()}</span> }.into_view()
        })
        .hide_phone(),
    ];
    let alias_actions: RowActions<FwAlias> = Rc::new(move |a: &FwAlias| {
        let n = a.name.clone();
        view! { <button class="btn sm ghost danger" type="button" aria-label=format!("Delete {n}") on:click=move |_| del_alias(n.clone())><Icon name="trash" class="sm"/></button> }.into_view()
    });
    let macro_cols = vec![
        Col::new("name", "Macro", |m: &FwMacro| view! { <b class="mono">{m.name.clone()}</b> }.into_view()).sort(|a, b| a.name.cmp(&b.name)),
        Col::new("d", "Service", |m: &FwMacro| view! { <span>{m.description.clone()}</span> }.into_view()),
        Col::new("p", "Ports", |m: &FwMacro| view! { <span class="mono muted">{m.rules.iter().map(|(p, d)| format!("{p}/{d}")).collect::<Vec<_>>().join(", ")}</span> }.into_view()).hide_phone(),
    ];
    let log_cols = vec![
        Col::new("time", "Time", |l: &FwLogEntry| {
            view! { <span class="muted">{l.time.clone()}</span> }.into_view()
        })
        .sort(|a, b| a.time.cmp(&b.time)),
        Col::new("src", "From", |l: &FwLogEntry| {
            view! { <span class="mono">{l.src.clone()}</span> }.into_view()
        }),
        Col::new("dst", "To", |l: &FwLogEntry| {
            view! { <span class="mono">{l.dst.clone()}</span> }.into_view()
        }),
        Col::new("proto", "Protocol", |l: &FwLogEntry| {
            view! { <span>{format!("{} {}", l.proto, l.dport)}</span> }.into_view()
        })
        .hide_phone(),
        Col::new("if", "Interface", |l: &FwLogEntry| {
            view! { <span class="mono muted">{format!("{} → {}", l.iface_in, l.iface_out)}</span> }
                .into_view()
        })
        .hide_phone(),
    ];

    let policy_select = move |which: &'static str| {
        move || {
            let Some(cur) = (if which == "in" { cur_in() } else { cur_out() }) else {
                return ().into_view();
            };
            let sel = Signal::derive(move || {
                (if which == "in" {
                    want_in.get()
                } else {
                    want_out.get()
                })
                .unwrap_or_else(|| cur.clone())
            });
            view! {
                <select class="in" aria-label=if which == "in" { "Incoming by default" } else { "Outgoing by default" } data-testid=format!("fw-policy-{which}")
                    on:change=move |e| { let v = event_target_value(&e); if which == "in" { want_in.set(Some(v)) } else { want_out.set(Some(v)) } }>
                    <option value="accept" selected=move || sel.get() == "accept">"Allow"</option>
                    <option value="drop" selected=move || sel.get() == "drop">"Drop"</option>
                </select>
            }.into_view()
        }
    };
    let sub = Signal::derive(move || {
        rules.with(|r| {
            r.ready()
                .map(|r| {
                    format!(
                        "{} host rules. Rules for one guest are on that guest's Firewall tab.",
                        r.len()
                    )
                })
                .unwrap_or_default()
        })
    });

    view! {
        <div class="page" data-testid="network-firewall">
            <NetHead active="/network/firewall-objects" title="Network" sub=sub/>
            <Card title="Host default" icon="fw" sub="What the host does with traffic no rule matches.".to_string()>
                {move || not_ready(opts.get(), refresh)}
                <div class="frm" style="max-width:520px">
                    <Field label="Incoming">{policy_select("in")}</Field>
                    <Field label="Outgoing" hint="With Drop, replies, loopback, SSH (22) and the web UI ports stay allowed.">{policy_select("out")}</Field>
                </div>
            </Card>
            <div style="height:10px"></div>
            <Seg options=vec![("rules", "Rules"), ("ipsets", "IP sets"), ("aliases", "Aliases"), ("macros", "Macros"), ("log", "Log")] value=part/>
            <div style="height:10px"></div>
            <div style:display=move || if part.get() == "rules" { "" } else { "none" }>
                <Card title="Add a rule" icon="plus" sub="Installed on the host as soon as you press Add. Anything not matched follows the default above.".to_string()>
                    <div class="row wrap" data-testid="fw-add-rule">
                        <select class="in" style="width:auto" aria-label="Direction" on:change=move |e| r_dir.set(event_target_value(&e))><option value="in">"Incoming"</option><option value="out">"Outgoing"</option></select>
                        <select class="in" style="width:auto" aria-label="Action" data-testid="fw-r-action" on:change=move |e| r_act.set(event_target_value(&e))><option value="DROP">"Drop"</option><option value="ACCEPT">"Allow"</option><option value="REJECT">"Reject"</option></select>
                        <select class="in" style="width:auto" aria-label="Protocol" data-testid="fw-r-proto" on:change=move |e| r_proto.set(event_target_value(&e))><option value="tcp">"TCP"</option><option value="udp">"UDP"</option><option value="icmp">"ICMP"</option><option value="">"Any"</option></select>
                        <input class="in mono" style="width:110px" aria-label="Port" placeholder="port, e.g. 22" data-testid="fw-r-port" prop:value=move || r_port.get() on:input=move |e| r_port.set(event_target_value(&e))/>
                        <input class="in mono" style="width:170px" aria-label="From" placeholder="from (any)" prop:value=move || r_src.get() on:input=move |e| r_src.set(event_target_value(&e))/>
                        <input class="in" style="width:200px" aria-label="Comment" placeholder="comment" prop:value=move || r_note.get() on:input=move |e| r_note.set(event_target_value(&e))/>
                        <button class="btn pri" type="button" disabled=move || busy.get() data-testid="fw-r-add" on:click=add_rule>"Add rule"</button>
                    </div>
                </Card>
                <div style="height:10px"></div>
                {move || not_ready(rules.get(), refresh)}
                <DataTable rows=rule_rows cols=rule_cols key=|r: &HostRule| r.id.clone() sort=rsort actions=rule_actions testid="fw-rules" label="Host firewall rules"
                    empty=frag(move || rules.with(|r| r.ready().is_some()).then(|| view! { <EmptyState icon="fw" title="No host rules" text="Everything follows the default above. Add a rule to allow or drop one kind of traffic."/> }).into_view())/>
            </div>
            <div style:display=move || if part.get() == "ipsets" { "" } else { "none" }>
                <Card title="Create an IP set" icon="plus" sub="A named list of addresses a rule can use.".to_string()>
                    <div class="row wrap">
                        <input class="in mono" style="width:150px" aria-label="IP set name" placeholder="name" data-testid="fw-s-name" prop:value=move || s_name.get() on:input=move |e| s_name.set(event_target_value(&e))/>
                        <input class="in mono" style="width:280px" aria-label="Addresses" placeholder="addresses, separated by commas" prop:value=move || s_entries.get() on:input=move |e| s_entries.set(event_target_value(&e))/>
                        <input class="in" style="width:200px" aria-label="Comment" placeholder="comment" prop:value=move || s_note.get() on:input=move |e| s_note.set(event_target_value(&e))/>
                        <button class="btn pri" type="button" data-testid="fw-s-create" on:click=add_set>"Create"</button>
                    </div>
                </Card>
                <div style="height:10px"></div>
                {move || not_ready(sets.get(), refresh)}
                <DataTable rows=set_rows cols=set_cols key=|s: &FwIpSet| s.name.clone() sort=ssort actions=set_actions testid="fw-ipsets" label="IP sets"
                    empty=frag(move || sets.with(|r| r.ready().is_some()).then(|| view! { <EmptyState icon="fw" title="No IP sets" text="Create one above to name a group of addresses."/> }).into_view())/>
            </div>
            <div style:display=move || if part.get() == "aliases" { "" } else { "none" }>
                <Card title="Create an alias" icon="plus" sub="A name for one address or network.".to_string()>
                    <div class="row wrap">
                        <input class="in mono" style="width:150px" aria-label="Alias name" placeholder="name" data-testid="fw-a-name" prop:value=move || a_name.get() on:input=move |e| a_name.set(event_target_value(&e))/>
                        <input class="in mono" style="width:200px" aria-label="Address" placeholder="10.0.0.0/24" data-testid="fw-a-cidr" prop:value=move || a_cidr.get() on:input=move |e| a_cidr.set(event_target_value(&e))/>
                        <input class="in" style="width:200px" aria-label="Comment" placeholder="comment" prop:value=move || a_note.get() on:input=move |e| a_note.set(event_target_value(&e))/>
                        <button class="btn pri" type="button" data-testid="fw-a-create" on:click=add_alias>"Create"</button>
                    </div>
                </Card>
                <div style="height:10px"></div>
                {move || not_ready(aliases.get(), refresh)}
                <DataTable rows=alias_rows cols=alias_cols key=|a: &FwAlias| a.name.clone() sort=asort actions=alias_actions testid="fw-aliases" label="Aliases"
                    empty=frag(move || aliases.with(|r| r.ready().is_some()).then(|| view! { <EmptyState icon="fw" title="No aliases" text="Create one above to give an address a name."/> }).into_view())/>
            </div>
            <div style:display=move || if part.get() == "macros" { "" } else { "none" }>
                {move || not_ready(macros.get(), refresh)}
                <DataTable rows=macro_rows cols=macro_cols key=|m: &FwMacro| m.name.clone() sort=msort testid="fw-macros" label="Macros"/>
            </div>
            <div style:display=move || if part.get() == "log" { "" } else { "none" }>
                <div class="row" style="margin-bottom:8px"><span class="muted grow">"Packets matched by rules that have logging on (kernel log, newest first)."</span>
                    <button class="btn sm" type="button" on:click=move |_| spawn_local(async move { log.set(Load::from(api::get_fw_log(200).await)) })>"Refresh"</button></div>
                {move || not_ready(log.get(), refresh)}
                <DataTable rows=log_rows cols=log_cols key=|l: &FwLogEntry| l.raw.clone() sort=lsort testid="fw-log" label="Firewall log"
                    empty=frag(move || log.with(|r| r.ready().is_some()).then(|| view! { <EmptyState icon="fw" title="Nothing logged" text="Turn on logging on a rule and the packets it matches show up here."/> }).into_view())/>
            </div>
            <PendingBar items=items on_apply=apply_policy on_discard=drop_policy apply_label="Apply to the host" says="Saved and installed on the host in one step."/>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_reads_as_a_sentence() {
        let r = HostRule {
            action: "DROP".into(),
            direction: "in".into(),
            protocol: Some("tcp".into()),
            dport: Some("22".into()),
            source: Some("10.0.0.0/8".into()),
            enabled: true,
            ..Default::default()
        };
        assert_eq!(rule_words(&r), "Drop incoming TCP port 22 from 10.0.0.0/8");
        let any = HostRule {
            action: "ACCEPT".into(),
            direction: "out".into(),
            enabled: true,
            ..Default::default()
        };
        assert_eq!(rule_words(&any), "Allow outgoing any protocol");
    }
}

//! Overview: is anything wrong, how loaded is the node (with stored history), what is using it, what happened lately,
//! how full is storage. Every figure comes from the node; where the node cannot say something, nothing is shown.
//! Fits 1440x900 and 1366x768 without scrolling (compact density on short screens, see kit.css `.dash`), uses the full
//! width at 1920 (a third chart column for network and disk).

use super::super::super::components::{Bar, Card, Chart, IconChip, Seg, Series, StackBar, Unit};
use super::super::super::history::{self, Hist, Range};
use super::super::super::icons::Icon;
use super::super::super::live::{use_live, GState, Guest};
use super::super::super::tasks::TStatus;
use super::super::super::{actions, clock, fmt, links, ui::use_ui};
use horcrux_common::memory::MemSplit;
use leptos::*;

/// One thing that needs a person: what is wrong, in plain words, and the fix.
#[derive(Clone, Debug, PartialEq)]
pub struct Issue {
    pub crit: bool,
    pub title: String,
    pub detail: String,
    /// (label, path) of the button that goes to the cause.
    pub go: Option<(String, String)>,
    /// Guest to offer "Try again" (start) for.
    pub retry: Option<Guest>,
}

/// The list the status strip shows, most serious first.
pub fn issues(
    guests: &[Guest],
    alerts: &[crate::api::ActiveAlert],
    pools: &[crate::api::StoragePoolInfo],
    mem: Option<&MemSplit>,
) -> Vec<Issue> {
    let mut out = Vec::new();
    for g in guests.iter().filter(|g| g.state == GState::Failed) {
        out.push(Issue {
            crit: true,
            title: format!("{} did not start", g.name),
            detail: g
                .failed
                .clone()
                .map(|f| format!("— {}", f.trim_end_matches('.')))
                .unwrap_or_default(),
            go: Some(("Look at it".into(), links::guest_hardware(g))),
            retry: Some(g.clone()),
        });
    }
    for a in alerts.iter().filter(|a| a.status == "firing") {
        out.push(Issue {
            crit: a.severity == "critical",
            title: a.rule_name.clone(),
            detail: if a.message.is_empty() {
                String::new()
            } else {
                format!("— {}", a.message)
            },
            go: Some(("Open alerts".into(), links::alerts().into())),
            retry: None,
        });
    }
    for p in pools.iter().filter(|p| p.total_bytes > 0) {
        let pc = fmt::share(p.used_bytes, p.total_bytes);
        if pc >= 85.0 {
            out.push(Issue {
                crit: pc >= 95.0,
                title: format!("{} is {:.0} % full", p.name, pc),
                detail: format!(
                    "— {} free",
                    fmt::bytes(p.total_bytes.saturating_sub(p.used_bytes))
                ),
                go: Some(("Open storage".into(), links::storage().into())),
                retry: None,
            });
        }
    }
    if let Some(m) = mem {
        if let Some(why) = &m.short {
            out.push(Issue {
                crit: false,
                title: "Memory is short".into(),
                detail: format!("— {why}"),
                go: Some(("Open guests".into(), links::guests().into())),
                retry: None,
            });
        }
    }
    out.sort_by_key(|i| !i.crit);
    out
}

/// Running guests ordered by the number shown (largest first). `cores` = the host's processor count.
pub fn top_users(guests: &[Guest], by_cpu: bool, cores: Option<u32>) -> Vec<(Guest, f64)> {
    let mut v: Vec<(Guest, f64)> = guests
        .iter()
        .filter(|g| g.state == GState::Running)
        .filter_map(|g| {
            let val = if by_cpu {
                let own = g.cpu_cores_pct?;
                // the node reports a guest's CPU as a share of its own vCPUs; show the share of the whole host
                let c = cores? as f64;
                own * g.cpus.max(1) as f64 / c
            } else {
                g.mem_used_mb? as f64
            };
            Some((g.clone(), val))
        })
        .collect();
    v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    v
}

fn seg_cpu_mem() -> Vec<(&'static str, &'static str)> {
    vec![("cpu", "Processor"), ("mem", "Memory")]
}

#[component]
pub fn Overview() -> impl IntoView {
    let live = use_live();
    let ui = use_ui();
    let range_key = create_rw_signal("24h");
    let top_key = create_rw_signal("cpu");
    let tick = create_rw_signal(0u32);
    // stored history refreshes every minute while this page is open
    let alive = store_value(true);
    on_cleanup(move || alive.set_value(false));
    spawn_local(async move {
        while alive.try_get_value() == Some(true) {
            gloo_timers::future::TimeoutFuture::new(60_000).await;
            if alive.try_get_value() == Some(true) {
                tick.update(|t| *t += 1);
            }
        }
    });
    let cpu_hist = create_local_resource(
        move || (range_key.get(), tick.get()),
        |(r, _)| async move {
            history::fetch(&["node.cpu.usage"], Range::from_key(r), clock::now())
                .await
                .ok()
        },
    );
    let mem_hist = create_local_resource(
        move || (range_key.get(), tick.get()),
        |(r, _)| async move {
            history::fetch(
                &[
                    "node.mem.guests",
                    "node.mem.programs",
                    "node.mem.cache",
                    "node.mem.free",
                ],
                Range::from_key(r),
                clock::now(),
            )
            .await
            .ok()
        },
    );
    let io_hist = create_local_resource(
        move || (range_key.get(), tick.get()),
        |(r, _)| async move {
            history::fetch(
                &[
                    "node.net.rx",
                    "node.net.tx",
                    "node.disk.read",
                    "node.disk.write",
                ],
                Range::from_key(r),
                clock::now(),
            )
            .await
            .ok()
        },
    );
    let idx = create_local_resource(|| (), |_| async { history::index().await });

    let split = Memo::new(move |_| live.memory.get().map(|m| m.split()));
    let all_issues = Memo::new(move |_| {
        let (g, a, p) = (
            live.guests.get(),
            live.alerts.get(),
            live.pools.get().unwrap_or_default(),
        );
        issues(&g, &a, &p, split.get().as_ref())
    });
    let counts = Memo::new(move |_| {
        live.guests.with(|g| {
            let n = |s: GState| g.iter().filter(|x| x.state == s).count();
            (
                n(GState::Running),
                n(GState::Stopped) + n(GState::Unknown),
                n(GState::Failed),
                n(GState::Paused),
            )
        })
    });
    let any_failed = move || counts.get().2 > 0;
    let cores = move || {
        live.host
            .get()
            .map(|h| h.system_info.cpu_cores)
            .filter(|c| *c > 0)
    };
    let empty_text = move || {
        let days = idx.get().flatten().map(|i| i.history_days).unwrap_or(7);
        format!("No history stored yet. The node records it every minute and keeps {days} days, even over a restart.")
    };
    let cpu_series = Signal::derive(move || {
        cpu_hist
            .get()
            .flatten()
            .map(|h| {
                vec![Series {
                    name: "Processor".into(),
                    color: "var(--s1)",
                    points: h.series[0].clone(),
                }]
            })
            .unwrap_or_default()
    });
    let cpu_times = Signal::derive(move || {
        cpu_hist
            .get()
            .flatten()
            .map(|h| h.times)
            .unwrap_or_default()
    });
    let mem_total = Signal::derive(move || live.memory.get().map(|m| m.ram_total_mb as f64));
    let mem_series = Signal::derive(move || {
        mem_hist
            .get()
            .flatten()
            .map(|h: Hist| {
                [
                    ("Guests", "var(--s1)"),
                    ("Programs", "var(--s2)"),
                    ("Freeable cache", "var(--s3)"),
                    ("Free", "var(--track)"),
                ]
                .iter()
                .enumerate()
                .map(|(i, (n, c))| Series {
                    name: (*n).into(),
                    color: c,
                    points: h.series[i].clone(),
                })
                .collect()
            })
            .unwrap_or_default()
    });
    let mem_times = Signal::derive(move || {
        mem_hist
            .get()
            .flatten()
            .map(|h| h.times)
            .unwrap_or_default()
    });
    let io_net = Signal::derive(move || {
        io_hist
            .get()
            .flatten()
            .map(|h| {
                vec![
                    Series {
                        name: "In".into(),
                        color: "var(--s1)",
                        points: h.series[0].clone(),
                    },
                    Series {
                        name: "Out".into(),
                        color: "var(--s2)",
                        points: h.series[1].clone(),
                    },
                ]
            })
            .unwrap_or_default()
    });
    let io_disk = Signal::derive(move || {
        io_hist
            .get()
            .flatten()
            .map(|h| {
                vec![
                    Series {
                        name: "Read".into(),
                        color: "var(--s3)",
                        points: h.series[2].clone(),
                    },
                    Series {
                        name: "Write".into(),
                        color: "var(--s7)",
                        points: h.series[3].clone(),
                    },
                ]
            })
            .unwrap_or_default()
    });
    let io_times =
        Signal::derive(move || io_hist.get().flatten().map(|h| h.times).unwrap_or_default());
    let top = Memo::new(move |_| {
        live.guests
            .with(|g| top_users(g, top_key.get() == "cpu", cores()))
    });
    let top_max = move || {
        top.with(|t| t.first().map(|x| x.1).unwrap_or(0.0))
            .max(0.0001)
    };
    let feed = Memo::new(move |_| {
        let mut f: Vec<(i64, &'static str, String)> = Vec::new();
        for t in live.tasks.get().iter().take(12) {
            let tone = match t.status {
                TStatus::Failed => "bad",
                TStatus::Running => "run",
                _ => "",
            };
            let what = format!(
                "{}{}",
                t.title,
                t.target
                    .as_ref()
                    .map(|x| format!(" · {x}"))
                    .unwrap_or_default()
            );
            let text = match t.status {
                TStatus::Running => format!("{what} is running"),
                TStatus::Failed => format!(
                    "{what} failed{}",
                    t.error
                        .as_ref()
                        .map(|e| format!(" — {e}"))
                        .unwrap_or_default()
                ),
                TStatus::Cancelled => format!("{what} was cancelled"),
                TStatus::Ok => format!("{what} finished"),
            };
            f.push((t.finished.unwrap_or(t.started), tone, text));
        }
        for a in live
            .alerts
            .get()
            .iter()
            .filter(|a| a.status == "firing")
            .take(4)
        {
            f.push((
                a.fired_at,
                "bad",
                format!("{} — {}", a.rule_name, a.message),
            ));
        }
        f.sort_by_key(|x| std::cmp::Reverse(x.0));
        f.truncate(8);
        f
    });
    let pools_sorted = Signal::derive(move || {
        let mut p = live.pools.get().unwrap_or_default();
        p.retain(|x| x.total_bytes > 0);
        p.sort_by(|a, b| {
            fmt::share(b.used_bytes, b.total_bytes)
                .partial_cmp(&fmt::share(a.used_bytes, a.total_bytes))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        p
    });
    let loaded = move || live.loaded.get();

    view! {
        <div class="page dashpage" data-testid="overview">
            <div class="dash">
                // 1. is anything wrong
                <div class="card status-strip" class:bad=move || all_issues.with(|i| i.iter().any(|x| x.crit)) class:warn=move || all_issues.with(|i| !i.is_empty()) data-testid="status-strip">
                    <div class="big">
                        {move || if !loaded() {
                            view! { <Icon name="info" class="lg"/><div>"Loading…"</div> }.into_view()
                        } else {
                            let n = all_issues.with(|i| i.len());
                            if n == 0 {
                                view! { <span class="good-t"><Icon name="check" class="lg"/></span><div>"Everything is fine"<div class="muted small">{move || format!("{} running", counts.get().0)}</div></div> }.into_view()
                            } else {
                                view! { <span class=if all_issues.with(|i| i.iter().any(|x| x.crit)) { "crit-t" } else { "warn-t" }><Icon name="warn" class="lg"/></span>
                                    <div>{format!("{n} {} attention", if n == 1 { "thing needs" } else { "things need" })}<div class="muted small">"everything else is fine"</div></div> }.into_view()
                            }
                        }}
                    </div>
                    <div class="grow issues">
                        {move || {
                            let all = all_issues.get();
                            let more = all.len().saturating_sub(3);
                            let mut v = all.into_iter().take(3).map(|i| {
                                let retry = i.retry.clone();
                                view! {
                                    <div class="issue" data-testid="issue">
                                        <span class=if i.crit { "crit-t" } else { "warn-t" }><Icon name=if i.crit { "err" } else { "warn" } class="lg"/></span>
                                        <div class="grow"><b>{i.title.clone()}</b>" "<span class="muted">{i.detail.clone()}</span></div>
                                        {i.go.clone().map(|(l, p)| { let rel = links::rel(&p); view! { <a class="btn sm" href=p rel=rel>{l}</a> } })}
                                        {retry.map(|g| view! { <button class="btn sm ghost" type="button" on:click=move |_| actions::start(ui, live, g.clone())>"Try again"</button> })}
                                    </div>
                                }.into_view()
                            }).collect::<Vec<_>>();
                            if more > 0 { v.push(view! { <div class="issue muted">{format!("and {more} more")}</div> }.into_view()); }
                            v.into_iter().collect_view()
                        }}
                    </div>
                    <div class="counts">
                        <a class="stat" href=links::guests() rel="external"><b class="good-t" data-testid="count-running">{move || counts.get().0}</b><span>"running"</span></a>
                        <a class="stat" href=links::guests() rel="external"><b class="muted" data-testid="count-stopped">{move || counts.get().1}</b><span>"stopped"</span></a>
                        {move || (counts.get().3 > 0).then(|| view! { <a class="stat" href=links::guests() rel="external"><b class="warn-t" data-testid="count-paused">{counts.get().3}</b><span>"paused"</span></a> })}
                        <a class="stat" href=links::guests() rel="external"><b class:crit-t=any_failed data-testid="count-failed">{move || counts.get().2}</b><span>"failed"</span></a>
                    </div>
                </div>

                // 2. load, with stored history
                <section class="card c-cpu" data-testid="card-cpu">
                    <div class="card-h"><Icon name="cpu" class="sm"/>"Processor"
                        <span class="sub">{move || cores().map(|c| format!("{c} {}", if c == 1 { "core" } else { "cores" })).unwrap_or_default()}</span>
                        <span class="grow"></span><Seg options=vec![("1h", "1h"), ("24h", "24h"), ("7d", "7d")] value=range_key/></div>
                    <div class="card-b fillcol">
                        <div class="row base">
                            <span class="stat"><b data-testid="cpu-now">{move || live.node.get().map(|n| format!("{:.0} %", n.cpu_usage)).unwrap_or_else(|| "…".into())}</b></span>
                            <span class="muted">"busy now"
                                {move || cpu_hist.get().flatten().and_then(|h| h.peak(0)).map(|(t, v)| format!(" · busiest period {} at {:.0} %", if range_key.get() == "7d" { clock::date_time(t) } else { clock::time(t) }, v))}</span>
                        </div>
                        <Chart series=cpu_series times=cpu_times unit=Unit::Percent max=Some(100.0) label="Processor use over time" empty=empty_text() fill=true/>
                    </div>
                </section>
                <section class="card c-mem" data-testid="card-mem">
                    <div class="card-h"><Icon name="mem" class="sm"/>"Memory"
                        <span class="sub">{move || split.get().map(|s| format!("of {}", fmt::mib(s.total_mb)))}</span><span class="grow"></span>
                        {move || split.get().map(|s| match &s.short {
                            None => view! { <IconChip state="ok" icon="check" label="Nothing is short"/> }.into_view(),
                            Some(w) => view! { <span class="st warn" title=w.clone()><Icon name="warn" class="sm"/>"Short of memory"</span> }.into_view(),
                        })}</div>
                    <div class="card-b fillcol">
                        {move || split.get().map(|s| view! {
                            <div class="row base"><span class="stat"><b data-testid="mem-used">{fmt::mib(s.guests_mb + s.programs_mb)}</b></span>
                                <span class="muted">{format!("in use by guests and programs · {} available", fmt::mib(s.can_give_mb))}</span></div>
                        })}
                        <StackBar segments=Signal::derive(move || split.get().map(|s| vec![
                            ("Guests".to_string(), s.guests_mb as f64, "var(--s1)", fmt::mib(s.guests_mb)),
                            ("Programs".to_string(), s.programs_mb as f64, "var(--s2)", fmt::mib(s.programs_mb)),
                            ("Freeable cache".to_string(), s.cache_mb as f64, "var(--s3)", fmt::mib(s.cache_mb)),
                            ("Free".to_string(), s.free_mb as f64, "var(--track)", fmt::mib(s.free_mb)),
                        ]).unwrap_or_default()) aria=Signal::derive(move || split.get().map(|s| format!("Memory: guests {}, programs {}, cache {}, free {}", fmt::mib(s.guests_mb), fmt::mib(s.programs_mb), fmt::mib(s.cache_mb), fmt::mib(s.free_mb))).unwrap_or_default())/>
                        {move || split.get().map(|s| view! {
                            <div class="memrows">
                                <i class="sw" style="background:var(--s1)"></i><span>"Guests"</span><span class="v" data-testid="mem-guests">{fmt::mib(s.guests_mb)}</span>
                                <i class="sw" style="background:var(--s2)"></i><span>"Programs"</span><span class="v" data-testid="mem-programs">{fmt::mib(s.programs_mb)}</span>
                                <i class="sw" style="background:var(--s3)"></i><span>"Freeable cache"</span><span class="v" data-testid="mem-cache">{fmt::mib(s.cache_mb)}</span>
                                <i class="sw" style="background:var(--track)"></i><span>"Free"</span><span class="v" data-testid="mem-free">{fmt::mib(s.free_mb)}</span>
                            </div>
                        })}
                        <Chart series=mem_series times=mem_times unit=Unit::GibFromMib max=mem_total stacked=true label="Memory over time" empty=empty_text() fill=true xticks=4/>
                    </div>
                </section>
                <section class="card c-io" data-testid="card-io">
                    <div class="card-h"><Icon name="net" class="sm"/>"Network and disks"<span class="sub">"this node"</span></div>
                    <div class="card-b fillcol">
                        <div class="muted small">"Network, bytes per second"</div>
                        <Chart series=io_net times=io_times unit=Unit::Rate label="Network traffic over time" empty=empty_text() fill=true xticks=4/>
                        <div class="muted small">"Disks, bytes per second"</div>
                        <Chart series=io_disk times=io_times unit=Unit::Rate label="Disk traffic over time" empty=empty_text() fill=true xticks=4/>
                    </div>
                </section>

                // 3. what is using it, what happened, how full
                <Card title="What is using it" class="c-top">
                    <div class="row base2"><Seg options=seg_cpu_mem() value=top_key/></div>
                    <div data-testid="top-users">
                        {move || {
                            let t = top.get();
                            if t.is_empty() {
                                let why = if top_key.get() == "cpu" && cores().is_none() { "Measurements arrive in a moment." } else { "No guest is running, or none reports use yet." };
                                return view! { <div class="muted">{why}</div> }.into_view();
                            }
                            let by_cpu = top_key.get() == "cpu";
                            let mx = top_max();
                            t.into_iter().take(6).map(|(g, v)| {
                                let href = links::guest(&g);
                                let rel = links::rel(&href);
                                view! {
                                    <a class="topl" href=href rel=rel data-testid="top-row">
                                        <span class="row trunc" style="gap:6px"><Icon name=g.kind_icon() class="sm"/><span class="trunc">{g.name.clone()}</span></span>
                                        <Bar pct=Signal::derive(move || v * 100.0 / mx)/>
                                        <span class="v">{if by_cpu { format!("{v:.1} %") } else { fmt::mib(v as u64) }}</span>
                                    </a>
                                }
                            }).collect_view()
                        }}
                    </div>
                    {move || (top_key.get() == "cpu").then(|| view! { <div class="faint small foot">"Share of the whole host's processor."</div> })}
                </Card>
                <section class="card c-feed" data-testid="card-recent">
                    <div class="card-h">"Recently"<a class="sub grow" style="text-align:right" href=links::tasks() rel=links::rel(links::tasks())>"All activity →"</a></div>
                    <div class="card-b">
                        {move || {
                            let f = feed.get();
                            if f.is_empty() {
                                return view! { <div class="muted">"Nothing has happened on this node yet."</div> }.into_view();
                            }
                            view! { <ul class="feed">{f.into_iter().map(|(t, tone, text)| view! {
                                <li><time>{clock::time(t)}</time><span class=match tone { "bad" => "crit-t", "run" => "acc-t", _ => "" }>{text}</span></li>
                            }).collect_view()}</ul> }.into_view()
                        }}
                    </div>
                </section>
                <section class="card c-store" data-testid="card-storage">
                    <div class="card-h">"Storage"<a class="sub grow" style="text-align:right" href=links::storage() rel=links::rel(links::storage())>"Details →"</a></div>
                    <div class="card-b">
                        {move || match live.pools.get() {
                            None => view! { <div class="muted">"Loading…"</div> }.into_view(),
                            Some(_) if pools_sorted.with(|p| p.is_empty()) => view! { <div class="muted">"No storage pool is set up on this node."</div> }.into_view(),
                            Some(_) => pools_sorted.get().into_iter().take(6).map(|p| {
                                let pc = fmt::share(p.used_bytes, p.total_bytes);
                                let tone = if pc >= 95.0 { "crit" } else if pc >= 85.0 { "warn" } else { "" };
                                let free = fmt::bytes(p.total_bytes.saturating_sub(p.used_bytes));
                                view! {
                                    <a href=links::storage() rel=links::rel(links::storage()) class="topl pool" data-testid="pool-row">
                                        <span class="trunc"><b>{p.name.clone()}</b></span>
                                        <Bar pct=pc tone=tone/>
                                        <span class="v nowrap">{format!("{pc:.0} % · {free} free")}</span>
                                    </a>
                                }
                            }).collect_view(),
                        }}
                    </div>
                </section>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{ActiveAlert, StoragePoolInfo};
    use crate::ui2::live::Kind;

    fn guest(name: &str, state: GState, cpu: Option<f64>, mem: Option<u64>, cpus: u32) -> Guest {
        Guest {
            id: name.into(),
            name: name.into(),
            kind: Kind::Vm,
            state,
            cpus,
            mem_mb: 1024,
            cpu_cores_pct: cpu,
            mem_used_mb: mem,
            failed: None,
        }
    }

    fn pool(name: &str, used: u64, total: u64) -> StoragePoolInfo {
        StoragePoolInfo {
            id: name.into(),
            name: name.into(),
            pool_type: "dir".into(),
            total_bytes: total,
            used_bytes: used,
            available_bytes: total - used,
            status: "online".into(),
            path: None,
            backing: None,
        }
    }

    #[test]
    fn top_users_are_ordered_by_the_number_they_show() {
        let g = vec![
            guest("a", GState::Running, Some(50.0), Some(100), 2),
            guest("b", GState::Running, Some(10.0), Some(900), 4),
            guest("c", GState::Stopped, Some(99.0), Some(5000), 1),
            guest("d", GState::Running, None, None, 1),
        ];
        let cpu = top_users(&g, true, Some(8));
        assert_eq!(
            cpu.iter().map(|x| x.0.name.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert!(
            (cpu[0].1 - 12.5).abs() < 1e-9,
            "50 % of 2 vCPUs on an 8 core host is 12.5 % of the host"
        );
        let mem = top_users(&g, false, Some(8));
        assert_eq!(
            mem.iter().map(|x| x.0.name.as_str()).collect::<Vec<_>>(),
            ["b", "a"]
        );
        assert!(
            top_users(&g, true, None).is_empty(),
            "no core count, no invented share"
        );
    }

    #[test]
    fn issues_say_what_is_wrong_and_nothing_else() {
        let mut bad = guest("mail-relay", GState::Failed, None, None, 1);
        bad.failed = Some("disk image fast/vm-109-disk-0 is missing.".into());
        let alert = ActiveAlert {
            id: "1".into(),
            rule_id: "r".into(),
            rule_name: "CPU high".into(),
            severity: "warning".into(),
            status: "firing".into(),
            message: "92 % for 5 minutes".into(),
            target: "node".into(),
            metric_value: 92.0,
            threshold: 90.0,
            fired_at: 1,
            resolved_at: None,
            acknowledged_at: None,
            acknowledged_by: None,
        };
        let mut resolved = alert.clone();
        resolved.status = "resolved".into();
        let i = issues(
            &[bad, guest("ok", GState::Running, None, None, 1)],
            &[alert, resolved],
            &[pool("tank", 50, 100), pool("backup-nas", 96, 100)],
            None,
        );
        assert_eq!(i.len(), 3);
        assert!(i[0].crit && i[0].title == "mail-relay did not start");
        assert!(i[0].detail.contains("is missing") && !i[0].detail.ends_with('.'));
        assert!(i
            .iter()
            .any(|x| x.title == "backup-nas is 96 % full" && x.crit));
        assert!(i.iter().any(|x| x.title == "CPU high" && !x.crit));
        assert!(
            issues(&[], &[], &[pool("tank", 84, 100)], None).is_empty(),
            "84 % is not a problem"
        );
    }

    #[test]
    fn the_62_gib_zfs_case_is_not_short() {
        // 62 GiB host, 57 GiB "used" by the old formula, 12.2 GiB of it freeable cache
        let s = horcrux_common::memory::split(horcrux_common::memory::MemInput {
            total_mb: 63_488,
            available_mb: 6_000,
            free_mb: Some(2_000),
            arc_size_mb: Some(12_493),
            arc_min_mb: 0,
            page_cache_mb: Some(0),
            guests_mb: 40_000,
            refused: false,
        });
        assert!(issues(&[], &[], &[], Some(&s)).is_empty(), "{s:?}");
    }
}

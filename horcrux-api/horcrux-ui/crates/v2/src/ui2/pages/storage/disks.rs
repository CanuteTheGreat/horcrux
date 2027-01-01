//! Storage > Disks & health (`/storage/disks`, `/storage/smart`): every physical disk with what the node knows of its
//! health, SMART alerts to acknowledge, self-tests to run, and monitoring on or off per disk. Only what the API returns is
//! drawn: no wear figure and no forecast (the node reports none).

use super::super::super::components::{
    Banner, Bar, Btn, Col, DataTable, EmptyState, ErrorState, Skeleton, SortState, StatusChip,
    Toggle,
};
use super::super::super::ui::use_ui;
use super::super::super::{clock, fmt};
use super::common::{err_text, FormError, Modal, StorageHead};
use crate::api::{self, DiskInfo, PartitionInfo, SmartAlert, SmartDiskInfo};
use leptos::*;
use leptos_router::use_query_map;
use std::cmp::Ordering;
use std::rc::Rc;

/// A disk as the page shows it: the disk list joined with its SMART record (when the node has one).
#[derive(Clone)]
pub struct DiskRow {
    pub disk: DiskInfo,
    pub smart: Option<SmartDiskInfo>,
}

/// (chip state, word, ordering weight) for a SMART status word.
pub fn health_of(word: &str) -> (&'static str, &'static str, u8) {
    match word.to_ascii_lowercase().as_str() {
        "healthy" | "passed" | "ok" => ("ok", "Healthy", 0),
        "warning" => ("warn", "Warning", 2),
        "critical" | "failed" => ("failed", "Critical", 3),
        _ => ("stopped", "Not reported", 1),
    }
}

impl DiskRow {
    fn status_word(&self) -> String {
        match &self.smart {
            Some(s) => s.smart_status.as_str().to_string(),
            None => self.disk.smart_status.clone(),
        }
    }
    fn health(&self) -> (&'static str, &'static str, u8) {
        health_of(&self.status_word())
    }
    fn temp(&self) -> Option<u32> {
        self.smart
            .as_ref()
            .and_then(|s| s.temperature)
            .or(self.disk.temperature)
    }
    fn hours(&self) -> Option<u64> {
        self.smart.as_ref().and_then(|s| s.power_on_hours)
    }
}

/// "10 512 h (438 days)".
pub fn hours_text(h: u64) -> String {
    let n = h.to_string();
    let mut s = String::new();
    for (i, c) in n.chars().enumerate() {
        if i > 0 && (n.len() - i).is_multiple_of(3) {
            s.push('\u{202f}');
        }
        s.push(c);
    }
    if h >= 48 {
        format!("{s} h ({} days)", h / 24)
    } else {
        format!("{s} h")
    }
}

fn by_name(a: &DiskRow, b: &DiskRow) -> Ordering {
    a.disk.name.cmp(&b.disk.name)
}
fn by_size(a: &DiskRow, b: &DiskRow) -> Ordering {
    a.disk.size_bytes.cmp(&b.disk.size_bytes)
}
fn by_health(a: &DiskRow, b: &DiskRow) -> Ordering {
    a.health().2.cmp(&b.health().2)
}
fn by_temp(a: &DiskRow, b: &DiskRow) -> Ordering {
    a.temp().cmp(&b.temp())
}
fn by_hours(a: &DiskRow, b: &DiskRow) -> Ordering {
    a.hours().cmp(&b.hours())
}

const TESTS: [(&str, &str, &str); 3] = [
    (
        "short",
        "Short test",
        "A quick check of the disk's electronics and a little surface; about 2 minutes.",
    ),
    (
        "long",
        "Long test",
        "Reads the whole surface; 1 to 2 hours, depending on size.",
    ),
    (
        "conveyance",
        "Transport test",
        "Looks for damage from shipping; about 5 minutes.",
    ),
];

#[component]
pub fn DisksPage() -> impl IntoView {
    let ui = use_ui();
    let tick = create_rw_signal(0u32);
    // refresh every 30 s while the page is open (a running self-test ends by itself)
    let alive = store_value(true);
    on_cleanup(move || alive.set_value(false));
    spawn_local(async move {
        while alive.try_get_value() == Some(true) {
            gloo_timers::future::TimeoutFuture::new(30_000).await;
            if alive.try_get_value() == Some(true) {
                tick.update(|t| *t += 1);
            }
        }
    });
    let disks = create_local_resource(move || tick.get(), |_| async { api::get_disk_list().await });
    let smart = create_local_resource(
        move || tick.get(),
        |_| async { api::get_smart_disk_info().await },
    );
    let alerts = create_local_resource(
        move || tick.get(),
        |_| async { api::get_smart_alerts().await },
    );
    let q = use_query_map();
    let want = Memo::new(move |_| q.with(|m| m.get("disk").cloned()));
    let sort: RwSignal<SortState> = create_rw_signal(("health", false));
    let testing = create_rw_signal(None::<DiskRow>);

    let rows = Signal::derive(move || -> Vec<DiskRow> {
        let s = smart.get().and_then(|r| r.ok()).unwrap_or_default();
        disks
            .get()
            .and_then(|r| r.ok())
            .unwrap_or_default()
            .into_iter()
            .map(|d| DiskRow {
                smart: s.iter().find(|x| x.id == d.id || x.name == d.name).cloned(),
                disk: d,
            })
            .collect()
    });
    let chosen = Signal::derive(move || {
        let r = rows.get();
        want.get()
            .and_then(|w| {
                r.iter()
                    .find(|x| x.disk.id == w || x.disk.name == w)
                    .cloned()
            })
            .or_else(|| r.first().cloned())
    });
    let open_alerts = Signal::derive(move || -> Vec<SmartAlert> {
        alerts
            .get()
            .and_then(|r| r.ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|a| !a.acknowledged)
            .collect()
    });
    let sub = Signal::derive(move || {
        let r = rows.get();
        if r.is_empty() {
            return String::new();
        }
        let bad = r.iter().filter(|x| x.health().2 >= 2).count();
        let total: u64 = r.iter().map(|x| x.disk.size_bytes).sum();
        format!(
            "{} · {} · {}",
            fmt::plural(r.len(), "disk"),
            fmt::bytes(total),
            if bad == 0 {
                "none need attention".to_string()
            } else {
                format!("{bad} need attention")
            }
        )
    });

    let ack = move |id: String| {
        spawn_local(async move {
            match api::acknowledge_smart_alert(&id).await {
                Ok(_) => ui.ok("Alert acknowledged"),
                Err(e) => ui.bad(err_text(&e)),
            }
            tick.update(|t| *t += 1);
        });
    };

    let cols = move || -> Vec<Col<DiskRow>> {
        vec![
        Col::new("name", "Disk", |r: &DiskRow| {
            let href = format!("/storage/disks?disk={}", urlencoding::encode(&r.disk.id));
            view! { <a class="nm" href=href data-testid="disk-row"><b>{r.disk.name.clone()}</b></a><div class="faint">{r.disk.model.clone()}</div> }.into_view()
        })
        .sort(by_name),
        Col::new("kind", "Kind", |r: &DiskRow| {
            view! { <span class="muted">{format!("{} · {}", r.disk.disk_type.to_uppercase(), r.disk.interface)}</span> }.into_view()
        })
        .hide_phone(),
        Col::new("size", "Size", |r: &DiskRow| view! { <span data-testid="disk-size">{fmt::bytes(r.disk.size_bytes)}</span> }.into_view())
            .sort(by_size)
            .right(),
        Col::new("health", "Health", |r: &DiskRow| {
            let (s, w, _) = r.health();
            view! { <StatusChip state=s label=w/> }.into_view()
        })
        .sort(by_health),
        Col::new("temp", "Temperature", |r: &DiskRow| match r.temp() {
            Some(t) => view! { <span data-testid="disk-temp">{format!("{t} °C")}</span> }.into_view(),
            None => view! { <span class="faint">"—"</span> }.into_view(),
        })
        .sort(by_temp)
        .right()
        .hide_phone(),
        Col::new("hours", "Powered on", |r: &DiskRow| match r.hours() {
            Some(h) => view! { <span>{hours_text(h)}</span> }.into_view(),
            None => view! { <span class="faint">"—"</span> }.into_view(),
        })
        .sort(by_hours)
        .right()
        .hide_phone(),
    ]
    };
    let actions: Rc<dyn Fn(&DiskRow) -> View> = Rc::new(move |r: &DiskRow| {
        let t = r.clone();
        let can = r.smart.as_ref().is_some_and(|s| s.smart_enabled);
        view! {
            <button class="btn sm ghost" type="button" disabled=!can data-testid="disk-test"
                title=if can { "" } else { "Turn monitoring on for this disk first" }
                on:click=move |_| testing.set(Some(t.clone()))>"Run test"</button>
        }
        .into_view()
    });

    view! {
        <div class="page" data-testid="disks-page">
            <StorageHead sub=sub/>
            {move || {
                let a = open_alerts.get();
                (!a.is_empty()).then(|| view! {
                    <section class="card" data-testid="smart-alerts" style="margin-bottom:12px">
                        <div class="card-h">"Needs attention"<span class="sub">{fmt::plural(a.len(), "alert")}</span></div>
                        <div class="card-b">
                            {a.into_iter().map(|x| {
                                let id = x.id.clone();
                                let crit = x.severity.to_ascii_lowercase().starts_with("crit");
                                view! {
                                    <div class=format!("issue {}", if crit { "crit" } else { "warn" }) data-testid="smart-alert">
                                        <div class="grow"><b>{format!("{}: {}", x.disk_name, x.message)}</b>
                                            <div class="muted">{format!("{}{}", x.alert_type, clock::parse_iso(&x.created_at).map(|t| format!(" · {}", clock::date_time(t))).unwrap_or_default())}</div></div>
                                        <a class="btn sm" href=format!("/storage/disks?disk={}", urlencoding::encode(&x.disk_id))>"Look at the disk"</a>
                                        <button class="btn sm" type="button" data-testid="smart-ack" on:click=move |_| ack(id.clone())>"Acknowledge"</button>
                                    </div>
                                }
                            }).collect_view()}
                        </div>
                    </section>
                })
            }}
            {move || match (disks.get(), smart.get()) {
                (None, _) => view! { <Skeleton lines=5/> }.into_view(),
                (Some(Err(e)), _) => view! {
                    <ErrorState title="Disks could not be read" what=err_text(&e)
                        next="Try again. If it keeps failing, check that the node can list its block devices.">
                        <Btn kind="pri" on_click=Callback::new(move |_| tick.update(|t| *t += 1))>"Try again"</Btn>
                    </ErrorState>
                }.into_view(),
                (Some(Ok(l)), _) if l.is_empty() => view! {
                    <EmptyState icon="disk" title="No disks reported" text="The node lists no physical disks. A virtual machine host without direct disks answers like this."/>
                }.into_view(),
                (Some(Ok(_)), s) => view! {
                    {matches!(s, Some(Err(_))).then(|| {
                        let msg = match s { Some(Err(e)) => err_text(&e), _ => String::new() };
                        view! { <Banner kind="info"><b>"SMART health is not available on this node. "</b>{msg}" The disks below are listed without it."</Banner> }
                    })}
                    <div class="card">
                        <DataTable rows=rows cols=cols() key=|r: &DiskRow| r.disk.id.clone() sort=sort actions=actions.clone() testid="disks-table" label="Disks"/>
                    </div>
                    {move || chosen.get().map(|r| view! { <DiskDetail row=r tick=tick/> })}
                }.into_view(),
            }}
            {move || testing.get().map(|r| view! { <RunTest row=r on_close=Callback::new(move |_| testing.set(None)) done=Callback::new(move |_| { testing.set(None); tick.update(|t| *t += 1) })/> })}
        </div>
    }
}

#[component]
fn DiskDetail(row: DiskRow, tick: RwSignal<u32>) -> impl IntoView {
    let ui = use_ui();
    let d = row.disk.clone();
    let (state, word, _) = row.health();
    let used = fmt::share(d.used_bytes, d.size_bytes);
    let monitored = create_rw_signal(row.smart.as_ref().is_some_and(|s| s.smart_enabled));
    let has_smart = row.smart.is_some();
    let id = d.id.clone();
    // flipping the switch calls the node; the page then shows what the node says
    create_effect(move |prev: Option<bool>| {
        let now = monitored.get();
        if let Some(p) = prev {
            if p != now {
                let id = id.clone();
                spawn_local(async move {
                    let r = if now {
                        api::enable_smart_monitoring(&id).await
                    } else {
                        api::disable_smart_monitoring(&id).await
                    };
                    match r {
                        Ok(_) => ui.ok(if now {
                            "Health monitoring is on for this disk"
                        } else {
                            "Health monitoring is off for this disk"
                        }),
                        Err(e) => {
                            ui.bad(err_text(&e));
                            monitored.set(p);
                        }
                    }
                    tick.update(|t| *t += 1);
                });
            }
        }
        now
    });
    let parts = d.partitions.clone();
    let smart = row.smart.clone();
    view! {
        <div class="cols" style="margin-top:14px;grid-template-columns:minmax(0,520px) minmax(0,1fr)" data-testid="disk-detail">
            <section class="card">
                <div class="card-h"><b data-testid="disk-detail-name">{d.name.clone()}</b><StatusChip state=state label=word/></div>
                <div class="card-b">
                    <div class="kv">
                        <div class="k">"Model"</div><div>{d.model.clone()}</div>
                        <div class="k">"Serial"</div><div class="mono">{d.serial.clone()}</div>
                        {smart.as_ref().filter(|s| !s.firmware.trim().is_empty()).map(|s| view! { <div class="k">"Firmware"</div><div class="mono">{s.firmware.clone()}</div> })}
                        <div class="k">"Device"</div><div class="mono">{d.path.clone()}</div>
                        <div class="k">"Kind"</div><div>{format!("{} · {}", d.disk_type.to_uppercase(), d.interface)}</div>
                        <div class="k">"Size"</div><div>{fmt::bytes(d.size_bytes)}</div>
                        <div class="k">"Used"</div><div class="row" style="gap:8px;flex:1"><Bar pct=used label=format!("{used:.0} % used") style="flex:1"/><span>{format!("{} ({used:.0} %)", fmt::bytes(d.used_bytes))}</span></div>
                        {smart.as_ref().and_then(|s| s.power_cycle_count).map(|c| view! { <div class="k">"Power cycles"</div><div>{c}</div> })}
                        {smart.as_ref().filter(|s| health_of(s.smart_status.as_str()).2 != 1).map(|s| view! { <div class="k">"Health score"</div><div data-testid="disk-score">{format!("{} of 100", s.health_score)}</div> })}
                        {smart.as_ref().and_then(|s| s.last_test.clone()).map(|t| view! {
                            <div class="k">"Last test"</div>
                            <div data-testid="disk-last-test">{format!("{} · {}{}", t.test_type, t.status,
                                clock::parse_iso(&t.started_at).map(|x| format!(" · {}", clock::date_time(x))).unwrap_or_default())}
                                {(t.error_count > 0).then(|| format!(" · {} errors", t.error_count))}</div>
                        })}
                        <div class="k">"Health monitoring"</div>
                        <div class="row"><Toggle on=monitored label="Health monitoring" disabled=!has_smart/>
                            <span class="muted">{if has_smart { "The node reads this disk's SMART data" } else { "The node has no SMART record for this disk" }}</span></div>
                    </div>
                </div>
            </section>
            <div class="col">
                <section class="card">
                    <div class="card-h">"Partitions"<span class="sub">{parts.len()}</span></div>
                    <div class="card-b">
                        {if parts.is_empty() { view! { <p class="muted">"No partitions: the disk is empty or used whole."</p> }.into_view() } else { view! { <PartitionTable parts=parts/> }.into_view() }}
                    </div>
                </section>
                {smart.map(|s| view! { <Attributes attrs=s.attributes/> })}
            </div>
        </div>
    }
}

#[component]
fn PartitionTable(parts: Vec<PartitionInfo>) -> impl IntoView {
    view! {
        <div class="tw"><table class="tbl cards" data-testid="partitions">
            <thead><tr><th>"Partition"</th><th>"Filesystem"</th><th class="right">"Size"</th><th class="hp">"Mounted at"</th></tr></thead>
            <tbody>{parts.into_iter().map(|p| view! {
                <tr><td><b>{p.name.clone()}</b>{p.label.clone().filter(|l| !l.is_empty()).map(|l| view! { <span class="faint">{format!(" · {l}")}</span> })}</td>
                    <td>{if p.filesystem.is_empty() { "none".to_string() } else { p.filesystem.clone() }}</td>
                    <td class="right">{fmt::bytes(p.size_bytes)}</td>
                    <td class="hp mono">{p.mount_point.clone().unwrap_or_else(|| "—".into())}</td></tr>
            }).collect_view()}</tbody>
        </table></div>
    }
}

#[component]
fn Attributes(attrs: Vec<api::SmartAttribute>) -> impl IntoView {
    view! {
        <section class="card">
            <div class="card-h">"SMART attributes"<span class="sub">{attrs.len()}</span></div>
            <div class="card-b">
                {if attrs.is_empty() { view! { <p class="muted">"The disk reports no attributes."</p> }.into_view() } else { view! {
                    <div class="tw"><table class="tbl" data-testid="smart-attrs">
                        <thead><tr><th>"Attribute"</th><th class="right">"Value"</th><th class="right">"Worst"</th><th class="right">"Threshold"</th><th class="right">"Raw"</th><th>"Status"</th></tr></thead>
                        <tbody>{attrs.into_iter().map(|a| {
                            let (s, w, _) = health_of(&a.status);
                            view! { <tr title=a.description.clone()>
                                <td>{a.name.replace('_', " ")}<span class="faint">{format!(" · {}", a.id)}</span></td>
                                <td class="right">{a.value}</td><td class="right">{a.worst}</td><td class="right">{a.threshold}</td>
                                <td class="right mono">{a.raw_value.clone()}</td>
                                <td><StatusChip state=s label=w/></td></tr> }
                        }).collect_view()}</tbody>
                    </table></div> }.into_view() }}
            </div>
        </section>
    }
}

#[component]
fn RunTest(row: DiskRow, on_close: Callback<()>, done: Callback<()>) -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let kind = create_rw_signal("short".to_string());
    let err = create_rw_signal(None::<String>);
    let busy = create_rw_signal(false);
    let (id, name) = (row.disk.id.clone(), row.disk.name.clone());
    let n2 = name.clone();
    let start = move |_| {
        let (id, k, name) = (id.clone(), kind.get_untracked(), n2.clone());
        busy.set(true);
        spawn_local(async move {
            match api::start_smart_test(&id, &k).await {
                Ok(_) => {
                    ui.ok(format!("{k} test started on {name}. It runs in the background; the result shows under Last test."));
                    if mounted.try_get_value().is_some() {
                        done.call(())
                    };
                }
                Err(e) => err.set(Some(err_text(&e))),
            }
            busy.set(false);
        });
    };
    view! {
        <Modal title=format!("Test {name}") on_close=on_close testid="smart-test-dialog">
            <p class="muted">"The test runs on the disk itself while it stays in use; guests keep working, a little slower on a busy disk."</p>
            <FormError error=err/>
            <div class="col" style="margin-top:10px" role="radiogroup" aria-label="Kind of test">
                {TESTS.iter().map(|t| {
                    let v = t.0;
                    view! {
                        <div class="opt" class:on=move || kind.get() == v role="radio" tabindex="0" aria-checked=move || (kind.get() == v).to_string()
                            data-testid=format!("smart-test-{v}")
                            on:click=move |_| kind.set(v.to_string())
                            on:keydown=move |e| if e.key() == "Enter" || e.key() == " " { e.prevent_default(); kind.set(v.to_string()); }>
                            <div><b>{t.1}</b><span>{t.2}</span></div>
                        </div>
                    }
                }).collect_view()}
            </div>
            <div class="ft">
                <button class="btn" type="button" on:click=move |_| on_close.call(())>"Cancel"</button>
                <button class="btn pri" type="button" data-testid="smart-test-start" disabled=move || busy.get() on:click=start.clone()>"Start test"</button>
            </div>
        </Modal>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::SmartStatus;

    #[test]
    fn health_words_order_the_worst_last() {
        assert_eq!(health_of("healthy").1, "Healthy");
        assert_eq!(health_of("PASSED").2, 0);
        assert!(health_of("critical").2 > health_of("warning").2);
        assert!(health_of("warning").2 > health_of("unknown").2);
        assert_eq!(health_of("").1, "Not reported");
    }

    #[test]
    fn power_on_time_reads_plainly() {
        assert_eq!(hours_text(12), "12 h");
        assert_eq!(hours_text(10512), "10\u{202f}512 h (438 days)");
        assert_eq!(SmartStatus::Healthy.as_str(), "healthy");
    }
}

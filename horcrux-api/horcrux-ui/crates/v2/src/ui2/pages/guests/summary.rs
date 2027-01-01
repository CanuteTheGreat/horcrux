//! Summary tab: what the guest is doing now (from the live store), its stored history, what it is made of (from its
//! configuration), why it stopped when it did, and its tags.

use super::super::super::components::{Banner, Bar, Card, Chart, Seg, Series, Unit};
use super::super::super::history::{self, Range};
use super::super::super::live::use_live;
use super::super::super::ui::use_ui;
use super::super::super::{clock, fmt};
use super::common::*;
use crate::api;
use horcrux_common::VmConfig;
use leptos::*;

#[component]
pub fn Summary(id: String) -> impl IntoView {
    let live = use_live();
    let ui = use_ui();
    let range = create_rw_signal("24h");
    let tick = create_rw_signal(0u32);
    let alive = store_value(true);
    on_cleanup(move || alive.set_value(false));
    spawn_local(async move {
        while alive.try_get_value().unwrap_or(false) {
            gloo_timers::future::TimeoutFuture::new(60_000).await;
            if alive.try_get_value().unwrap_or(false) {
                tick.try_update(|t| *t += 1);
            }
        }
    });
    let gid = store_value(id.clone());
    let guest = use_guest(move || gid.get_value());
    let cfg = create_local_resource(
        move || live.kick.get(),
        move |_| async move { api::get_vm(&gid.try_get_value()?).await.ok() },
    );
    let last_exit = create_local_resource(
        move || guest.get().map(|g| g.state),
        move |_| async move {
            api::get_vm_last_exit(&gid.try_get_value()?)
                .await
                .ok()
                .and_then(|r| r.last_exit)
        },
    );
    let keys = move || {
        let i = gid.get_value();
        vec![
            format!("vm.{i}.cpu.usage"),
            format!("vm.{i}.mem.usage"),
            format!("vm.{i}.net.rx"),
            format!("vm.{i}.net.tx"),
            format!("vm.{i}.disk.read"),
            format!("vm.{i}.disk.write"),
        ]
    };
    let hist = create_local_resource(
        move || (range.get(), tick.get()),
        move |(r, _)| async move {
            let k = keys();
            let refs: Vec<&str> = k.iter().map(|s| s.as_str()).collect();
            history::fetch(&refs, Range::from_key(r), clock::now())
                .await
                .ok()
        },
    );
    let pick = move |idx: &'static [usize],
                     names: &'static [&'static str],
                     colors: &'static [&'static str]| {
        Signal::derive(move || {
            hist.get()
                .flatten()
                .map(|h| {
                    idx.iter()
                        .enumerate()
                        .map(|(n, i)| Series {
                            name: names[n].to_string(),
                            color: colors[n],
                            points: h.series.get(*i).cloned().unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default()
        })
    };
    let times = Signal::derive(move || hist.get().flatten().map(|h| h.times).unwrap_or_default());
    let cpu = pick(&[0], &["CPU"], &["var(--s1)"]);
    let mem = pick(&[1], &["Memory"], &["var(--s2)"]);
    let net = pick(&[2, 3], &["Received", "Sent"], &["var(--s1)", "var(--s2)"]);
    let dsk = pick(&[4, 5], &["Read", "Written"], &["var(--s1)", "var(--s2)"]);
    let empty =
        "No history stored yet for this guest. It is recorded every minute while the guest runs.";

    let tags_text = create_rw_signal(String::new());
    let tag_state = create_rw_signal("");
    let tag_load = move || {
        let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
        spawn_local(async move {
            if let Ok(r) = api::search_resources(&id_now.clone(), "vm", "", "").await {
                if let Some(me) = r.into_iter().find(|x| x.id == id_now.clone()) {
                    tags_text.put(me.tags.join(", "));
                }
            }
        });
    };
    tag_load();
    let save_tags = Callback::new(move |v: String| {
        let tags: Vec<String> = v
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .collect();
        let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
        spawn_local(async move {
            match api::put_guest_tags("vm", &id_now.clone(), &tags).await {
                Ok(t) => {
                    tags_text.put(t.join(", "));
                    ui.ok("Tags saved");
                }
                Err(e) => ui.bad(format!("Tags not saved: {}", err_text(&e))),
            }
        });
    });

    view! {
        <div class="grid cols" style="grid-template-columns:minmax(0,1fr)">
            {move || last_exit.get().flatten().filter(|_| guest.get().is_some_and(|g| !is_up(&g))).map(|e| view! {
                <Banner kind="warn">
                    <b>"It stopped by itself. "</b>{e.reason.clone()}
                    <span class="muted">{format!(" ({})", clock::date_time(clock::parse_iso(&e.at).unwrap_or(0)))}</span>
                    {(!e.lines.is_empty()).then(|| view! { <pre class="mono small trunc" style="white-space:pre-wrap">{e.lines.join("\n")}</pre> })}
                </Banner>
            })}
            <div class="grid g3" data-testid="summary-cards">
                <Card title="Now" icon="cpu">
                    {move || guest.get().map(|g| {
                        let cpu_p = g.cpu_cores_pct;
                        let mp = mem_pct(&g);
                        view! {
                            <div class="kv">
                                <div class="k">"State"</div><div data-testid="sum-state">{state_chip(&g)}</div>
                            </div>
                            <div data-testid="sum-cpu" style="margin-top:12px">
                                <div class="row" style="justify-content:space-between"><span class="muted">"Processor"</span>
                                    {match cpu_p {
                                        Some(p) => view! { <span style="white-space:nowrap"><b class="mono">{format!("{:.0} %", p)}</b>" "<span class="muted">{format!("of {}", fmt::plural(g.cpus as usize, "vCPU"))}</span></span> }.into_view(),
                                        None => view! { <span class="muted">{format!("{} · measured while it runs", fmt::plural(g.cpus as usize, "vCPU"))}</span> }.into_view(),
                                    }}
                                </div>
                                {cpu_p.map(|p| view! { <Bar pct=p tone=tone(p) style="width:100%" label=format!("CPU {:.0} %", p)/> })}
                            </div>
                            <div data-testid="sum-mem" style="margin-top:12px">
                                <div class="row" style="justify-content:space-between"><span class="muted">"Memory"</span>
                                    <b class="mono" style="white-space:nowrap">{mem_text(&g)}</b></div>
                                {mp.map(|p| view! { <Bar pct=p tone=tone(p) style="width:100%" label=format!("Memory {:.0} %", p)/> })}
                            </div>
                        }
                    })}
                </Card>
                <Card title="Made of" icon="server" right=frag(move || { let h = format!("/vms/{}/hardware", gid.get_value()); view! { <a class="btn sm ghost" href=h data-testid="sum-edit-hw">"Edit hardware"</a> }.into_view() })>
                    {move || match cfg.get() {
                        None => view! { <span class="muted">"Loading…"</span> }.into_view(),
                        Some(None) => view! { <span class="muted">"The configuration could not be read."</span> }.into_view(),
                        Some(Some(c)) => made_of(&c),
                    }}
                </Card>
                <Card title="Tags" icon="tgl">
                    <div class="row">{move || tags_text.get().trim().is_empty().then(|| view! { <span class="muted">"No tags yet"</span> })}<crate::ui2::components::InlineEdit value=Signal::derive(move || tags_text.get()) state=tag_state on_commit=save_tags label="tags" testid="sum-tags" />
                        <span class="muted small">"Comma separated. Tags are searched in the list."</span></div>
                </Card>
            </div>
            <Card title="History" icon="cpu" right=frag(move || view! { <Seg options=vec![("1h", "1h"), ("24h", "24h"), ("7d", "7d")] value=range/> }.into_view())>
                <div class="grid g2">
                    <div><div class="muted small">"Processor, percent of its own vCPUs"</div>
                        <Chart series=cpu times=times unit=Unit::Percent max=Some(100.0) label="Guest processor use over time" empty=empty/></div>
                    <div><div class="muted small">"Memory, percent of what it is given"</div>
                        <Chart series=mem times=times unit=Unit::Percent max=Some(100.0) label="Guest memory use over time" empty=empty/></div>
                    <div><div class="muted small">"Network, bytes per second"</div>
                        <Chart series=net times=times unit=Unit::Rate label="Guest network traffic over time" empty=empty/></div>
                    <div><div class="muted small">"Disks, bytes per second"</div>
                        <Chart series=dsk times=times unit=Unit::Rate label="Guest disk traffic over time" empty=empty/></div>
                </div>
            </Card>
        </div>
    }
}

fn made_of(c: &VmConfig) -> View {
    let disks = c
        .disks
        .iter()
        .map(|d| format!("{} GB {}", d.size_gb, d.disk_type))
        .collect::<Vec<_>>()
        .join(" · ");
    let nets = c
        .hardware
        .nets
        .iter()
        .map(|n| {
            format!(
                "{} on {}",
                n.model.qemu_device().replace("-pci", ""),
                n.bridge
            )
        })
        .collect::<Vec<_>>()
        .join(" · ");
    view! {
        <div class="kv" data-testid="sum-config">
            <div class="k">"Processors"</div><div>{fmt::plural(c.cpus as usize, "vCPU")}</div>
            <div class="k">"Memory"</div><div>{size(c.memory)}</div>
            <div class="k">"Disks"</div><div>{if disks.is_empty() { "none".to_string() } else { disks }}</div>
            <div class="k">"Network"</div><div>{if nets.is_empty() { "none".to_string() } else { nets }}</div>
            <div class="k">"CD-ROM"</div><div class="trunc">{c.hardware.cdrom.clone().unwrap_or_else(|| "empty".into())}</div>
        </div>
    }
    .into_view()
}

//! `/ui2/components`: every shared component in every state, in the real UI, dark and light. Lanes copy from here, and the
//! screenshot tests walk it. Nothing here is fetched: states are fixed so the page looks the same on every node.

use super::super::super::components::*;
use super::super::super::icons::Icon;
use super::super::super::ui::{use_ui, DialogSpec, MenuEntry, MenuItem};
use super::super::super::{fmt, theme};
use leptos::*;
use std::collections::HashSet;

#[derive(Clone, PartialEq)]
struct Row {
    name: &'static str,
    state: &'static str,
    cpu: f64,
    mem: u64,
}

fn sample() -> Vec<f64> {
    (0..60)
        .map(|i| {
            18.0 + 14.0 * ((i as f64) / 6.0).sin() + if (20..24).contains(&i) { 30.0 } else { 0.0 }
        })
        .collect()
}

#[component]
pub fn Gallery() -> impl IntoView {
    let ui = use_ui();
    let theme_sig = theme::use_theme();
    let range = create_rw_signal("24h");
    let sort: RwSignal<SortState> = create_rw_signal(("name", true));
    let selected = create_rw_signal(HashSet::<String>::new());
    let rows = Signal::derive(|| {
        vec![
            Row {
                name: "web-frontend",
                state: "running",
                cpu: 16.0,
                mem: 4096,
            },
            Row {
                name: "db-primary",
                state: "running",
                cpu: 7.0,
                mem: 8192,
            },
            Row {
                name: "mail-relay",
                state: "failed",
                cpu: 0.0,
                mem: 0,
            },
            Row {
                name: "scratch-ct",
                state: "stopped",
                cpu: 0.0,
                mem: 0,
            },
            Row {
                name: "build-runner",
                state: "paused",
                cpu: 0.0,
                mem: 2048,
            },
        ]
    });
    let cols = vec![
        Col::new("name", "Name", |r: &Row| {
            view! { <a class="nm" href="#">{r.name}</a> }.into_view()
        })
        .sort(|a, b| a.name.cmp(b.name)),
        Col::new("state", "State", |r: &Row| {
            view! { <StatusChip state=r.state label=r.state/> }.into_view()
        })
        .sort(|a, b| a.state.cmp(b.state)),
        Col::new("cpu", "Processor", |r: &Row| {
            view! { <span class="nowrap">{format!("{:.0} %", r.cpu)}</span> }.into_view()
        })
        .sort(|a, b| a.cpu.partial_cmp(&b.cpu).unwrap())
        .right(),
        Col::new("mem", "Memory", |r: &Row| fmt::mib(r.mem).into_view())
            .sort(|a, b| a.mem.cmp(&b.mem))
            .right()
            .hide_phone(),
    ];
    let t_state = create_rw_signal("");
    let items = Signal::derive(move || match t_state.get() {
        "dirty" => vec![
            PendingItem {
                what: "Memory 4 GiB → 8 GiB".into(),
                when: "applies now",
            },
            PendingItem {
                what: "Machine type pc → q35".into(),
                when: "after restart",
            },
        ],
        _ => vec![],
    });
    let seconds = create_rw_signal(90u32);
    let rollback = create_rw_signal(false);
    let toggle_a = create_rw_signal(true);
    let toggle_b = create_rw_signal(false);
    let line = Signal::derive(|| {
        vec![Series {
            name: "Processor".into(),
            color: "var(--s1)",
            points: sample(),
        }]
    });
    let stack_s = Signal::derive(|| {
        vec![
            Series {
                name: "Guests".into(),
                color: "var(--s1)",
                points: vec![30.0; 60],
            },
            Series {
                name: "Programs".into(),
                color: "var(--s2)",
                points: vec![5.0; 60],
            },
            Series {
                name: "Freeable cache".into(),
                color: "var(--s3)",
                points: (0..60).map(|i| 10.0 + (i as f64 / 10.0)).collect(),
            },
        ]
    });
    let times = Signal::derive(|| {
        (0..60)
            .map(|i| 1_700_000_000 + i * 1440)
            .collect::<Vec<i64>>()
    });
    let none_s = Signal::derive(Vec::<Series>::new);
    let none_t = Signal::derive(Vec::<i64>::new);
    let menu = Callback::new(move |_| {
        vec![
            MenuEntry::Label("Guest".into()),
            MenuEntry::Item(MenuItem::new("Start", || {}).icon("play").hint("S")),
            MenuEntry::Item(MenuItem::new("Console", || {}).icon("console")),
            MenuEntry::Sep,
            MenuEntry::Item(MenuItem::new("Delete…", || {}).icon("trash").danger()),
            MenuEntry::Item(MenuItem::new("Not allowed", || {}).disabled(true)),
        ]
    });
    let pending_val = create_rw_signal("8 GiB".to_string());
    let editing_state = Signal::derive(|| "");
    view! {
        <div class="page gallery" data-testid="gallery">
            <PageHead title="Interface components" sub="every shared component in every state".to_string()>
                <button class="btn" type="button" on:click=move |_| theme::toggle(theme_sig)><Icon name="sun" class="sm"/>"Dark / light"</button>
            </PageHead>

            <h2 class="sect">"Buttons"</h2>
            <div class="row wrap">
                <Btn>"Default"</Btn><Btn kind="pri" icon="plus">"Create"</Btn><Btn kind="danger" icon="trash">"Delete"</Btn><Btn kind="ghost">"Ghost"</Btn>
                <Btn sm=true>"Small"</Btn><Btn icon_only=true icon="gear" label="Settings"/><Btn disabled=true>"Disabled"</Btn>
                <MenuButton items=menu icon="dots" label="Menu"/>
            </div>

            <h2 class="sect">"Status, tags, chips"</h2>
            <div class="row wrap">
                <StatusChip state="running" label="Running"/><StatusChip state="stopped" label="Stopped"/><StatusChip state="failed" label="Failed to start"/>
                <StatusChip state="paused" label="Paused"/>
                <IconChip state="ok" icon="check" label="Nothing is short"/><IconChip state="warn" icon="warn" label="76 % full"/><IconChip state="bad" icon="err" label="1 failed"/><IconChip state="info" icon="info" label="Working"/>
                <Tag text="production"/><Tag text="k3s"/>
                <Chip label="All" count=Some(20) on=true on_click=Callback::new(|_| {})/><Chip label="Running" count=Some(15) on=false on_click=Callback::new(|_| {})/>
            </div>

            <h2 class="sect">"Banners"</h2>
            <div class="col">
                <Banner kind="crit"><b>"mail-relay did not start"</b>" — its disk image is missing."</Banner>
                <Banner kind="warn"><b>"backup-nas is 86 % full"</b></Banner>
                <Banner kind="ok"><b>"Backup finished"</b>" for 12 guests."</Banner>
                <Banner kind="info">"A restart is needed for 2 changes to take effect."</Banner>
            </div>

            <h2 class="sect">"Cards, stats, tabs, segmented control"</h2>
            <div class="cards3">
                <Card title="Card" icon="cpu" sub="with a quiet subtitle".to_string()><div class="row"><Stat value="18 %".to_string() label="busy now"/><Stat value="3".to_string() label="failed" tone="crit-t"/></div></Card>
                <Card title="Usage bars"><Bar pct=40.0 label="40 percent"/><div style="height:8px"></div><Bar pct=82.0 tone="warn"/><div style="height:8px"></div><Bar pct=96.0 tone="crit"/></Card>
                <Card title="Stacked bar"><StackBar segments=Signal::derive(|| vec![("Guests".to_string(), 36.0, "var(--s1)", "36 GiB".to_string()), ("Programs".to_string(), 5.0, "var(--s2)", "5 GiB".to_string()), ("Cache".to_string(), 12.0, "var(--s3)", "12 GiB".to_string()), ("Free".to_string(), 9.0, "var(--track)", "9 GiB".to_string())]) aria="Memory split"/></Card>
            </div>
            <div style="height:10px"></div>
            <div class="row wrap"><Seg options=vec![("1h", "1h"), ("24h", "24h"), ("7d", "7d")] value=range/><span class="muted">{move || format!("selected: {}", range.get())}</span></div>
            <div style="height:6px"></div>
            <Tabs tabs=vec![("/ui2/components".to_string(), "Summary".to_string(), None), ("/vms".to_string(), "Hardware".to_string(), None), ("/snapshots".to_string(), "Snapshots".to_string(), Some(3))] active="/ui2/components".to_string()/>

            <h2 class="sect">"Table: sort, select, bulk bar, cards on a phone"</h2>
            <div class="card"><DataTable rows=rows cols=cols key=|r: &Row| r.name.to_string() sort=sort selected=selected label="Example guests" testid="gallery-table"
                actions=std::rc::Rc::new(|r: &Row| view! { <button class="btn sm ghost icon" aria-label=format!("Console of {}", r.name)><Icon name="console" class="sm"/></button> }.into_view())
                bulk=std::rc::Rc::new(|rows: Vec<Row>| view! { <button class="btn sm">{format!("Shut down {}", rows.len())}</button><button class="btn sm danger">"Delete…"</button> }.into_view())/></div>

            <h2 class="sect">"Charts: line, stacked area, spark, empty"</h2>
            <div class="cards3">
                <Card title="Line"><Chart series=line times=times unit=Unit::Percent max=Some(100.0) label="Example line" height=140/></Card>
                <Card title="Stacked area"><Chart series=stack_s times=times unit=Unit::GibFromMib stacked=true label="Example stacked area" height=140/></Card>
                <Card title="No history yet"><Chart series=none_s times=none_t unit=Unit::Percent label="Empty chart" height=140 empty="No history stored yet. The node records it every minute."/></Card>
            </div>
            <div class="row" style="margin-top:8px"><span class="muted">"Spark:"</span><Spark points=Signal::derive(sample)/></div>

            <h2 class="sect">"Inline edit, pending bar, roll-back"</h2>
            <div class="kv" style="max-width:560px">
                <div class="k">"Name"</div><div><InlineEdit value=Signal::derive(|| "web-frontend".to_string()) state=editing_state on_commit=Callback::new(|_| {}) label="Name"/></div>
                <div class="k">"Memory"</div><div><InlineEdit value=pending_val state=Signal::derive(move || if t_state.get() == "dirty" { "dirty" } else { "live" }) on_commit=Callback::new(move |v| { pending_val.set(v); t_state.set("dirty") }) label="Memory"/></div>
                <div class="k">"Machine type"</div><div><InlineEdit value=Signal::derive(|| "q35".to_string()) state=Signal::derive(|| "restart") on_commit=Callback::new(|_| {}) label="Machine type" mono=true/></div>
                <div class="k">"Start at boot"</div><div><Toggle on=toggle_a label="Start at boot"/><Toggle on=toggle_b label="Protection"/></div>
            </div>
            <PendingBar items=items says="Applies now where it can; the rest waits for a restart." on_apply=Callback::new(move |_| { t_state.set(""); ui.ok("Applied: memory now, machine type after the next restart") }) on_discard=Callback::new(move |_| t_state.set(""))/>
            <div class="row wrap" style="margin-top:8px">
                <Btn on_click=Callback::new(move |_| t_state.set("dirty"))>"Show pending bar"</Btn>
                <Btn on_click=Callback::new(move |_| { seconds.set(90); rollback.set(true) })>"Show roll-back dialog"</Btn>
            </div>
            {move || rollback.get().then(|| view! {
                <RollbackDialog title="Keep the new management address?" body="The node now answers on 10.0.0.5. If you cannot reach it there, do nothing: the old address comes back by itself."
                    seconds_left=seconds on_keep=Callback::new(move |_| rollback.set(false)) on_rollback=Callback::new(move |_| rollback.set(false))/>
            })}

            <h2 class="sect">"Dialog, toast, palette, shortcuts"</h2>
            <div class="row wrap">
                <Btn on_click=Callback::new(move |_| ui.confirm(DialogSpec { title: "Delete web-frontend?".into(), body: "Its disks (40 GiB) are deleted with it. This cannot be undone; backups stay.".into(), confirm: "Delete".into(), danger: true, on_confirm: Callback::new(|_| {}) }))>"Danger dialog"</Btn>
                <Btn on_click=Callback::new(move |_| ui.ok("Backup started"))>"Toast: done"</Btn>
                <Btn on_click=Callback::new(move |_| ui.info("Working on it"))>"Toast: info"</Btn>
                <Btn on_click=Callback::new(move |_| ui.bad("db-primary did not start: disk image missing"))>"Toast: error"</Btn>
                <Btn icon="search" on_click=Callback::new(move |_| ui.palette.set(true))>"Palette"</Btn>
                <Btn icon="kbd" on_click=Callback::new(move |_| ui.help.set(true))>"Shortcuts"</Btn>
                <Kbd k="Ctrl K"/><Kbd k="G"/><Kbd k="?"/>
            </div>

            <h2 class="sect">"Empty, error, offline, loading"</h2>
            <div class="cards3">
                <Card title="Empty state"><EmptyState icon="vm" title="No virtual machines yet" text="Create one from an installer image or import one."><Btn kind="pri" icon="plus">"Create"</Btn></EmptyState></Card>
                <Card title="Error state"><ErrorState title="Could not load the disks" what="The node answered with an error." why="The disk service may have stopped." next="Restart it from System, then try again." detail="HTTP 500"><Btn kind="pri">"Try again"</Btn></ErrorState></Card>
                <Card title="Loading"><Skeleton lines=4/></Card>
            </div>
            <div style="height:8px"></div>
            <div class="card" style="overflow:hidden"><StaleBanner since=Signal::derive(|| Some("2:52 pm".to_string())) on_retry=Callback::new(|_| {})/></div>

            <h2 class="sect">"Form fields"</h2>
            <div class="frm" style="max-width:560px">
                <Field label="Name" hint="Letters, digits and dashes."><input class="in" value="web-frontend" aria-label="Name"/></Field>
                <Field label="Memory"><select class="in" aria-label="Memory"><option>"4 GiB"</option><option>"8 GiB"</option></select></Field>
                <Field label="Notes"><textarea class="in" rows="2" aria-label="Notes"></textarea></Field>
            </div>
        </div>
    }
}

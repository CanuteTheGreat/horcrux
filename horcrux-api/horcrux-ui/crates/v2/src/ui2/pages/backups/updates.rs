//! Updates (`/system/packages`, keeps its rail slot): what can be updated, one button to do it, what the node says about a
//! restart, then the rest of the package manager (browse, search, install, remove), the kernel line and the boot
//! environments. Counts come from the package list the node returns; nothing is guessed about severity.

use super::super::super::components::{
    Banner, Btn, Col, DataTable, EmptyState, PageHead, Seg, StatusChip, Tag,
};
use super::super::super::icons::Icon;
use super::super::super::live::{use_live, GState};
use super::super::super::tasks::TStatus;
use super::super::super::ui::{use_ui, DialogSpec};
use super::super::super::{clock, fmt};
use super::common::{cf, LoadError};
use crate::api::{self, platform as p, PackageInfo, RebootRequired};
use leptos::*;
use std::collections::HashSet;
use std::rc::Rc;

fn size_of(p: &PackageInfo) -> String {
    p.size.map(fmt::bytes).unwrap_or_else(|| "—".into())
}

#[derive(Clone, PartialEq)]
struct Running {
    upid: String,
    what: String,
    since: i64,
}

#[component]
pub fn Updates() -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let section = create_rw_signal("updates");
    let pkgs = create_rw_signal(Vec::<PackageInfo>::new());
    let loaded = create_rw_signal(false);
    let load_err = create_rw_signal(None::<String>);
    let reboot = create_rw_signal(RebootRequired::default());
    let running = create_rw_signal(None::<Running>);
    let query = create_rw_signal(String::new());
    let filter = create_rw_signal("all");
    let picked = create_rw_signal(HashSet::<String>::new());
    let sort_u = create_rw_signal(("name", true));
    let sort_a = create_rw_signal(("name", true));
    let gen = horcrux_ui_base::LoadSeq::default();

    let reload = Callback::new(move |_: ()| {
        let mine = gen.start();
        spawn_local(async move {
            let r = api::get_installed_packages().await;
            let rb = api::get_reboot_required().await;
            if !mine.is_current() {
                return;
            }
            match r {
                Ok(l) => {
                    // keep packages found by "search the repositories" that are not in the installed list
                    pkgs.update(|cur| {
                        let extra: Vec<PackageInfo> = cur
                            .iter()
                            .filter(|c| {
                                c.status == "not-installed" && !l.iter().any(|x| x.name == c.name)
                            })
                            .cloned()
                            .collect();
                        *cur = l;
                        cur.extend(extra);
                    });
                    load_err.set(None);
                }
                Err(e) => load_err.set(Some(e.message)),
            }
            if let Ok(rb) = rb {
                reboot.set(rb);
            }
            loaded.set(true);
        });
    });
    create_effect(move |_| reload.call(()));
    // While a package task runs, look at the list again every few seconds and follow the task in the shared task list.
    let h = set_interval_with_handle(
        move || {
            if let Some(r) = running.try_get_untracked().flatten() {
                let t = live
                    .tasks
                    .try_get_untracked()
                    .unwrap_or_default()
                    .into_iter()
                    .find(|t| t.id == r.upid);
                let waited = clock::now() - r.since;
                match t {
                    Some(t) if t.status == TStatus::Running => {}
                    Some(t) => {
                        running.set(None);
                        if t.status == TStatus::Ok {
                            ui.ok(format!("{} finished.", r.what));
                        } else {
                            ui.bad(format!(
                                "{} did not finish: {} Open the task for its log.",
                                r.what,
                                t.error.unwrap_or_default()
                            ));
                        }
                        reload.call(());
                    }
                    None if waited > 20 => {
                        running.set(None);
                        ui.info(format!(
                            "{} is no longer running. The list below shows the result.",
                            r.what
                        ));
                        reload.call(());
                    }
                    None => {}
                }
                reload.call(());
            }
        },
        std::time::Duration::from_secs(4),
    )
    .ok();
    on_cleanup(move || {
        if let Some(h) = h {
            h.clear()
        }
    });

    let started = move |what: String, r: Result<api::TaskRef, api::ApiError>| match r {
        Ok(t) => {
            ui.info(format!("{what} started."));
            running.set(Some(Running {
                upid: t.upid,
                what,
                since: clock::now(),
            }));
            live.refresh();
        }
        Err(e) => ui.bad(format!(
            "{what} did not start: {} Nothing was changed.",
            e.message
        )),
    };
    let check_now = move || {
        spawn_local(async move {
            started(
                "Checking for updates".into(),
                api::update_package_database().await,
            )
        });
    };
    let n_updates = move || pkgs.with(|p| p.iter().filter(|x| x.status == "upgradeable").count());
    let install_all = move || {
        let n = n_updates();
        let running_guests = live
            .guests
            .with(|g| g.iter().filter(|g| g.state == GState::Running).count());
        ui.confirm(DialogSpec {
            title: format!("Install {}?", fmt::plural(n, "update")),
            body: format!(
                "All pending updates are installed in one task; it shows under Tasks. Guests running now: {running_guests}. If the node needs a restart afterwards, this page tells you."
            ),
            confirm: format!("Install {n}"),
            danger: false,
            on_confirm: Callback::new(move |_| {
                spawn_local(async move { started(format!("Installing {}", fmt::plural(n, "update")), api::upgrade_all_packages().await) });
            }),
        });
    };
    let update_one = move |name: String| {
        spawn_local(async move {
            started(
                format!("Updating {name}"),
                api::upgrade_package(&name).await,
            )
        });
    };
    let install_one = move |name: String| {
        spawn_local(async move {
            started(
                format!("Installing {name}"),
                api::install_package(&name).await,
            )
        });
    };
    let remove_one = move |name: String| {
        let n = name.clone();
        ui.confirm(DialogSpec {
            title: format!("Remove {name}?"),
            body: "The package is removed from this node. Packages that need it are not removed; the node refuses if something depends on it.".into(),
            confirm: "Remove".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                let n = n.clone();
                spawn_local(async move { started(format!("Removing {n}"), api::remove_package(&n).await) });
            }),
        });
    };
    let install_picked = move || {
        let names: Vec<String> = picked.get_untracked().into_iter().collect();
        if names.is_empty() {
            return;
        }
        spawn_local(async move {
            let n = names.len();
            started(
                format!("Installing {}", fmt::plural(n, "package")),
                api::bulk_install_packages(names).await,
            );
            picked.set(HashSet::new());
        });
    };
    let search = move || {
        let q = query.get_untracked();
        if q.trim().len() < 2 {
            ui.bad("Type at least 2 letters to search the repositories.");
            return;
        }
        spawn_local(async move {
            match api::search_packages(q.trim()).await {
                Ok(found) => {
                    let n = found.len();
                    pkgs.update(|l| {
                        for f in found {
                            if !l.iter().any(|p| p.name == f.name) {
                                l.push(f)
                            }
                        }
                    });
                    filter.set("all");
                    ui.info(format!("{} in the repositories.", fmt::plural(n, "match")));
                }
                Err(e) => ui.bad(format!("The search failed: {}", e.message)),
            }
        });
    };

    // ---- tables
    let updates_rows = Signal::derive(move || {
        pkgs.get()
            .into_iter()
            .filter(|p| p.status == "upgradeable")
            .collect::<Vec<_>>()
    });
    let all_rows = Signal::derive(move || {
        let q = query.get().to_lowercase();
        let f = filter.get();
        pkgs.get()
            .into_iter()
            .filter(|p| match f {
                "installed" => p.status != "not-installed",
                "upgradeable" => p.status == "upgradeable",
                "available" => p.status == "not-installed",
                _ => true,
            })
            .filter(|p| {
                q.is_empty()
                    || p.name.to_lowercase().contains(&q)
                    || p.description.to_lowercase().contains(&q)
            })
            .collect::<Vec<_>>()
    });
    let upd_actions: Rc<dyn Fn(&PackageInfo) -> View> = Rc::new(move |pk: &PackageInfo| {
        super::common::visible({
            let n = pk.name.clone();
            view! { <Btn sm=true testid="update-one" disabled=Signal::derive(move || running.get().is_some()) on_click=Callback::new(move |_| update_one(n.clone()))>"Update"</Btn> }.into_view()
        })
    });
    let all_actions: Rc<dyn Fn(&PackageInfo) -> View> = Rc::new(move |pk: &PackageInfo| {
        super::common::visible({
            let n = pk.name.clone();
            let busy = Signal::derive(move || running.get().is_some());
            match pk.status.as_str() {
            "not-installed" => view! { <Btn sm=true kind="pri" testid="package-install" disabled=busy on_click=Callback::new(move |_| install_one(n.clone()))>"Install"</Btn> }.into_view(),
            "upgradeable" => { let m = n.clone(); view! {
                <Btn sm=true testid="package-update" disabled=busy on_click=Callback::new(move |_| update_one(n.clone()))>"Update"</Btn>
                <Btn sm=true kind="danger" testid="package-remove" disabled=busy on_click=Callback::new(move |_| remove_one(m.clone()))>"Remove…"</Btn> }.into_view() }
            _ => view! { <Btn sm=true kind="danger" testid="package-remove" disabled=busy on_click=Callback::new(move |_| remove_one(n.clone()))>"Remove…"</Btn> }.into_view(),
        }
        })
    });

    let sub = Signal::derive(move || {
        if !loaded.get() {
            return String::new();
        }
        let n = n_updates();
        if n == 0 {
            "Everything is up to date".to_string()
        } else {
            format!("{} waiting", fmt::plural(n, "update"))
        }
    });

    view! {
        <div class="page" data-testid="updates-page">
            <PageHead title="Updates" sub=sub>
                <Btn icon="update" testid="updates-check" disabled=Signal::derive(move || running.get().is_some()) on_click=Callback::new(move |_| check_now())>"Check now"</Btn>
                <Btn kind="pri" icon="update" testid="updates-install" disabled=Signal::derive(move || running.get().is_some() || n_updates() == 0) on_click=Callback::new(move |_| install_all())>
                    {move || if n_updates() == 0 { "Install updates".to_string() } else { format!("Install {}", fmt::plural(n_updates(), "update")) }}
                </Btn>
            </PageHead>
            {move || load_err.get().map(|e| view! { <LoadError what="The package list could not be loaded." detail=e/> })}
            {move || running.get().map(|r| view! {
                <Banner kind="info" actions=cf(|| view! { <a class="btn sm" href="/tasks" rel="external">"Open task log"</a> })>
                    <div class="row"><b data-testid="updates-running">{format!("{}…", r.what)}</b><span class="prog indet"><i></i></span></div>
                    <div class="muted">"It runs on the node, so you can leave this page. The list updates by itself when it ends."</div>
                </Banner>
            })}
            {move || { let r = reboot.get(); r.required.then(|| view! {
                <Banner kind="warn"><b data-testid="reboot-needed">"A restart of this node is needed."</b>
                    <div class="muted">{format!("The system is running older software than what is installed: {}.", r.reasons.join("; "))}</div>
                    <div class="muted">{move || format!("{} are running; your guest power setting decides what happens to them when the node restarts.", fmt::plural(live.guests.with(|g| g.iter().filter(|g| g.state == GState::Running).count()), "guest"))}</div></Banner>
            }) }}
            <div class="row" style="margin:10px 0">
                <Seg options=vec![("updates", "Updates"), ("all", "All packages"), ("kernel", "Kernel"), ("boot", "Boot environments")] value=section/>
            </div>

            {move || (section.get() == "updates").then(|| view! {
                <DataTable rows=updates_rows cols=upd_cols_fn() key=|p: &PackageInfo| p.name.clone() sort=sort_u actions=upd_actions.clone() testid="updates-table" label="Updates waiting"
                    empty=cf(move || view! {
                        {move || if loaded.get() {
                            view! { <EmptyState icon="check" title="Everything is up to date" text="No package has a newer version. Check now looks again.">
                                <Btn on_click=Callback::new(move |_| check_now())>"Check now"</Btn></EmptyState> }.into_view()
                        } else {
                            view! { <div class="skel"><div class="sk" style="width:80%"></div><div class="sk" style="width:55%"></div></div> }.into_view()
                        }}
                    })/>
                <div class="muted small" style="margin-top:10px"><Icon name="shield" class="sm"/>" The Boot environments tab lists the points you can boot back to."</div>
            })}

            {move || (section.get() == "all").then(|| view! {
                <div class="row" style="margin-bottom:8px;flex-wrap:wrap">
                    <label class="field" style="width:300px"><Icon name="search" class="sm"/>
                        <input placeholder="Search packages" aria-label="Search packages" data-testid="package-search"
                            prop:value=move || query.get() on:input=move |e| query.set(event_target_value(&e))
                            on:keydown=move |e| if e.key() == "Enter" { search() }/></label>
                    <Btn on_click=Callback::new(move |_| search())>"Search the repositories"</Btn>
                    <select class="in" aria-label="Show" data-testid="package-filter" on:change=move |e| filter.set(match event_target_value(&e).as_str() { "installed" => "installed", "upgradeable" => "upgradeable", "available" => "available", _ => "all" })>
                        <option value="all">"All packages"</option><option value="installed">"Installed"</option><option value="upgradeable">"Update available"</option><option value="available">"Not installed"</option>
                    </select>
                    <span class="grow"></span>
                    {move || (!picked.get().is_empty()).then(|| view! {
                        <span class="muted">{format!("{} selected", picked.get().len())}</span>
                        <Btn kind="pri" testid="package-install-selected" disabled=Signal::derive(move || running.get().is_some()) on_click=Callback::new(move |_| install_picked())>"Install selected"</Btn>
                        <Btn kind="ghost" on_click=Callback::new(move |_| picked.set(HashSet::new()))>"Clear"</Btn>
                    })}
                </div>
                <DataTable rows=all_rows cols=all_cols_fn() key=|p: &PackageInfo| p.name.clone() sort=sort_a selected=picked actions=all_actions.clone() testid="packages-table" label="Packages"
                    empty=cf(|| view! { <EmptyState icon="search" title="No package matches" text="Change the search, or use Search the repositories to find packages that are not installed."/> })/>
            })}

            {move || (section.get() == "kernel").then(|| view! { <KernelLine/> })}
            {move || (section.get() == "boot").then(|| view! { <BootEnvs/> })}
        </div>
    }
}

fn upd_cols_fn() -> Vec<Col<PackageInfo>> {
    vec![
        Col::new("name", "Package", |p: &PackageInfo| view! { <b data-testid="update-row">{p.name.clone()}</b> }.into_view()).sort(|a, b| a.name.cmp(&b.name)),
        Col::new("ver", "Version", |p: &PackageInfo| view! { <span class="mono muted">{format!("{} → {}", p.installed_version.clone().unwrap_or_default(), p.available_version.clone().unwrap_or_default())}</span> }.into_view()),
        Col::new("size", "Size", |p: &PackageInfo| view! { <span>{size_of(p)}</span> }.into_view()).sort(|a, b| a.size.cmp(&b.size)).right().hide_phone(),
        Col::new("desc", "What it is", |p: &PackageInfo| view! { <span class="muted" data-foreign-text="package-description">{p.description.clone()}</span> }.into_view()).hide_phone(),
    ]
}

fn all_cols_fn() -> Vec<Col<PackageInfo>> {
    vec![
        Col::new("name", "Package", |p: &PackageInfo| view! { <b data-testid="package-row">{p.name.clone()}</b> }.into_view()).sort(|a, b| a.name.cmp(&b.name)),
        Col::new("status", "State", |p: &PackageInfo| match p.status.as_str() {
            "upgradeable" => view! { <StatusChip state="warn" label="Update available"/> }.into_view(),
            "installed" => view! { <StatusChip state="ok" label="Installed"/> }.into_view(),
            _ => view! { <Tag text="Not installed"/> }.into_view(),
        }),
        Col::new("ver", "Version", |p: &PackageInfo| view! { <span class="mono muted">{p.installed_version.clone().or(p.available_version.clone()).unwrap_or_else(|| "—".into())}</span> }.into_view()).hide_phone(),
        Col::new("size", "Size", |p: &PackageInfo| view! { <span>{size_of(p)}</span> }.into_view()).sort(|a, b| a.size.cmp(&b.size)).right().hide_phone(),
        Col::new("desc", "What it is", |p: &PackageInfo| view! { <span class="muted" data-foreign-text="package-description">{p.description.clone()}</span> }.into_view()).hide_phone(),
    ]
}

/// Which kernel line the node follows, the kernels installed and which one runs.
#[component]
fn KernelLine() -> impl IntoView {
    let ui = use_ui();
    let st = create_rw_signal(None::<p::KernelLineStatus>);
    let unavailable = create_rw_signal(None::<String>);
    let load = move || {
        spawn_local(async move {
            match p::kernel_line().await {
                Ok(s) => {
                    st.set(Some(s));
                    unavailable.set(None)
                }
                Err(e) => unavailable.set(Some(match e.unavailable() {
                    Some(u) => format!("{} {}", u.what, u.todo),
                    None => e.message,
                })),
            }
        });
    };
    create_effect(move |_| load());
    let set_line = move |l: &'static str| {
        spawn_local(async move {
            match p::set_kernel_line(l).await {
                Ok(s) => {
                    ui.ok(format!(
                        "Kernel line set to {}. It comes with the next update.",
                        if l == "newest" { "Newest" } else { "Default" }
                    ));
                    st.set(Some(s))
                }
                Err(e) => ui.bad(format!("Not changed: {}", e.message)),
            }
        });
    };
    let apply = move || {
        spawn_local(async move {
            match p::apply_kernel_line().await {
                Ok(_) => ui.info("The kernel update started. Follow it in the task log."),
                Err(e) => ui.bad(format!("Did not start: {}", e.message)),
            }
        });
    };
    view! {
        <div data-testid="kernel-line">
            {move || unavailable.get().map(|u| view! { <Banner kind="info"><b>"The kernel line is not available on this node."</b><div class="muted">{u}</div></Banner> })}
            {move || st.get().map(|s| {
                let v = |o: &Option<String>| o.clone().unwrap_or_else(|| "none in the repositories".into());
                let cur = s.line.clone();
                let mut kernels = s.installed.clone();
                if !s.running.is_empty() && !kernels.contains(&s.running) { kernels.push(s.running.clone()) }
                let running = s.running.clone();
                view! {
                    <div class="card"><div class="card-b">
                        <p class="muted" style="margin:0 0 10px">"The new kernel comes with the next update. The previous kernel stays in the boot menu."</p>
                        <div class="cards3" style="grid-template-columns:repeat(2,minmax(0,1fr))">
                            {[("default", "Default (stable)", format!("{}: the distribution's stable kernel", v(&s.default_version)), "Recommended"), ("newest", "Newest", format!("{}: the newest kernel the installed OpenZFS supports", v(&s.newest_version)), "Opt-in")].into_iter().map(|(val, title, detail, tag)| {
                                let on = cur == val;
                                view! {
                                    <button type="button" class="card" style="text-align:left;cursor:pointer" class:on=on aria-pressed=on.to_string() data-testid=format!("kernel-{val}") on:click=move |_| set_line(val)>
                                        <div class="card-b"><div class="row"><b>{title}</b><Tag text=tag/>{on.then(|| view! { <StatusChip state="ok" label="Selected"/> })}</div><div class="muted small">{detail}</div></div>
                                    </button>
                                }
                            }).collect_view()}
                        </div>
                        {s.held_back.clone().map(|h| view! { <p class="muted" data-testid="kernel-held">{h}</p> })}
                        <div class="kv" style="margin-top:10px">
                            {kernels.into_iter().map(|k| { let r = k == running; view! { <div class="k">{k}</div><div>{if r { view! { <StatusChip state="ok" label="Running"/> }.into_view() } else { view! { <Tag text="Installed"/> }.into_view() }}</div> } }).collect_view()}
                        </div>
                        {s.update_pending.clone().map(|u| view! {
                            <div class="row" style="margin-top:10px"><span>{format!("{u} is selected but not installed yet.")}</span><Btn kind="pri" sm=true testid="kernel-apply" on_click=Callback::new(move |_| apply())>"Update now"</Btn></div>
                        })}
                        {s.reboot_required.then(|| view! { <Banner kind="warn">"A newer kernel is installed. Restart this node when it suits you."</Banner> })}
                        {(!s.pins_in_sync).then(|| view! { <Banner kind="crit">"The Portage files for this setting were changed outside Horcrux. Choose the line again to repair them."</Banner> })}
                    </div></div>
                }
            })}
        </div>
    }
}

/// Boot environments the node keeps (read-only here; making, activating and deleting stay on their own page).
#[component]
fn BootEnvs() -> impl IntoView {
    let info = create_rw_signal(None::<Result<api::BootEnvInfo, String>>);
    create_effect(move |_| {
        spawn_local(async move {
            info.set(Some(api::get_boot_environments().await.map_err(
                |e| match e.unavailable() {
                    Some(u) => format!("{} {}", u.what, u.todo),
                    None => e.message,
                },
            )));
        });
    });
    view! {
        <div data-testid="boot-envs">
            {move || match info.get() {
                None => view! { <div class="skel"><div class="sk" style="width:70%"></div></div> }.into_view(),
                Some(Err(e)) => view! { <EmptyState icon="shield" title="No boot environments on this node" text=e/> }.into_view(),
                Some(Ok(i)) => view! {
                    <div class="card"><div class="card-b">
                        <p class="muted" style="margin:0 0 10px">{format!("Every update can be undone from the boot menu by choosing an earlier environment. The node keeps the last {}.", i.keep)}</p>
                        <div class="kv" style="grid-template-columns:200px 1fr">
                            <div class="k">"Running now"</div><div>{i.running.clone().unwrap_or_else(|| "—".into())}</div>
                            <div class="k">"Starts next"</div><div>{i.active.clone().unwrap_or_else(|| "—".into())}</div>
                            {i.environments.iter().map(|e| view! { <div class="k">{e.name.clone()}</div><div class="row">{clock::date_time(e.created)}<span class="muted small">{e.kernel.clone()}</span>{e.pinned.then(|| view! { <Tag text="Pinned"/> })}{e.running.then(|| view! { <StatusChip state="ok" label="Running"/> })}</div> }).collect_view()}
                        </div>
                        <div style="margin-top:12px"><a class="btn" href="/system/boot-environments" rel="external">"Manage boot environments"</a></div>
                    </div></div>
                }.into_view(),
            }}
        </div>
    }
}

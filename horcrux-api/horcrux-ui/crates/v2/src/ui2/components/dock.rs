//! The task dock: one line at the bottom ("1 running · Backup · db-primary [bar]  1 failed  Tasks (T)"), opens into the
//! list of recent tasks. Failed tasks stay red until seen. Progress is drawn only when the node reports it; otherwise
//! a moving "working" bar. Clicking a task opens its log in the classic task page until the guests lane has one.

use super::super::icons::Icon;
use super::super::tasks::{TStatus, Task};
use super::super::{clock, fmt, links, live::use_live, ui::use_ui};
use leptos::*;

fn row(t: &Task) -> impl IntoView {
    let t = t.clone();
    let when = format!(
        "{} · {}",
        clock::time(t.started),
        fmt::ago(clock::now(), t.started)
    );
    view! {
        <tr data-testid="task-row">
            <td class="nowrap">{when}</td>
            <td>{t.title.clone()}{t.target.clone().map(|x| view! { <span class="muted">{format!(" · {x}")}</span> })}
                {t.error.clone().map(|e| view! { <div class="crit-t trunc">{e}</div> })}</td>
            <td class="hp">{t.user.clone().unwrap_or_default()}</td>
            <td>
                {if t.status == TStatus::Running {
                    match t.progress {
                        Some(p) => view! { <span class="prog"><i style=format!("width:{p:.0}%")></i></span>" "<span class="muted">{format!("{p:.0} %")}</span> }.into_view(),
                        None => view! { <span class="prog indet"><i></i></span> }.into_view(),
                    }
                } else {
                    view! { <span class=format!("st {}", t.status.chip())>{t.status.label()}</span> }.into_view()
                }}
            </td>
        </tr>
    }
}

#[component]
pub fn Dock() -> impl IntoView {
    let live = use_live();
    let ui = use_ui();
    let seen = create_rw_signal(clock::now());
    let running = move || {
        live.tasks.with(|t| {
            t.iter()
                .filter(|x| x.status == TStatus::Running)
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    let failed = move || {
        live.tasks.with(|t| {
            t.iter()
                .filter(|x| {
                    x.status == TStatus::Failed && x.finished.unwrap_or(x.started) > seen.get()
                })
                .count()
        })
    };
    view! {
        <div id="dock" class:open=move || ui.dock_open.get() data-testid="dock">
            <button class="dh" type="button" aria-expanded=move || ui.dock_open.get().to_string() on:click=move |_| {
                ui.dock_open.update(|o| *o = !*o);
                if ui.dock_open.get_untracked() { seen.set(clock::now()); }
            }>
                {move || {
                    let r = running();
                    if let Some(t) = r.first() {
                        let more = r.len();
                        view! {
                            <span class="spin" style="display:inline-flex;color:var(--accent-text)"><Icon name="reboot" class="sm"/></span>
                            <b style="color:var(--text)">{format!("{more} running")}</b>
                            <span class="trunc">{t.title.clone()}{t.target.clone().map(|x| format!(" · {x}"))}</span>
                            {match t.progress {
                                Some(p) => view! { <span class="prog"><i style=format!("width:{p:.0}%")></i></span><span>{format!("{p:.0}%")}</span> }.into_view(),
                                None => view! { <span class="prog indet"><i></i></span> }.into_view(),
                            }}
                        }.into_view()
                    } else if let Some(t) = live.tasks.with(|t| t.first().cloned()) {
                        view! {
                            <Icon name="check" class="sm"/><span>"No tasks running"</span>
                            <span class="faint trunc">{format!("Last: {}{} · {}", t.title, t.target.map(|x| format!(" · {x}")).unwrap_or_default(), clock::time(t.finished.unwrap_or(t.started)))}</span>
                        }.into_view()
                    } else {
                        view! { <Icon name="check" class="sm"/><span>"No tasks yet"</span> }.into_view()
                    }
                }}
                <span class="grow"></span>
                {move || { let n = failed(); (n > 0).then(|| view! { <span class="st failed"><Icon name="err" class="sm"/>{format!("{n} failed")}</span> }) }}
                <span class="hidephone faint">"Tasks ( T )"</span>
                <Icon name="chev" class="sm"/>
            </button>
            <div class="dbody">
                {move || ui.dock_open.get().then(|| view! {
                    <table class="tbl cards" aria-label="Recent tasks">
                        <thead><tr><th>"Time"</th><th>"Task"</th><th class="hp">"By"</th><th>"Status"</th></tr></thead>
                        <tbody>
                            {live.tasks.with(|t| t.iter().take(40).map(|x| row(x).into_view()).collect_view())}
                        </tbody>
                    </table>
                    {move || live.tasks.with(|t| t.is_empty()).then(|| view! { <div class="empty" style="padding:24px"><p>"Nothing has run on this node yet. Starting a guest, a backup or a download shows up here."</p></div> })}
                    <div class="dfoot"><a class="sub" href=links::tasks() rel=links::rel(links::tasks())>"All task history →"</a></div>
                })}
            </div>
        </div>
    }
}

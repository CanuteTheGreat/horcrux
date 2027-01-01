//! Small pieces every storage page uses: the section tabs, a modal for forms, upload helper, error text.

use super::super::super::components::PageHead;
use super::super::super::icons::Icon;
use crate::api::ApiError;
use leptos::*;

/// The sections of Storage as tabs. The active one follows the path (`/storage/content` is part of Pools, and so on).
pub fn section_of(path: &str) -> &'static str {
    let p = path.split(['?', '#']).next().unwrap_or("");
    if p.starts_with("/storage/disks") || p.starts_with("/storage/smart") {
        "/storage/disks"
    } else if p.starts_with("/storage/isos") {
        "/storage/isos"
    } else if p.starts_with("/storage/san") || p.starts_with("/storage/ceph") {
        "/storage/san"
    } else if p.starts_with("/pools") {
        "/pools"
    } else {
        "/storage"
    }
}

/// Page head plus the section tabs (the Pools tab carries the live number of pools). The children sit on the right of the head.
#[component]
pub fn StorageHead(
    #[prop(into)] sub: MaybeSignal<String>,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    let here = leptos_router::use_location().pathname;
    let live = super::super::super::live::use_live();
    let active = Signal::derive(move || section_of(&here.get()));
    let tabs = [
        ("/storage", "Pools"),
        ("/storage/disks", "Disks & health"),
        ("/storage/isos", "ISOs & images"),
        ("/storage/san", "Shares, SAN & Ceph"),
        ("/pools", "Resource pools"),
    ];
    view! {
        <PageHead title="Storage" sub=sub>{children.map(|c| c())}</PageHead>
        <nav class="tabs" role="tablist">
            {tabs.into_iter().map(|(href, label)| view! {
                <a class="tab" role="tab" class:act=move || active.get() == href href=href data-testid="storage-tab">
                    {label}
                    {if href == "/storage" { Some(view! { {move || live.pools.with(|p| p.as_ref().map(|p| view! { <span class="n">{p.len()}</span> }))} }) } else { None }}
                </a>
            }).collect_view()}
        </nav>
    }
}

/// A dialog for a form. Closes with Esc or the scrim; the caller ends `children` with `<div class="ft">` and the buttons.
#[component]
pub fn Modal(
    #[prop(into)] title: String,
    on_close: Callback<()>,
    #[prop(optional)] wide: bool,
    #[prop(optional, into)] testid: Option<String>,
    children: ChildrenFn,
) -> impl IntoView {
    let _esc = window_event_listener(ev::keydown, move |e| {
        if e.key() == "Escape" {
            on_close.call(())
        }
    });
    view! {
        <div class="scrim" on:click=move |e| {
            if event_target::<web_sys::Element>(&e).class_list().contains("scrim") { on_close.call(()) }
        }>
            <div class="modal" role="dialog" aria-modal="true" aria-label=title.clone() data-testid=testid
                style=if wide { "width:min(640px,94vw)" } else { "" }>
                <h3>{title.clone()}</h3>
                {children()}
            </div>
        </div>
    }
}

/// An inline error under a form: what went wrong, in the node's words.
#[component]
pub fn FormError(#[prop(into)] error: Signal<Option<String>>) -> impl IntoView {
    view! {
        {move || error.get().map(|e| view! {
            <div class="formerr show" role="alert" data-testid="form-error"><Icon name="err" class="lg"/><div><b>"That did not work"</b>{e}</div></div>
        })}
    }
}

/// The text of an API error. A 424 "not available on this node" answer says what is missing and what to do.
pub fn err_text(e: &ApiError) -> String {
    match e.unavailable() {
        Some(u) if !u.todo.is_empty() => format!("{} {}", u.what, u.todo),
        Some(u) => u.what,
        None => e.message.clone(),
    }
}

/// First file chosen in an `<input type=file>`.
pub fn picked_file(input: &NodeRef<html::Input>) -> Option<web_sys::File> {
    input.get().and_then(|i| i.files()).and_then(|f| f.get(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_belongs_to_the_pool_tab() {
        assert_eq!(section_of("/storage/content?pool=a"), "/storage");
        assert_eq!(section_of("/storage/smart"), "/storage/disks");
        assert_eq!(section_of("/storage/san/new"), "/storage/san");
        assert_eq!(section_of("/storage/ceph"), "/storage/san");
        assert_eq!(section_of("/pools"), "/pools");
        assert_eq!(section_of("/storage"), "/storage");
    }
}

/// Switch between the things under "Shares, SAN & Ceph". Links, so each is a page you can bookmark.
#[component]
pub fn ShareNav(active: &'static str) -> impl IntoView {
    let nas = super::super::super::links::rel("/nas/pools");
    view! {
        <nav class="chips" aria-label="Kind of shared storage" style="margin:4px 0 12px">
            <a class="chip" class:on=active == "san" href="/storage/san">"SAN (iSCSI, NVMe, Fibre Channel)"</a>
            <a class="chip" class:on=active == "ceph" href="/storage/ceph">"Ceph"</a>
            <a class="chip" href="/nas/pools" rel=nas>"Network shares (NAS)"</a>
        </nav>
    }
}

/// Asks the person to type the name of the thing before something that cannot be undone (erasing a disk, deleting a pool).
#[component]
pub fn TypeToConfirm(
    #[prop(into)] title: String,
    #[prop(into)] body: String,
    #[prop(into)] expect: String,
    #[prop(into)] button: String,
    on_close: Callback<()>,
    on_confirm: Callback<()>,
) -> impl IntoView {
    let typed = create_rw_signal(String::new());
    let want = expect.clone();
    let ok = Signal::derive(move || typed.get().trim() == want);
    let want2 = expect.clone();
    view! {
        <Modal title=title on_close=on_close testid="type-confirm">
            <p class="muted">{body.clone()}</p>
            <div class="frm" style="margin-top:10px">
                <label for="tc-in">{format!("Type {} to confirm", expect.clone())}</label>
                <input id="tc-in" class="in full" autocomplete="off" data-testid="type-confirm-input" placeholder=want2.clone()
                    prop:value=move || typed.get() on:input=move |e| typed.set(event_target_value(&e))/>
            </div>
            <div class="ft">
                <button class="btn" type="button" on:click=move |_| on_close.call(())>"Cancel"</button>
                <button class="btn danger" type="button" data-testid="type-confirm-go" disabled=move || !ok.get()
                    on:click=move |_| { on_close.call(()); on_confirm.call(()) }>{button.clone()}</button>
            </div>
        </Modal>
    }
}

/// Live output of a task started by a button on this page: status, the log tail, a link to the task list.
#[component]
pub fn TaskLog(
    upid: String,
    #[prop(into)] title: String,
    #[prop(optional, into)] on_done: Option<Callback<String>>,
) -> impl IntoView {
    use crate::api::{fetch_json, TaskLog as Log, TaskRecord};
    let lines = create_rw_signal(Vec::<String>::new());
    let status = create_rw_signal("running".to_string());
    let next = store_value(0usize);
    let finished = store_value(false);
    let busy = store_value(false);
    let pre = create_node_ref::<html::Pre>();
    let u = upid.clone();
    let poll = move || {
        if finished.try_get_value() != Some(false) || busy.try_get_value() != Some(false) {
            return;
        }
        busy.set_value(true);
        let u = u.clone();
        spawn_local(async move {
            if let Ok(l) = fetch_json::<Log>(&format!(
                "/tasks/{u}/log?start={}",
                horcrux_ui_base::while_mounted!(next.try_get_value())
            ))
            .await
            {
                if !l.lines.is_empty() {
                    lines.update(|v| v.extend(l.lines));
                }
                next.set_value(l.total);
                if !l.running {
                    let st = fetch_json::<TaskRecord>(&format!("/tasks/{u}"))
                        .await
                        .map(|t| t.status)
                        .unwrap_or_else(|_| "ok".into());
                    finished.set_value(true);
                    status.set(st.clone());
                    if finished.try_get_value().is_none() {
                        return;
                    }
                    if let Some(cb) = on_done {
                        cb.call(st);
                    }
                }
            }
            busy.set_value(false);
        });
    };
    poll();
    let p2 = poll.clone();
    let h = set_interval_with_handle(p2, std::time::Duration::from_millis(2000)).ok();
    on_cleanup(move || {
        if let Some(h) = h {
            h.clear();
        }
    });
    create_effect(move |_| {
        lines.track();
        if let Some(el) = pre.get() {
            el.set_scroll_top(el.scroll_height());
        }
    });
    view! {
        <section class="card" aria-live="polite" data-testid="task-log" style="margin:10px 0">
            <div class="card-h"><b>{title}</b>
                {move || { let (st, w) = match status.get().as_str() { "running" => ("info", "Running"), "ok" => ("ok", "Finished"), "error" => ("failed", "Failed"), _ => ("warn", "Stopped") }; view! { <span class=format!("st {st}")><i class=format!("dot {st}")></i>{w}</span> } }}
                <span class="grow"></span><a href="/tasks" class="btn sm ghost">"All tasks"</a></div>
            <pre class="mono" node_ref=pre style="margin:0;padding:10px 14px;max-height:260px;overflow:auto;white-space:pre-wrap;font-size:12px">
                {move || { let l = lines.get(); if l.is_empty() { "Waiting for output…".to_string() } else { l.join("\n") } }}
            </pre>
        </section>
    }
}

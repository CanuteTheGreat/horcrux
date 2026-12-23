//! Inline editing and the pending-changes bar.
//!
//! `InlineEdit` shows a value; a click turns it into a field. Enter keeps the new value (`on_commit`), Esc drops it.
//! The caller says what happens to a kept value with `state`: "" (nothing waits), "live" (applies now), "restart"
//! (after restart) or "dirty" (pending: not sent yet). The marker word is drawn by the kit (`.ed.live::after`).
//! `PendingBar` is the one bar for every multi-field edit and every host or network change that has a roll-back timer:
//! it lists what will change, says what happens, and has Apply and Discard. `RollbackDialog` is its second half: after
//! applying a risky change, a countdown with Keep and Roll back (the default when the time runs out is to roll back).

use super::super::icons::Icon;
use leptos::*;

#[component]
pub fn InlineEdit(
    #[prop(into)] value: Signal<String>,
    #[prop(into)] state: Signal<&'static str>,
    on_commit: Callback<String>,
    #[prop(optional, into)] label: String,
    #[prop(optional, into)] testid: Option<String>,
    #[prop(optional)] mono: bool,
) -> impl IntoView {
    let editing = create_rw_signal(false);
    let draft = create_rw_signal(String::new());
    let aria = label.clone();
    let commit = move || {
        let v = draft.get_untracked();
        editing.set(false);
        if v != value.get_untracked() {
            on_commit.call(v);
        }
    };
    view! {
        <span class="inl">
        {move || if editing.get() {
            view! {
                <input class="in" aria-label=aria.clone() prop:value=move || draft.get() autofocus
                    on:input=move |e| draft.set(event_target_value(&e))
                    on:keydown=move |e| match e.key().as_str() {
                        "Enter" => commit(),
                        "Escape" => { e.stop_propagation(); editing.set(false) },
                        _ => {}
                    }
                    on:blur=move |_| editing.set(false)/>
            }.into_view()
        } else {
            let tid = testid.clone();
            view! {
                <button type="button" class=move || format!("ed {}", state.get()) data-testid=tid aria-label=format!("Edit {label}")
                    on:click=move |_| { draft.set(value.get_untracked()); editing.set(true) }>
                    <span class:mono=mono>{move || value.get()}</span>
                    <Icon name="pen" class="sm pen"/>
                </button>
            }.into_view()
        }}
        </span>
    }
}

/// A switch. `on` is two-way.
#[component]
pub fn Toggle(
    on: RwSignal<bool>,
    #[prop(into)] label: String,
    #[prop(optional)] disabled: bool,
) -> impl IntoView {
    view! {
        <button type="button" class="toggle" class:on=move || on.get() role="switch" aria-checked=move || on.get().to_string()
            aria-label=label disabled=disabled on:click=move |_| on.update(|v| *v = !*v)><i></i></button>
    }
}

/// One form row: label, control, optional hint. Labels sit above the control on a phone.
#[component]
pub fn Field(
    #[prop(into)] label: String,
    #[prop(optional, into)] hint: Option<String>,
    children: Children,
) -> impl IntoView {
    view! {
        <>
            <label class="muted">{label}</label>
            <div>{children()}</div>
            {hint.map(|h| view! { <div class="hintt">{h}</div> })}
        </>
    }
}

/// One line in the pending bar: what changes, and when it takes effect ("applies now" / "after restart").
#[derive(Clone, PartialEq, Debug)]
pub struct PendingItem {
    pub what: String,
    pub when: &'static str,
}

#[component]
pub fn PendingBar(
    #[prop(into)] items: Signal<Vec<PendingItem>>,
    on_apply: Callback<()>,
    on_discard: Callback<()>,
    /// What Apply does, in words, e.g. "Applies at once; a restart is needed for the rest."
    #[prop(optional, into)]
    says: String,
    #[prop(default = "Apply")] apply_label: &'static str,
) -> impl IntoView {
    view! {
        {move || {
            let it = items.get();
            (!it.is_empty()).then(|| view! {
                <div class="pendbar" role="region" aria-label="Pending changes" data-testid="pending-bar">
                    <b>{format!("{} pending", it.len())}</b>
                    <ul>{it.iter().map(|i| view! { <li>{i.what.clone()}<span class="faint">{format!(" · {}", i.when)}</span></li> }).collect_view()}</ul>
                    <span class="muted">{says.clone()}</span>
                    <button class="btn" type="button" on:click=move |_| on_discard.call(())>"Discard"</button>
                    <button class="btn pri" type="button" data-testid="pending-apply" on:click=move |_| on_apply.call(())>{apply_label}</button>
                </div>
            })
        }}
    }
}

/// Countdown after a change that could lock the admin out (management link, bridge). Keep it, or let it roll back.
/// `seconds_left` is driven by the caller (the node owns the real timer).
#[component]
pub fn RollbackDialog(
    #[prop(into)] title: String,
    #[prop(into)] body: String,
    #[prop(into)] seconds_left: Signal<u32>,
    on_keep: Callback<()>,
    on_rollback: Callback<()>,
) -> impl IntoView {
    view! {
        <div class="scrim"><div class="modal" role="alertdialog" aria-modal="true" data-testid="rollback-dialog">
            <h3>{title}</h3>
            <p class="muted">{body}</p>
            <p class="countdown"><b>{move || format!("{}:{:02}", seconds_left.get() / 60, seconds_left.get() % 60)}</b>" until it is undone automatically"</p>
            <div class="ft">
                <button class="btn" type="button" on:click=move |_| on_rollback.call(())>"Roll back now"</button>
                <button class="btn pri" type="button" on:click=move |_| on_keep.call(())>"Keep this change"</button>
            </div>
        </div></div>
    }
}

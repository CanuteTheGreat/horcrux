//! Empty state, error state, offline banner, loading skeleton. An error says what went wrong, why it probably did, and
//! what to do next; the main button is the fix. An empty state names the obvious next action.

use super::super::icons::Icon;
use leptos::*;

/// Nothing here yet. `children` = the action buttons.
#[component]
pub fn EmptyState(
    #[prop(default = "search")] icon: &'static str,
    #[prop(into)] title: String,
    #[prop(into)] text: String,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    view! {
        <div class="empty" data-testid="empty-state">
            <div class="ill"><Icon name=icon class="lg"/></div>
            <h2>{title}</h2>
            <p>{text}</p>
            {children.map(|c| view! { <div class="row">{c()}</div> })}
        </div>
    }
}

/// Something went wrong. `what` = what happened, `why` = the likely cause, `next` = what to do. `detail` is the raw message
/// (kept small and mono, for support). `children` = the buttons (the first one should be the fix).
#[component]
pub fn ErrorState(
    #[prop(into)] title: String,
    #[prop(into)] what: String,
    #[prop(optional, into)] why: Option<String>,
    #[prop(optional, into)] next: Option<String>,
    #[prop(optional, into)] detail: Option<String>,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    view! {
        <div class="empty err" role="alert" data-testid="error-state">
            <div class="ill bad"><Icon name="err" class="lg"/></div>
            <h2>{title}</h2>
            <p>{what}</p>
            {why.map(|w| view! { <p class="faint">{w}</p> })}
            {next.map(|n| view! { <p><b>"What to do: "</b>{n}</p> })}
            {children.map(|c| view! { <div class="row">{c()}</div> })}
            {detail.map(|d| view! { <div class="errbox"><code class="detail">{d}</code></div> })}
        </div>
    }
}

/// Shown above the page when the node does not answer: the last known state stays on screen, dimmed by the shell.
#[component]
pub fn StaleBanner(
    #[prop(into)] since: Signal<Option<String>>,
    #[prop(into)] on_retry: Callback<()>,
) -> impl IntoView {
    view! {
        <div class="stale" role="alert" data-testid="stale-banner">
            <Icon name="err" class="sm"/>
            <b>"No answer from this node."</b>
            <span>{move || match since.get() { Some(t) => format!("You are looking at what it said at {t}."), None => "Nothing was loaded yet.".to_string() }}</span>
            <span class="grow"></span>
            <button class="btn sm" type="button" on:click=move |_| on_retry.call(())>"Try again"</button>
        </div>
    }
}

/// Placeholder lines while the first answer is on its way.
#[component]
pub fn Skeleton(#[prop(default = 3)] lines: usize) -> impl IntoView {
    view! {
        <div class="skel" aria-busy="true" aria-label="Loading">
            {(0..lines).map(|i| view! { <div class="sk" style=format!("width:{}%", 92 - (i * 17) % 40)></div> }).collect_view()}
        </div>
    }
}

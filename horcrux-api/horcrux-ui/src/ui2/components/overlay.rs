//! Menu, dialog and toasts, drawn once by `<Overlays/>` from the state in `ui2::ui`.

use super::super::icons::Icon;
use super::super::ui::{use_ui, MenuEntry};
use leptos::*;

#[component]
pub fn Overlays() -> impl IntoView {
    let ui = use_ui();
    // close the menu on any click outside it (the click that opens a menu comes from a menu button and must not close it again)
    let _h = window_event_listener(ev::click, move |e| {
        if ui.menu.get_untracked().is_some() {
            let inside = event_target::<web_sys::Element>(&e)
                .closest(".menu, [aria-haspopup=menu]")
                .ok()
                .flatten()
                .is_some();
            if !inside {
                ui.menu.set(None);
            }
        }
    });
    view! {
        {move || ui.menu.get().map(|m| {
            let (l, t, r, b) = m.anchor;
            let n_items = m.items.len() as f64;
            let w = 230.0;
            let vw = web_sys::window().and_then(|w| w.inner_width().ok()).and_then(|v| v.as_f64()).unwrap_or(1200.0);
            let vh = web_sys::window().and_then(|w| w.inner_height().ok()).and_then(|v| v.as_f64()).unwrap_or(800.0);
            let left = (if m.align_right { r - w } else { l }).clamp(6.0, (vw - w - 6.0).max(6.0));
            let est_h = n_items * 32.0 + 10.0;
            let top = if b + 4.0 + est_h > vh - 6.0 { (t - est_h - 4.0).max(6.0) } else { b + 4.0 };
            view! {
                <div class="menu" role="menu" style=format!("left:{left}px;top:{top}px;min-width:{w}px")>
                    {m.items.into_iter().map(|e| match e {
                        MenuEntry::Sep => view! { <hr/> }.into_view(),
                        MenuEntry::Label(s) => view! { <div class="lbl">{s}</div> }.into_view(),
                        MenuEntry::Item(it) => {
                            let run = it.run;
                            view! {
                                <button role="menuitem" class:dng=it.danger disabled=it.disabled
                                    on:click=move |ev| { ev.stop_propagation(); ui.menu.set(None); run.call(()); }>
                                    {it.icon.map(|i| view! { <Icon name=i class="sm"/> })}
                                    <span>{it.text}</span>
                                    {it.hint.map(|h| view! { <span class="hint">{h}</span> })}
                                </button>
                            }.into_view()
                        }
                    }).collect_view()}
                </div>
            }
        })}
        {move || ui.dialog.get().map(|d| {
            let on = d.on_confirm;
            view! {
                <div class="scrim" on:click=move |e| { if event_target::<web_sys::Element>(&e).class_list().contains("scrim") { ui.dialog.set(None) } }>
                    <div class="modal" role="dialog" aria-modal="true" aria-label=d.title.clone() data-testid="dialog">
                        <h3>{d.title.clone()}</h3>
                        <p class="muted">{d.body.clone()}</p>
                        <div class="ft">
                            <button class="btn" type="button" on:click=move |_| ui.dialog.set(None)>"Cancel"</button>
                            <button class=if d.danger { "btn danger" } else { "btn pri" } type="button" data-testid="dialog-confirm"
                                on:click=move |_| { ui.dialog.set(None); on.call(()); }>{d.confirm.clone()}</button>
                        </div>
                    </div>
                </div>
            }
        })}
        <div class="toasts" aria-live="polite">
            {move || ui.toasts.get().into_iter().map(|t| view! {
                <div class="toast" role="status">
                    <Icon name=match t.kind { "ok" => "check", "bad" => "err", _ => "info" } class="sm"/>
                    <span>{t.text}</span>
                </div>
            }).collect_view()}
        </div>
    }
}

/// A button that opens a menu under itself.
#[component]
pub fn MenuButton(
    items: Callback<(), Vec<MenuEntry>>,
    #[prop(optional)] icon: Option<&'static str>,
    #[prop(optional)] icon_only: bool,
    #[prop(optional)] right: bool,
    #[prop(optional)] kind: &'static str,
    #[prop(optional, into)] label: String,
    #[prop(optional, into)] testid: Option<String>,
) -> impl IntoView {
    let ui = use_ui();
    let class = format!("btn {kind}{}", if icon_only { " icon" } else { "" });
    let aria = label.clone();
    view! {
        <button class=class type="button" aria-haspopup="menu" aria-label=aria data-testid=testid
            on:click=move |e| {
                e.stop_propagation();
                let el = event_target::<web_sys::Element>(&e);
                let btn = el.closest("button").ok().flatten().unwrap_or(el);
                ui.menu_at(&btn, items.call(()), right);
            }>
            {icon.map(|i| view! { <Icon name=i class="sm"/> })}
            {(!icon_only).then(|| view! { <span>{label.clone()}</span> })}
        </button>
    }
}

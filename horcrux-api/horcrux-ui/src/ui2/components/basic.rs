//! Small building blocks: buttons, chips, tags, cards, banners, stats, segmented control, tabs, bars.
//! Markup and class names follow ui-kit/kit.css (also used by Patronus templates).

use super::super::icons::Icon;
use leptos::*;

/// Button. `kind`: "" (default), "pri" (the one main action), "danger", "ghost". `icon` = icon name.
#[component]
pub fn Btn(
    #[prop(optional)] kind: &'static str,
    #[prop(optional)] sm: bool,
    #[prop(optional)] icon: Option<&'static str>,
    #[prop(optional)] icon_only: bool,
    #[prop(optional, into)] disabled: MaybeSignal<bool>,
    #[prop(optional, into)] title: Option<String>,
    #[prop(optional, into)] label: Option<String>,
    #[prop(optional, into)] testid: Option<String>,
    #[prop(optional, into)] on_click: Option<Callback<ev::MouseEvent>>,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    let class = format!(
        "btn {kind}{}{}",
        if sm { " sm" } else { "" },
        if icon_only { " icon" } else { "" }
    );
    view! {
        <button class=class type="button" disabled=move || disabled.get() title=title.clone() aria-label=label.or(title)
            data-testid=testid
            on:click=move |e| { if let Some(cb) = on_click { cb.call(e) } }>
            {icon.map(|i| view! { <Icon name=i class="sm"/> })}
            {children.map(|c| c())}
        </button>
    }
}

/// Link styled as a button (internal v2 route).
#[component]
pub fn LinkBtn(
    href: String,
    #[prop(optional)] kind: &'static str,
    #[prop(optional)] sm: bool,
    #[prop(optional)] icon: Option<&'static str>,
    #[prop(optional)] external: bool,
    children: Children,
) -> impl IntoView {
    let class = format!("btn {kind}{}", if sm { " sm" } else { "" });
    let rel = if external { Some("external") } else { None };
    view! { <a class=class href=href rel=rel>{icon.map(|i| view! { <Icon name=i class="sm"/> })}{children()}</a> }
}

/// Guest / task state chip: a dot, a word. `state` = running | stopped | failed | paused | ok | warn | info | bad.
#[component]
pub fn StatusChip(state: &'static str, #[prop(into)] label: String) -> impl IntoView {
    view! { <span class=format!("st {state}")><i class=format!("dot {state}")></i>{label}</span> }
}

/// Status chip with an icon instead of a dot (for "Nothing is short", "Done", "1 failed").
#[component]
pub fn IconChip(
    state: &'static str,
    icon: &'static str,
    #[prop(into)] label: String,
) -> impl IntoView {
    view! { <span class=format!("st {state}")><Icon name=icon class="sm"/>{label}</span> }
}

/// Filter chip with a count: `on` highlights it.
#[component]
pub fn Chip(
    #[prop(into)] label: String,
    #[prop(optional, into)] count: MaybeSignal<Option<usize>>,
    #[prop(into)] on: MaybeSignal<bool>,
    on_click: Callback<()>,
) -> impl IntoView {
    view! {
        <button class="chip" class:on=move || on.get() type="button" on:click=move |_| on_click.call(())>
            {label}
            {move || count.get().map(|n| view! { <span class="n">{n}</span> })}
        </button>
    }
}

#[component]
pub fn Tag(#[prop(into)] text: String) -> impl IntoView {
    view! { <span class="tag">{text}</span> }
}

/// Card with an optional header line (`title`, quiet `sub`, `right` slot).
#[component]
pub fn Card(
    #[prop(optional)] title: Option<&'static str>,
    #[prop(optional)] icon: Option<&'static str>,
    #[prop(optional, into)] sub: MaybeSignal<String>,
    #[prop(optional)] style: &'static str,
    #[prop(optional)] class: &'static str,
    #[prop(optional)] right: Option<ChildrenFn>,
    children: Children,
) -> impl IntoView {
    view! {
        <section class=format!("card {class}") style=style>
            {title.map(|t| view! {
                <div class="card-h">
                    {icon.map(|i| view! { <Icon name=i class="sm"/> })}
                    {t}
                    <span class="sub">{move || sub.get()}</span>
                    <span class="grow"></span>
                    {right.as_ref().map(|r| r())}
                </div>
            })}
            <div class="card-b">{children()}</div>
        </section>
    }
}

/// Banner: `kind` = crit | warn | ok | info | "" . Icon follows the kind.
#[component]
pub fn Banner(
    kind: &'static str,
    #[prop(optional)] actions: Option<ChildrenFn>,
    children: Children,
) -> impl IntoView {
    let icon = match kind {
        "crit" => "err",
        "warn" => "warn",
        "ok" => "check",
        _ => "info",
    };
    view! {
        <div class=format!("banner {kind}") role=if kind == "crit" { "alert" } else { "status" }>
            <Icon name=icon class="lg"/>
            <div class="grow">{children()}</div>
            {actions.map(|a| view! { <div class="row">{a()}</div> })}
        </div>
    }
}

/// Big number with a caption (counts on the overview).
#[component]
pub fn Stat(
    #[prop(into)] value: MaybeSignal<String>,
    label: &'static str,
    #[prop(optional)] tone: &'static str,
    #[prop(optional, into)] href: Option<String>,
) -> impl IntoView {
    let inner = view! { <b class=tone>{move || value.get()}</b><span>{label}</span> };
    match href {
        Some(h) => view! { <a class="stat" href=h>{inner}</a> }.into_view(),
        None => view! { <div class="stat">{inner}</div> }.into_view(),
    }
}

/// Segmented control (1h / 24h / 7d). `options` = (value, label).
#[component]
pub fn Seg(
    options: Vec<(&'static str, &'static str)>,
    value: RwSignal<&'static str>,
) -> impl IntoView {
    view! {
        <span class="seg" role="tablist">
            {options.into_iter().map(|(v, l)| view! {
                <button type="button" role="tab" class:on=move || value.get() == v aria-selected=move || (value.get() == v).to_string()
                    on:click=move |_| value.set(v)>{l}</button>
            }).collect_view()}
        </span>
    }
}

/// Tabs as links (a page's sections are routes): `tabs` = (href, label, optional count).
#[component]
pub fn Tabs(
    tabs: Vec<(String, String, Option<usize>)>,
    #[prop(into)] active: MaybeSignal<String>,
) -> impl IntoView {
    view! {
        <nav class="tabs" role="tablist">
            {tabs.into_iter().map(|(href, label, n)| {
                let h = href.clone();
                let active = active.clone();
                view! {
                    <a class="tab" role="tab" class:act=move || active.get() == h href=href>
                        {label}{n.map(|n| view! { <span class="n">{n}</span> })}
                    </a>
                }
            }).collect_view()}
        </nav>
    }
}

/// Horizontal usage bar. `tone`: "" | "warn" | "crit". Width in percent 0..100. Text alternative = `label`.
#[component]
pub fn Bar(
    #[prop(into)] pct: MaybeSignal<f64>,
    #[prop(optional)] tone: &'static str,
    #[prop(optional, into)] label: Option<String>,
    #[prop(optional)] style: &'static str,
) -> impl IntoView {
    view! {
        <div class=format!("bar {tone}") style=style role="img" aria-label=label>
            <i style=move || format!("width:{:.1}%", pct.get().clamp(0.0, 100.0))></i>
        </div>
    }
}

/// Stacked bar: segments (label, value, colour var, explanation).
#[component]
pub fn StackBar(
    segments: Signal<Vec<(String, f64, &'static str, String)>>,
    #[prop(into)] aria: MaybeSignal<String>,
) -> impl IntoView {
    view! {
        <div class="stack" role="img" aria-label=move || aria.get()>
            {move || {
                let segs = segments.get();
                let total: f64 = segs.iter().map(|s| s.1).sum::<f64>().max(1.0);
                segs.into_iter().map(|(name, v, color, tip)| view! {
                    <i style=format!("width:{:.2}%;background:{color}", v * 100.0 / total) title=format!("{name}: {tip}")></i>
                }).collect_view()
            }}
        </div>
    }
}

/// Page header: title, quiet subtitle, actions on the right.
#[component]
pub fn PageHead(
    #[prop(into)] title: String,
    #[prop(optional, into)] sub: MaybeSignal<String>,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    view! {
        <div class="ph">
            <h1>{title}</h1>
            <span class="sub">{move || sub.get()}</span>
            <span class="grow"></span>
            {children.map(|c| c())}
        </div>
    }
}

/// Keyboard key cap.
#[component]
pub fn Kbd(#[prop(into)] k: String) -> impl IntoView {
    view! { <kbd>{k}</kbd> }
}

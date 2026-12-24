//! The v2 app root: theme, shared UI state, router, one session gate, one live-data poll, the shell around each page.

use super::components::Shell;
use super::live::{self, use_live};
use super::routes::{self, Params};
use super::{keys, links, theme, ui};
use crate::api;
use leptos::*;
use leptos_router::*;

/// Pages mount only for a signed-in browser (no 401 storm on a first visit). Without a token the server is asked once
/// (a session cookie may still be valid), then the browser goes to the sign-in page and comes back to where it was.
#[component]
fn Gate(children: ChildrenFn, #[prop(into)] open: Signal<bool>) -> impl IntoView {
    let (server_session, set_server_session) = create_signal(false);
    let allowed =
        create_memo(move |_| open.get() || api::get_auth_token().is_some() || server_session.get());
    create_effect(move |_| {
        if allowed.get() {
            return;
        }
        spawn_local(async move {
            match api::get_me().await {
                Ok(_) => set_server_session.set(true),
                Err(_) => {
                    if let Some(w) = web_sys::window() {
                        let _ = w.location().set_href(&crate::pages::login::login_href());
                    }
                }
            }
        });
    });
    view! { <Show when=move || allowed.get() fallback=|| ()>{children()}</Show> }
}

#[component]
fn Page() -> impl IntoView {
    let loc = use_location();
    let params = create_rw_signal(std::collections::HashMap::new());
    provide_context(Params(params));
    let matched = Signal::derive(move || routes::resolve(&loc.pathname.get()));
    create_effect(move |_| {
        if let Some((r, p)) = matched.get() {
            params.set(p);
            if let Some(d) = web_sys::window().and_then(|w| w.document()) {
                d.set_title(&format!("{} · Horcrux", r.title));
            }
        }
    });
    move || match matched.get() {
        None => view! { <div class="page"><p>"This page moved."</p></div> }.into_view(),
        Some((r, _)) if r.bare => (r.view)(),
        Some((r, _)) => {
            let _live = use_live();
            view! { <Shell>{(r.view)()}</Shell> }.into_view()
        }
    }
}

#[component]
fn Authed() -> impl IntoView {
    let u = ui::use_ui();
    let theme_sig = theme::use_theme();
    live::provide();
    // a console would own the keyboard: the lanes mark such routes `bare` and set this signal themselves
    let console_mode = Signal::derive(|| false);
    keys::install(u, theme_sig, console_mode);
    view! { <Page/> }
}

#[component]
pub fn App2() -> impl IntoView {
    theme::provide();
    ui::provide();
    crate::features::provide_features();
    view! {
        <Router>
            <Root/>
        </Router>
    }
}

#[component]
fn Root() -> impl IntoView {
    links::install_nav();
    let loc = use_location();
    // a memo: a plain derived signal would re-run this view (and re-create the session, the live poll and the shell) on EVERY
    // navigation, not only when the page enters or leaves /login
    let on_login = create_memo(move |_| loc.pathname.get() == "/login");
    view! {
        <div class="appwrap" data-testid="ui2">
            {move || if on_login.get() {
                view! { <Page/> }.into_view()
            } else {
                view! { <Gate open=Signal::from(on_login)><Authed/></Gate> }.into_view()
            }}
        </div>
    }
}

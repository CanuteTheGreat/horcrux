//! Sign-in in the new look. Same flow as the classic page (realms, OpenID, second factor by app code, recovery code or
//! security key, return to the page you came from); only the drawing is new.

use super::super::super::components::{Banner, Btn};
use super::super::super::world;
use crate::api::{self, LoginOutcome, LoginRealms, LoginRequest, TfaChallenge};
use crate::pages::login::{clear_fragment, fragment_params, login_error_text, safe_redirect};
use leptos::*;
use leptos_router::use_query_map;

#[component]
pub fn Login() -> impl IntoView {
    let (username, set_username) = create_signal(String::new());
    let (password, set_password) = create_signal(String::new());
    let (realm, set_realm) = create_signal("pam".to_string());
    let (realms, set_realms) = create_signal(LoginRealms::default());
    let multi_realm = move || realms.get().realms.len() > 1;
    let (error, set_error) = create_signal(None::<String>);
    let (busy, set_busy) = create_signal(false);
    let (challenge, set_challenge) = create_signal(None::<TfaChallenge>);
    let (code, set_code) = create_signal(String::new());
    let (use_recovery, set_use_recovery) = create_signal(false);
    let back_to = use_query_map()
        .get_untracked()
        .get("redirect")
        .and_then(|r| safe_redirect(r))
        .unwrap_or_else(|| "/".to_string());
    let back_to = store_value(back_to);

    let finish = move |outcome: LoginOutcome| match outcome {
        LoginOutcome::LoggedIn(r) => {
            let target = if r.tfa_setup_required {
                "/auth/mfa?setup=required".to_string()
            } else {
                horcrux_ui_base::while_mounted!(back_to.try_get_value())
            };
            // a new session: read the user's own choice of look before drawing anything (one page load)
            spawn_local(async move {
                if let Ok(p) = super::super::super::prefs::load().await {
                    if let Some(on) = p.get("ui_v2").and_then(|v| v.as_bool()) {
                        world::set_local(Some(on));
                    }
                }
                if let Some(w) = web_sys::window() {
                    let _ = w.location().set_href(&target);
                }
            });
        }
        LoginOutcome::SecondFactor(ch) => {
            set_challenge.set(Some(ch));
            set_busy.set(false);
        }
    };

    {
        let params = fragment_params();
        if let Some((_, t)) = params.iter().find(|(k, _)| k == "ticket") {
            api::set_auth_token(t);
            let to = params
                .iter()
                .find(|(k, _)| k == "redirect")
                .map(|(_, v)| v.clone())
                .filter(|r| r.starts_with('/') && !r.starts_with("//"))
                .unwrap_or_else(|| "/".into());
            clear_fragment();
            if let Some(w) = web_sys::window() {
                let _ = w.location().set_href(&to);
            }
        } else if let Some((_, e)) = params.iter().find(|(k, _)| k == "error") {
            set_error.set(Some(e.clone()));
            clear_fragment();
        }
    }
    spawn_local(async move {
        if let Ok(r) = api::get_login_realms().await {
            set_realms.set(r);
        }
    });
    let selected_type = move || {
        realms
            .get()
            .realms
            .iter()
            .find(|r| r.name == realm.get())
            .map(|r| r.realm_type.clone())
            .unwrap_or_else(|| "pam".into())
    };

    let submit = move |ev: ev::SubmitEvent| {
        ev.prevent_default();
        set_error.set(None);
        if selected_type() == "openid" {
            if let Some(w) = web_sys::window() {
                let _ = w
                    .location()
                    .set_href(&format!("/api/auth/oidc/{}/login?redirect=/", realm.get()));
            }
            return;
        }
        set_busy.set(true);
        let request = LoginRequest {
            username: username.get(),
            password: password.get(),
            realm: Some(realm.get()),
        };
        spawn_local(async move {
            match api::login(request).await {
                Ok(o) => finish(o),
                Err(e) => {
                    set_error.set(Some(login_error_text(&e.message)));
                    set_busy.set(false);
                }
            }
        });
    };
    let submit_code = move |ev: ev::SubmitEvent| {
        ev.prevent_default();
        let Some(ch) = challenge.get() else { return };
        set_error.set(None);
        set_busy.set(true);
        let method = if use_recovery.get() {
            "recovery"
        } else {
            "totp"
        };
        let c = code.get();
        spawn_local(async move {
            match api::login_tfa(&ch.ticket, method, Some(c), None).await {
                Ok(o) => finish(o),
                Err(e) => {
                    set_error.set(Some(format!("That code was not accepted ({}). Check the clock on your phone and try the next code.", e.message)));
                    set_busy.set(false);
                }
            }
        });
    };
    let use_key = move |_| {
        let Some(ch) = challenge.get() else { return };
        let Some(opts) = ch.webauthn.clone() else {
            return;
        };
        set_error.set(None);
        set_busy.set(true);
        spawn_local(async move {
            let result = async {
                let cred = crate::webauthn::get(&opts).await?;
                api::login_tfa(&ch.ticket, "webauthn", None, Some(cred)).await
            }
            .await;
            match result {
                Ok(o) => finish(o),
                Err(e) => {
                    set_error.set(Some(e.message));
                    set_busy.set(false);
                }
            }
        });
    };

    view! {
        <div class="login" data-testid="login">
            <div class="box">
                <img alt="Horcrux" src="/brand/mark.png"/>
                <h1>"Sign in to Horcrux"</h1>
                {move || error.get().map(|msg| view! { <Banner kind="crit"><span id="login-error">{msg}</span></Banner> })}
                {move || challenge.get().map(|ch| {
                    let has_totp = ch.methods.iter().any(|m| m == "totp");
                    let has_key = ch.methods.iter().any(|m| m == "webauthn");
                    let has_recovery = ch.methods.iter().any(|m| m == "recovery");
                    if !has_totp && has_recovery { set_use_recovery.set(true); }
                    view! {
                        <div class="col" id="tfa-step">
                            <h2>"Second step"</h2>
                            <p class="muted">{format!("Signing in as {}", ch.username)}</p>
                            {has_key.then(|| view! { <Btn kind="pri" on_click=Callback::new(use_key) disabled=busy testid="tfa-webauthn">"Use security key or passkey"</Btn> })}
                            {(has_totp || has_recovery).then(|| view! {
                                <form class="col" on:submit=submit_code>
                                    <label for="tfa-code" class="muted">{move || if use_recovery.get() { "Recovery code" } else { "Code from your authenticator app" }}</label>
                                    <input class="in" id="tfa-code" required autocomplete="one-time-code" inputmode="numeric" prop:value=code on:input=move |e| set_code.set(event_target_value(&e))/>
                                    <button class="btn pri" type="submit" id="tfa-submit" disabled=busy>"Verify"</button>
                                </form>
                            })}
                            {(has_recovery && has_totp).then(|| view! {
                                <button class="btn ghost" type="button" id="tfa-use-recovery" on:click=move |_| set_use_recovery.update(|v| *v = !*v)>
                                    {move || if use_recovery.get() { "Use the authenticator app instead" } else { "Use a recovery code" }}</button>
                            })}
                            <button class="btn ghost" type="button" on:click=move |_| { set_challenge.set(None); set_code.set(String::new()); }>"Back"</button>
                        </div>
                    }
                })}
                <Show when=move || challenge.get().is_none() fallback=|| ()>
                    <form class="col" on:submit=submit>
                        <Show when=multi_realm fallback=|| ()>
                            <label for="login-realm" class="muted">"Sign in with"</label>
                            <select class="in" id="login-realm" on:change=move |e| set_realm.set(event_target_value(&e))>
                                {move || realms.get().realms.into_iter().map(|r| {
                                    let label = match r.comment.clone().filter(|c| !c.is_empty()) { Some(c) => format!("{} - {}", r.name, c), None => format!("{} ({})", r.name, r.realm_type) };
                                    let selected = r.name == realm.get_untracked();
                                    view! { <option value=r.name.clone() selected=selected>{label}</option> }
                                }).collect_view()}
                            </select>
                        </Show>
                        <Show when=move || selected_type() != "openid" fallback=|| ()>
                            <label for="login-username" class="muted">"User name"</label>
                            <input class="in" id="login-username" required autofocus autocomplete="username" autocapitalize="none" spellcheck="false"
                                prop:value=username on:input=move |e| set_username.set(event_target_value(&e))/>
                            <label for="login-password" class="muted">"Password"</label>
                            <input class="in" id="login-password" type="password" required autocomplete="current-password"
                                prop:value=password on:input=move |e| set_password.set(event_target_value(&e))/>
                        </Show>
                        <button class="btn pri" type="submit" id="login-submit" disabled=busy>
                            {move || if busy.get() { "Signing in…".to_string() } else if selected_type() == "openid" { format!("Continue with {}", realm.get()) } else { "Sign in".to_string() }}
                        </button>
                    </form>
                </Show>
                {move || error.get().is_none().then(|| view! { <p class="faint small" id="system-user-hint">"Use your Linux user name and password for this node."</p> })}
                <p class="faint small">"Version " {env!("CARGO_PKG_VERSION")}</p>
            </div>
        </div>
    }
}

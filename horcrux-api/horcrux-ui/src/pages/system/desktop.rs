//! "Horcrux Console: this computer's desktop" (`/system/desktop`, C6): the
//! node's own graphical desktop through the Horcrux Console. The signed-in
//! computer account (`<name>@pam`) views its own session (a headless one
//! is started when it is signed in to no desktop); an administrator with
//! Sys.Console.Desktop can ask to view another user's session, who must
//! allow it on the desktop. When it cannot be shown the page says exactly
//! why (`GET /api/console/host/<user|me>/hxc/status`).
use crate::api;
use leptos::*;

#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
struct HostProbe {
    #[serde(default)]
    user: String,
    #[serde(default)]
    own: bool,
    #[serde(default)]
    session_type: Option<String>,
    #[serde(default)]
    headless: bool,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    capture: Option<String>,
    #[serde(default)]
    viewer: Option<String>,
    #[serde(default)]
    consent: bool,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
struct HostStatus {
    #[serde(default)]
    available: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    host: Option<HostProbe>,
}

/// What a viewer will get, in words.
fn summary(p: &HostProbe) -> String {
    let whose = if p.own {
        "your desktop".to_string()
    } else {
        format!("{}'s desktop", p.user)
    };
    if p.headless {
        return format!(
            "No one is signed in to a desktop as {}: opening the console starts a headless \
             desktop session for you, sized to your window. It is signed out after it has \
             been idle for a while.",
            p.user
        );
    }
    let kind = match p.session_type.as_deref() {
        Some("wayland") => " (Wayland)",
        Some("x11") => " (X11)",
        _ => "",
    };
    if p.consent {
        format!(
            "{} is signed in{kind}. Opening {whose} asks for permission on the desktop first: \
             the session starts when it is allowed there.",
            p.user
        )
    } else {
        format!("Opening {whose}{kind}.")
    }
}

/// Is `who` an account name the API accepts (empty = the viewer's own)?
fn valid_user(who: &str) -> bool {
    who.is_empty() || horcrux_common::console::valid_system_user(who)
}

#[component]
pub fn HostDesktopPage() -> impl IntoView {
    // whose desktop: "" = the signed-in account's own (`me`)
    let (who, set_who) = create_signal(String::new());
    let (draft, set_draft) = create_signal(String::new());
    let (status, set_status) = create_signal(None::<Result<HostStatus, String>>);
    let (open, set_open) = create_signal(false);
    let path_user = move || {
        let w = who.get();
        if w.is_empty() {
            "me".to_string()
        } else {
            urlencoding::encode(&w).into_owned()
        }
    };
    let load = move || {
        let p = path_user();
        set_status.set(None);
        spawn_local(async move {
            let r = api::fetch_json::<HostStatus>(&format!("/console/host/{p}/hxc/status"))
                .await
                .map_err(|e| e.message);
            set_status.set(Some(r));
        });
    };
    create_effect(move |_| {
        who.track();
        set_open.set(false);
        load();
    });
    let client = move || format!("/api/console/host/{}/hxc", path_user());

    view! {
        <div class="page host-desktop-page">
            <div class="page-header">
                <h1>"Horcrux Console: this computer's desktop"</h1>
            </div>
            <p class="form-help">
                "View and control this computer's own screen from this browser, with the same \
                 Horcrux Console as a VM's. A desktop someone is signed in to is shown only \
                 after they allow it on the desktop, and every session is in the audit log."
            </p>
            <div class="card" id="host-desktop-status">
                {move || match status.get() {
                    None => view! { <p class="loading" id="host-desktop-checking">"Checking this computer's desktop..."</p> }.into_view(),
                    Some(Err(e)) => view! {
                        <div class="error-banner" id="hxc-host-unavailable">
                            "The desktop cannot be shown: " {e}
                        </div>
                    }.into_view(),
                    Some(Ok(st)) if !st.available => view! {
                        <div class="error-banner" id="hxc-host-unavailable">
                            "The desktop cannot be shown: "
                            {st.reason.unwrap_or_else(|| "unknown reason".into())}
                        </div>
                        <button class="btn btn-secondary" id="host-desktop-recheck" on:click=move |_| load()>"Check again"</button>
                    }.into_view(),
                    Some(Ok(st)) => {
                        let p = st.host.unwrap_or_default();
                        let agent = p.agent.clone();
                        let viewer = p.viewer.clone();
                        let capture = p.capture.clone();
                        view! {
                            <p id="host-desktop-summary">{summary(&p)}</p>
                            {viewer.map(|v| view! { <p class="form-help">"Viewing now: " {v} " (opening it takes the session over)"</p> })}
                            {agent.map(|a| view! { <p class="form-help">"Desktop agent: " {a} {capture.map(|c| format!(", capture {c}")).unwrap_or_default()}</p> })}
                            <div class="btn-row">
                                <button class="btn btn-primary" id="host-desktop-open" on:click=move |_| set_open.set(true)>
                                    "Open here"
                                </button>
                                <a class="btn btn-secondary" id="host-desktop-window" href=client target="_blank" rel="noopener">
                                    "Open in a new window"
                                </a>
                            </div>
                        }.into_view()
                    }
                }}
            </div>
            <details class="card" id="host-desktop-other">
                <summary>"Another user's desktop"</summary>
                <p class="form-help">
                    "Administrators with the Sys.Console.Desktop privilege can ask to view a desktop \
                     another user is signed in to. That user must allow it on their screen; their \
                     clipboard and files are not shared."
                </p>
                <div class="form-row">
                    <label for="host-desktop-user">"Computer account"</label>
                    <input id="host-desktop-user" type="text" autocomplete="off" autocapitalize="none"
                        placeholder="your own"
                        prop:value=move || draft.get()
                        on:input=move |ev| set_draft.set(event_target_value(&ev).trim().to_string())/>
                    <button class="btn btn-secondary" id="host-desktop-user-check"
                        disabled=move || !valid_user(&draft.get())
                        on:click=move |_| set_who.set(draft.get_untracked())>
                        "Check"
                    </button>
                </div>
                {move || (!valid_user(&draft.get())).then(|| view! {
                    <p class="form-error">"Account names are lower-case letters, digits, '_', '-' and '.'"</p>
                })}
            </details>
            {move || open.get().then(|| view! {
                <div class="console-container console-stage">
                    <iframe
                        id="hxc-frame"
                        class="console-iframe"
                        src=client()
                        allow="fullscreen; autoplay; clipboard-read; clipboard-write"
                        allowfullscreen=true
                    />
                </div>
            })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_says_what_happens() {
        let mut p = HostProbe {
            user: "alice".into(),
            own: true,
            headless: true,
            ..Default::default()
        };
        assert!(summary(&p).contains("headless desktop session"));
        p.headless = false;
        p.consent = true;
        p.session_type = Some("wayland".into());
        let s = summary(&p);
        assert!(
            s.contains("(Wayland)") && s.contains("asks for permission"),
            "{s}"
        );
        assert!(valid_user("") && valid_user("bob") && !valid_user("../x") && !valid_user("Bob"));
    }
}

//! Options tab: what the host does with this guest when it shuts down or restarts (save state, shut down, power off),
//! saving and resuming its state, hibernate, protection against deletion, remote play, and the host-wide settings.

use super::super::super::components::{Banner, Btn, Card};
use super::super::super::live::use_live;
use super::super::super::ui::{use_ui, DialogSpec};
use super::super::super::{clock, fmt, links};
use super::common::*;
use crate::api::{self, GuestPowerOverride};
use leptos::*;

#[component]
pub fn Options(id: String) -> impl IntoView {
    let ui = use_ui();
    let live = use_live();
    let gid = store_value(id);
    let guest = use_guest(move || gid.get_value());
    let pol = create_rw_signal(None::<api::GuestPolicyView>);
    let power = create_rw_signal(None::<api::PowerGuest>);
    let stop_sel = create_rw_signal(String::new());
    let hib_sel = create_rw_signal(String::new());
    let protected = create_rw_signal(false);
    let load = move || {
        let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
        spawn_local(async move {
            if let Ok(p) = api::guest_power_policy("vm", &id_now.clone()).await {
                stop_sel.put(p.overrides.stop_action.clone().unwrap_or_default());
                hib_sel.put(
                    match p.overrides.guest_hibernate {
                        Some(true) => "on",
                        Some(false) => "off",
                        None => "",
                    }
                    .to_string(),
                );
                pol.put(Some(p));
            }
            if let Ok(o) = api::power_overview().await {
                power.put(
                    o.guests
                        .into_iter()
                        .find(|g| g.id == id_now.clone() && g.kind == "vm"),
                );
            }
            if let Ok(p) = api::fetch_json::<serde_json::Value>(&format!(
                "/vms/{}/protection",
                urlencoding::encode(&id_now.clone())
            ))
            .await
            {
                protected.put(p["protected"].as_bool().unwrap_or(false));
            }
        });
    };
    load();
    let save_power = move |_| {
        let o = GuestPowerOverride {
            stop_action: Some(stop_sel.get_untracked()).filter(|s| !s.is_empty()),
            guest_hibernate: match hib_sel.get_untracked().as_str() {
                "on" => Some(true),
                "off" => Some(false),
                _ => None,
            },
            ..pol.get_untracked().map(|p| p.overrides).unwrap_or_default()
        };
        let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
        spawn_local(async move {
            match api::put_guest_power("vm", &id_now.clone(), &o).await {
                Ok(_) => ui.ok("Saved"),
                Err(e) => ui.bad(format!("Not saved: {}", err_text(&e))),
            }
            load();
        });
    };
    let set_protect = move |on: bool| {
        let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
        spawn_local(async move {
            match api::put_json::<serde_json::Value, _>(
                &format!("/vms/{}/protection", urlencoding::encode(&id_now.clone())),
                &serde_json::json!({"protected": on}),
            )
            .await
            {
                Ok(_) => {
                    protected.put(on);
                    ui.ok(if on {
                        "Protected: it cannot be deleted until you switch this off"
                    } else {
                        "Protection is off"
                    })
                }
                Err(e) => ui.bad(format!("Not changed: {}", err_text(&e))),
            }
        });
    };
    let state_act = move |what: &'static str| {
        let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
        spawn_local(async move {
            let id = id_now.clone();
            let r = match what {
                "save" => api::save_guest_state("vm", &id).await.map(|_| ()),
                "resume" => api::resume_guest_state("vm", &id).await.map(|_| ()),
                _ => api::discard_guest_state("vm", &id).await,
            };
            match r {
                Ok(()) => ui.ok(match what {
                    "save" => "State saved. The VM is stopped; Resume continues where it was.",
                    "resume" => "Resumed where it was",
                    _ => "Saved state discarded",
                }),
                Err(e) => ui.bad(format!("Not done: {}", err_text(&e))),
            }
            live.refresh();
            load();
        });
    };
    let hibernate = move |_| {
        ui.confirm(DialogSpec {
            title: "Hibernate the guest?".into(),
            body: "The guest operating system is asked to hibernate itself. Start the VM to wake it up where it was.".into(),
            confirm: "Hibernate".into(),
            danger: true,
            on_confirm: Callback::new(move |_| {
                ui.info("Asking the guest to hibernate…");
                let id_now = horcrux_ui_base::while_mounted!(gid.try_get_value());
                spawn_local(async move {
                    match api::hibernate_vm(&id_now.clone()).await { Ok(_) => ui.ok("The guest hibernated. Start the VM to resume it."), Err(e) => ui.bad(format!("Hibernate failed: {}", err_text(&e))) }
                    live.refresh();
                });
            }),
        });
    };
    view! {
        <div class="grid g2" data-testid="options">
            <Card title="When the host shuts down or restarts" icon="power">
                {move || pol.get().map(|p| view! {
                    <p data-testid="opt-effective">{format!("At the moment this VM will be: {}.", match p.effective.stop_action.as_str() { "save" => "saved, then resumed where it was", "shutdown" => "shut down cleanly", "poweroff" => "powered off", "none" => "left to end with the host", o => o })}
                        {p.host_stop_reason.clone().map(|r| view! { <span class="muted">{format!(" {r}")}</span> })}</p>
                })}
                <div class="frm">
                    <label for="opt-stop">"Do this"</label>
                    <select id="opt-stop" class="in" data-testid="opt-stop" on:change=move |e| stop_sel.set(event_target_value(&e))>
                        {[("", "The host's default"), ("save", "Save state (resume where it was)"), ("shutdown", "Shut down cleanly"), ("poweroff", "Power off"), ("none", "Nothing (it ends with the host)")].into_iter().map(|(v, l)| view! { <option value=v selected=move || stop_sel.get() == v>{l}</option> }).collect_view()}
                    </select>
                    <label for="opt-hib">"Guest hibernate"</label>
                    <select id="opt-hib" class="in" on:change=move |e| hib_sel.set(event_target_value(&e))>
                        {[("", "Node default"), ("on", "On"), ("off", "Off")].into_iter().map(|(v, l)| view! { <option value=v selected=move || hib_sel.get() == v>{l}</option> }).collect_view()}
                    </select>
                </div>
                <div class="row" style="margin-top:10px"><Btn kind="pri" testid="opt-save" on_click=Callback::new(save_power)>"Save"</Btn>
                    <a class="btn ghost" href="/system/power" rel=links::rel("/system/power")>"Host power settings"</a></div>
            </Card>
            <Card title="Saved state and hibernate" icon="pause">
                {move || match power.get() {
                    None => view! { <span class="muted">"Reading what the host can do…"</span> }.into_view(),
                    Some(p) => view! {
                        {match &p.saved {
                            Some(s) => view! { <p data-testid="opt-saved">{format!("State saved {} ({}).", clock::parse_iso(&s.saved_at).map(clock::date_time).unwrap_or_else(|| s.saved_at.clone()), s.size_bytes.map(fmt::bytes).unwrap_or_else(|| "size unknown".into()))}</p> }.into_view(),
                            None => view! { <p class="muted">"No saved state."</p> }.into_view(),
                        }}
                        {p.save_blocker.clone().filter(|_| p.saved.is_none()).map(|b| view! { <p class="muted small" data-testid="opt-blocker">{format!("Saving its state is not possible now: {b}")}</p> })}
                        <div class="row" style="flex-wrap:wrap">
                            <Btn sm=true testid="opt-save-state" disabled=Signal::derive(move || !p.can_save || !guest.get().is_some_and(|g| is_up(&g))) on_click=Callback::new(move |_| state_act("save"))>"Save state now"</Btn>
                            {p.saved.is_some().then(|| view! { <Btn sm=true on_click=Callback::new(move |_| state_act("resume"))>"Resume"</Btn><Btn sm=true on_click=Callback::new(move |_| state_act("discard"))>"Discard"</Btn> })}
                            <Btn sm=true testid="opt-hibernate" disabled=Signal::derive(move || !guest.get().is_some_and(|g| is_up(&g))) on_click=Callback::new(hibernate)>"Hibernate now"</Btn>
                        </div>
                    }.into_view(),
                }}
            </Card>
            <Card title="Protection" icon="lock">
                <label class="row"><input type="checkbox" class="cb" data-testid="opt-protect" prop:checked=move || protected.get() on:change=move |e| set_protect(event_target_checked(&e))/>"Protect from deletion"</label>
                <p class="muted small">"A protected VM cannot be deleted until this is switched off. Backups and snapshots keep working."</p>
            </Card>
            <Card title="Remote play" icon="vol">
                <p class="muted">"Stream games from this VM with the remote play settings and checklist."</p>
                <a class="btn" data-testid="opt-remote-play" href=move || format!("/vms/{}/remote-play", gid.get_value()) rel="external">"Open remote play settings"</a>
            </Card>
            {move || guest.get().filter(|g| g.failed.is_some()).map(|g| view! { <Banner kind="crit"><b>"Last start failed. "</b>{g.failed.clone()}</Banner> })}
        </div>
    }
}

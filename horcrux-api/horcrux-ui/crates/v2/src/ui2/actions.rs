//! Guest power actions shared by the tree, the palette and (later) the guest pages. Every one says what will happen
//! first (a dialog for anything that stops something), then reports the real result in a toast, then refreshes `Live`.

use super::live::{Guest, Kind, Live};
use super::ui::{DialogSpec, Ui};
use crate::api;
use leptos::*;

pub fn start(ui: Ui, live: Live, g: Guest) {
    spawn_local(async move {
        let r = match g.kind {
            Kind::Vm => api::start_vm(&g.id).await,
            Kind::Ct => api::start_container(&g.id).await,
        };
        match r {
            Ok(()) => ui.ok(format!("Starting {}", g.name)),
            Err(e) => ui.bad(format!("{} did not start: {}", g.name, e.message)),
        }
        live.refresh();
    });
}

/// Ask first: shutting a guest down closes whatever runs in it.
pub fn shutdown(ui: Ui, live: Live, g: Guest) {
    let name = g.name.clone();
    ui.confirm(DialogSpec {
        title: format!("Shut down {name}?"),
        body: match g.kind {
            Kind::Vm => "The guest gets a normal shutdown request, like pressing the power button. If it ignores it, nothing is forced; it stays running and you can stop it hard from its page.".into(),
            Kind::Ct => "The container is stopped. Programs inside it end.".into(),
        },
        confirm: "Shut down".into(),
        danger: true,
        on_confirm: Callback::new(move |_| {
            let g = g.clone();
            spawn_local(async move {
                let r = match g.kind {
                    Kind::Vm => api::shutdown_vm(&g.id, 120, false).await.map(|_| ()),
                    Kind::Ct => api::stop_container(&g.id).await,
                };
                match r {
                    Ok(()) => ui.info(format!("Shutting down {}", g.name)),
                    Err(e) => ui.bad(format!("{} did not shut down: {}", g.name, e.message)),
                }
                live.refresh();
            });
        }),
    });
}

//! Shared helpers of the guest pages: the guest from the live store, power actions with their dialogs, small formatters.

use super::super::super::actions;
use super::super::super::components::StatusChip;
use super::super::super::links;
use super::super::super::live::{use_live, GState, Guest, Kind, Live};
use super::super::super::ui::{use_ui, DialogSpec, MenuEntry, MenuItem, Ui};
use crate::api::{self, ApiError};
use leptos::*;

/// The error text the node gave, with the HTTP wrapper trimmed.
pub fn err_text(e: &ApiError) -> String {
    let m = e.message.trim();
    m.strip_prefix("Error: ").unwrap_or(m).to_string()
}

pub fn state_chip(g: &Guest) -> View {
    view! { <StatusChip state=g.state.class() label=g.state.label()/> }.into_view()
}

/// A memory size the way a person types it: "512 MiB", "4 GiB", "1.5 GiB" (whole MiB below a GiB, no trailing ".0").
pub fn size(mb: u64) -> String {
    if mb < 1024 {
        format!("{mb} MiB")
    } else if mb.is_multiple_of(1024) {
        format!("{} GiB", mb / 1024)
    } else {
        format!("{:.1} GiB", mb as f64 / 1024.0)
    }
}

/// "1.2 GiB of 4 GiB" or just the configured size when it is not measured.
pub fn mem_text(g: &Guest) -> String {
    match (g.mem_used_mb, g.mem_mb) {
        (Some(u), t) if t > 0 => format!("{} of {}", size(u), size(t)),
        (None, t) if t > 0 => size(t),
        _ => "no limit".into(),
    }
}

pub fn mem_pct(g: &Guest) -> Option<f64> {
    match (g.mem_used_mb, g.mem_mb) {
        (Some(u), t) if t > 0 => Some(u as f64 * 100.0 / t as f64),
        _ => None,
    }
}

pub fn tone(p: f64) -> &'static str {
    if p >= 90.0 {
        "crit"
    } else if p >= 75.0 {
        "warn"
    } else {
        ""
    }
}

pub fn is_up(g: &Guest) -> bool {
    matches!(g.state, GState::Running | GState::Paused)
}

/// The VM `id` from the live store (reactive).
pub fn use_guest(id: impl Fn() -> String + Copy + 'static) -> Memo<Option<Guest>> {
    let live = use_live();
    create_memo(move |_| {
        let id = id();
        live.guests
            .with(|g| g.iter().find(|x| x.id == id && x.kind == Kind::Vm).cloned())
    })
}

/// `set` that does nothing when the page was left while a request was still in flight (a plain `set` would panic).
pub trait Put<T> {
    fn put(&self, v: T);
}
impl<T> Put<T> for RwSignal<T> {
    fn put(&self, v: T) {
        let _ = self.try_set(v);
    }
}

/// A card slot made from a view function.
pub fn frag(f: impl Fn() -> View + 'static) -> ChildrenFn {
    std::rc::Rc::new(move || Fragment::new(vec![f()]))
}

/// A dialog with a title, a body, a problem line and Cancel / confirm.
#[component]
pub fn FormDialog(
    #[prop(into)] title: String,
    #[prop(into)] confirm: MaybeSignal<String>,
    #[prop(optional)] danger: bool,
    busy: RwSignal<bool>,
    problem: RwSignal<Option<String>>,
    on_close: Callback<()>,
    on_confirm: Callback<()>,
    children: Children,
) -> impl IntoView {
    view! {
        <div class="scrim" on:click=move |e| { if event_target::<web_sys::Element>(&e).class_list().contains("scrim") { on_close.call(()) } }>
            <div class="modal" role="dialog" aria-modal="true" aria-label=title.clone() data-testid="form-dialog">
                <h3>{title.clone()}</h3>
                {children()}
                {move || problem.get().map(|p| view! { <div class="fielderr" role="alert" data-testid="dialog-problem">{p}</div> })}
                <div class="ft">
                    <button class="btn" type="button" on:click=move |_| on_close.call(())>"Cancel"</button>
                    <button class=if danger { "btn danger" } else { "btn pri" } type="button" data-testid="dialog-confirm"
                        disabled=move || busy.get() on:click=move |_| on_confirm.call(())>
                        {move || if busy.get() { "Working…".to_string() } else { confirm.get() }}
                    </button>
                </div>
            </div>
        </div>
    }
}

/// Dialogs that need a field: clone, template, delete. One signal per page, drawn by `GuestDialogs`.
#[derive(Clone, PartialEq)]
pub enum Dialog {
    Clone(Guest),
    Template(Guest),
    Delete(Guest),
}

#[derive(Clone, Copy)]
pub struct Dlg(pub RwSignal<Option<Dialog>>);

pub fn provide_dlg() -> Dlg {
    let d = Dlg(create_rw_signal(None));
    provide_context(d);
    d
}

pub fn use_dlg() -> Dlg {
    use_context::<Dlg>().expect("Dlg is provided by the page")
}

/// Everything an action needs, taken once while the component is built (event handlers have no reactive owner).
#[derive(Clone, Copy)]
pub struct Ctx {
    pub ui: Ui,
    pub live: Live,
    pub dlg: Dlg,
}

impl Ctx {
    pub fn get() -> Self {
        Ctx {
            ui: use_ui(),
            live: use_live(),
            dlg: use_dlg(),
        }
    }
}

/// Hard stop and reset: say what is lost first.
pub fn confirm_hard(cx: Ctx, g: Guest, hard: bool) {
    let (ui, live) = (cx.ui, cx.live);
    let name = g.name.clone();
    ui.confirm(DialogSpec {
        title: if hard {
            format!("Force {name} off?")
        } else {
            format!("Reset {name}?")
        },
        body: if hard {
            "The guest is stopped at once, like pulling the power plug. Data it had not written to disk is lost.".into()
        } else {
            "The guest restarts at once, like pressing the reset button. Data it had not written to disk is lost.".into()
        },
        confirm: if hard { "Force off".into() } else { "Reset".into() },
        danger: true,
        on_confirm: Callback::new(move |_| {
            let g = g.clone();
            spawn_local(async move {
                let r = if hard {
                    api::stop_vm(&g.id).await
                } else {
                    api::reset_vm(&g.id).await.map(|_| ())
                };
                match r {
                    Ok(()) => ui.ok(if hard {
                        format!("{} is off", g.name)
                    } else {
                        format!("{} was reset", g.name)
                    }),
                    Err(e) => ui.bad(format!("{}: {}", g.name, err_text(&e))),
                }
                live.refresh();
            });
        }),
    });
}

pub fn reboot(cx: Ctx, g: Guest) {
    let (ui, live) = (cx.ui, cx.live);
    ui.confirm(DialogSpec {
        title: format!("Restart {}?", g.name),
        body: "The guest gets a normal restart request. If it ignores it, nothing is forced: use Reset from the menu.".into(),
        confirm: "Restart".into(),
        danger: true,
        on_confirm: Callback::new(move |_| {
            let g = g.clone();
            spawn_local(async move {
                match api::reboot_vm(&g.id).await {
                    Ok(_) => ui.info(format!("{} is restarting", g.name)),
                    Err(e) => ui.bad(format!("{} did not restart: {}", g.name, err_text(&e))),
                }
                live.refresh();
            });
        }),
    });
}

pub fn pause_resume(cx: Ctx, g: Guest) {
    let (ui, live) = (cx.ui, cx.live);
    spawn_local(async move {
        let paused = g.state == GState::Paused;
        let r = if paused {
            api::resume_vm(&g.id).await
        } else {
            api::pause_vm(&g.id).await
        };
        match r {
            Ok(_) => ui.ok(if paused {
                format!("{} is running again", g.name)
            } else {
                format!("{} is paused", g.name)
            }),
            Err(e) => ui.bad(format!("{}: {}", g.name, err_text(&e))),
        }
        live.refresh();
    });
}

fn item(text: &str, icon: &'static str, f: impl Fn() + 'static) -> MenuEntry {
    MenuEntry::Item(MenuItem::new(text, f).icon(icon))
}
fn danger(text: &str, icon: &'static str, f: impl Fn() + 'static) -> MenuEntry {
    MenuEntry::Item(MenuItem::new(text, f).icon(icon).danger())
}

/// What the old list had as extra buttons: gaming VM, the four importers and the Incus instances (their pages stay as they are).
pub fn more_menu() -> Vec<MenuEntry> {
    let go = |text: &'static str, icon: &'static str, path: &'static str| {
        MenuEntry::Item(MenuItem::new(text, move || links::go(path)).icon(icon))
    };
    vec![
        go("New gaming VM", "play", "/vms/gaming/new"),
        MenuEntry::Sep,
        go("Import OVF / OVA", "file", "/vms/import-ovf"),
        go("Import from ESXi", "file", "/vms/import-esxi"),
        go("Import from libvirt", "file", "/vms/import-libvirt"),
        go("Import from Proxmox", "file", "/vms/import-proxmox"),
        MenuEntry::Sep,
        go("Incus instances", "vm", "/vms/incus"),
    ]
}

/// Every action a guest has, as menu entries (list row menu and guest header menu).
pub fn menu_for(cx: Ctx, g: &Guest) -> Vec<MenuEntry> {
    let (ui, live, dlg) = (cx.ui, cx.live, cx.dlg);
    let mut v: Vec<MenuEntry> = Vec::new();
    let up = is_up(g);
    let vm = g.kind == Kind::Vm;
    if !up {
        let g2 = g.clone();
        v.push(item("Start", "play", move || {
            actions::start(ui, live, g2.clone())
        }));
    } else {
        let g2 = g.clone();
        v.push(item("Shut down", "power", move || {
            actions::shutdown(ui, live, g2.clone())
        }));
        if vm {
            let g2 = g.clone();
            v.push(item("Restart", "reboot", move || reboot(cx, g2.clone())));
            let g2 = g.clone();
            v.push(item(
                if g.state == GState::Paused {
                    "Resume"
                } else {
                    "Pause"
                },
                "pause",
                move || pause_resume(cx, g2.clone()),
            ));
            let g2 = g.clone();
            v.push(danger("Reset (hard)", "reboot", move || {
                confirm_hard(cx, g2.clone(), false)
            }));
        }
        let g2 = g.clone();
        v.push(danger("Force off", "stop", move || {
            confirm_hard(cx, g2.clone(), true)
        }));
    }
    v.push(MenuEntry::Sep);
    let g2 = g.clone();
    v.push(item("Open console", "console", move || {
        links::go(&links::console(&g2))
    }));
    if vm {
        let g2 = g.clone();
        v.push(item("Snapshots", "snap", move || {
            links::go(&format!("/vms/{}/snapshots", g2.id))
        }));
        let g2 = g.clone();
        v.push(item("Back up", "backup", move || {
            links::go(&format!("/vms/{}/backup", g2.id))
        }));
        let g2 = g.clone();
        v.push(item("Clone", "copy", move || {
            dlg.0.set(Some(Dialog::Clone(g2.clone())))
        }));
        let g2 = g.clone();
        let mut t = MenuItem::new("Make template", move || {
            dlg.0.set(Some(Dialog::Template(g2.clone())))
        })
        .icon("file");
        if up || g.state == GState::Paused {
            // the node refuses it: a template is made from a stopped VM's disk
            t = t.disabled(true).hint("stop it first");
        }
        v.push(MenuEntry::Item(t));
        v.push(MenuEntry::Sep);
        let g2 = g.clone();
        v.push(danger("Delete", "trash", move || {
            dlg.0.set(Some(Dialog::Delete(g2.clone())))
        }));
    }
    v
}

/// The dialogs with fields: clone, template, delete. Drawn once per page.
#[component]
pub fn GuestDialogs() -> impl IntoView {
    let dlg = use_dlg();
    let ui = use_ui();
    let live = use_live();
    let name = create_rw_signal(String::new());
    let full = create_rw_signal(true);
    let start = create_rw_signal(false);
    let purge = create_rw_signal(true);
    let busy = create_rw_signal(false);
    let problem = create_rw_signal(None::<String>);
    create_effect(move |_| {
        if let Some(d) = dlg.0.get() {
            problem.set(None);
            busy.set(false);
            match d {
                Dialog::Clone(g) => name.set(format!("{}-clone", g.name)),
                Dialog::Template(g) => name.set(format!("{}-template", g.name)),
                Dialog::Delete(_) => name.set(String::new()),
            }
        }
    });
    view! {
        {move || dlg.0.get().map(|d| {
            let close = Callback::new(move |_| dlg.0.set(None));
            match d {
                Dialog::Clone(g) => {
                    let gid = g.id.clone();
                    let title = format!("Clone {}", g.name);
                    let running = is_up(&g);
                    view! {
                        <FormDialog title=title confirm="Clone" busy=busy problem=problem on_close=close
                            on_confirm=Callback::new(move |_| {
                                let n = name.get_untracked();
                                if n.trim().is_empty() { problem.set(Some("Give the clone a name.".into())); return; }
                                let (gid, full_now, st) = (gid.clone(), full.get_untracked(), start.get_untracked());
                                busy.set(true);
                                spawn_local(async move {
                                    match api::clone_vm(&gid, &n, if full_now { "full" } else { "linked" }, st).await {
                                        Ok(v) => { dlg.0.put(None); ui.ok(format!("Cloned as {} ({})", v.name, v.id)); live.refresh(); links::go(&format!("/vms/{}", v.id)); }
                                        Err(e) => { busy.put(false); problem.put(Some(err_text(&e))); }
                                    }
                                });
                            })>
                            <div class="frm">
                                <label for="clone-name">"Name"</label>
                                <input id="clone-name" class="in full" data-testid="clone-name" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                                <label>"Copy"</label>
                                <select class="in" data-testid="clone-mode" on:change=move |e| full.set(event_target_value(&e) == "full")>
                                    <option value="full" selected>"Full copy (independent)"</option>
                                    <option value="linked">"Linked (small, needs the original's disk)"</option>
                                </select>
                                <label>"Start"</label>
                                <label class="row"><input type="checkbox" class="cb" on:change=move |e| start.set(event_target_checked(&e))/>"Start the clone when it is ready"</label>
                            </div>
                            {running.then(|| view! { <p class="muted small">"The VM is running: the clone is made from its disks as they are now (like a power cut), not from memory."</p> })}
                        </FormDialog>
                    }.into_view()
                }
                Dialog::Template(g) => {
                    let gid = g.id.clone();
                    view! {
                        <FormDialog title=format!("Make a template of {}", g.name) confirm="Create template" busy=busy problem=problem on_close=close
                            on_confirm=Callback::new(move |_| {
                                let n = name.get_untracked();
                                if n.trim().is_empty() { problem.set(Some("Give the template a name.".into())); return; }
                                let gid = gid.clone();
                                busy.set(true);
                                spawn_local(async move {
                                    let req = api::CreateTemplateRequest { name: n.trim().to_string(), description: None, source_vm_id: gid };
                                    match api::create_template(req).await {
                                        Ok(t) => { dlg.0.put(None); ui.ok(format!("Template {} created. Deploy it from Templates.", t.name)); }
                                        Err(e) => { busy.put(false); problem.put(Some(err_text(&e))); }
                                    }
                                });
                            })>
                            <div class="frm">
                                <label for="tpl-name">"Template name"</label>
                                <input id="tpl-name" class="in full" data-testid="template-name" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                            </div>
                            <p class="muted small">"The VM stays as it is. The template is a copy of its disks to deploy new VMs from."</p>
                        </FormDialog>
                    }.into_view()
                }
                Dialog::Delete(g) => {
                    let gid = g.id.clone();
                    let gname = g.name.clone();
                    let gname2 = g.name.clone();
                    let running = is_up(&g);
                    view! {
                        <FormDialog title=format!("Delete {}?", g.name) confirm="Delete" danger=true busy=busy problem=problem on_close=close
                            on_confirm=Callback::new(move |_| {
                                if name.get_untracked().trim() != gname { problem.set(Some("Type the name exactly to confirm.".into())); return; }
                                let (gid, p) = (gid.clone(), purge.get_untracked());
                                busy.set(true);
                                spawn_local(async move {
                                    let path = format!("/vms/{}?purge={}&destroy_unreferenced_disks={}", urlencoding::encode(&gid), p as u8, p as u8);
                                    match api::delete_json(&path).await {
                                        Ok(()) => { dlg.0.put(None); ui.ok("Deleted".to_string()); live.refresh(); links::go("/vms"); }
                                        Err(e) => { busy.put(false); problem.put(Some(err_text(&e))); }
                                    }
                                });
                            })>
                            <p class="muted">{if running { "It is running: it is stopped at once. " } else { "" }}"The VM and its disk images are removed from this node. This cannot be undone; backups and snapshots kept elsewhere stay."</p>
                            <div class="frm">
                                <label for="del-name">"Type its name"</label>
                                <input id="del-name" class="in full" data-testid="delete-name" placeholder=gname2 prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                                <label>"Disks"</label>
                                <label class="row"><input type="checkbox" class="cb" prop:checked=move || purge.get() on:change=move |e| purge.set(event_target_checked(&e))/>"Also delete the disk images and its other traces"</label>
                            </div>
                        </FormDialog>
                    }.into_view()
                }
            }
        })}
    }
}

/// A copy of a column list (a `Col` holds closures and is not `Clone`; the table takes its columns by value).
pub fn cols_clone<T: 'static>(
    c: &[super::super::super::components::Col<T>],
) -> Vec<super::super::super::components::Col<T>> {
    c.iter()
        .map(|c| {
            let r = c.render.clone();
            let mut n = super::super::super::components::Col::new(c.id, c.title, move |x: &T| r(x));
            n.sort = c.sort;
            n.hide_phone = c.hide_phone;
            n.right = c.right;
            n
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::size;

    #[test]
    fn sizes_read_the_way_they_are_typed() {
        assert_eq!(size(96), "96 MiB");
        assert_eq!(size(1023), "1023 MiB");
        assert_eq!(size(1024), "1 GiB");
        assert_eq!(size(4096), "4 GiB");
        assert_eq!(size(1536), "1.5 GiB");
    }
}

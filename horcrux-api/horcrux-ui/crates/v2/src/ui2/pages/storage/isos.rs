//! Storage > ISOs & images (`/storage/isos`): paste a URL (one field, one click) or upload from this computer; progress is
//! shown while it downloads and the finished file is listed with its real size. Delete asks first.

use super::super::super::components::{
    Btn, Col, DataTable, EmptyState, ErrorState, Seg, Skeleton, SortState, StatusChip,
};
use super::super::super::fmt;
use super::super::super::ui::{use_ui, DialogSpec};
use super::common::{err_text, picked_file, FormError, StorageHead};
use crate::api::{self, IsoFile};
use leptos::*;
use std::cmp::Ordering;
use std::rc::Rc;

/// (chip state, word) of an image: what the node says about it.
pub fn iso_state(i: &IsoFile) -> (&'static str, String) {
    if let Some(e) = &i.error {
        ("failed", format!("Failed: {e}"))
    } else if i.downloading {
        ("info", "Downloading".to_string())
    } else {
        ("ok", "Ready".to_string())
    }
}

/// A file name for a URL when the person gave none: the last path segment without query or fragment.
pub fn name_from_url(u: &str) -> Option<String> {
    let path = u.split(['?', '#']).next()?;
    let last = path.rsplit('/').next()?.trim();
    (!last.is_empty() && last.contains('.')).then(|| last.to_string())
}

fn by_name(a: &IsoFile, b: &IsoFile) -> Ordering {
    a.name.to_lowercase().cmp(&b.name.to_lowercase())
}
fn by_size(a: &IsoFile, b: &IsoFile) -> Ordering {
    a.size.cmp(&b.size)
}

#[component]
pub fn IsosPage() -> impl IntoView {
    let mounted = store_value(());
    let ui = use_ui();
    let tick = create_rw_signal(0u32);
    let isos = create_local_resource(move || tick.get(), |_| async { api::list_isos().await });
    let opts = create_local_resource(|| (), |_| async { api::get_vm_host_options().await });
    let list = Signal::derive(move || isos.get().and_then(|r| r.ok()).unwrap_or_default());
    let sort: RwSignal<SortState> = create_rw_signal(("name", true));
    let mode = create_rw_signal("url");

    // while something downloads, look again every 2 s; say so when it ends
    let was_downloading = store_value(Vec::<String>::new());
    create_effect(move |_| {
        let l = list.get();
        let now: Vec<String> = l
            .iter()
            .filter(|i| i.downloading)
            .map(|i| i.name.clone())
            .collect();
        for n in was_downloading.get_value() {
            if !now.contains(&n) {
                match l.iter().find(|i| i.name == n) {
                    Some(i) if i.error.is_some() => ui.bad(format!(
                        "{n} failed: {}",
                        i.error.clone().unwrap_or_default()
                    )),
                    Some(i) => ui.ok(format!("{n} is ready ({})", fmt::bytes(i.size))),
                    None => {}
                }
            }
        }
        was_downloading.set_value(now.clone());
        if !now.is_empty() {
            set_timeout(
                move || tick.update(|t| *t += 1),
                std::time::Duration::from_secs(2),
            );
        }
    });

    let storages = Signal::derive(move || {
        opts.get()
            .and_then(|r| r.ok())
            .map(|o| o.iso_storages)
            .unwrap_or_default()
    });
    let default_storage = Signal::derive(move || {
        opts.get()
            .and_then(|r| r.ok())
            .map(|o| o.default_iso_storage)
            .unwrap_or_default()
    });
    let iso_dir = Signal::derive(move || {
        opts.get()
            .and_then(|r| r.ok())
            .map(|o| o.iso_dir)
            .unwrap_or_default()
    });
    let storage = create_rw_signal(None::<String>);
    let chosen = move || storage.get().unwrap_or_else(|| default_storage.get());
    let url = create_rw_signal(String::new());
    let filename = create_rw_signal(String::new());
    let sha = create_rw_signal(String::new());
    let more = create_rw_signal(false);
    let busy = create_rw_signal(false);
    let err = create_rw_signal(None::<String>);
    let file = create_node_ref::<html::Input>();
    let sum = move || {
        let s = sha.get_untracked().trim().to_string();
        (!s.is_empty()).then_some(s)
    };

    let download = move || {
        err.set(None);
        let u = url.get_untracked().trim().to_string();
        if !(u.starts_with("http://") || u.starts_with("https://")) {
            err.set(Some(
                "Paste the address of the image: it starts with http:// or https://".into(),
            ));
            return;
        }
        let f = {
            let typed = filename.get_untracked().trim().to_string();
            if typed.is_empty() {
                None
            } else {
                Some(typed)
            }
        };
        let (st, sm) = (chosen(), sum());
        busy.set(true);
        spawn_local(async move {
            match api::download_iso(&u, f.as_deref(), &st, sm.as_deref()).await {
                Ok(i) => {
                    ui.info(format!(
                        "Downloading {}. Progress is shown in the list below.",
                        i.name
                    ));
                    url.set(String::new());
                    filename.set(String::new());
                    sha.set(String::new());
                }
                Err(e) => err.set(Some(err_text(&e))),
            }
            busy.set(false);
            tick.update(|t| *t += 1);
        });
    };
    let upload = move |_| {
        err.set(None);
        let Some(f) = picked_file(&file) else {
            err.set(Some("Choose an image file first".into()));
            return;
        };
        let (st, sm) = (chosen(), sum());
        busy.set(true);
        spawn_local(async move {
            let n = f.name();
            match api::upload_iso(&st, f, sm.as_deref()).await {
                Ok(i) => {
                    ui.ok(format!("{} uploaded ({})", i.name, fmt::bytes(i.size)));
                    if let Some(x) = mounted.try_with_value(|_| file.get()).flatten() {
                        x.set_value("");
                    }
                    sha.set(String::new());
                }
                Err(e) => err.set(Some(format!("{n} was not uploaded: {}", err_text(&e)))),
            }
            busy.set(false);
            tick.update(|t| *t += 1);
        });
    };

    let cols = move || -> Vec<Col<IsoFile>> {
        vec![
        Col::new("name", "Image", |i: &IsoFile| view! { <b data-testid="iso-name">{i.name.clone()}</b> }.into_view()).sort(by_name),
        Col::new("storage", "Stored in", |i: &IsoFile| {
            view! { <span class="muted">{if i.storage_name.is_empty() { "Image library".to_string() } else { i.storage_name.clone() }}</span> }.into_view()
        })
        .hide_phone(),
        Col::new("size", "Size", |i: &IsoFile| {
            view! { <span data-testid="iso-size">{if i.downloading { format!("{} so far", fmt::bytes(i.size)) } else { fmt::bytes(i.size) }}</span> }.into_view()
        })
        .sort(by_size)
        .right(),
        Col::new("state", "State", |i: &IsoFile| {
            let (s, w) = iso_state(i);
            view! {
                <StatusChip state=s label=w/>
                {i.downloading.then(|| view! { <span class="prog indet" style="margin-left:8px"><i></i></span> })}
            }
            .into_view()
        }),
        Col::new("path", "File", |i: &IsoFile| view! { <span class="mono faint trunc">{i.path.clone()}</span> }.into_view()).hide_phone(),
    ]
    };
    let actions: Rc<dyn Fn(&IsoFile) -> View> = Rc::new(move |i: &IsoFile| {
        let d = i.clone();
        view! {
            <button class="btn sm ghost danger" type="button" data-testid="iso-delete" disabled=i.downloading on:click=move |_| {
                let (n, s) = (d.name.clone(), d.storage.clone());
                ui.confirm(DialogSpec {
                    title: format!("Delete {n}?"),
                    body: "The image file is deleted from the storage. A VM whose CD drive points at it will not find it until you add it again.".into(),
                    confirm: "Delete image".into(),
                    danger: true,
                    on_confirm: Callback::new(move |_| {
                        let (n, s) = (n.clone(), s.clone());
                        spawn_local(async move {
                            match api::delete_iso(&n, &s).await {
                                Ok(()) => ui.ok(format!("{n} deleted")),
                                Err(e) => ui.bad(err_text(&e)),
                            }
                            tick.update(|t| *t += 1);
                        });
                    }),
                });
            }>"Delete"</button>
        }
        .into_view()
    });
    let sub = Signal::derive(move || {
        let l = list.get();
        if l.is_empty() {
            String::new()
        } else {
            format!(
                "{} · {}",
                fmt::plural(l.len(), "image"),
                fmt::bytes(l.iter().map(|i| i.size).sum())
            )
        }
    });
    let seg_mode: RwSignal<&'static str> = mode;
    view! {
        <div class="page" data-testid="isos-page">
            <StorageHead sub=sub/>
            <section class="card" style="margin-bottom:14px" data-testid="iso-add">
                <div class="card-h">"Add an image"<span class="grow"></span>
                    <Seg options=vec![("url", "From a URL"), ("file", "From this computer")] value=seg_mode/></div>
                <div class="card-b">
                    <FormError error=err/>
                    {move || if mode.get() == "url" {
                        view! {
                            <div class="toolbar" style="margin-bottom:6px">
                                <input class="in" style="flex:1;min-width:260px" type="url" placeholder="https://example.org/installer.iso" aria-label="Address of the image"
                                    data-testid="iso-url" prop:value=move || url.get()
                                    on:input=move |e| url.set(event_target_value(&e))
                                    on:keydown=move |e| if e.key() == "Enter" { e.prevent_default(); download() }/>
                                <Btn kind="pri" icon="up" testid="iso-download" disabled=busy on_click=Callback::new(move |_| download())>
                                    {move || if busy.get() { "Starting…" } else { "Download" }}
                                </Btn>
                            </div>
                            {move || name_from_url(&url.get()).filter(|_| filename.get().is_empty()).map(|n| view! { <p class="faint" style="margin:0 0 6px">{format!("It will be saved as {n}.")}</p> })}
                        }.into_view()
                    } else {
                        view! {
                            <div class="toolbar" style="margin-bottom:6px">
                                <input type="file" accept=".iso,.img" node_ref=file class="in" aria-label="Image file" data-testid="iso-file" style="height:auto;padding:3px 6px"/>
                                <Btn kind="pri" icon="up" testid="iso-upload" disabled=busy on_click=Callback::new(upload)>
                                    {move || if busy.get() { "Uploading…" } else { "Upload" }}
                                </Btn>
                                {move || busy.get().then(|| view! { <span class="prog indet"><i></i></span><span class="muted">"Writing the file to the storage…"</span> })}
                            </div>
                        }.into_view()
                    }}
                    <button class="btn sm ghost" type="button" data-testid="iso-more" on:click=move |_| more.update(|m| *m = !*m)>
                        {move || if more.get() { "Fewer options" } else { "More options: checksum, file name, storage" }}
                    </button>
                    {move || more.get().then(|| view! {
                        <div class="frm" style="margin-top:10px;max-width:720px">
                            <label for="iso-sha">"SHA-256 checksum"</label>
                            <input id="iso-sha" class="in full" placeholder="optional: the download is refused if it does not match" data-testid="iso-sha"
                                prop:value=move || sha.get() on:input=move |e| sha.set(event_target_value(&e))/>
                            {move || (mode.get() == "url").then(|| view! {
                                <label for="iso-fn">"Save as"</label>
                                <input id="iso-fn" class="in full" placeholder="installer.iso" data-testid="iso-filename"
                                    prop:value=move || filename.get() on:input=move |e| filename.set(event_target_value(&e))/>
                            })}
                            <label for="iso-st">"Store in"</label>
                            <select id="iso-st" class="in" data-testid="iso-storage" on:change=move |e| storage.set(Some(event_target_value(&e)))>
                                {move || { let cur = chosen(); storages.get().into_iter().map(|s| {
                                    let sel = s.id == cur;
                                    view! { <option value=s.id.clone() selected=sel>{format!("{} ({} GB free)", s.name, s.available)}</option> }
                                }).collect_view() }}
                            </select>
                        </div>
                    })}
                    <p class="faint" style="margin:8px 0 0">{move || format!("Images go to the image library{} unless you pick another storage.", if iso_dir.get().is_empty() { String::new() } else { format!(" ({})", iso_dir.get()) })}</p>
                </div>
            </section>
            {move || match isos.get() {
                None => view! { <Skeleton lines=4/> }.into_view(),
                Some(Err(e)) => view! {
                    <ErrorState title="Images could not be listed" what=err_text(&e) next="Try again; check that the storage is mounted.">
                        <Btn kind="pri" on_click=Callback::new(move |_| tick.update(|t| *t += 1))>"Try again"</Btn>
                    </ErrorState>
                }.into_view(),
                Some(Ok(l)) if l.is_empty() => view! {
                    <EmptyState icon="disk" title="No images yet" text="Paste the address of an installer above and press Download. VMs boot from these images."/>
                }.into_view(),
                Some(Ok(_)) => view! {
                    <div class="card"><DataTable rows=list cols=cols() key=|i: &IsoFile| format!("{}/{}", i.storage, i.name) sort=sort actions=actions.clone() testid="isos-table" label="Images"/></div>
                }.into_view(),
            }}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iso(downloading: bool, error: Option<&str>) -> IsoFile {
        IsoFile {
            name: "a.iso".into(),
            path: "/x/a.iso".into(),
            size: 1,
            downloading,
            error: error.map(|e| e.to_string()),
            storage: String::new(),
            storage_name: String::new(),
            task: None,
        }
    }

    #[test]
    fn state_words() {
        assert_eq!(iso_state(&iso(false, None)).1, "Ready");
        assert_eq!(iso_state(&iso(true, None)).1, "Downloading");
        assert!(iso_state(&iso(false, Some("checksum")))
            .1
            .starts_with("Failed"));
    }

    #[test]
    fn file_name_from_a_url() {
        assert_eq!(
            name_from_url("https://x.org/a/alpine-3.22.iso?x=1").as_deref(),
            Some("alpine-3.22.iso")
        );
        assert_eq!(name_from_url("https://x.org/download/"), None);
        assert_eq!(name_from_url("https://x.org/latest"), None);
    }
}

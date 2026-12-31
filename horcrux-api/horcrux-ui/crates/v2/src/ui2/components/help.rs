//! The `?` sheet. Shared keys first, then this product's `g` chords, then whatever the open page adds.

use super::super::ui::use_ui;
use leptos::*;

/// `g` then a letter, Horcrux. (Patronus lists its own in its sheet.)
pub const CHORDS: &[(&str, &str, &str)] = &[
    ("o", "Overview", "/"),
    ("g", "Guests", "/vms"),
    ("s", "Storage", "/storage"),
    ("n", "Network", "/network"),
    ("b", "Backups", "/backup"),
    ("u", "Updates", "/system/packages"),
];

#[component]
pub fn Help() -> impl IntoView {
    let ui = use_ui();
    view! {
        {move || ui.help.get().then(|| {
            let extra = ui.extra_shortcuts.get();
            view! {
                <div class="scrim" on:click=move |e| { if event_target::<web_sys::Element>(&e).class_list().contains("scrim") { ui.help.set(false) } }>
                    <div class="modal" role="dialog" aria-modal="true" aria-label="Keyboard shortcuts" data-testid="help" style="width:min(520px,94vw)">
                        <h3>"Keyboard"</h3>
                        <div class="helpgrid">
                            <span><kbd>"Ctrl K"</kbd></span><span>"Search guests, pages and actions"</span>
                            <span><kbd>"/"</kbd></span><span>"Filter the tree"</span>
                            <span><kbd>"["</kbd></span><span>"Hide or show the tree"</span>
                            <span><kbd>"T"</kbd></span><span>"Open or close the task list"</span>
                            <span><kbd>"C"</kbd></span><span>"Create a virtual machine"</span>
                            <span><kbd>"?"</kbd></span><span>"This sheet"</span>
                            <span><kbd>"Esc"</kbd></span><span>"Close the top layer"</span>
                            {CHORDS.iter().map(|(k, t, _)| view! { <span><kbd>"G"</kbd>" then "<kbd>{k.to_uppercase()}</kbd></span><span>{format!("Go to {t}")}</span> }).collect_view()}
                            {extra.into_iter().map(|(k, w)| view! { <span><kbd>{k}</kbd></span><span>{w}</span> }).collect_view()}
                        </div>
                        <p class="faint" style="margin-top:10px">"In a console, every key goes to the guest. Use the toolbar above it."</p>
                        <div class="ft"><button class="btn pri" type="button" on:click=move |_| ui.help.set(false)>"Close"</button></div>
                    </div>
                </div>
            }
        })}
    }
}

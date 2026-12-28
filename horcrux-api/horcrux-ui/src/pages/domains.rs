//! Domains (`/domains`): VMs cloned from read-only templates, each with a trust label drawn by the node.
//! API: `/api/domains` (docs/DOMAINS.md). The label colour and text shown here come from the node's signed record;
//! the colour is never the only signal: the text and the colour name are always written out.
use crate::api;
use horcrux_common::domain::{
    Class, CreateDomain, Domain, DomainView, Label, SetLabel, Template, TemplateSource,
    TemplateUpdate, Trust,
};
use leptos::*;

const CLASSES: [(&str, Class); 6] = [
    ("work", Class::Work),
    ("personal", Class::Personal),
    ("vault", Class::Vault),
    ("untrusted", Class::Untrusted),
    ("disposable", Class::Disposable),
    ("custom", Class::Custom),
];
const TRUSTS: [(&str, Trust); 6] = [
    ("red", Trust::Red),
    ("orange", Trust::Orange),
    ("yellow", Trust::Yellow),
    ("green", Trust::Green),
    ("blue", Trust::Blue),
    ("black", Trust::Black),
];

fn class_of(s: &str) -> Class {
    CLASSES
        .iter()
        .find(|(n, _)| *n == s)
        .map(|(_, c)| *c)
        .unwrap_or(Class::Custom)
}
fn trust_of(s: &str) -> Trust {
    TRUSTS
        .iter()
        .find(|(n, _)| *n == s)
        .map(|(_, t)| *t)
        .unwrap_or(Trust::Red)
}

/// Colour swatch + text + colour name. Colour comes from the node (palette), text is always shown.
#[component]
fn Chip(
    colour: String,
    on_colour: String,
    text: String,
    trust: &'static str,
    verified: bool,
) -> impl IntoView {
    let style = format!("--dom-c:{colour};--dom-f:{on_colour}");
    view! {
        <span class="dom-chip" style=style data-verified=verified.to_string()>
            <strong class="dom-chip-text">{text}</strong>
            <span class="dom-chip-colour">{trust}</span>
        </span>
    }
}

#[component]
pub fn DomainsPage() -> impl IntoView {
    let (doms, set_doms) = create_signal(Vec::<DomainView>::new());
    let (tpls, set_tpls) = create_signal(Vec::<Template>::new());
    let (error, set_error) = create_signal(None::<String>);
    let (notice, set_notice) = create_signal(None::<String>);
    let (loaded, set_loaded) = create_signal(false);
    let (busy, set_busy) = create_signal(false);
    // create form
    let (name, set_name) = create_signal(String::new());
    let (class, set_class) = create_signal("work".to_string());
    let (template, set_template) = create_signal(String::new());
    let (trust, set_trust) = create_signal(String::new());
    let (text, set_text) = create_signal(String::new());
    let (zone, set_zone) = create_signal(String::new());
    let (mem, set_mem) = create_signal("1024".to_string());
    let (cpus, set_cpus) = create_signal("1".to_string());
    let (home, set_home) = create_signal("10".to_string());
    // template forms
    let (t_name, set_t_name) = create_signal(String::new());
    let (t_src, set_t_src) = create_signal(String::new());

    let load_n = store_value(0u32);
    let reload = move || {
        let n = {
            load_n.update_value(|n| *n += 1);
            load_n.get_value()
        };
        spawn_local(async move {
            let d = api::fetch_json::<Vec<DomainView>>("/domains").await;
            let t = api::fetch_json::<Vec<Template>>("/domains/templates").await;
            if load_n.get_value() != n {
                return; // a newer load is in flight: never let an older answer land last
            }
            match (d, t) {
                (Ok(d), Ok(t)) => {
                    set_doms.set(d);
                    set_tpls.set(t);
                    set_error.set(None);
                }
                (Err(e), _) | (_, Err(e)) => set_error.set(Some(e.message)),
            }
            set_loaded.set(true);
        });
    };
    create_effect(move |_| reload());

    let act = move |what: String,
                    fut: std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<(), api::ApiError>>>,
    >| {
        set_busy.set(true);
        spawn_local(async move {
            match fut.await {
                Ok(()) => {
                    set_notice.set(Some(what));
                    set_error.set(None);
                }
                Err(e) => set_error.set(Some(e.message)),
            }
            set_busy.set(false);
            reload();
        });
    };

    let create = move |ev: ev::SubmitEvent| {
        ev.prevent_default();
        let c = class_of(&class.get());
        let label = (!trust.get().is_empty() || !text.get().trim().is_empty()).then(|| {
            let mut l: Label = c.default_label();
            if !trust.get().is_empty() {
                l.trust = trust_of(&trust.get());
            }
            if !text.get().trim().is_empty() {
                l.text = text.get().trim().to_string();
            }
            l
        });
        let req = CreateDomain {
            name: if c == Class::Disposable {
                String::new()
            } else {
                name.get().trim().to_string()
            },
            class: Some(c),
            template: template.get(),
            label,
            zone: (!zone.get().trim().is_empty()).then(|| zone.get().trim().to_string()),
            memory_mb: mem.get().parse().ok(),
            cpus: cpus.get().parse().ok(),
            home_gb: home.get().parse().ok(),
        };
        let n = req.name.clone();
        act(
            format!("Domain {n} created"),
            Box::pin(async move {
                api::post_json::<Domain, _>("/domains", &req)
                    .await
                    .map(|_| ())
            }),
        );
        set_name.set(String::new());
    };

    let add_template = move |ev: ev::SubmitEvent| {
        ev.prevent_default();
        let req = TemplateSource {
            name: t_name.get().trim().to_string(),
            source_path: t_src.get().trim().to_string(),
        };
        let n = req.name.clone();
        act(
            format!("Template {n} added"),
            Box::pin(async move {
                api::post_json::<Template, _>("/domains/templates", &req)
                    .await
                    .map(|_| ())
            }),
        );
    };

    let dom_ids = create_memo(move |_| {
        doms.get()
            .into_iter()
            .map(|v| v.domain.id)
            .collect::<Vec<String>>()
    });
    let tpl_names = create_memo(move |_| {
        tpls.get()
            .into_iter()
            .map(|t| t.name)
            .collect::<Vec<String>>()
    });

    view! {
        <div class="page domains">
            <div class="page-header"><h1>"Domains"</h1></div>
            <p class="help">
                "A domain is a VM cloned from a read-only template. Its root disk is rebuilt from the template's current version every time it starts; "
                "only its home disk is kept. The label (colour and text) is stored and signed by this node, and viewers show it outside the guest's picture. "
                "A vault has no network device at all. A disposable domain is deleted when it stops."
            </p>
            {move || notice.get().map(|n| view! { <div class="alert alert-info" id="dom-notice" role="status">{n}</div> })}
            {move || error.get().map(|e| view! { <div class="alert alert-error" id="dom-error" role="alert">{e}</div> })}

            <section class="card" id="dom-list">
                <div class="card-header"><h2>"Your domains"</h2>
                    <button type="button" id="dom-refresh" on:click=move |_| reload()>"Refresh"</button></div>
                {move || (loaded.get() && doms.get().is_empty()).then(|| view! {
                    <p class="empty" id="dom-empty">"No domain yet. Add a template below, then create a domain from it."</p>
                })}
                <ul class="dom-cards">
                <For each=move || dom_ids.get() key=|id| id.clone() children=move |id: String| {
                    // The card (and the open "Change label" form inside it) lives as long as the domain exists; a refresh only
                    // updates the parts that read `view`, so an open form, typed text and focus survive it.
                    let lookup = id.clone();
                    let view_of = Signal::derive(move || doms.get().into_iter().find(|v| v.domain.id == lookup));
                    let first = view_of.get_untracked().expect("domain card built from the list");
                    let (id_start, id_stop, id_del, id_lab) = (id.clone(), id.clone(), id.clone(), id.clone());
                    let (lab_trust, set_lab_trust) = create_signal(first.domain.label.trust.as_str().to_string());
                    let (lab_text, set_lab_text) = create_signal(first.domain.label.text.clone());
                    let running = move || view_of.get().is_some_and(|v| v.state == "running" || v.state == "paused");
                    view! {
                        <li class="dom-card" data-domain=first.domain.name.clone() data-state=move || view_of.get().map(|v| v.state).unwrap_or_default()>
                            {move || view_of.get().map(|v| {
                                let d = v.domain.clone();
                                let trust_name = d.label.trust.as_str();
                                let net = match &v.bridge {
                                    Some(b) => format!("network zone {} (bridge {b})", d.zone),
                                    None => "no network device".to_string(),
                                };
                                view! {
                                    <div class="dom-head">
                                        <Chip colour=v.colour.clone() on_colour=v.on_colour.clone() text=d.label.text.clone() trust=trust_name verified=v.verified/>
                                        <strong class="dom-name">{d.name.clone()}</strong>
                                        <span class="hx-badge">{d.class.as_str()}</span>
                                        <span class="hx-badge" data-role="state">{v.state.clone()}</span>
                                        {(!v.verified).then(|| view! { <span class="hx-badge hx-badge-error">"UNVERIFIED: not started"</span> })}
                                        {v.update_pending.then(|| view! { <span class="hx-badge hx-badge-warn">"template update applies at next start"</span> })}
                                    </div>
                                    <p class="dom-meta">
                                        {net}" · template "{d.template.clone()}" v"{d.template_version.to_string()}
                                        " · "{d.memory_mb.to_string()}" MB, "{d.cpus.to_string()}" CPU"
                                    </p>
                                }
                            })}
                            <div class="dom-actions">
                                <button type="button" class="dom-start" disabled=move || busy.get() || running()
                                    on:click=move |_| { let i = id_start.clone(); let n = i.clone();
                                        act(format!("Domain {n} started"), Box::pin(async move { api::post_json::<Domain, _>(&format!("/domains/{i}/start"), &()).await.map(|_| ()) })) }>"Start"</button>
                                <button type="button" class="dom-stop" disabled=move || busy.get() || !running()
                                    on:click=move |_| { let i = id_stop.clone(); let n = i.clone();
                                        act(format!("Domain {n} stopped"), Box::pin(async move { api::post_json::<serde_json::Value, _>(&format!("/domains/{i}/stop"), &()).await.map(|_| ()) })) }>"Stop"</button>
                                <a class="button dom-open" href=format!("/api/console/{id}/hxc") target="_blank" rel="noopener"
                                   aria-disabled=move || (!running()).to_string()>"Open console"</a>
                                <button type="button" class="dom-delete danger" disabled=move || busy.get() || running()
                                    on:click=move |_| {
                                        if !web_sys::window().and_then(|w| w.confirm_with_message("Delete this domain and its home volume?").ok()).unwrap_or(false) { return; }
                                        let i = id_del.clone(); let n = i.clone();
                                        act(format!("Domain {n} deleted"), Box::pin(async move { api::delete_json(&format!("/domains/{i}")).await })) }>"Delete"</button>
                            </div>
                            <details class="dom-label-edit">
                                <summary>"Change label"</summary>
                                <form class="form-row fields" on:submit=move |ev: ev::SubmitEvent| {
                                    ev.prevent_default();
                                    let i = id_lab.clone();
                                    let req = SetLabel { trust: trust_of(&lab_trust.get()), text: lab_text.get().trim().to_string() };
                                    act("Label saved and signed".into(), Box::pin(async move { api::put_json::<Domain, _>(&format!("/domains/{i}/label"), &req).await.map(|_| ()) }))
                                }>
                                    <div class="form-group"><label>"Colour"
                                        <select class="dom-lab-trust" on:change=move |ev| set_lab_trust.set(event_target_value(&ev)) prop:value=lab_trust>
                                            {TRUSTS.iter().map(|(n, _)| view! { <option value=*n>{*n}</option> }).collect_view()}
                                        </select></label></div>
                                    <div class="form-group"><label>"Text"
                                        <input class="dom-lab-text" type="text" maxlength="24" required prop:value=lab_text
                                            on:input=move |ev| set_lab_text.set(event_target_value(&ev))/></label></div>
                                    <button type="submit" disabled=move || busy.get()>"Save label"</button>
                                </form>
                            </details>
                        </li>
                    }
                }/>
                </ul>
            </section>

            <section class="card" id="dom-create">
                <h2>"Create a domain"</h2>
                <form class="form-row fields dom-form" on:submit=create>
                    <div class="form-group"><label for="dom-name">"Name"</label>
                        <input id="dom-name" type="text" required=move || class.get() != "disposable" prop:disabled=move || class.get() == "disposable" maxlength="31" pattern="[a-z0-9][a-z0-9\\-]*" placeholder="work" prop:value=name on:input=move |ev| set_name.set(event_target_value(&ev))/>
                        <small class="form-help">{move || if class.get() == "disposable" { "A disposable domain gets a random name: nothing it was called is kept or logged.".to_string() } else { "Lower-case letters, digits and '-', up to 31.".to_string() }}</small></div>
                    <div class="form-group"><label for="dom-class">"Class"</label>
                        <select id="dom-class" on:change=move |ev| set_class.set(event_target_value(&ev)) prop:value=class>
                            {CLASSES.iter().map(|(n, _)| view! { <option value=*n>{*n}</option> }).collect_view()}
                        </select></div>
                    <div class="form-group"><label for="dom-template">"Template"</label>
                        <select id="dom-template" required on:change=move |ev| set_template.set(event_target_value(&ev)) prop:value=template>
                            <option value="">"choose..."</option>
                            <For each=move || tpls.get() key=|t| format!("{}:{}", t.name, t.current) children=|t| view! { <option value=t.name.clone()>{format!("{} (v{})", t.name, t.current)}</option> }/>
                        </select></div>
                    <div class="form-group"><label for="dom-trust">"Label colour"</label>
                        <select id="dom-trust" on:change=move |ev| set_trust.set(event_target_value(&ev)) prop:value=trust>
                            <option value="">"class default"</option>
                            {TRUSTS.iter().map(|(n, _)| view! { <option value=*n>{*n}</option> }).collect_view()}
                        </select></div>
                    <div class="form-group"><label for="dom-text">"Label text"</label>
                        <input id="dom-text" type="text" maxlength="24" placeholder="class default" prop:value=text on:input=move |ev| set_text.set(event_target_value(&ev))/></div>
                    <div class="form-group"><label for="dom-zone">"Network zone"</label>
                        <input id="dom-zone" type="text" maxlength="8" pattern="[a-z0-9]{1,8}" placeholder="class default" prop:value=zone prop:disabled=move || class.get() == "vault" on:input=move |ev| set_zone.set(event_target_value(&ev))/>
                        <small class="form-help">{move || if class.get() == "vault" { "A vault has no network device.".to_string() } else { "Empty = the class default. none = no network device; otherwise 1 to 8 lower-case letters and digits. The bridge hxz-<zone> must exist when the domain starts.".to_string() }}</small></div>
                    <div class="form-group"><label for="dom-mem">"Memory (MB)"</label>
                        <input id="dom-mem" type="number" min="128" prop:value=mem on:input=move |ev| set_mem.set(event_target_value(&ev))/></div>
                    <div class="form-group"><label for="dom-cpus">"CPUs"</label>
                        <input id="dom-cpus" type="number" min="1" prop:value=cpus on:input=move |ev| set_cpus.set(event_target_value(&ev))/></div>
                    <div class="form-group"><label for="dom-home">"Home disk (GB)"</label>
                        <input id="dom-home" type="number" min="1" prop:value=home prop:disabled=move || class.get() == "disposable" on:input=move |ev| set_home.set(event_target_value(&ev))/></div>
                    <button type="submit" id="dom-create-btn" disabled=move || busy.get() || tpls.get().is_empty()>"Create"</button>
                </form>
                {move || tpls.get().is_empty().then(|| view! { <p class="help">"Add a template first."</p> })}
            </section>

            <section class="card" id="dom-templates">
                <h2>"Templates"</h2>
                <p class="help">"A template version is read-only once added. Updating adds a version; every domain uses it from its next start. Needs Sys.Modify."</p>
                <ul class="dom-cards">
                <For each=move || tpl_names.get() key=|n| n.clone() children=move |n: String| {
                    let n2 = n.clone();
                    let nn = n.clone();
                    let t = Signal::derive(move || tpls.get().into_iter().find(|t| t.name == nn));
                    let (src, set_src) = create_signal(String::new());
                    view! {
                        <li class="dom-card" data-template=n.clone()>
                            <div class="dom-head"><strong>{n.clone()}</strong>
                                <span class="hx-badge">{move || t.get().map(|t| format!("{:?}", t.backend).to_lowercase())}</span>
                                <span class="hx-badge">{move || t.get().map(|t| format!("current v{} of {}", t.current, t.versions.len()))}</span></div>
                            <form class="form-row fields" on:submit=move |ev: ev::SubmitEvent| {
                                ev.prevent_default();
                                let req = TemplateUpdate { source_path: src.get().trim().to_string() };
                                let n = n2.clone();
                                act(format!("Template {n} updated"), Box::pin(async move { api::post_json::<Template, _>(&format!("/domains/templates/{n}/update"), &req).await.map(|_| ()) }))
                            }>
                                <div class="form-group"><label>"New version from image path"
                                    <input class="tpl-update-src" type="text" required placeholder="/path/image.qcow2" prop:value=src on:input=move |ev| set_src.set(event_target_value(&ev))/></label></div>
                                <button type="submit" disabled=move || busy.get()>"Update"</button>
                            </form>
                        </li>
                    }
                }/>
                </ul>
                <form class="form-row fields" id="dom-template-add" on:submit=add_template>
                    <div class="form-group"><label for="tpl-name">"Name"</label>
                        <input id="tpl-name" type="text" required maxlength="31" pattern="[a-z0-9][a-z0-9\\-]*" prop:value=t_name on:input=move |ev| set_t_name.set(event_target_value(&ev))/></div>
                    <div class="form-group"><label for="tpl-src">"Image path on this node (qcow2 or raw)"</label>
                        <input id="tpl-src" type="text" required placeholder="/path/image.qcow2" prop:value=t_src on:input=move |ev| set_t_src.set(event_target_value(&ev))/></div>
                    <button type="submit" id="tpl-add-btn" disabled=move || busy.get()>"Add template"</button>
                </form>
            </section>
        </div>
    }
}

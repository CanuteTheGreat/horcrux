//! System > USB and sound (`/api/occlumency/svcvm`). Route: `/system/devices`.
//! What is plugged in behind the USB VM, the prompts waiting for you (a new keyboard asks first; storage goes only to the one domain you pick) and who may
//! play sound. Everything shown comes from the HOST's records; the text a device reports about itself is shown as text, never as markup.
use crate::api;
use leptos::*;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Clone, Debug, Default, Deserialize)]
struct Pending {
    id: String,
    kind: String,
    #[serde(default)]
    product: String,
    #[serde(default)]
    classes: Vec<String>,
    #[serde(default)]
    flags: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Known {
    key: String,
    #[serde(default)]
    verdict: String,
    #[serde(default)]
    product: String,
    #[serde(default)]
    classes: Vec<String>,
    #[serde(default)]
    grant: Option<Value>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct AudioRow {
    domain: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    play: bool,
    #[serde(default)]
    default_muted: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Overview {
    #[serde(default)]
    pending: Vec<Pending>,
    #[serde(default)]
    domains: Vec<String>,
    #[serde(default)]
    usb: Value,
    #[serde(default)]
    audio: Value,
    #[serde(default)]
    note: String,
    #[serde(default)]
    forwards: Value,
}

/// device keys hold `:` and `@` (vendor:product:serial@port): percent-encode everything but unreserved characters
fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn state_of(v: &Value) -> String {
    v.get("state")
        .and_then(|s| s.as_str())
        .unwrap_or("no status (supervisor not running)")
        .to_string()
}

#[component]
pub fn DevicesPage() -> impl IntoView {
    let (ov, set_ov) = create_signal(None::<Overview>);
    let (unavail, set_unavail) = create_signal(None::<api::Unavailable>);
    let (err, set_err) = create_signal(None::<String>);
    let load = move || {
        spawn_local(async move {
            match api::fetch_json::<Overview>("/occlumency/svcvm").await {
                Ok(x) => {
                    set_unavail.set(None);
                    set_ov.set(Some(x));
                }
                Err(e) => match e.unavailable() {
                    Some(u) => set_unavail.set(Some(u)),
                    None => set_err.set(Some(e.message)),
                },
            }
        });
    };
    create_effect(move |_| load());
    crate::poll::poll_every(std::time::Duration::from_secs(3), load);

    let act = move |path: String, body: Value, put: bool| {
        spawn_local(async move {
            let r = if put {
                api::put_json::<Value, _>(&path, &body).await.map(|_| ())
            } else {
                api::post_json::<Value, _>(&path, &body).await.map(|_| ())
            };
            match r {
                Ok(()) => set_err.set(None),
                Err(e) => set_err.set(Some(e.message)),
            }
            load();
        });
    };
    let forget = move |key: String| {
        spawn_local(async move {
            if let Err(e) =
                api::delete_json(&format!("/occlumency/svcvm/usb/devices/{}", enc(&key))).await
            {
                set_err.set(Some(e.message));
            }
            load();
        });
    };
    let forward_stop = move |key: String| {
        spawn_local(async move {
            if let Err(e) =
                api::delete_json(&format!("/occlumency/svcvm/usb/forwards/{}", enc(&key))).await
            {
                set_err.set(Some(e.message));
            }
            load();
        });
    };
    let mic_stop = move |domain: String| {
        spawn_local(async move {
            if let Err(e) = api::post_json::<Value, _>(&format!("/occlumency/svcvm/mic/{}/stop", enc(&domain)), &json!({})).await.map(|_| ()) {
                set_err.set(Some(e.message));
            }
            load();
        });
    };
    view! {
        <div class="page system-devices">
            <div class="page-header"><h1>"USB and sound"</h1></div>
            <p class="help">
                "USB controllers and the sound chip belong to two small helper VMs, not to the host. A keyboard or mouse you never used before waits for your answer here; "
                "a USB disk goes only to the one domain you choose, and only when the policy allows it or you say yes to the question drawn here; sound is muted for untrusted and vault domains until you allow it; recording with the microphone needs its own permission. "
                "What is tested and what is not: "<code>"docs/OCCLUMENCY-USB-AUDIO.md"</code>"."
            </p>
            {move || err.get().map(|m| view! { <div class="alert alert-error" id="devices-error"><pre style="white-space:pre-wrap;margin:0">{m}</pre></div> })}
            {move || unavail.get().map(|u| view! { <crate::components::UnavailableState info=u on_retry=Callback::new(move |_| load())/> })}
            {move || ov.get().map(|o| {
                let doms = o.domains.clone();
                let doms2 = o.domains.clone();
                let doms3 = o.domains.clone();
                let usb_state = state_of(&o.usb["status"]);
                let audio_state = state_of(&o.audio["status"]);
                // why a helper VM is not doing its job (an image that failed its check, a crash loop): plain words with the real reason, never hidden behind a state name
                let problems: Vec<String> = [&o.usb["message"], &o.audio["message"]]
                    .into_iter()
                    .filter_map(|m| m.as_str().map(str::to_string))
                    .collect();
                let known: Vec<Known> = serde_json::from_value(o.usb["known"].clone()).unwrap_or_default();
                let audio_rows: Vec<AudioRow> = serde_json::from_value(o.audio["domains"].clone()).unwrap_or_default();
                let devs: Vec<Value> = o.usb["devices"]["devices"].as_array().cloned().unwrap_or_default();
                let fw_sessions: Vec<Value> = o.forwards["sessions"].as_array().cloned().unwrap_or_default();
                let fw_asks: Vec<Value> = o.forwards["asks"].as_array().cloned().unwrap_or_default();
                let fw_notes: Vec<Value> = o.forwards["notices"].as_array().cloned().unwrap_or_default();
                let mic_rec: Vec<Value> = o.forwards["mic"]["recording"].as_array().cloned().unwrap_or_default();
                let mic_asks: Vec<Value> = o.forwards["mic"]["asks"].as_array().cloned().unwrap_or_default();
                let mic_notes: Vec<Value> = o.forwards["mic"]["notices"].as_array().cloned().unwrap_or_default();
                view! {
                    <section class="card" id="devices-state">
                        <h2>"Helper VMs"</h2>
                        <p>"USB VM: "<strong>{usb_state}</strong>", audio VM: "<strong>{audio_state}</strong>"."</p>
                        {problems.into_iter().map(|m| view! { <div class="alert alert-error" id="devices-vm-problem"><pre style="white-space:pre-wrap;margin:0">{m}</pre></div> }).collect_view()}
                        <p class="help">{o.note.clone()}</p>
                    </section>
                    <section class="card" id="devices-asks">
                        <h2>"Questions about USB devices"</h2>
                        {if fw_asks.is_empty() { view! { <p class="empty">"No question is waiting."</p> }.into_view() } else {
                            fw_asks.iter().map(|a| {
                                let id = a["id"].as_str().unwrap_or("").to_string();
                                let (i1, i2) = (id.clone(), id.clone());
                                view! {
                                    <div class="notice device-prompt" style="margin:.5rem 0;padding:.5rem;border:1px solid #888">
                                        <p><strong>"Send this USB device to domain "{a["domain"].as_str().unwrap_or("?").to_string()}"?"</strong></p>
                                        <p>{a["product"].as_str().unwrap_or("").to_string()}" ("{a["class"].as_str().unwrap_or("").to_string()}", "{a["vid"].as_str().unwrap_or("").to_string()}":"{a["pid"].as_str().unwrap_or("").to_string()}") "<code>{a["key"].as_str().unwrap_or("").to_string()}</code></p>
                                        <p class="help">"Only that domain will see the device. No answer in two minutes is no."</p>
                                        <button class="btn btn-primary" on:click=move |_| act(format!("/occlumency/svcvm/usb/forwards/{}/answer", enc(&i1)), json!({"yes": true}), false)>"Yes, send it"</button>" "
                                        <button class="btn" on:click=move |_| act(format!("/occlumency/svcvm/usb/forwards/{}/answer", enc(&i2)), json!({"yes": false}), false)>"No"</button>
                                    </div>
                                }
                            }).collect_view()
                        }}
                    </section>
                    <section class="card" id="devices-mic">
                        <h2>"Microphone"</h2>
                        {mic_rec.iter().map(|r| {
                            let d = r["domain"].as_str().unwrap_or("").to_string();
                            let d2 = d.clone();
                            view! { <div class="alert alert-error" id="devices-mic-recording" style="font-weight:bold">
                                "RECORDING: the microphone is being recorded for domain "{d}". "
                                <button class="btn" on:click=move |_| mic_stop(d2.clone())>"Stop recording"</button></div> }
                        }).collect_view()}
                        {mic_asks.iter().map(|a| {
                            let id = a["id"].as_str().unwrap_or("").to_string();
                            let (i1, i2) = (id.clone(), id.clone());
                            view! {
                                <div class="notice device-prompt" style="margin:.5rem 0;padding:.5rem;border:1px solid #888">
                                    <p><strong>"Let domain "{a["domain"].as_str().unwrap_or("?").to_string()}" record from the microphone?"</strong></p>
                                    <p class="help">"It stays on until you stop it or the policy says no. No answer in a minute is no."</p>
                                    <button class="btn btn-primary" on:click=move |_| act(format!("/occlumency/svcvm/usb/forwards/{}/answer", enc(&i1)), json!({"yes": true}), false)>"Yes, let it record"</button>" "
                                    <button class="btn" on:click=move |_| act(format!("/occlumency/svcvm/usb/forwards/{}/answer", enc(&i2)), json!({"yes": false}), false)>"No"</button>
                                </div>
                            }
                        }).collect_view()}
                        {(mic_rec.is_empty() && mic_asks.is_empty()).then(|| view! { <p class="empty">"No domain is recording and no question is waiting. Recording is off for every domain until the policy (a [[mic]] rule) allows it or asks."</p> })}
                        {mic_notes.into_iter().map(|n| view! { <p class="help" id="devices-mic-note">{n["text"].as_str().unwrap_or("").to_string()}</p> }).collect_view()}
                    </section>
                    <section class="card" id="devices-forwards">
                        <h2>"Devices sent to domains"</h2>
                        {if fw_sessions.is_empty() { view! { <p class="empty">"No device is sent to a domain."</p> }.into_view() } else {
                            fw_sessions.iter().filter(|s| s["state"] != "asking").map(|s| {
                                let key = s["key"].as_str().unwrap_or("").to_string();
                                let key2 = key.clone();
                                view! { <p><code>{key}</code>" goes to domain "<strong>{s["domain"].as_str().unwrap_or("?").to_string()}</strong>" ("{s["state"].as_str().unwrap_or("").to_string()}") "
                                    <button class="btn" on:click=move |_| forward_stop(key2.clone())>"Stop"</button></p> }
                            }).collect_view()
                        }}
                        {fw_notes.into_iter().map(|n| view! { <p class="help" id="devices-forward-note">{n["text"].as_str().unwrap_or("").to_string()}</p> }).collect_view()}
                    </section>
                    <section class="card" id="devices-pending">
                        <h2>"Waiting for you"</h2>
                        {if o.pending.is_empty() { view! { <p class="empty">"Nothing."</p> }.into_view() } else {
                            o.pending.iter().map(|p| {
                                let storage = p.kind == "storage" || p.kind == "composite";
                                let (i1, i2) = (p.id.clone(), p.id.clone());
                                let (choice, set_choice) = create_signal(doms.first().cloned().unwrap_or_default());
                                let options = doms.clone();
                                view! {
                                    <div class="notice device-prompt" style="margin:.5rem 0;padding:.5rem;border:1px solid #888">
                                        <p><strong>{match p.kind.as_str() {
                                            "new-input" => "A keyboard or mouse you have not used before",
                                            "class-changed" => "A device you approved now behaves differently",
                                            "composite" => "A USB disk that also pretends to be a keyboard",
                                            _ => "A USB disk",
                                        }}</strong>": "{p.product.clone()}" ("{p.classes.join(", ")}")"</p>
                                        {(!p.flags.is_empty()).then(|| view! { <p class="notice">"Flags: "{p.flags.join(", ")}</p> })}
                                        {storage.then(|| view! {
                                            <p>"Give it to: "
                                            <select on:change=move |e| set_choice.set(event_target_value(&e))>
                                                {options.iter().map(|d| view! { <option value=d.clone()>{d.clone()}</option> }).collect_view()}
                                            </select>" (only this domain will see it)"</p>
                                        })}
                                        <button class="btn btn-primary" on:click=move |_| {
                                            let body = if storage { json!({"domain": choice.get_untracked(), "read_only": false}) } else { json!({}) };
                                            act(format!("/occlumency/svcvm/usb/pending/{}/allow", i1), body, false)
                                        }>"Allow"</button>" "
                                        <button class="btn" on:click=move |_| act(format!("/occlumency/svcvm/usb/pending/{}/deny", i2), json!({}), false)>"Deny"</button>
                                    </div>
                                }
                            }).collect_view()
                        }}
                    </section>
                    <section class="card" id="devices-usb">
                        <h2>"Plugged in"</h2>
                        <table class="table"><thead><tr><th>"Port"</th><th>"Device"</th><th>"Kind"</th><th>"Decision"</th><th>"Send to a domain"</th></tr></thead><tbody>
                        {devs.into_iter().map(|d| {
                            let key = d["key"].as_str().unwrap_or("").to_string();
                            let forwardable = d["classes"].as_array().is_some_and(|c| c.len() == 1 && c[0] == "storage");
                            let (choice, set_choice) = create_signal(doms3.first().cloned().unwrap_or_default());
                            let options = doms3.clone();
                            view! { <tr>
                            <td>{d["path"].as_str().unwrap_or("").to_string()}</td>
                            <td>{d["product"].as_str().unwrap_or("").to_string()}</td>
                            <td>{d["classes"].to_string()}</td>
                            <td>{d["decision"].as_str().unwrap_or("").to_string()}" "{d["reason"].as_str().unwrap_or("").to_string()}</td>
                            <td>{forwardable.then(|| view! {
                                <select on:change=move |e| set_choice.set(event_target_value(&e))>
                                    {options.iter().map(|x| view! { <option value=x.clone()>{x.clone()}</option> }).collect_view()}
                                </select>" "
                                <button class="btn" on:click=move |_| act("/occlumency/svcvm/usb/forward".to_string(), json!({"key": key.clone(), "domain": choice.get_untracked()}), false)>"Send"</button>
                            })}</td>
                        </tr> } }).collect_view()}
                        </tbody></table>
                        <h3>"Devices you decided about"</h3>
                        <table class="table"><thead><tr><th>"Device"</th><th>"Answer"</th><th>"Domain"</th><th></th></tr></thead><tbody>
                        {known.into_iter().map(|k| { let key = k.key.clone(); let key2 = k.key.clone(); let has_grant = k.grant.is_some();
                            let grant = k.grant.as_ref().and_then(|g| g["domain"].as_str()).unwrap_or("-").to_string();
                            view! { <tr>
                                <td>{k.product.clone()}" ("{k.classes.join(", ")}") "<code>{k.key.clone()}</code></td>
                                <td>{k.verdict.clone()}</td><td>{grant}</td>
                                <td>{has_grant.then(|| view! { <button class="btn" on:click=move |_| act(format!("/occlumency/svcvm/usb/devices/{}/revoke", enc(&key2)), json!({}), false)>"Take away"</button> })}" "
                                    <button class="btn" on:click=move |_| forget(key.clone())>"Forget"</button></td>
                            </tr> } }).collect_view()}
                        </tbody></table>
                    </section>
                    <section class="card" id="devices-audio">
                        <h2>"Sound"</h2>
                        <table class="table"><thead><tr><th>"Domain"</th><th>"Label"</th><th>"May play"</th><th></th></tr></thead><tbody>
                        {audio_rows.into_iter().map(|a| { let (d1, p) = (a.domain.clone(), a.play); view! { <tr>
                            <td>{a.domain.clone()}</td><td>{a.label.clone()}</td>
                            <td>{if a.play { "yes" } else if a.default_muted { "no (muted by default)" } else { "no" }}</td>
                            <td><button class="btn" on:click=move |_| act(format!("/occlumency/svcvm/audio/{}", d1), json!({"play": !p}), true)>{if a.play { "Mute" } else { "Allow" }}</button></td>
                        </tr> } }).collect_view()}
                        </tbody></table>
                        <p class="help">{format!("{} domain(s) known to the host.", doms2.len())}</p>
                    </section>
                }
            })}
        </div>
    }
}

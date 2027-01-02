//! What the owner can do, in one place, for the CLI and the API: answer a prompt, forget a device, set the audio rule of a domain, and read the whole picture.
//! Every change goes through the store lock and is written to the audit log with who did it.

use crate::audio::{self, DomainRef};
use crate::config::Config;
use crate::store::{FwdCmd, Store, Verdict, MAX_CMDS};
use crate::usb;
use horcrux_netvm::status::RUN_DIR;
use serde_json::{json, Value};
use std::path::Path;

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn domains(run: &Path) -> Vec<DomainRef> {
    audio::load_domains(&run.join("domains.json")).unwrap_or_default()
}

pub fn approve(
    store: &Store,
    run: &Path,
    who: &str,
    id: &str,
    domain: Option<&str>,
    read_only: bool,
) -> Result<String, String> {
    let names: Vec<String> = domains(run).into_iter().map(|d| d.id).collect();
    let key = store.update(|st| usb::approve(st, id, domain, read_only, &names, now()))?;
    store.audit(
        who,
        "approve",
        json!({"key": key, "domain": domain, "read_only": read_only}),
    );
    Ok(key)
}
pub fn deny(store: &Store, who: &str, id: &str) -> Result<String, String> {
    let key = store.update(|st| usb::deny(st, id, now()))?;
    store.audit(who, "deny", json!({"key": key}));
    Ok(key)
}
pub fn forget(store: &Store, who: &str, key: &str) -> Result<(), String> {
    if !store.update(|st| Ok(usb::forget(st, key)))? {
        return Err(format!("nothing known about {key}"));
    }
    store.audit(who, "forget", json!({"key": key}));
    Ok(())
}
pub fn revoke(store: &Store, who: &str, key: &str) -> Result<(), String> {
    if !store.update(|st| Ok(usb::revoke(st, key)))? {
        return Err(format!("{key} is not granted to any domain"));
    }
    store.audit(who, "revoke-storage", json!({"key": key}));
    Ok(())
}
pub fn set_audio(
    store: &Store,
    run: &Path,
    who: &str,
    domain: &str,
    play: bool,
    capture: bool,
) -> Result<(), String> {
    let d = domains(run);
    store.update(|st| audio::set_rule(st, domain, play, capture, &d))?;
    store.audit(
        who,
        "audio-rule",
        json!({"domain": domain, "play": play, "capture": capture}),
    );
    Ok(())
}

/// Queue one wish of the owner for the daemon (the daemon alone holds the forwardings). Returns the number to look the answer up by.
fn fwd_queue(store: &Store, mk: impl FnOnce(u64) -> FwdCmd) -> Result<u64, String> {
    store.update(|st| {
        if st.cmds.len() >= MAX_CMDS {
            return Err(
                "too many requests are waiting for the daemon: is horcrux-svcvm running?".into(),
            );
        }
        let id = st.next_id;
        st.next_id += 1;
        st.cmds.push(mk(id));
        Ok(id)
    })
}

/// Send the plugged-in device `key` to the ONE domain `domain`. The daemon asks the policy; the answer is `Ok(message)` or the plain reason.
pub fn forward(
    store: &Store,
    run: &Path,
    who: &str,
    key: &str,
    domain: &str,
    read_only: bool,
) -> Result<String, String> {
    if read_only {
        return Err("read-only cannot be enforced on a forwarded USB device (the domain talks to the device itself): mount it read-only inside the domain, or use a write-protected stick".into());
    }
    if !audio::valid_domain_id(domain) {
        return Err(format!("{domain:?} is not a domain name"));
    }
    if ["host", "console", "any", "all", "*", "none"].contains(&domain) {
        return Err(format!("{domain:?} is not a domain: a device goes to ONE domain you name, never to the host or to everybody"));
    }
    let (key, domain, who) = (key.to_string(), domain.to_string(), who.to_string());
    let id = fwd_queue(store, |id| FwdCmd::Request {
        id,
        key,
        domain,
        by: who,
        at: now(),
    })?;
    fwd_result(run, id)
}
/// Stop the recording of `domain` (the microphone relay ends it and says why).
pub fn mic_stop(store: &Store, run: &Path, who: &str, domain: &str) -> Result<String, String> {
    if !audio::valid_domain_id(domain) {
        return Err(format!("{domain:?} is not a domain name"));
    }
    let (domain, who) = (domain.to_string(), who.to_string());
    let id = fwd_queue(store, |id| FwdCmd::MicStop {
        id,
        domain,
        by: who,
        at: now(),
    })?;
    fwd_result(run, id)
}
pub fn forward_answer(
    store: &Store,
    run: &Path,
    who: &str,
    ask: &str,
    yes: bool,
) -> Result<String, String> {
    let (ask, who) = (ask.to_string(), who.to_string());
    let id = fwd_queue(store, |id| FwdCmd::Answer {
        id,
        ask,
        yes,
        by: who,
        at: now(),
    })?;
    fwd_result(run, id)
}
pub fn forward_stop(store: &Store, run: &Path, who: &str, key: &str) -> Result<String, String> {
    let (key, who) = (key.to_string(), who.to_string());
    let id = fwd_queue(store, |id| FwdCmd::Stop {
        id,
        key,
        by: who,
        at: now(),
    })?;
    fwd_result(run, id)
}

/// Wait (up to 15 s) for the daemon's answer to one queued wish.
fn fwd_result(run: &Path, id: u64) -> Result<String, String> {
    for _ in 0..60 {
        std::thread::sleep(std::time::Duration::from_millis(250));
        for f in ["usb-forwards.json", "mic.json"] {
            let doc = read_json(&run.join(f));
            if let Some(r) = doc["results"].get(id.to_string()) {
                let msg = r["message"].as_str().unwrap_or("").to_string();
                return if r["ok"] == true { Ok(msg) } else { Err(msg) };
            }
        }
    }
    Err(
        "the daemon did not answer in 15 seconds: is horcrux-svcvm running (and is the USB VM up)?"
            .into(),
    )
}

/// What is forwarded, what is being asked, and what was cut and why (plain sentences), as the daemon last published it.
pub fn forwards(run: &Path) -> Value {
    let d = read_json(&run.join("usb-forwards.json"));
    let m = read_json(&run.join("mic.json"));
    let mic = if m.is_null() {
        json!({"asks": [], "recording": [], "notices": [], "daemon": false})
    } else {
        json!({"asks": m["asks"], "recording": m["recording"], "notices": m["notices"], "at": m["at"], "daemon": true})
    };
    if d.is_null() {
        return json!({"sessions": [], "asks": [], "notices": [], "daemon": false, "mic": mic});
    }
    json!({"sessions": d["sessions"], "asks": d["asks"], "notices": d["notices"], "at": d["at"], "daemon": true, "mic": mic})
}

fn read_json(p: &Path) -> Value {
    std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}

/// What the owner reads when a helper VM is not doing its job: plain words, the real reason, and what that means for USB / sound. `None` = nothing to say.
/// `status` is `<vm>-status.json`, `image` is `<vm>-image.json` (what the last image check found).
pub fn vm_message(usb: bool, enabled: bool, status: &Value, image: &Value) -> Option<String> {
    if !enabled {
        return None;
    }
    let (vm, effect) = if usb {
        ("USB VM", "USB is locked: no USB device works until it runs")
    } else {
        ("audio VM", "sound is off until it runs")
    };
    let refused = image["refused"].as_str().filter(|r| !r.is_empty());
    let state = status["state"].as_str();
    match state {
        // a VM that is (re)starting with no accepted image is not running: only a VM up on its previous image keeps running
        Some("up") | Some("starting") if image["verified"] != false => refused.map(|r| {
            format!("A newer packaged {vm} image was refused ({r}); the previous verified image keeps running.")
        }),
        None => Some(format!(
            "The {vm} has no status: the supervisor (horcrux-svcvm) is not running, so {effect}."
        )),
        Some(st) => {
            let why = if image["verified"] == false {
                refused.map(|r| format!("its image was not accepted: {r}"))
            } else {
                None
            }
            .or_else(|| status["reason"].as_str().map(str::to_string))
            .or_else(|| status["last_crash"]["reason"].as_str().map(str::to_string))
            .unwrap_or_else(|| format!("state {st}"));
            Some(format!("The {vm} is not running ({why}); {effect}."))
        }
    }
}

/// Everything the UI, the API and `status --json` show.
pub fn overview(store: &Store, run: &Path, cfg: Option<&Config>) -> Result<Value, String> {
    let st = store.load()?;
    let doms = domains(run);
    let audio_rows: Vec<Value> = doms
        .iter()
        .map(|d| {
            let r = audio::rule_for(&st, d);
            json!({"domain": d.id, "label": d.label, "play": r.play, "capture": false, "explicit": st.audio.contains_key(&d.id),
                   "default_muted": !audio::default_rule(&d.label).play})
        })
        .collect();
    let known: Vec<Value> = st
        .known
        .iter()
        .map(|(k, v)| {
            json!({"key": k, "verdict": v.verdict, "classes": crate::store::class_names(&v.classes), "product": v.product, "decided_at": v.decided_at,
                   "grant": st.grants.get(k).map(|g| json!({"domain": g.domain, "read_only": g.read_only, "only_ifaces": g.only_ifaces})),
                   "denied": v.verdict == Verdict::Denied})
        })
        .collect();
    let (usb_status, usb_image) = (
        read_json(&run.join("usbvm-status.json")),
        read_json(&run.join("usbvm-image.json")),
    );
    let (audio_status, audio_image) = (
        read_json(&run.join("audiovm-status.json")),
        read_json(&run.join("audiovm-image.json")),
    );
    let usb_msg = vm_message(
        true,
        cfg.is_some_and(|c| c.usb.enabled),
        &usb_status,
        &usb_image,
    );
    let audio_msg = vm_message(
        false,
        cfg.is_some_and(|c| c.audio.enabled),
        &audio_status,
        &audio_image,
    );
    Ok(json!({
        "schema_version": st.schema_version,
        "configured": cfg.is_some(),
        "usb": {"enabled": cfg.map(|c| c.usb.enabled), "status": usb_status, "image": usb_image, "message": usb_msg, "devices": read_json(&run.join("usb-devices.json")), "known": known},
        "audio": {"enabled": cfg.map(|c| c.audio.enabled), "status": audio_status, "image": audio_image, "message": audio_msg, "streams": read_json(&run.join("audio-streams.json")), "domains": audio_rows},
        "domains": doms.iter().map(|d| d.id.clone()).collect::<Vec<_>>(),
        "pending": st.pending.values().map(|p| json!({"id": p.id, "key": p.key, "kind": p.kind, "flags": p.flags, "since": p.since, "expires": p.expires,
            "product": p.device.product, "classes": crate::store::class_names(&p.device.classes())})).collect::<Vec<_>>(),
        "forwards": forwards(run),
        "note": "keyboards and pointers type into the console and are never handed to a domain; storage goes only to the one domain you choose; sound is muted by default for untrusted and vault domains; the microphone is not available in this version",
        "run_dir": RUN_DIR,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb::{Device, Iface, Runtime};

    fn setup() -> (tempfile::TempDir, Store, std::path::PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let run = d.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(
            run.join("domains.json"),
            r#"[{"id":"work1","label":"blue","vsock_cid":1001,"taps":[]},{"id":"bad1","label":"red","vsock_cid":1002}]"#,
        )
        .unwrap();
        let s = Store::at(&d.path().join("state"));
        (d, s, run)
    }
    fn kbd() -> Device {
        Device {
            path: "1-1".into(),
            vid: "0627".into(),
            pid: "0001".into(),
            serial: "A".into(),
            product: "kbd".into(),
            ifaces: vec![Iface {
                class: 3,
                sub: 1,
                proto: 1,
            }],
        }
    }

    #[test]
    fn answering_a_prompt_persists_and_is_audited() {
        let (_d, s, run) = setup();
        s.update(|st| {
            usb::evaluate(st, &mut Runtime::default(), &kbd(), 10, 100);
            Ok(())
        })
        .unwrap();
        assert!(approve(&s, &run, "test", "p9", None, false).is_err());
        let key = approve(&s, &run, "test", "p1", None, false).unwrap();
        assert_eq!(key, kbd().key());
        assert_eq!(s.load().unwrap().known.len(), 1);
        assert!(std::fs::read_to_string(s.audit_path())
            .unwrap()
            .contains("\"approve\""));
        forget(&s, "test", &key).unwrap();
        assert!(forget(&s, "test", &key).is_err());
    }
    #[test]
    fn a_refused_image_is_said_in_plain_words_with_its_real_reason() {
        let down = json!({"state": "backoff", "until": 5, "reason": "start failed: image check failed: the packaged USB VM image was refused: changed: file initrd.img: sha256 aa is not the signed bb"});
        let img = json!({"verified": false, "refused": "the packaged USB VM image was refused: changed: file initrd.img: sha256 aa is not the signed bb"});
        let m = vm_message(true, true, &down, &img).unwrap();
        assert!(m.starts_with("The USB VM is not running (its image was not accepted: the packaged USB VM image was refused: changed: file initrd.img"), "{m}");
        assert!(
            m.ends_with("USB is locked: no USB device works until it runs."),
            "{m}"
        );
        let a = vm_message(
            false,
            true,
            &json!({"state": "failed", "reason": "too many crashes"}),
            &json!({"verified": true}),
        )
        .unwrap();
        assert_eq!(
            a,
            "The audio VM is not running (too many crashes); sound is off until it runs."
        );
        assert!(vm_message(
            true,
            true,
            &json!({"state": "up"}),
            &json!({"verified": true})
        )
        .is_none());
        // up on the previous image while the new one was refused: not silent
        let m = vm_message(
            true,
            true,
            &json!({"state": "up"}),
            &json!({"verified": true, "refused": "older: created 5"}),
        )
        .unwrap();
        assert!(
            m.contains("older: created 5") && m.contains("keeps running"),
            "{m}"
        );
        // a restart attempt without an accepted image is not "running on the previous image"
        let m = vm_message(
            true,
            true,
            &json!({"state": "starting"}),
            &json!({"verified": false, "refused": "changed: file initrd.img"}),
        )
        .unwrap();
        assert!(
            m.contains("is not running")
                && m.contains("changed: file initrd.img")
                && !m.contains("keeps running"),
            "{m}"
        );
        assert!(vm_message(true, true, &Value::Null, &Value::Null)
            .unwrap()
            .contains("supervisor"));
        assert!(vm_message(true, false, &Value::Null, &Value::Null).is_none());
    }
    #[test]
    fn the_overview_shows_the_effective_audio_rule_and_never_a_capture() {
        let (_d, s, run) = setup();
        let v = overview(&s, &run, None).unwrap();
        let rows = v["audio"]["domains"].as_array().unwrap();
        let by = |id: &str| rows.iter().find(|r| r["domain"] == id).unwrap().clone();
        assert_eq!(by("work1")["play"], true);
        assert_eq!(by("bad1")["play"], false);
        assert_eq!(by("bad1")["default_muted"], true);
        set_audio(&s, &run, "test", "bad1", true, false).unwrap();
        assert_eq!(
            overview(&s, &run, None).unwrap()["audio"]["domains"][1]["play"],
            true
        );
        assert!(set_audio(&s, &run, "test", "bad1", true, true).is_err());
        assert!(set_audio(&s, &run, "test", "nobody", true, false).is_err());
        assert_eq!(v["schema_version"], 1);
    }
}

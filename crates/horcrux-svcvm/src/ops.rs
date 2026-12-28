//! What the owner can do, in one place, for the CLI and the API: answer a prompt, forget a device, set the audio rule of a domain, and read the whole picture.
//! Every change goes through the store lock and is written to the audit log with who did it.

use crate::audio::{self, DomainRef};
use crate::config::Config;
use crate::store::{Store, Verdict};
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

fn read_json(p: &Path) -> Value {
    std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}

/// Everything the UI, the API and `status --json` show.
pub fn overview(store: &Store, run: &Path, cfg: Option<&Config>) -> Result<Value, String> {
    let st = store.load()?;
    let doms = domains(run);
    let audio_rows: Vec<Value> = doms
        .iter()
        .map(|d| {
            let r = audio::rule_for(&st, d);
            json!({"domain": d.id, "label": d.label, "play": r.play, "capture": r.capture, "explicit": st.audio.contains_key(&d.id),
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
    Ok(json!({
        "schema_version": st.schema_version,
        "configured": cfg.is_some(),
        "usb": {"enabled": cfg.map(|c| c.usb.enabled), "status": read_json(&run.join("usbvm-status.json")), "devices": read_json(&run.join("usb-devices.json")), "known": known},
        "audio": {"enabled": cfg.map(|c| c.audio.enabled), "status": read_json(&run.join("audiovm-status.json")), "streams": read_json(&run.join("audio-streams.json")), "domains": audio_rows},
        "domains": doms.iter().map(|d| d.id.clone()).collect::<Vec<_>>(),
        "pending": st.pending.values().map(|p| json!({"id": p.id, "key": p.key, "kind": p.kind, "flags": p.flags, "since": p.since, "expires": p.expires,
            "product": p.device.product, "classes": crate::store::class_names(&p.device.classes())})).collect::<Vec<_>>(),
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

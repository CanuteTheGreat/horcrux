//! The daemon's forwarding runner: takes the owner's queued wishes, asks the policy, drives the [`Forwarder`] state machine and runs the sessions (one thread each,
//! real sockets in [`crate::fwdio`]). Everything the USB VM or a domain can do to it is to end a connection or send bytes that are only copied.
//!
//! `step` is called once per poll of the USB VM (about every second) with the device list the USB VM just reported (already validated), the domains that run, and
//! the device rules read from the policy file. It returns nothing; the state is published in `usb-forwards.json` for the CLI, the API and the page.

use crate::audio::DomainRef;
use crate::forward::*;
use crate::fwdio;
use crate::store::{FwdCmd, State, Store};
use crate::usb::Device;
use horcrux_policy::devices::{DeviceRules, UsbQuery};
use horcrux_policy::Decision;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

pub struct RulesGate<'a>(pub &'a DeviceRules);
impl Gate for RulesGate<'_> {
    fn usb(
        &self,
        domain: &str,
        class: &str,
        vid: &str,
        pid: &str,
        serial: &str,
        has_input: bool,
    ) -> GateAnswer {
        let v = self.0.decide_usb(
            domain,
            &UsbQuery {
                domain,
                label: "",
                class,
                vid,
                pid,
                serial,
                has_input_iface: has_input,
            },
        );
        GateAnswer {
            kind: match v.decision {
                Decision::Allow => GateKind::Allow,
                Decision::Ask => GateKind::Ask,
                Decision::Deny => GateKind::Deny,
            },
            line: v.line,
            reason: v.reason,
        }
    }
}

enum Ev {
    Attached(String),
    /// the session thread is over: (key, path, why)
    Over(String, String, String),
}

struct Live {
    stop: Arc<AtomicBool>,
    path: String,
}

pub struct Runner {
    pub fwd: Forwarder,
    live: BTreeMap<String, Live>,
    tx: Sender<Ev>,
    rx: Receiver<Ev>,
    results: BTreeMap<u64, (bool, String, u64)>,
}

impl Default for Runner {
    fn default() -> Self {
        let (tx, rx) = channel();
        Runner {
            fwd: Forwarder::new(),
            live: BTreeMap::new(),
            tx,
            rx,
            results: BTreeMap::new(),
        }
    }
}

impl Runner {
    pub fn new() -> Runner {
        Runner::default()
    }

    fn result(&mut self, id: u64, ok: bool, msg: impl Into<String>, now: u64) {
        self.results.insert(id, (ok, msg.into(), now));
        while self.results.len() > 64 {
            let first = *self.results.keys().next().expect("not empty");
            self.results.remove(&first);
        }
    }

    fn run_effects(
        &mut self,
        fx: Vec<Effect>,
        devices: &[Device],
        domains: &[DomainRef],
        store: &Store,
    ) {
        for e in fx {
            match e {
                Effect::Export {
                    path, key, domain, ..
                } => {
                    let Some(cid) = domains
                        .iter()
                        .find(|d| d.id == domain)
                        .and_then(|d| d.vsock_cid)
                    else {
                        let _ = self.tx.send(Ev::Over(
                            key,
                            path,
                            format!("domain {domain} has no vsock CID"),
                        ));
                        continue;
                    };
                    let stop = Arc::new(AtomicBool::new(false));
                    self.live.insert(
                        key.clone(),
                        Live {
                            stop: stop.clone(),
                            path: path.clone(),
                        },
                    );
                    store.audit(
                        "svcvmd",
                        "forward-start",
                        json!({"key": key, "domain": domain, "cid": cid}),
                    );
                    let tx = self.tx.clone();
                    let _ = devices;
                    std::thread::spawn(move || {
                        let why = match fwdio::establish(&path, cid) {
                            Err((m, exported)) => {
                                if exported {
                                    fwdio::unexport(&path);
                                }
                                m
                            }
                            Ok(mut ends) => {
                                let _ = tx.send(Ev::Attached(key.clone()));
                                let end = fwdio::pump(&mut ends, &stop);
                                fwdio::unexport(&path);
                                match end {
                                    crate::relay::PumpEnd::Cut => "cut by the host".to_string(),
                                    crate::relay::PumpEnd::UsbSide => {
                                        "the device was unplugged, or the USB VM closed its end"
                                            .to_string()
                                    }
                                    crate::relay::PumpEnd::DomainSide => {
                                        "the domain's end closed (the domain may have stopped)"
                                            .to_string()
                                    }
                                }
                            }
                        };
                        let _ = tx.send(Ev::Over(key, path, why));
                    });
                }
                Effect::Cut { key, .. } => {
                    if let Some(l) = self.live.get(&key) {
                        l.stop.store(true, Ordering::SeqCst);
                    }
                    store.audit("svcvmd", "forward-cut", json!({"key": key}));
                }
            }
        }
    }

    /// One round. `st` is the locked state (its queue of wishes is emptied).
    #[allow(clippy::too_many_arguments)]
    pub fn step(
        &mut self,
        st: &mut State,
        store: &Store,
        devices: &[Device],
        domains: &[DomainRef],
        rules: &DeviceRules,
        now: u64,
    ) {
        let gate = RulesGate(rules);
        let running: Vec<String> = domains
            .iter()
            .filter(|d| d.vsock_cid.is_some())
            .map(|d| d.id.clone())
            .collect();
        let mut fx = Vec::new();
        // what the session threads report
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Ev::Attached(k) => {
                    self.fwd.attached(&k);
                }
                Ev::Over(k, path, why) => {
                    self.live.remove(&k);
                    if self.fwd.sessions.contains_key(&k) {
                        self.fwd.failed(&k, &why, now, &mut fx);
                    }
                    store.audit(
                        "svcvmd",
                        "forward-over",
                        json!({"key": k, "path": path, "why": why}),
                    );
                }
            }
        }
        // the world as the USB VM and the domains list say it is now
        self.fwd.on_report(devices, now, &mut fx);
        let gone: Vec<String> = self
            .fwd
            .sessions
            .values()
            .map(|s| s.domain.clone())
            .filter(|d| !running.contains(d))
            .collect();
        for d in gone {
            self.fwd.domain_stopped(&d, now, &mut fx);
        }
        self.fwd.on_policy(devices, &gate, now, &mut fx);
        // the owner's wishes
        let (theirs, mine): (Vec<_>, Vec<_>) = std::mem::take(&mut st.cmds)
            .into_iter()
            .partition(|c| c.is_mic());
        st.cmds = theirs; // the microphone's wishes stay for the microphone relay
        for c in mine {
            let id = c.id();
            match c {
                FwdCmd::Request {
                    key, domain, by, ..
                } => {
                    let Some(dev) = devices.iter().find(|d| d.key() == key) else {
                        self.result(
                            id,
                            false,
                            format!("{key} is not plugged in (or the USB VM does not report it)"),
                            now,
                        );
                        continue;
                    };
                    if self.live.values().any(|l| l.path == dev.path) {
                        self.result(id, false, "the previous forwarding of this port is still closing: try again in a moment", now);
                        continue;
                    }
                    match self
                        .fwd
                        .request(dev, &domain, false, false, &running, &gate, now, &mut fx)
                    {
                        Ok(Requested::Started) => {
                            store.audit(
                                &by,
                                "forward-request",
                                json!({"key": key, "domain": domain, "result": "started"}),
                            );
                            self.result(id, true, format!("sending {key} to {domain}"), now);
                        }
                        Ok(Requested::Asking { ask }) => {
                            store.audit(&by, "forward-request", json!({"key": key, "domain": domain, "result": "asking", "ask": ask}));
                            self.result(id, true, format!("the policy says ask: question {ask} is waiting for your answer"), now);
                        }
                        Err(e) => {
                            store.audit(&by, "forward-request", json!({"key": key, "domain": domain, "result": "refused", "why": e}));
                            self.result(id, false, e, now);
                        }
                    }
                }
                FwdCmd::Answer { ask, yes, by, .. } => match self
                    .fwd
                    .answer(&ask, yes, devices, &running, &gate, now, &mut fx)
                {
                    Ok(()) => {
                        store.audit(&by, "forward-answer", json!({"ask": ask, "yes": yes}));
                        self.result(
                            id,
                            true,
                            if yes {
                                "yes: sending the device".to_string()
                            } else {
                                "no: nothing is sent".to_string()
                            },
                            now,
                        );
                    }
                    Err(e) => {
                        store.audit(
                            &by,
                            "forward-answer",
                            json!({"ask": ask, "yes": yes, "refused": e}),
                        );
                        self.result(id, false, e, now);
                    }
                },
                FwdCmd::Stop { key, by, .. } => match self.fwd.stop(&key, now, &mut fx) {
                    Ok(()) => {
                        store.audit(&by, "forward-stop", json!({"key": key}));
                        self.result(
                            id,
                            true,
                            format!("{key} is no longer sent to its domain"),
                            now,
                        );
                    }
                    Err(e) => self.result(id, false, e, now),
                },
                FwdCmd::MicStop { .. } => {}
            }
        }
        self.fwd.expire(now, &mut fx);
        self.run_effects(fx, devices, domains, store);
    }

    /// The USB VM is down or restarting: every forwarding ends now, nothing carries over.
    pub fn usbvm_gone(&mut self, store: &Store, now: u64) {
        let mut fx = Vec::new();
        self.fwd.usbvm_gone(now, &mut fx);
        self.run_effects(fx, &[], &[], store);
        for l in self.live.values() {
            l.stop.store(true, Ordering::SeqCst);
        }
    }

    pub fn publish(&self, run: &Path, now: u64) {
        let doc = self.document(now);
        let _ = horcrux_netvm::status::write_atomic(
            &run.join("usb-forwards.json"),
            doc.to_string().as_bytes(),
        );
    }

    pub fn document(&self, now: u64) -> Value {
        let sessions: Vec<Value> = self
            .fwd
            .sessions
            .values()
            .map(|s| serde_json::to_value(s).unwrap_or(Value::Null))
            .collect();
        let asks: Vec<Value> = self
            .fwd
            .asks
            .values()
            .map(|a| serde_json::to_value(a).unwrap_or(Value::Null))
            .collect();
        let notices: Vec<Value> = self
            .fwd
            .notices
            .iter()
            .rev()
            .take(20)
            .map(|n| json!({"at": n.at, "key": n.key, "text": n.text}))
            .collect();
        let results: BTreeMap<String, Value> = self
            .results
            .iter()
            .map(|(k, (ok, m, at))| (k.to_string(), json!({"ok": ok, "message": m, "at": at})))
            .collect();
        json!({"at": now, "sessions": sessions, "asks": asks, "notices": notices, "results": results})
    }
}

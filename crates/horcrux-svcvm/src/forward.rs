//! Forwarding ONE chosen USB device from the USB VM to ONE chosen domain: the host's state machine (pure: no I/O, no clock, no randomness).
//!
//! What this module decides and promises:
//!
//! * **Only the owner starts a forwarding** (`request`, from the web page or the command line). Nothing the USB VM or a domain sends can create one.
//! * **The policy decides** (`Gate`: allow, ask or deny, default deny). `ask` opens a question that the HOST draws; a forwarding exists only after the
//!   owner answered yes, and the answer is re-checked against the policy and against the device as it is *now*.
//! * **A permission is tied to an identity**: vendor, product, serial, the port and the whole list of interface triples. A device that reports another
//!   identity, or one more interface, later (a keyboard hidden in a stick) is CUT OFF and must be asked for again. A device that is unplugged loses its
//!   permission with it; a replug (same or other port) is a new device, because nothing is kept for an absent one.
//! * **Input never goes this way.** A device with an input interface is refused here, whatever the policy says (it types into the console through the
//!   input rule only).
//! * **Nothing is persisted.** Forwardings, questions and tokens live as long as the daemon: a restart of the daemon, of the USB VM or a stop of the
//!   domain leaves no permission behind. Every cut leaves a plain sentence (`Notice`) that the page and the command line show.
//!
//! The host never parses the device's descriptors: it sees only what the USB VM's agent reports (ids and interface class triples, already validated
//! and size-capped by [`crate::proto`]) and relays opaque bytes later (see [`crate::relay`]). It binds no driver to the device.

use crate::usb::{Class, Device};
use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};

pub const MAX_SESSIONS: usize = 8;
pub const MAX_ASKS: usize = 16;
pub const MAX_NOTICES: usize = 64;
/// seconds the owner has to answer a question (no answer = no)
pub const ASK_TTL: u64 = 120;
/// seconds both ends have to connect to the relay after a start
pub const START_TTL: u64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GateKind {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateAnswer {
    pub kind: GateKind,
    pub line: Option<usize>,
    pub reason: String,
}

/// The policy as this module sees it (implemented over `horcrux_policy::Compiled`).
pub trait Gate {
    fn usb(
        &self,
        domain: &str,
        class: &str,
        vid: &str,
        pid: &str,
        serial: &str,
        has_input: bool,
    ) -> GateAnswer;
}

/// The class the policy is asked about for the WHOLE device, and whether it also shows an input interface.
pub fn device_class(d: &Device) -> (&'static str, bool) {
    let cs = d.classes();
    let input = cs
        .iter()
        .any(|c| matches!(c, Class::Keyboard | Class::Pointer));
    let never = cs.iter().find(|c| {
        matches!(
            c,
            Class::Hub | Class::Audio | Class::Wireless | Class::Keyboard | Class::Pointer
        )
    });
    let name = if cs.is_empty() {
        "other"
    } else if cs.iter().all(|c| *c == Class::Storage) {
        "storage"
    } else if cs.iter().all(|c| *c == Class::Video) {
        "video"
    } else if let Some(c) = never {
        // never forwarded: the policy answers deny for these names
        c.as_str()
    } else {
        "other"
    };
    (name, input)
}

/// The identity a permission is tied to (same text as `horcrux_policy::devices::identity_of`, plus the port).
pub fn identity(d: &Device) -> String {
    let mut s = format!("{}:{}:{}@{}", d.vid, d.pid, d.serial, d.path);
    for i in &d.ifaces {
        s.push_str(&format!("/{:02x}{:02x}{:02x}", i.class, i.sub, i.proto));
    }
    s
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum SessState {
    /// a question is open (`ask` in `asks`)
    Asking { ask: String },
    /// the USB VM was told to export and waits for both ends on the relay; gives up at `until`
    Starting { token: String, until: u64 },
    /// both ends are connected
    Attached,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Session {
    pub key: String,
    pub path: String,
    pub identity: String,
    pub domain: String,
    pub read_only: bool,
    /// the owner answered a question: the policy saying `ask` again later does not cut it (a policy that turns into `deny` does)
    pub asked: bool,
    pub since: u64,
    #[serde(flatten)]
    pub state: SessState,
}

/// The question the host draws: who, what, to where, and why it is asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ask {
    pub id: String,
    pub key: String,
    pub identity: String,
    pub domain: String,
    pub read_only: bool,
    pub product: String,
    pub vid: String,
    pub pid: String,
    pub serial: String,
    pub class: String,
    pub since: u64,
    pub expires: u64,
    /// the rule line that made it an `ask`
    pub rule_line: Option<usize>,
    /// the owner asked for a new disposable domain for this device: the name is decided when the domain exists
    pub disposable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Notice {
    pub at: u64,
    pub key: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// tell the USB VM's agent to export `path` over the relay with this token (the host gave the same token to the domain's side)
    Export {
        path: String,
        key: String,
        domain: String,
        token: String,
        read_only: bool,
    },
    /// tell the USB VM's agent to stop exporting `path`, and the domain's agent to detach
    Cut {
        path: String,
        key: String,
        domain: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requested {
    Started,
    Asking { ask: String },
}

#[derive(Debug, Default, Clone)]
pub struct Forwarder {
    pub sessions: BTreeMap<String, Session>,
    pub asks: BTreeMap<String, Ask>,
    pub notices: VecDeque<Notice>,
    next: u64,
}

impl Forwarder {
    pub fn new() -> Forwarder {
        Forwarder::default()
    }

    fn note(&mut self, now: u64, key: &str, text: impl Into<String>) {
        if self.notices.len() >= MAX_NOTICES {
            self.notices.pop_front();
        }
        self.notices.push_back(Notice {
            at: now,
            key: key.into(),
            text: text.into(),
        });
    }

    fn cut_session(&mut self, key: &str, now: u64, why: &str, out: &mut Vec<Effect>) {
        if let Some(s) = self.sessions.remove(key) {
            self.asks.retain(|_, a| a.key != s.key);
            if !matches!(s.state, SessState::Asking { .. }) {
                out.push(Effect::Cut {
                    path: s.path.clone(),
                    key: s.key.clone(),
                    domain: s.domain.clone(),
                });
            }
            self.note(
                now,
                &s.key,
                format!("{} no longer goes to domain {}: {why}", s.key, s.domain),
            );
        }
    }

    /// The owner asks for device `dev` to go to `domain`. `domains` are the domains that exist and run.
    #[allow(clippy::too_many_arguments)]
    pub fn request(
        &mut self,
        dev: &Device,
        domain: &str,
        read_only: bool,
        disposable: bool,
        domains: &[String],
        gate: &dyn Gate,
        token: &str,
        now: u64,
        out: &mut Vec<Effect>,
    ) -> Result<Requested, String> {
        let key = dev.key();
        if !domains.iter().any(|d| d == domain) {
            return Err(format!("there is no running domain {domain:?}: start it first (a device is never sent to the host, to everybody or to a domain that is off)"));
        }
        if let Some(s) = self.sessions.get(&key) {
            return Err(format!("{key} already goes to domain {} (or is being asked about): stop that first; a device never goes to two domains", s.domain));
        }
        if self.sessions.values().any(|s| s.path == dev.path) {
            return Err(format!(
                "port {} is already in use by another forwarding",
                dev.path
            ));
        }
        if self.sessions.len() >= MAX_SESSIONS {
            return Err(format!(
                "{MAX_SESSIONS} devices are already forwarded: stop one first"
            ));
        }
        let (class, has_input) = device_class(dev);
        let a = gate.usb(domain, class, &dev.vid, &dev.pid, &dev.serial, has_input);
        match a.kind {
            GateKind::Deny => Err(format!("not allowed: {}", a.reason)),
            GateKind::Allow => {
                self.start(dev, domain, read_only, false, token, now, out);
                Ok(Requested::Started)
            }
            GateKind::Ask => {
                if self.asks.len() >= MAX_ASKS {
                    return Err(
                        "too many open questions: answer or wait for them to time out".into(),
                    );
                }
                self.next += 1;
                let id = format!("u{}", self.next);
                let ident = identity(dev);
                self.asks.insert(
                    id.clone(),
                    Ask {
                        id: id.clone(),
                        key: key.clone(),
                        identity: ident.clone(),
                        domain: domain.into(),
                        read_only,
                        product: dev.product.clone(),
                        vid: dev.vid.clone(),
                        pid: dev.pid.clone(),
                        serial: dev.serial.clone(),
                        class: class.into(),
                        since: now,
                        expires: now + ASK_TTL,
                        rule_line: a.line,
                        disposable,
                    },
                );
                self.sessions.insert(
                    key.clone(),
                    Session {
                        key,
                        path: dev.path.clone(),
                        identity: ident,
                        domain: domain.into(),
                        read_only,
                        asked: true,
                        since: now,
                        state: SessState::Asking { ask: id.clone() },
                    },
                );
                Ok(Requested::Asking { ask: id })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start(
        &mut self,
        dev: &Device,
        domain: &str,
        read_only: bool,
        asked: bool,
        token: &str,
        now: u64,
        out: &mut Vec<Effect>,
    ) {
        let key = dev.key();
        self.sessions.insert(
            key.clone(),
            Session {
                key: key.clone(),
                path: dev.path.clone(),
                identity: identity(dev),
                domain: domain.into(),
                read_only,
                asked,
                since: now,
                state: SessState::Starting {
                    token: token.into(),
                    until: now + START_TTL,
                },
            },
        );
        out.push(Effect::Export {
            path: dev.path.clone(),
            key,
            domain: domain.into(),
            token: token.into(),
            read_only,
        });
    }

    /// The owner answers a question. Yes starts the forwarding only if the device is still there with the same identity and the policy still says
    /// yes or ask (an `ask` answered yes is the permission).
    #[allow(clippy::too_many_arguments)]
    pub fn answer(
        &mut self,
        id: &str,
        yes: bool,
        present: &[Device],
        domains: &[String],
        gate: &dyn Gate,
        token: &str,
        now: u64,
        out: &mut Vec<Effect>,
    ) -> Result<(), String> {
        let a = self
            .asks
            .remove(id)
            .ok_or("no such question (it may have timed out: nothing was forwarded)")?;
        self.sessions.remove(&a.key);
        if !yes {
            self.note(
                now,
                &a.key,
                format!("{} was not sent to domain {}: you said no", a.key, a.domain),
            );
            return Ok(());
        }
        let Some(dev) = present.iter().find(|d| d.key() == a.key) else {
            self.note(
                now,
                &a.key,
                format!("{} is no longer plugged in: nothing was forwarded", a.key),
            );
            return Err("the device is gone".into());
        };
        if identity(dev) != a.identity {
            self.note(now, &a.key, format!("{} changed while the question was open (another identity or interfaces): nothing was forwarded, ask again", a.key));
            return Err("the device changed while the question was open: ask again".into());
        }
        if !domains.iter().any(|d| d == &a.domain) {
            self.note(
                now,
                &a.key,
                format!("domain {} is not running: nothing was forwarded", a.domain),
            );
            return Err(format!("domain {} is not running", a.domain));
        }
        let (class, has_input) = device_class(dev);
        let g = gate.usb(&a.domain, class, &dev.vid, &dev.pid, &dev.serial, has_input);
        if g.kind == GateKind::Deny {
            self.note(
                now,
                &a.key,
                format!(
                    "{} was not sent to domain {}: the policy changed ({})",
                    a.key, a.domain, g.reason
                ),
            );
            return Err(format!("not allowed any more: {}", g.reason));
        }
        self.start(dev, &a.domain, a.read_only, true, token, now, out);
        Ok(())
    }

    /// The export is up and the domain side attached.
    pub fn attached(&mut self, key: &str) -> bool {
        match self.sessions.get_mut(key) {
            Some(s) if matches!(s.state, SessState::Starting { .. }) => {
                s.state = SessState::Attached;
                true
            }
            _ => false,
        }
    }

    /// Something went wrong on the way (the agent refused, a side never connected, the relay broke).
    pub fn failed(&mut self, key: &str, why: &str, now: u64, out: &mut Vec<Effect>) {
        self.cut_session(key, now, why, out);
    }

    /// The USB VM's new report (already validated). Cuts what is gone or has changed, drops questions about it.
    pub fn on_report(&mut self, devices: &[Device], now: u64, out: &mut Vec<Effect>) {
        let keys: Vec<String> = self.sessions.keys().cloned().collect();
        for k in keys {
            let ident = self
                .sessions
                .get(&k)
                .map(|s| s.identity.clone())
                .unwrap_or_default();
            match devices.iter().find(|d| d.key() == k) {
                None => {
                    // the key contains the port: the same stick on another port is another device, it is not this one
                    self.cut_session(&k, now, "the device was unplugged", out);
                }
                Some(d) if identity(d) != ident => {
                    let why = "it now reports another identity or more interfaces (a keyboard hidden in a stick looks like this): cut off, ask again";
                    self.cut_session(&k, now, why, out);
                }
                Some(_) => {}
            }
        }
    }

    /// Re-check every forwarding against a new policy: what is no longer allowed is cut (also `allow` turned into `ask`: the question comes again).
    pub fn on_policy(
        &mut self,
        present: &[Device],
        gate: &dyn Gate,
        now: u64,
        out: &mut Vec<Effect>,
    ) {
        let live: Vec<(String, String)> = self
            .sessions
            .iter()
            .map(|(k, s)| (k.clone(), s.domain.clone()))
            .collect();
        for (k, dom) in live {
            let Some(d) = present.iter().find(|d| d.key() == k) else {
                continue;
            };
            let (class, has_input) = device_class(d);
            let g = gate.usb(&dom, class, &d.vid, &d.pid, &d.serial, has_input);
            let asked = self.sessions.get(&k).is_some_and(|s| s.asked);
            let bad = match g.kind {
                GateKind::Deny => true,
                // it was let through by a rule that said allow, and the rule now says ask: the question comes again
                GateKind::Ask => !asked,
                GateKind::Allow => false,
            };
            if bad {
                self.cut_session(
                    &k,
                    now,
                    &format!("the policy no longer allows it ({})", g.reason),
                    out,
                );
            }
        }
    }

    pub fn domain_stopped(&mut self, domain: &str, now: u64, out: &mut Vec<Effect>) {
        let keys: Vec<String> = self
            .sessions
            .values()
            .filter(|s| s.domain == domain)
            .map(|s| s.key.clone())
            .collect();
        for k in keys {
            self.cut_session(&k, now, "the domain stopped", out);
        }
    }

    /// The USB VM crashed, restarted or went down: every device is gone, nothing carries over.
    pub fn usbvm_gone(&mut self, now: u64, out: &mut Vec<Effect>) {
        let keys: Vec<String> = self.sessions.keys().cloned().collect();
        for k in keys {
            self.cut_session(
                &k,
                now,
                "the USB VM restarted or stopped: plug the device in and ask again",
                out,
            );
        }
        self.asks.clear();
    }

    /// The owner stops a forwarding.
    pub fn stop(&mut self, key: &str, now: u64, out: &mut Vec<Effect>) -> Result<(), String> {
        if !self.sessions.contains_key(key) {
            return Err(format!("{key} is not forwarded"));
        }
        self.cut_session(key, now, "you stopped it", out);
        Ok(())
    }

    /// Unanswered questions are NO; a start whose two ends never connected is cut.
    pub fn expire(&mut self, now: u64, out: &mut Vec<Effect>) {
        let old: Vec<Ask> = self
            .asks
            .values()
            .filter(|a| a.expires <= now)
            .cloned()
            .collect();
        for a in old {
            self.asks.remove(&a.id);
            self.sessions.remove(&a.key);
            self.note(
                now,
                &a.key,
                format!(
                    "{} was not sent to domain {}: nobody answered in time (no answer is no)",
                    a.key, a.domain
                ),
            );
        }
        let stuck: Vec<String> = self
            .sessions
            .values()
            .filter(|s| matches!(&s.state, SessState::Starting { until, .. } if *until <= now))
            .map(|s| s.key.clone())
            .collect();
        for k in stuck {
            self.cut_session(&k, now, "the domain side did not answer in time", out);
        }
    }

    /// The token the relay accepts for this device, if it is still starting.
    pub fn token_of(&self, key: &str) -> Option<&str> {
        match self.sessions.get(key).map(|s| &s.state) {
            Some(SessState::Starting { token, .. }) => Some(token),
            _ => None,
        }
    }
}

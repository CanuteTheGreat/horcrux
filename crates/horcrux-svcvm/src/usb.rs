//! The USB device policy: pure decisions over what the (untrusted) USB VM reports.
//!
//! * a keyboard or pointer that was never seen is HELD until the owner approves it; no answer in `prompt_timeout_secs` means DENIED;
//! * an approved device that later presents other interface classes, and storage that also presents HID (BadUSB), is held and flagged;
//! * storage goes only to a domain the owner chose for that very device, read-only if asked, and never to two domains at once;
//! * hubs are authorized inside the USB VM only (so what is behind them can enumerate), nothing is ever forwarded for them;
//! * everything else (audio, video, wireless, vendor classes ...) is denied: sound goes through the audio VM.
//!
//! A keyboard is never handed to a domain: it types into the console (the viewer decides the focus), so approving one takes no domain.

use crate::store::{Grant, Known, Pending, PendingKind, State, Verdict};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Class {
    Keyboard,
    Pointer,
    Storage,
    Hub,
    Audio,
    Video,
    Wireless,
    Other,
}
impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Keyboard => "keyboard",
            Class::Pointer => "pointer",
            Class::Storage => "storage",
            Class::Hub => "hub",
            Class::Audio => "audio",
            Class::Video => "video",
            Class::Wireless => "wireless",
            Class::Other => "other",
        }
    }
    fn is_input(self) -> bool {
        matches!(self, Class::Keyboard | Class::Pointer)
    }
}

/// One USB interface descriptor triple (bInterfaceClass, SubClass, Protocol).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Iface {
    pub class: u8,
    pub sub: u8,
    pub proto: u8,
}
impl Iface {
    pub fn kind(&self) -> Class {
        match self.class {
            0x01 => Class::Audio,
            // HID: boot protocol 2 = mouse. Every other HID (boot keyboard, report-only) can type, so it is treated as a keyboard.
            0x03 if self.proto == 2 => Class::Pointer,
            0x03 => Class::Keyboard,
            0x08 => Class::Storage,
            0x09 => Class::Hub,
            0x0e => Class::Video,
            0xe0 => Class::Wireless,
            _ => Class::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    /// sysfs name in the USB VM, e.g. `1-1.2`: the port path
    pub path: String,
    pub vid: String,
    pub pid: String,
    pub serial: String,
    pub product: String,
    pub ifaces: Vec<Iface>,
}
impl Device {
    /// The fingerprint: vendor:product + serial + port path. Moving a device to another port is a new device (and asks again).
    pub fn key(&self) -> String {
        format!("{}:{}:{}@{}", self.vid, self.pid, self.serial, self.path)
    }
    pub fn classes(&self) -> BTreeSet<Class> {
        self.ifaces.iter().map(|i| i.kind()).collect()
    }
    /// interface numbers (their index in the descriptor list) of one class
    pub fn ifaces_of(&self, c: Class) -> Vec<u8> {
        self.ifaces
            .iter()
            .enumerate()
            .filter(|(_, i)| i.kind() == c)
            .map(|(n, _)| n as u8)
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "to", content = "domain", rename_all = "kebab-case")]
pub enum Target {
    /// keyboards and pointers: they type into the console, never into a domain directly
    Console,
    Domain(String),
    /// a hub: authorized inside the USB VM, nothing forwarded
    UsbVmOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Allow {
        target: Target,
        /// `None` = every interface; `Some` = only these interface numbers (a composite device's HID part stays unauthorized)
        ifaces: Option<Vec<u8>>,
        read_only: bool,
    },
    Hold {
        pending: String,
    },
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub action: Action,
    pub reason: String,
    pub flags: Vec<String>,
}
impl Decision {
    fn deny(reason: &str) -> Decision {
        Decision {
            action: Action::Deny,
            reason: reason.into(),
            flags: vec![],
        }
    }
    pub fn is_allow(&self) -> bool {
        matches!(self.action, Action::Allow { .. })
    }
}

/// What lives only as long as the daemon: which device is attached to which domain right now, and prompts that timed out for a device still plugged in.
#[derive(Debug, Default, Clone)]
pub struct Runtime {
    pub attached: BTreeMap<String, String>,
    pub timed_out: BTreeSet<String>,
}

/// Which USB VM the daemon's memory (what it authorized, what is attached) belongs to. The marker `usbvm.up` is not enough to know: a crash and a quick
/// restart can happen while the daemon is busy with one slow poll, so it never sees the marker missing. The QEMU process id of the running USB VM
/// (`usbvm.pid`, new at every start) tells a new VM from the old one. A memory that belongs to a VM that is gone must be dropped at once: the new VM
/// starts with every device unauthorized, and a daemon that believes it authorized them would never do it again (a keyboard that stays dead).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct VmWatch {
    pid: Option<String>,
}
impl VmWatch {
    /// `now` = the content of the pid file (None when it cannot be read). Returns true when this is a DIFFERENT VM than the one last seen.
    /// An unreadable pid file changes nothing (the marker's own check covers a VM that is down).
    pub fn observe(&mut self, now: Option<String>) -> bool {
        let Some(n) = now.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
            return false;
        };
        let changed = matches!(&self.pid, Some(old) if *old != n);
        self.pid = Some(n);
        changed
    }
}

pub const MAX_PENDING: usize = 64;

fn hold(
    st: &mut State,
    key: &str,
    kind: PendingKind,
    dev: &Device,
    flags: Vec<String>,
    now: u64,
    timeout: u64,
) -> Decision {
    // the same device now presents something else than the prompt that is open: that prompt is stale, the owner must see the new shape
    let stale: Vec<String> = st
        .pending
        .values()
        .filter(|p| p.key == key && p.device.ifaces != dev.ifaces)
        .map(|p| p.id.clone())
        .collect();
    for id in stale {
        st.pending.remove(&id);
    }
    if let Some(p) = st.pending.values().find(|p| p.key == key) {
        return Decision {
            action: Action::Hold {
                pending: p.id.clone(),
            },
            reason: "waiting for the owner".into(),
            flags: p.flags.clone(),
        };
    }
    if st.pending.len() >= MAX_PENDING {
        return Decision::deny("too many open prompts (a flood): ignored");
    }
    let id = format!("p{}", st.next_id);
    st.next_id += 1;
    st.pending.insert(
        id.clone(),
        Pending {
            id: id.clone(),
            key: key.into(),
            kind,
            device: dev.clone(),
            flags: flags.clone(),
            since: now,
            expires: now + timeout,
        },
    );
    Decision {
        action: Action::Hold { pending: id },
        reason: "waiting for the owner".into(),
        flags,
    }
}

/// The decision for one reported device. Creates a prompt when the owner has to decide; changes nothing else.
pub fn evaluate(
    st: &mut State,
    rt: &mut Runtime,
    dev: &Device,
    now: u64,
    timeout: u64,
) -> Decision {
    let key = dev.key();
    let classes = dev.classes();
    let input = classes.iter().any(|c| c.is_input());
    let storage = classes.contains(&Class::Storage);
    if classes.is_empty() {
        return Decision::deny("no interfaces reported");
    }
    if let Some(Known {
        verdict: Verdict::Denied,
        ..
    }) = st.known.get(&key)
    {
        return Decision::deny("denied by the owner");
    }
    if input && storage {
        // BadUSB shape: a "disk" that types. Only the storage interfaces can ever be authorized, and only after the owner chose a domain.
        let flags = vec!["hid+storage".to_string()];
        let storage_ifaces = dev.ifaces_of(Class::Storage);
        if let Some(g) = st.grants.get(&key) {
            if g.only_ifaces.as_deref() == Some(&storage_ifaces[..]) {
                return allow_storage(rt, &key, g, Some(storage_ifaces), flags);
            }
            let mut f = flags;
            f.push("class-changed".into());
            return hold(st, &key, PendingKind::ClassChanged, dev, f, now, timeout);
        }
        if rt.timed_out.contains(&key) {
            return Decision::deny("prompt timed out");
        }
        return hold(st, &key, PendingKind::Composite, dev, flags, now, timeout);
    }
    if input {
        return match st.known.get(&key) {
            Some(k) if k.verdict == Verdict::Approved && k.classes == classes => Decision {
                action: Action::Allow {
                    target: Target::Console,
                    ifaces: None,
                    read_only: false,
                },
                reason: "approved earlier".into(),
                flags: vec![],
            },
            Some(_) => hold(
                st,
                &key,
                PendingKind::ClassChanged,
                dev,
                vec!["class-changed".into()],
                now,
                timeout,
            ),
            None if rt.timed_out.contains(&key) => Decision::deny("prompt timed out"),
            None => hold(
                st,
                &key,
                PendingKind::NewInput,
                dev,
                vec!["new-input-device".into()],
                now,
                timeout,
            ),
        };
    }
    if storage {
        if classes.iter().any(|c| !matches!(c, Class::Storage)) {
            // storage plus something that is neither HID nor storage (audio, vendor): not a disk we hand out
            return Decision::deny("storage combined with other classes");
        }
        if let Some(g) = st.grants.get(&key) {
            return allow_storage(rt, &key, g, None, vec![]);
        }
        if rt.timed_out.contains(&key) {
            return Decision::deny("prompt timed out");
        }
        return hold(st, &key, PendingKind::Storage, dev, vec![], now, timeout);
    }
    if classes.iter().all(|c| *c == Class::Hub) {
        return Decision {
            action: Action::Allow {
                target: Target::UsbVmOnly,
                ifaces: None,
                read_only: false,
            },
            reason: "hub: authorized inside the USB VM, nothing forwarded".into(),
            flags: vec![],
        };
    }
    let names: Vec<_> = classes.iter().map(|c| c.as_str()).collect();
    Decision::deny(&format!(
        "class {} is not allowed (sound goes through the audio VM)",
        names.join("+")
    ))
}

fn allow_storage(
    rt: &mut Runtime,
    key: &str,
    g: &Grant,
    ifaces: Option<Vec<u8>>,
    flags: Vec<String>,
) -> Decision {
    // never to two domains at once: the grant names one domain; if the device is somehow attached to another one, refuse
    if let Some(d) = rt.attached.get(key) {
        if d != &g.domain {
            return Decision::deny("already attached to another domain");
        }
    }
    rt.attached.insert(key.into(), g.domain.clone());
    Decision {
        action: Action::Allow {
            target: Target::Domain(g.domain.clone()),
            ifaces,
            read_only: g.read_only,
        },
        reason: format!("the owner chose domain {}", g.domain),
        flags,
    }
}

/// Prompts nobody answered in time are DENIED: removed, and not asked again while the device stays plugged in.
pub fn expire(st: &mut State, rt: &mut Runtime, now: u64) -> Vec<Pending> {
    let gone: Vec<String> = st
        .pending
        .values()
        .filter(|p| p.expires <= now)
        .map(|p| p.id.clone())
        .collect();
    gone.into_iter()
        .filter_map(|id| st.pending.remove(&id))
        .inspect(|p| {
            rt.timed_out.insert(p.key.clone());
        })
        .collect()
}

/// Forget what belongs to devices that are no longer plugged in (prompts, attachments, timed-out marks). Decisions and grants stay.
pub fn drop_absent(st: &mut State, rt: &mut Runtime, present: &BTreeSet<String>) {
    st.pending.retain(|_, p| present.contains(&p.key));
    rt.attached.retain(|k, _| present.contains(k));
    rt.timed_out.retain(|k| present.contains(k));
}

pub fn valid_target_domain(d: &str, domains: &[String]) -> Result<(), String> {
    if d.is_empty() || ["host", "console", "any", "all", "*", "none"].contains(&d) {
        return Err(format!(
            "{d:?} is not a domain: storage goes to ONE domain you name, never to the host or to everybody"
        ));
    }
    if !domains.iter().any(|x| x == d) {
        return Err(format!("no domain {d:?}"));
    }
    Ok(())
}

/// The owner says yes. `domain` is required for storage and refused for a keyboard or pointer.
pub fn approve(
    st: &mut State,
    id: &str,
    domain: Option<&str>,
    read_only: bool,
    domains: &[String],
    now: u64,
) -> Result<String, String> {
    let p = st.pending.get(id).cloned().ok_or(
        "no such prompt (it may have timed out: the device is denied until it is plugged in again)",
    )?;
    let classes = p.device.classes();
    let first_seen = st.known.get(&p.key).map_or(now, |k| k.first_seen);
    let known = |verdict| Known {
        verdict,
        classes: classes.clone(),
        product: p.device.product.clone(),
        first_seen,
        decided_at: now,
        flags: p.flags.clone(),
    };
    match p.kind {
        PendingKind::NewInput | PendingKind::ClassChanged if !classes.contains(&Class::Storage) => {
            if domain.is_some() {
                return Err(
                    "a keyboard or pointer is never handed to a domain: it types into the console"
                        .into(),
                );
            }
            let k = known(Verdict::Approved);
            st.known.insert(p.key.clone(), k);
        }
        _ => {
            let d = domain.ok_or("storage needs the domain that may get it (--domain NAME)")?;
            valid_target_domain(d, domains)?;
            if let Some(g) = st.grants.get(&p.key) {
                if g.domain != d {
                    return Err(format!(
                        "already granted to domain {}: revoke it first (a device is never offered to two domains)",
                        g.domain
                    ));
                }
            }
            let only = classes
                .iter()
                .any(|c| c.is_input())
                .then(|| p.device.ifaces_of(Class::Storage));
            st.grants.insert(
                p.key.clone(),
                Grant {
                    domain: d.into(),
                    read_only,
                    only_ifaces: only,
                    at: now,
                },
            );
            let k = known(Verdict::Approved);
            st.known.insert(p.key.clone(), k);
        }
    }
    st.pending.remove(id);
    Ok(p.key)
}

pub fn deny(st: &mut State, id: &str, now: u64) -> Result<String, String> {
    let p = st.pending.remove(id).ok_or("no such prompt")?;
    st.known.insert(
        p.key.clone(),
        Known {
            verdict: Verdict::Denied,
            classes: p.device.classes(),
            product: p.device.product.clone(),
            first_seen: now,
            decided_at: now,
            flags: p.flags,
        },
    );
    Ok(p.key)
}

/// Forget a device: approval, denial, grant and any open prompt. It asks again the next time it is seen.
pub fn forget(st: &mut State, key: &str) -> bool {
    let a = st.known.remove(key).is_some();
    let b = st.grants.remove(key).is_some();
    let before = st.pending.len();
    st.pending.retain(|_, p| p.key != key);
    a || b || before != st.pending.len()
}

/// Take storage away from its domain (the device stays known; it asks which domain next time).
pub fn revoke(st: &mut State, key: &str) -> bool {
    st.grants.remove(key).is_some()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_restart_the_daemon_never_saw_as_down_is_still_a_new_vm() {
        // run 77318: the USB VM crashed and came back inside one slow poll; the marker was never seen missing
        let mut w = super::VmWatch::default();
        assert!(
            !w.observe(Some("4711\n".into())),
            "the first VM is not a change"
        );
        assert!(
            !w.observe(Some("4711".into())),
            "the same VM is not a change"
        );
        assert!(!w.observe(None), "an unreadable pid file says nothing");
        assert!(
            !w.observe(Some("4711".into())),
            "and the VM is still the same after it"
        );
        assert!(
            w.observe(Some("4802".into())),
            "another QEMU is another VM: forget what was authorized"
        );
        assert!(!w.observe(Some("4802".into())), "once");
        assert!(!w.observe(Some("  ".into())), "an empty file says nothing");
    }

    use super::*;

    fn kbd(serial: &str, path: &str) -> Device {
        Device {
            path: path.into(),
            vid: "0627".into(),
            pid: "0001".into(),
            serial: serial.into(),
            product: "QEMU USB Keyboard".into(),
            ifaces: vec![Iface {
                class: 3,
                sub: 1,
                proto: 1,
            }],
        }
    }
    fn disk(serial: &str) -> Device {
        Device {
            path: "1-2".into(),
            vid: "46f4".into(),
            pid: "0001".into(),
            serial: serial.into(),
            product: "QEMU HARDDISK".into(),
            ifaces: vec![Iface {
                class: 8,
                sub: 6,
                proto: 0x50,
            }],
        }
    }
    fn badusb() -> Device {
        Device {
            path: "1-3".into(),
            vid: "dead".into(),
            pid: "beef".into(),
            serial: "x".into(),
            product: "Flash".into(),
            ifaces: vec![
                Iface {
                    class: 8,
                    sub: 6,
                    proto: 0x50,
                },
                Iface {
                    class: 3,
                    sub: 1,
                    proto: 1,
                },
            ],
        }
    }
    fn doms() -> Vec<String> {
        vec!["work".into(), "personal".into()]
    }
    fn ev(st: &mut State, rt: &mut Runtime, d: &Device) -> Decision {
        evaluate(st, rt, d, 100, 120)
    }

    #[test]
    fn a_new_keyboard_is_held_and_asks_first() {
        let (mut st, mut rt) = (State::default(), Runtime::default());
        let d = ev(&mut st, &mut rt, &kbd("A", "1-1"));
        assert!(matches!(d.action, Action::Hold { .. }), "{d:?}");
        assert!(d.flags.contains(&"new-input-device".to_string()));
        assert_eq!(st.pending.len(), 1);
        // asking again does not open a second prompt
        ev(&mut st, &mut rt, &kbd("A", "1-1"));
        assert_eq!(st.pending.len(), 1);
    }
    #[test]
    fn approval_is_remembered_and_the_keyboard_goes_to_the_console_only() {
        let (mut st, mut rt) = (State::default(), Runtime::default());
        let Action::Hold { pending } = ev(&mut st, &mut rt, &kbd("A", "1-1")).action else {
            panic!()
        };
        assert!(approve(&mut st, &pending, Some("work"), false, &doms(), 101).is_err());
        approve(&mut st, &pending, None, false, &doms(), 101).unwrap();
        let d = ev(&mut st, &mut rt, &kbd("A", "1-1"));
        assert_eq!(
            d.action,
            Action::Allow {
                target: Target::Console,
                ifaces: None,
                read_only: false
            }
        );
        assert!(st.pending.is_empty());
        // the same keyboard in another port is a NEW device
        assert!(matches!(
            ev(&mut st, &mut rt, &kbd("A", "1-4")).action,
            Action::Hold { .. }
        ));
        // another keyboard with another serial too
        assert!(matches!(
            ev(&mut st, &mut rt, &kbd("B", "1-1")).action,
            Action::Hold { .. }
        ));
    }
    #[test]
    fn a_denied_keyboard_stays_denied_and_forget_makes_it_ask_again() {
        let (mut st, mut rt) = (State::default(), Runtime::default());
        let Action::Hold { pending } = ev(&mut st, &mut rt, &kbd("A", "1-1")).action else {
            panic!()
        };
        let key = deny(&mut st, &pending, 101).unwrap();
        assert_eq!(ev(&mut st, &mut rt, &kbd("A", "1-1")).action, Action::Deny);
        assert!(forget(&mut st, &key));
        assert!(matches!(
            ev(&mut st, &mut rt, &kbd("A", "1-1")).action,
            Action::Hold { .. }
        ));
    }
    #[test]
    fn no_answer_in_time_means_denied_and_it_does_not_nag() {
        let (mut st, mut rt) = (State::default(), Runtime::default());
        ev(&mut st, &mut rt, &kbd("A", "1-1")); // expires at 220
        assert!(expire(&mut st, &mut rt, 219).is_empty());
        assert_eq!(expire(&mut st, &mut rt, 220).len(), 1);
        assert!(st.pending.is_empty());
        let d = evaluate(&mut st, &mut rt, &kbd("A", "1-1"), 221, 120);
        assert_eq!(d.action, Action::Deny);
        assert_eq!(d.reason, "prompt timed out");
        // unplugging it clears the mark: plug it in again and it asks again
        let present = BTreeSet::new();
        drop_absent(&mut st, &mut rt, &present);
        assert!(matches!(
            evaluate(&mut st, &mut rt, &kbd("A", "1-1"), 300, 120).action,
            Action::Hold { .. }
        ));
    }
    #[test]
    fn an_approved_device_that_changes_its_classes_is_held_and_flagged() {
        let (mut st, mut rt) = (State::default(), Runtime::default());
        let Action::Hold { pending } = ev(&mut st, &mut rt, &kbd("A", "1-1")).action else {
            panic!()
        };
        approve(&mut st, &pending, None, false, &doms(), 1).unwrap();
        // the same fingerprint now also presents storage (a rubber-ducky style change)
        let mut changed = kbd("A", "1-1");
        changed.ifaces.push(Iface {
            class: 8,
            sub: 6,
            proto: 0x50,
        });
        let d = ev(&mut st, &mut rt, &changed);
        assert!(matches!(d.action, Action::Hold { .. }));
        assert!(d.flags.contains(&"hid+storage".to_string()), "{d:?}");
        // and one that turns from keyboard into a pointer only
        let mut ptr = kbd("A", "1-1");
        ptr.ifaces = vec![Iface {
            class: 3,
            sub: 1,
            proto: 2,
        }];
        let d = ev(&mut st, &mut rt, &ptr);
        assert!(matches!(d.action, Action::Hold { .. }));
        assert!(d.flags.contains(&"class-changed".to_string()));
    }
    #[test]
    fn storage_that_also_types_is_held_and_only_its_storage_interface_can_ever_be_authorized() {
        let (mut st, mut rt) = (State::default(), Runtime::default());
        let d = ev(&mut st, &mut rt, &badusb());
        let Action::Hold { pending } = d.action else {
            panic!("{d:?}")
        };
        assert!(d.flags.contains(&"hid+storage".to_string()));
        assert_eq!(st.pending[&pending].kind, PendingKind::Composite);
        assert!(approve(&mut st, &pending, None, false, &doms(), 1).is_err());
        approve(&mut st, &pending, Some("work"), true, &doms(), 1).unwrap();
        let d = ev(&mut st, &mut rt, &badusb());
        assert_eq!(
            d.action,
            Action::Allow {
                target: Target::Domain("work".into()),
                ifaces: Some(vec![0]),
                read_only: true
            },
            "interface 1 is the HID part and must stay dead"
        );
        // if it later shows a different layout, it is held again
        let mut other = badusb();
        other.ifaces.swap(0, 1);
        assert!(matches!(
            ev(&mut st, &mut rt, &other).action,
            Action::Hold { .. }
        ));
    }
    #[test]
    fn storage_goes_only_to_the_domain_the_owner_chose() {
        let (mut st, mut rt) = (State::default(), Runtime::default());
        let Action::Hold { pending } = ev(&mut st, &mut rt, &disk("S1")).action else {
            panic!()
        };
        for bad in ["", "host", "console", "any", "*", "nope"] {
            assert!(
                approve(&mut st, &pending, Some(bad), false, &doms(), 1).is_err(),
                "{bad}"
            );
        }
        assert!(
            approve(&mut st, &pending, None, false, &doms(), 1).is_err(),
            "no domain, no storage"
        );
        approve(&mut st, &pending, Some("personal"), false, &doms(), 1).unwrap();
        let d = ev(&mut st, &mut rt, &disk("S1"));
        assert_eq!(
            d.action,
            Action::Allow {
                target: Target::Domain("personal".into()),
                ifaces: None,
                read_only: false
            }
        );
        assert_eq!(rt.attached.get(&disk("S1").key()), Some(&"personal".into()));
    }
    #[test]
    fn a_device_is_never_offered_to_two_domains() {
        let (mut st, mut rt) = (State::default(), Runtime::default());
        let Action::Hold { pending } = ev(&mut st, &mut rt, &disk("S1")).action else {
            panic!()
        };
        approve(&mut st, &pending, Some("work"), false, &doms(), 1).unwrap();
        ev(&mut st, &mut rt, &disk("S1"));
        // a second prompt for the same device (replug) cannot move the grant to another domain without a revoke
        let key = disk("S1").key();
        st.pending.insert(
            "px".into(),
            Pending {
                id: "px".into(),
                key: key.clone(),
                kind: PendingKind::Storage,
                device: disk("S1"),
                flags: vec![],
                since: 1,
                expires: 999,
            },
        );
        let e = approve(&mut st, "px", Some("personal"), false, &doms(), 2).unwrap_err();
        assert!(e.contains("revoke"), "{e}");
        // the runtime check: attached to work, a grant that says personal is refused
        rt.attached.insert(key.clone(), "work".into());
        st.grants.get_mut(&key).unwrap().domain = "personal".into();
        assert_eq!(ev(&mut st, &mut rt, &disk("S1")).action, Action::Deny);
        // revoke takes it away
        assert!(revoke(&mut st, &key));
        assert!(matches!(
            ev(&mut st, &mut rt, &disk("S1")).action,
            Action::Hold { .. } | Action::Deny
        ));
    }
    #[test]
    fn hubs_are_authorized_inside_the_usb_vm_only_and_everything_else_is_denied() {
        let (mut st, mut rt) = (State::default(), Runtime::default());
        let mut hub = kbd("H", "1-5");
        hub.ifaces = vec![Iface {
            class: 9,
            sub: 0,
            proto: 0,
        }];
        assert!(matches!(
            ev(&mut st, &mut rt, &hub).action,
            Action::Allow {
                target: Target::UsbVmOnly,
                ..
            }
        ));
        for (class, what) in [
            (1u8, "audio"),
            (0x0e, "video"),
            (0xe0, "wireless"),
            (0xff, "other"),
            (7, "other"),
        ] {
            let mut d = kbd("Z", "1-6");
            d.ifaces = vec![Iface {
                class,
                sub: 0,
                proto: 0,
            }];
            let r = ev(&mut st, &mut rt, &d);
            assert_eq!(r.action, Action::Deny, "{what}");
            assert!(r.reason.contains(what), "{}", r.reason);
        }
        let mut none = kbd("Z", "1-7");
        none.ifaces.clear();
        assert_eq!(ev(&mut st, &mut rt, &none).action, Action::Deny);
        assert!(st.pending.is_empty(), "denied classes never open a prompt");
    }
    #[test]
    fn a_flood_of_new_keyboards_cannot_fill_memory() {
        let (mut st, mut rt) = (State::default(), Runtime::default());
        for n in 0..200 {
            ev(&mut st, &mut rt, &kbd(&format!("S{n}"), "1-1"));
        }
        assert_eq!(st.pending.len(), MAX_PENDING);
        assert_eq!(
            ev(&mut st, &mut rt, &kbd("S999", "1-1")).action,
            Action::Deny
        );
    }
    #[test]
    fn unplugging_forgets_prompts_and_attachments_but_not_decisions() {
        let (mut st, mut rt) = (State::default(), Runtime::default());
        let Action::Hold { pending } = ev(&mut st, &mut rt, &disk("S1")).action else {
            panic!()
        };
        approve(&mut st, &pending, Some("work"), false, &doms(), 1).unwrap();
        ev(&mut st, &mut rt, &disk("S1"));
        ev(&mut st, &mut rt, &kbd("A", "1-1"));
        drop_absent(&mut st, &mut rt, &BTreeSet::new());
        assert!(st.pending.is_empty() && rt.attached.is_empty());
        assert_eq!(
            st.grants.len(),
            1,
            "the grant is the owner's decision and stays"
        );
    }
}

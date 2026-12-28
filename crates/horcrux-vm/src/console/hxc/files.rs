//! The node's part of file and drive redirection and the guest printer
//! (C5): the client's `files` data channel <-> the guest tools' file
//! messages. The node checks rights and limits, counts, and reports every
//! finished transfer for the audit log; the bytes pass through unchanged
//! (the receiver acknowledges them end to end, so neither side runs ahead
//! of the other by more than the window).
//!
//! `files` channel (ordered, reliable): JSON text messages and binary data
//! messages (`id u32 LE`, `offset u64 LE`, bytes; the guest-proto
//! `FileData` layout).
//!
//! | client -> node | node -> client |
//! |---|---|
//! | `{"t":"list","req","path"}` | `{"t":"listing","req","path","root","entries":[{name,dir,size,mtime}],"error"}` |
//! | `{"t":"put","id","path","name","size"}` + data | `{"t":"status","id","bytes","done","error","path"}` |
//! | `{"t":"get","id","path"}` | `{"t":"open","id","kind","name","size","mime"}` + data |
//! | `{"t":"status","id","bytes","done"}` (acknowledges a download / print job) | |
//! | `{"t":"cancel","id"}` | `{"t":"cancel","id"}` |
//!
//! Print jobs arrive unasked as `open` with `kind: "print"` and an id at or
//! above 2^31.
use horcrux_guest_proto::{self as gproto, Msg, GUEST_ID_BASE};
use serde_json::{json, Value};
use std::collections::HashMap;

/// What a transfer was, for the audit log and the session's numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEvent {
    /// `upload` (client -> guest), `download` (guest -> client) or `print`.
    pub direction: &'static str,
    pub name: String,
    /// Upload: where it ended up in the guest; download: what was asked.
    pub path: String,
    pub size: u64,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug)]
struct Transfer {
    direction: &'static str,
    name: String,
    path: String,
    size: u64,
    /// Bytes passed so far.
    moved: u64,
}

/// What the relay asks the session to do.
#[derive(Debug, PartialEq)]
pub enum Action {
    Guest(Msg),
    ClientText(String),
    ClientData(Vec<u8>),
    Event(FileEvent),
    /// The policy says "ask": the request is held until the owner answers (then `Relay::release`).
    Wait(Box<Waiting>),
}

/// A held request and its question.
#[derive(Debug)]
pub struct Waiting {
    pub key: (u8, u32),
    pub ask: String,
    pub summary: String,
    pub preview: String,
    pub out: bool,
    pub rx: tokio::sync::oneshot::Receiver<bool>,
}
impl PartialEq for Waiting {
    fn eq(&self, o: &Self) -> bool {
        self.key == o.key && self.ask == o.ask
    }
}

/// At most this many requests wait for an answer at once; more are refused.
const MAX_HELD: usize = 4;

pub struct Relay {
    allowed: bool,
    max_bytes: u64,
    transfers: HashMap<u32, Transfer>,
    /// Downloads asked for and not yet opened by the guest: id -> path.
    asked: HashMap<u32, String>,
    pub bytes_in: u64,
    pub bytes_out: u64,
    /// Set for a domain's viewer: every list / download / upload goes through the policy first.
    gate_vm: Option<String>,
    held: HashMap<(u8, u32), Value>,
    granted: std::collections::HashSet<(u8, u32)>,
}

const DENIED: &str = "moving files needs VM.Console.Files (and files enabled on the node)";

impl Relay {
    pub fn new(allowed: bool, max_file_mib: u32) -> Self {
        Self {
            allowed,
            max_bytes: max_file_mib as u64 * 1024 * 1024,
            transfers: HashMap::new(),
            asked: HashMap::new(),
            bytes_in: 0,
            bytes_out: 0,
            gate_vm: None,
            held: HashMap::new(),
            granted: Default::default(),
        }
    }

    /// Put this relay behind the policy when the VM is a domain (the owner's screen <-> domain rules).
    pub fn gate_for(&mut self, vm_id: &str) {
        if super::frame_guard::is_domain(vm_id) {
            self.gate_vm = Some(vm_id.to_string());
        }
    }

    /// Policy check for one request. `None` = go on, `Some(actions)` = handled here (refused or held).
    fn gate(
        &mut self,
        key: (u8, u32),
        v: &Value,
        out: bool,
        summary: String,
        preview: &str,
        bytes: usize,
    ) -> Option<Vec<Action>> {
        use super::frame_guard::{check, Dir, Gated, Kind};
        let vm = self.gate_vm.clone()?;
        if self.granted.remove(&key) {
            return None;
        }
        let refuse = |what: &str| -> Vec<Action> {
            match key.0 {
                b'l' => vec![Action::ClientText(
                    json!({"t": "listing", "req": key.1, "path": "", "error": what}).to_string(),
                )],
                _ => vec![Self::status(key.1, what)],
            }
        };
        if self.held.len() >= MAX_HELD {
            return Some(refuse("too many requests are waiting for your answer"));
        }
        match check(
            &vm,
            if out { Dir::Out } else { Dir::In },
            Kind::File,
            summary.clone(),
            preview,
            bytes,
        ) {
            Gated::Open => None,
            Gated::Blocked => Some(refuse("the policy of this domain does not allow this")),
            Gated::Wait(ask, rx) => {
                self.held.insert(key, v.clone());
                let mut acts = vec![];
                if key.0 != b'l' {
                    acts.push(Action::ClientText(
                        json!({"t": "status", "id": key.1, "ask": ask}).to_string(),
                    ));
                }
                acts.push(Action::Wait(Box::new(Waiting {
                    key,
                    ask,
                    summary,
                    preview: super::frame_guard::clean_preview(preview),
                    out,
                    rx,
                })));
                Some(acts)
            }
        }
    }

    /// The owner answered a held request: carry it out, or refuse it. A request that is not held (session ended, cancelled) does nothing.
    pub fn release(&mut self, key: (u8, u32), allow: bool) -> Vec<Action> {
        let Some(v) = self.held.remove(&key) else {
            return vec![];
        };
        if !allow {
            return match key.0 {
                b'l' => vec![Action::ClientText(
                    json!({"t": "listing", "req": key.1, "path": "", "error": "you said no"})
                        .to_string(),
                )],
                _ => vec![Self::status(key.1, "you said no")],
            };
        }
        self.granted.insert(key);
        let mut out = vec![];
        if key.0 == b'p' {
            out.push(Action::ClientText(
                json!({"t": "status", "id": key.1, "go": true}).to_string(),
            ));
        }
        out.extend(self.from_client(v.to_string().as_bytes(), false));
        self.granted.remove(&key);
        out
    }

    fn status(id: u32, error: &str) -> Action {
        Action::ClientText(json!({"t": "status", "id": id, "error": error}).to_string())
    }

    fn end(
        &mut self,
        id: u32,
        ok: bool,
        error: Option<String>,
        path: Option<String>,
    ) -> Option<Action> {
        let t = self.transfers.remove(&id)?;
        Some(Action::Event(FileEvent {
            direction: t.direction,
            name: t.name,
            path: path.unwrap_or(t.path),
            size: if ok { t.size } else { t.moved },
            ok,
            error,
        }))
    }

    /// A message on the client's `files` channel.
    pub fn from_client(&mut self, data: &[u8], binary: bool) -> Vec<Action> {
        if binary {
            let Some((id, off, bytes)) = gproto::parse_file_data(data) else {
                return vec![];
            };
            let Some(t) = self
                .transfers
                .get_mut(&id)
                .filter(|t| t.direction == "upload")
            else {
                return vec![];
            };
            t.moved = t.moved.max(off + bytes.len() as u64);
            if t.moved > t.size {
                let mut v = vec![
                    Action::Guest(Msg::FileCancel(id)),
                    Self::status(id, "more data than announced"),
                ];
                v.extend(self.end(id, false, Some("more data than announced".into()), None));
                return v;
            }
            self.bytes_in += bytes.len() as u64;
            return vec![Action::Guest(Msg::FileData(gproto::FileData {
                id,
                offset: off,
                data: bytes.to_vec(),
            }))];
        }
        let Ok(v) = serde_json::from_slice::<Value>(data) else {
            return vec![];
        };
        let id = v["id"].as_u64().unwrap_or(u64::MAX);
        let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
        match v["t"].as_str().unwrap_or("") {
            "list" => {
                let req = v["req"].as_u64().unwrap_or(0) as u32;
                if self.allowed {
                    if let Some(a) = self.gate(
                        (b'l', req),
                        &v,
                        true,
                        "list the folders of this domain".into(),
                        &s("path"),
                        0,
                    ) {
                        return a;
                    }
                }
                if !self.allowed {
                    return vec![Action::ClientText(
                        json!({"t": "listing", "req": req, "path": s("path"), "error": DENIED})
                            .to_string(),
                    )];
                }
                vec![Action::Guest(Msg::FileList(gproto::FileList {
                    req,
                    path: s("path"),
                }))]
            }
            t @ ("put" | "get") => {
                if id >= GUEST_ID_BASE as u64 {
                    return vec![Self::status(id as u32, "bad transfer id")];
                }
                let id = id as u32;
                if !self.allowed {
                    return vec![Self::status(id, DENIED)];
                }
                if self.transfers.contains_key(&id) || self.asked.contains_key(&id) {
                    return vec![Self::status(id, "this transfer id is in use")];
                }
                let held_key = (if t == "get" { b'g' } else { b'p' }, id);
                if t == "get" {
                    if let Some(a) = self.gate(
                        held_key,
                        &v,
                        true,
                        "download a file from this domain".into(),
                        &s("path"),
                        0,
                    ) {
                        return a;
                    }
                    self.asked.insert(id, s("path"));
                    return vec![Action::Guest(Msg::FileGet(gproto::FileGet {
                        id,
                        path: s("path"),
                    }))];
                }
                let size = v["size"].as_u64().unwrap_or(0);
                if let Some(a) = self.gate(
                    held_key,
                    &v,
                    false,
                    format!("upload a file into this domain, {size} bytes"),
                    &s("name"),
                    size as usize,
                ) {
                    return a;
                }
                if self.max_bytes > 0 && size > self.max_bytes {
                    return vec![Self::status(
                        id,
                        "the file is larger than this node allows (files.max_file_mib)",
                    )];
                }
                if !gproto::safe_file_name(&s("name")) || !gproto::safe_rel_path(&s("path")) {
                    return vec![Self::status(id, "this file name or folder cannot be used")];
                }
                self.transfers.insert(
                    id,
                    Transfer {
                        direction: "upload",
                        name: s("name"),
                        path: s("path"),
                        size,
                        moved: 0,
                    },
                );
                vec![Action::Guest(Msg::FileOpen(gproto::FileOpen {
                    id,
                    kind: "file".into(),
                    path: s("path"),
                    name: s("name"),
                    size,
                    mime: String::new(),
                }))]
            }
            "status" => {
                let id = id as u32;
                if !self
                    .transfers
                    .get(&id)
                    .is_some_and(|t| t.direction != "upload")
                {
                    return vec![];
                }
                let st = gproto::FileStatus {
                    id,
                    bytes: v["bytes"].as_u64().unwrap_or(0),
                    done: v["done"].as_bool().unwrap_or(false),
                    error: v["error"].as_str().map(str::to_string),
                    path: None,
                };
                let mut out = vec![];
                if st.done || st.error.is_some() {
                    out.extend(self.end(id, st.error.is_none(), st.error.clone(), None));
                }
                out.insert(0, Action::Guest(Msg::FileStatus(st)));
                out
            }
            "cancel" => {
                let id = id as u32;
                self.asked.remove(&id);
                let mut out = vec![Action::Guest(Msg::FileCancel(id))];
                out.extend(self.end(id, false, Some("cancelled".into()), None));
                out
            }
            _ => vec![],
        }
    }

    /// A file message from the guest tools.
    pub fn from_guest(&mut self, m: Msg) -> Vec<Action> {
        match m {
            Msg::FileListing(l) => vec![Action::ClientText(
                json!({"t": "listing", "req": l.req, "path": l.path, "root": l.root,
                       "entries": l.entries, "error": l.error})
                .to_string(),
            )],
            Msg::FileOpen(o) => {
                let print = o.kind == "print" && o.id >= GUEST_ID_BASE;
                let asked = self.asked.remove(&o.id);
                // a print job is pushed by the guest, nobody is there to be asked: only an explicit "allow" lets it through
                let print_blocked = print
                    && self.gate_vm.as_ref().is_some_and(|vm| {
                        super::frame_guard::gate().and_then(|g| {
                            g.verdict(
                                vm,
                                super::frame_guard::Dir::Out,
                                super::frame_guard::Kind::File,
                            )
                        }) != Some(super::frame_guard::Verdict::Allow)
                    });
                if !self.allowed || print_blocked || (!print && asked.is_none()) {
                    return vec![Action::Guest(Msg::FileCancel(o.id))];
                }
                if self.max_bytes > 0 && o.size > self.max_bytes {
                    let err = "the file is larger than this node allows (files.max_file_mib)";
                    let mut v = vec![Action::Guest(Msg::FileStatus(gproto::FileStatus {
                        id: o.id,
                        error: Some(err.into()),
                        ..Default::default()
                    }))];
                    if !print {
                        v.push(Self::status(o.id, err));
                    }
                    return v;
                }
                self.transfers.insert(
                    o.id,
                    Transfer {
                        direction: if print { "print" } else { "download" },
                        name: o.name.clone(),
                        path: asked.unwrap_or_default(),
                        size: o.size,
                        moved: 0,
                    },
                );
                vec![Action::ClientText(
                    json!({"t": "open", "id": o.id, "kind": if print {"print"} else {"file"},
                           "name": o.name, "size": o.size, "mime": o.mime})
                    .to_string(),
                )]
            }
            Msg::FileData(d) => {
                let Some(t) = self
                    .transfers
                    .get_mut(&d.id)
                    .filter(|t| t.direction != "upload")
                else {
                    return vec![];
                };
                t.moved = t.moved.max(d.offset + d.data.len() as u64);
                self.bytes_out += d.data.len() as u64;
                vec![Action::ClientData(gproto::file_data_bytes(
                    d.id, d.offset, &d.data,
                ))]
            }
            Msg::FileStatus(st) => {
                // a refused download has no transfer yet: only "asked"
                if st.error.is_some() && self.asked.remove(&st.id).is_some() {
                    return vec![Action::ClientText(
                        json!({"t": "status", "id": st.id, "error": st.error}).to_string(),
                    )];
                }
                let mut out = vec![Action::ClientText(
                    json!({"t": "status", "id": st.id, "bytes": st.bytes, "done": st.done,
                           "error": st.error, "path": st.path})
                    .to_string(),
                )];
                if st.done || st.error.is_some() {
                    out.extend(self.end(st.id, st.error.is_none() && st.done, st.error, st.path));
                }
                out
            }
            Msg::FileCancel(id) => {
                let mut out = vec![Action::ClientText(
                    json!({"t": "cancel", "id": id}).to_string(),
                )];
                out.extend(self.end(id, false, Some("cancelled in the guest".into()), None));
                out
            }
            _ => vec![],
        }
    }

    /// The session ends: stop what is still moving.
    pub fn close(&mut self) -> Vec<Action> {
        let ids: Vec<u32> = self.transfers.keys().copied().collect();
        let mut out = Vec::new();
        for id in ids {
            out.push(Action::Guest(Msg::FileCancel(id)));
            out.extend(self.end(id, false, Some("session ended".into()), None));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(a: &Action) -> Value {
        match a {
            Action::ClientText(t) => serde_json::from_str(t).unwrap(),
            a => panic!("{a:?}"),
        }
    }

    #[test]
    fn denied_without_the_right() {
        let mut r = Relay::new(false, 10);
        let a = r.from_client(br#"{"t":"list","req":4,"path":""}"#, false);
        assert_eq!(text(&a[0])["error"], DENIED);
        let a = r.from_client(
            br#"{"t":"put","id":1,"path":"","name":"x","size":3}"#,
            false,
        );
        assert_eq!(text(&a[0])["error"], DENIED);
        // a print job of the guest is cancelled, never shown
        let a = r.from_guest(Msg::FileOpen(gproto::FileOpen {
            id: GUEST_ID_BASE,
            kind: "print".into(),
            ..Default::default()
        }));
        assert_eq!(a, vec![Action::Guest(Msg::FileCancel(GUEST_ID_BASE))]);
    }

    #[test]
    fn upload_relays_and_audits() {
        let mut r = Relay::new(true, 1);
        assert!(matches!(
            text(&r.from_client(br#"{"t":"put","id":1,"path":"","name":"big","size":2000000}"#, false)[0])["error"].as_str(),
            Some(e) if e.contains("max_file_mib")
        ));
        assert!(text(
            &r.from_client(
                br#"{"t":"put","id":1,"path":"..","name":"x","size":1}"#,
                false
            )[0]
        )["error"]
            .is_string());
        let a = r.from_client(
            br#"{"t":"put","id":2,"path":"Downloads","name":"a.txt","size":5}"#,
            false,
        );
        assert!(matches!(&a[0], Action::Guest(Msg::FileOpen(o)) if o.id == 2 && o.size == 5));
        let a = r.from_client(&gproto::file_data_bytes(2, 0, b"hello"), true);
        assert!(matches!(&a[0], Action::Guest(Msg::FileData(d)) if d.data == b"hello"));
        assert_eq!(r.bytes_in, 5);
        let a = r.from_guest(Msg::FileStatus(gproto::FileStatus {
            id: 2,
            bytes: 5,
            done: true,
            path: Some("Downloads/a.txt".into()),
            ..Default::default()
        }));
        assert_eq!(text(&a[0])["path"], "Downloads/a.txt");
        assert_eq!(
            a[1],
            Action::Event(FileEvent {
                direction: "upload",
                name: "a.txt".into(),
                path: "Downloads/a.txt".into(),
                size: 5,
                ok: true,
                error: None
            })
        );
        // data for a finished/unknown transfer goes nowhere
        assert!(r
            .from_client(&gproto::file_data_bytes(2, 5, b"x"), true)
            .is_empty());
    }

    #[test]
    fn download_print_and_close() {
        let mut r = Relay::new(true, 0);
        // an open the client did not ask for is cancelled
        let a = r.from_guest(Msg::FileOpen(gproto::FileOpen {
            id: 9,
            ..Default::default()
        }));
        assert_eq!(a, vec![Action::Guest(Msg::FileCancel(9))]);
        r.from_client(br#"{"t":"get","id":9,"path":"Docs/r.pdf"}"#, false);
        let a = r.from_guest(Msg::FileOpen(gproto::FileOpen {
            id: 9,
            kind: "file".into(),
            name: "r.pdf".into(),
            size: 3,
            ..Default::default()
        }));
        assert_eq!(text(&a[0])["t"], "open");
        let a = r.from_guest(Msg::FileData(gproto::FileData {
            id: 9,
            offset: 0,
            data: vec![1, 2, 3],
        }));
        assert_eq!(
            a,
            vec![Action::ClientData(gproto::file_data_bytes(
                9,
                0,
                &[1, 2, 3]
            ))]
        );
        let a = r.from_client(br#"{"t":"status","id":9,"bytes":3,"done":true}"#, false);
        assert!(matches!(&a[0], Action::Guest(Msg::FileStatus(s)) if s.done && s.bytes == 3));
        assert!(
            matches!(&a[1], Action::Event(e) if e.direction == "download" && e.path == "Docs/r.pdf" && e.ok)
        );
        // a refused download
        r.from_client(br#"{"t":"get","id":10,"path":"nope"}"#, false);
        let a = r.from_guest(Msg::FileStatus(gproto::FileStatus {
            id: 10,
            error: Some("no such file".into()),
            ..Default::default()
        }));
        assert_eq!(text(&a[0])["error"], "no such file");
        // a print job, then the session ends mid-way
        let pid = GUEST_ID_BASE + 3;
        let a = r.from_guest(Msg::FileOpen(gproto::FileOpen {
            id: pid,
            kind: "print".into(),
            name: "1-doc.pdf".into(),
            size: 10,
            mime: "application/pdf".into(),
            ..Default::default()
        }));
        assert_eq!(text(&a[0])["kind"], "print");
        let a = r.close();
        assert_eq!(a[0], Action::Guest(Msg::FileCancel(pid)));
        assert!(matches!(&a[1], Action::Event(e) if e.direction == "print" && !e.ok));
        // client ids may not take the guest's range
        let a = r.from_client(
            format!(r#"{{"t":"get","id":{pid},"path":"x"}}"#).as_bytes(),
            false,
        );
        assert_eq!(text(&a[0])["error"], "bad transfer id");
    }

    // ---- the gate of a domain's viewer (policy: owner's screen <-> domain) ----
    use crate::console::hxc::frame_guard::{self as fg, fake::*, Dir, Kind, Verdict};
    use std::sync::Arc;

    fn gated(g: &Arc<FakeGate>) -> Relay {
        fg::set_gate(Some(g.clone()));
        let mut r = Relay::new(true, 10);
        r.gate_for("dom1");
        r
    }
    fn errs(a: &[Action]) -> Vec<String> {
        a.iter()
            .filter_map(|x| match x {
                Action::ClientText(t) => serde_json::from_str::<Value>(t)
                    .ok()
                    .and_then(|v| v["error"].as_str().map(str::to_string)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_domain_viewer_is_denied_by_default_and_a_plain_vm_is_not_gated() {
        let _l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let g = Arc::new(FakeGate::default());
        let mut r = gated(&g);
        let put = br#"{"t":"put","id":1,"path":"","name":"x","size":3}"#;
        let a = r.from_client(put, false);
        assert!(errs(&a)[0].contains("policy"), "{a:?}");
        assert!(r
            .from_client(br#"{"t":"get","id":2,"path":"a"}"#, false)
            .iter()
            .all(|x| !matches!(x, Action::Guest(_))));
        let a = r.from_client(br#"{"t":"list","req":4,"path":""}"#, false);
        assert!(matches!(&a[0], Action::ClientText(t) if t.contains("policy")));
        // a VM that is not a domain: no gate at all
        let mut plain = Relay::new(true, 10);
        plain.gate_for("vm-7");
        assert!(plain
            .from_client(put, false)
            .iter()
            .any(|x| matches!(x, Action::Guest(Msg::FileOpen(_)))));
        fg::set_gate(None);
    }

    #[test]
    fn allow_passes_and_ask_holds_until_the_answer() {
        let _l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let g = Arc::new(FakeGate::default());
        g.set(Dir::In, Kind::File, Verdict::Allow);
        g.set(Dir::Out, Kind::File, Verdict::Ask);
        let mut r = gated(&g);
        let a = r.from_client(
            br#"{"t":"put","id":1,"path":"","name":"x","size":3}"#,
            false,
        );
        assert!(
            a.iter()
                .any(|x| matches!(x, Action::Guest(Msg::FileOpen(_)))),
            "allow: goes on"
        );
        // a download asks
        let a = r.from_client(br#"{"t":"get","id":2,"path":"Docs/r.pdf"}"#, false);
        assert!(
            !a.iter().any(|x| matches!(x, Action::Guest(_))),
            "nothing reaches the guest while asking"
        );
        assert!(a
            .iter()
            .any(|x| matches!(x, Action::ClientText(t) if t.contains("\"ask\""))));
        let Some(Action::Wait(w)) = a.into_iter().find(|x| matches!(x, Action::Wait(_))) else {
            panic!()
        };
        assert_eq!(w.key, (b'g', 2));
        assert!(w.preview.contains("r.pdf") && w.summary.contains("download"));
        // no: refused, nothing for the guest
        let a = r.release((b'g', 2), false);
        assert_eq!(errs(&a), vec!["you said no".to_string()]);
        // releasing twice does nothing
        assert!(r.release((b'g', 2), true).is_empty());
        // yes: the held request is carried out once
        let a = r.from_client(br#"{"t":"get","id":3,"path":"b"}"#, false);
        assert!(a.iter().any(|x| matches!(x, Action::Wait(_))));
        let a = r.release((b'g', 3), true);
        assert!(a
            .iter()
            .any(|x| matches!(x, Action::Guest(Msg::FileGet(_)))));
        // the grant is single use: the same id asks again
        r.from_client(br#"{"t":"cancel","id":3}"#, false);
        let a = r.from_client(br#"{"t":"get","id":3,"path":"b"}"#, false);
        assert!(a.iter().any(|x| matches!(x, Action::Wait(_))));
        fg::set_gate(None);
    }

    #[test]
    fn held_requests_are_capped_and_a_held_upload_tells_the_client_to_wait() {
        let _l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let g = Arc::new(FakeGate::default());
        g.set(Dir::In, Kind::File, Verdict::Ask);
        let mut r = gated(&g);
        let a = r.from_client(
            br#"{"t":"put","id":1,"path":"","name":"x","size":3}"#,
            false,
        );
        assert!(a
            .iter()
            .any(|x| matches!(x, Action::ClientText(t) if t.contains("\"ask\""))));
        let a = r.release((b'p', 1), true);
        assert!(
            matches!(&a[0], Action::ClientText(t) if t.contains("\"go\":true")),
            "the client is told to start sending"
        );
        assert!(a
            .iter()
            .any(|x| matches!(x, Action::Guest(Msg::FileOpen(_)))));
        for i in 10..14 {
            r.from_client(
                format!(r#"{{"t":"put","id":{i},"path":"","name":"x","size":3}}"#).as_bytes(),
                false,
            );
        }
        let a = r.from_client(
            br#"{"t":"put","id":20,"path":"","name":"x","size":3}"#,
            false,
        );
        assert!(errs(&a)[0].contains("too many"), "{a:?}");
        fg::set_gate(None);
    }

    #[test]
    fn a_print_job_pushed_by_a_domain_guest_needs_an_explicit_allow() {
        let _l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let g = Arc::new(FakeGate::default());
        let mut r = gated(&g);
        let open = || {
            Msg::FileOpen(gproto::FileOpen {
                id: GUEST_ID_BASE,
                kind: "print".into(),
                path: String::new(),
                name: "p.pdf".into(),
                size: 5,
                mime: "application/pdf".into(),
            })
        };
        assert!(
            matches!(r.from_guest(open())[0], Action::Guest(Msg::FileCancel(_))),
            "deny: cancelled"
        );
        g.set(Dir::Out, Kind::File, Verdict::Ask);
        assert!(
            matches!(r.from_guest(open())[0], Action::Guest(Msg::FileCancel(_))),
            "ask: nobody to ask, cancelled"
        );
        g.set(Dir::Out, Kind::File, Verdict::Allow);
        assert!(
            matches!(r.from_guest(open())[0], Action::ClientText(_)),
            "allow: shown"
        );
        fg::set_gate(None);
    }
}

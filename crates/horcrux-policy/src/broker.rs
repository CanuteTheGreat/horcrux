//! Services between domains: copy text, send a file, open a link in another domain.
//!
//! The only channel is guest -> HOST over vsock (host CID 2, one port per service). The host knows who is calling from the
//! peer CID the kernel reports, never from anything the guest writes. The decision comes from the compiled policy
//! (allow / deny / ask). For "ask" the HOST draws the prompt from its own records of the two domains (id, label); the guest
//! only supplies the target id and the payload. Delivery to the target is done by the host (`Deliver`); there is no path
//! from one guest to another.
//!
//! Wire format of one request (everything the guest sends is hostile input): one JSON header line (<= 4096 bytes, `\n`
//! terminated), then exactly `size` raw bytes.
use crate::audit::AuditLog;
use crate::compile::Compiled;
use crate::model::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

pub const MAX_HEADER: usize = 4096;
pub const MAX_TEXT: usize = 1 << 20;
pub const MAX_FILE: usize = 64 << 20;
pub const MAX_URL: usize = 2048;
pub const MAX_PENDING_PER_DOMAIN: usize = 4;
pub const MAX_PENDING_BYTES: usize = 128 << 20;
pub const ASK_TTL_SECS: u64 = 120;
pub const RATE_PER_MIN: usize = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Copy {
        to: String,
        text: String,
    },
    File {
        to: String,
        name: String,
        data: Vec<u8>,
    },
    Url {
        to: String,
        url: String,
    },
}

impl Request {
    pub fn kind(&self) -> ServiceKind {
        match self {
            Request::Copy { .. } => ServiceKind::Clipboard,
            Request::File { .. } => ServiceKind::File,
            Request::Url { .. } => ServiceKind::Url,
        }
    }
    pub fn to(&self) -> &str {
        match self {
            Request::Copy { to, .. } | Request::File { to, .. } | Request::Url { to, .. } => to,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Malformed(pub String);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    op: String,
    to: String,
    #[serde(default)]
    size: u64,
    name: Option<String>,
    sha256: Option<String>,
    url: Option<String>,
}

/// How many payload bytes the header announces (so the reader knows how much to read), after validating the header.
pub fn parse_header(line: &[u8]) -> Result<(ServiceKind, u64), Malformed> {
    let h = header(line)?;
    let k = kind_of(&h.op)?;
    check_size(k, h.size)?;
    Ok((k, h.size))
}

fn kind_of(op: &str) -> Result<ServiceKind, Malformed> {
    match op {
        "copy" => Ok(ServiceKind::Clipboard),
        "file" => Ok(ServiceKind::File),
        "url" => Ok(ServiceKind::Url),
        _ => Err(Malformed("unknown op".into())),
    }
}

fn check_size(k: ServiceKind, size: u64) -> Result<(), Malformed> {
    let (max, min) = match k {
        ServiceKind::Clipboard => (MAX_TEXT, 1),
        ServiceKind::File => (MAX_FILE, 0),
        ServiceKind::Url => (0, 0),
    };
    if size as usize > max || size > max as u64 || size < min {
        return Err(Malformed(format!("size {size} out of range for {k}")));
    }
    Ok(())
}

fn header(line: &[u8]) -> Result<Header, Malformed> {
    if line.len() > MAX_HEADER {
        return Err(Malformed("header too long".into()));
    }
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    if line.contains(&b'\n') {
        return Err(Malformed("more than one line in the header".into()));
    }
    serde_json::from_slice::<Header>(line)
        .map_err(|_| Malformed("header is not the expected JSON".into()))
}

/// Parse and fully validate one request. `payload` must be exactly the announced size.
pub fn parse_request(line: &[u8], payload: &[u8]) -> Result<Request, Malformed> {
    let h = header(line)?;
    let k = kind_of(&h.op)?;
    check_size(k, h.size)?;
    if payload.len() as u64 != h.size {
        return Err(Malformed("payload length differs from the header".into()));
    }
    if !valid_target(&h.to) {
        return Err(Malformed("target is not a domain id".into()));
    }
    match k {
        ServiceKind::Clipboard => {
            if h.name.is_some() || h.sha256.is_some() || h.url.is_some() {
                return Err(Malformed("unexpected field".into()));
            }
            let text =
                std::str::from_utf8(payload).map_err(|_| Malformed("text is not UTF-8".into()))?;
            if text.contains('\0') {
                return Err(Malformed("text contains NUL".into()));
            }
            Ok(Request::Copy {
                to: h.to,
                text: text.to_string(),
            })
        }
        ServiceKind::File => {
            if h.url.is_some() {
                return Err(Malformed("unexpected field".into()));
            }
            let name = h
                .name
                .ok_or_else(|| Malformed("file name missing".into()))?;
            check_file_name(&name)?;
            let want = h.sha256.ok_or_else(|| Malformed("sha256 missing".into()))?;
            if want.len() != 64 || !want.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Malformed("sha256 is not 64 hex digits".into()));
            }
            if hex::encode(Sha256::digest(payload)) != want.to_ascii_lowercase() {
                return Err(Malformed("sha256 does not match the bytes".into()));
            }
            Ok(Request::File {
                to: h.to,
                name,
                data: payload.to_vec(),
            })
        }
        ServiceKind::Url => {
            if h.name.is_some() || h.sha256.is_some() {
                return Err(Malformed("unexpected field".into()));
            }
            let url = h.url.ok_or_else(|| Malformed("url missing".into()))?;
            check_url(&url)?;
            Ok(Request::Url { to: h.to, url })
        }
    }
}

fn valid_target(s: &str) -> bool {
    valid_id(s)
}

/// Characters that make a name look like something else (bidi overrides, zero width, BOM) or break tools.
fn is_spoofy(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}' | '\u{2028}' | '\u{2029}')
}

pub fn check_file_name(n: &str) -> Result<(), Malformed> {
    let bad = |m: &str| Err(Malformed(format!("file name refused: {m}")));
    if n.is_empty() || n.len() > 255 {
        return bad("empty or longer than 255 bytes");
    }
    if n == "." || n == ".." {
        return bad("dot name");
    }
    if n.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) {
        return bad("path separator or a character Windows refuses");
    }
    if n.chars().any(is_spoofy) {
        return bad("control, zero-width or direction-override character");
    }
    if n.starts_with('-') || n.starts_with(' ') || n.ends_with(' ') || n.ends_with('.') {
        return bad("leading dash/space or trailing space/dot");
    }
    let stem = n.split('.').next().unwrap_or("").to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
    {
        return bad("reserved Windows device name");
    }
    Ok(())
}

pub fn check_url(u: &str) -> Result<(), Malformed> {
    let bad = |m: &str| Err(Malformed(format!("url refused: {m}")));
    if u.is_empty() || u.len() > MAX_URL {
        return bad("empty or too long");
    }
    if u.chars()
        .any(|c| c.is_control() || c.is_whitespace() || is_spoofy(c))
        || !u.is_ascii()
    {
        return bad("whitespace, control or non-ASCII character (use the punycode/percent form)");
    }
    // the same characters the guest tools refuse (guest-proto `safe_open_url`): a link the host passes on must be one they open
    if u.bytes().any(|b| b"\"'`\\<>^{}|".contains(&b)) {
        return bad("a quote, backslash, angle bracket, caret, brace or bar");
    }
    let rest = if let Some(r) = u.strip_prefix("https://") {
        r
    } else if let Some(r) = u.strip_prefix("http://") {
        r
    } else {
        return bad("only http and https links");
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains('\\') {
        return bad("no host, or a user@ part (a classic way to fake the visible host)");
    }
    Ok(())
}

/// What the host's own records say about a domain. Used to draw the prompt: never taken from the guest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Party {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AskView {
    pub id: String,
    pub from: Party,
    pub to: Party,
    pub kind: ServiceKind,
    /// Host-computed description ("text, 214 characters"); safe to draw.
    pub summary: String,
    /// Guest-supplied text, control characters replaced. Draw it in its own, clearly marked box.
    pub preview: String,
    pub created: u64,
    pub expires: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Delivered,
    Denied(&'static str),
    /// Waiting for the user: the id of the prompt.
    Pending(String),
    /// The policy said yes (and the user, if asked) but the target domain could not take it (not running, no guest tools, ...).
    Failed(String),
}

pub trait Deliver {
    /// `Ok(note)`: delivered; a non-empty note says HOW when it was not the plain way (goes into the audit line).
    /// `from` is the SENDING domain's name (the host's own record of the caller, never text from the guest).
    fn deliver(&self, from: &str, to: &str, req: &Request) -> Result<String, String>;
    /// Is this domain's VM running right now? The peer CID is only trustworthy while the domain that owns it holds it: a CID of a
    /// STOPPED domain is free, and a compromised QEMU of another domain can claim a free CID on /dev/vhost-vsock. Requests that
    /// name a CID whose domain is not running are therefore refused. Asked at every connection, from the host's own process table.
    fn running(&self, _domain: &str) -> bool {
        true
    }
}

struct Pending {
    view: AskView,
    from_cid: u32,
    /// CID of the target when the question was asked: an answer only counts for the same domain it was asked about
    to_cid: Option<u32>,
    req: Request,
    bytes: usize,
}

struct State {
    compiled: Compiled,
    domains: BTreeMap<String, Party>,
    cids: BTreeMap<u32, String>,
    pending: Vec<Pending>,
    recent: BTreeMap<u32, VecDeque<u64>>,
    /// last time a refused connection of this CID was written to the audit log, and how many were refused since
    refused: BTreeMap<u32, (u64, u32)>,
}

pub struct Broker<D: Deliver> {
    st: Mutex<State>,
    audit: AuditLog,
    deliver: D,
}

fn preview_of(r: &Request) -> (String, String) {
    let clean = |s: &str| {
        s.chars()
            .take(200)
            .map(|c| if c.is_control() { '\u{fffd}' } else { c })
            .collect::<String>()
    };
    match r {
        Request::Copy { text, .. } => (
            format!("text, {} characters", text.chars().count()),
            clean(text),
        ),
        Request::File { name, data, .. } => (format!("file, {} bytes", data.len()), clean(name)),
        Request::Url { url, .. } => ("link".into(), clean(url)),
    }
}

impl<D: Deliver> Broker<D> {
    pub fn new(compiled: Compiled, domains: &[DomainView], audit: AuditLog, deliver: D) -> Self {
        let b = Broker {
            st: Mutex::new(State {
                compiled: compiled.clone(),
                domains: BTreeMap::new(),
                cids: BTreeMap::new(),
                pending: vec![],
                recent: BTreeMap::new(),
                refused: BTreeMap::new(),
            }),
            audit,
            deliver,
        };
        b.update(compiled, domains);
        b
    }

    /// Swap in a new policy/domain list (atomic from the broker's point of view). Pending asks are re-checked when answered.
    pub fn update(&self, compiled: Compiled, domains: &[DomainView]) {
        let mut st = self.st.lock().unwrap();
        st.compiled = compiled;
        st.domains = domains
            .iter()
            .map(|d| {
                (
                    d.id.clone(),
                    Party {
                        id: d.id.clone(),
                        label: d.label.clone(),
                    },
                )
            })
            .collect();
        st.cids = domains
            .iter()
            .filter_map(|d| d.vsock_cid.map(|c| (c, d.id.clone())))
            .collect();
        // a question is about two particular domains (name, CID and colour as they were when it was asked): when either one
        // was deleted, recreated under the same name, or relabelled, the question is dropped (no click can answer it)
        let State {
            cids,
            domains: doms,
            pending,
            ..
        } = &mut *st;
        let before = pending.len();
        pending.retain(|p| {
            cids.get(&p.from_cid) == Some(&p.view.from.id)
                && doms.get(&p.view.from.id).map(|x| &x.label) == Some(&p.view.from.label)
                && doms.get(&p.view.to.id).map(|x| &x.label) == Some(&p.view.to.label)
                && p.to_cid.is_none_or(|c| cids.get(&c) == Some(&p.view.to.id))
        });
        let dropped = before - pending.len();
        drop(st);
        if dropped > 0 {
            let _ = self.audit.append(
                "ask-dropped",
                "",
                "",
                "",
                "deny",
                "domains",
                &format!(
                    "{dropped} waiting question(s) dropped: a domain they name changed or is gone"
                ),
            );
        }
    }

    /// May this CID connect to this port at all? (checked at accept(), before reading a byte)
    pub fn allow_connect(&self, cid: u32, port: u32) -> bool {
        let st = self.st.lock().unwrap();
        let owner = st.cids.get(&cid).cloned();
        let ok = owner
            .as_deref()
            .and_then(|_| st.compiled.vsock_for_cid(cid))
            .is_some_and(|v| v.ports.contains(&port));
        drop(st);
        // the owner of the CID must be running, else somebody else borrowed a free CID
        let ok = ok && owner.as_deref().is_some_and(|d| self.deliver.running(d));
        if !ok {
            // one audit line per CID per 10 s (with the count): a guest that connects in a loop must not fill the log
            let t = now();
            let (write, n) = {
                let mut st = self.st.lock().unwrap();
                if st.refused.len() > 4096 {
                    st.refused.clear();
                }
                let e = st.refused.entry(cid).or_insert((0, 0));
                e.1 += 1;
                if t.saturating_sub(e.0) >= 10 {
                    let n = e.1;
                    *e = (t, 0);
                    (true, n)
                } else {
                    (false, 0)
                }
            };
            if write {
                let _ = self.audit.append(
                    "vsock",
                    &format!("cid:{cid}"),
                    "host",
                    &format!("port:{port}"),
                    "deny",
                    "policy",
                    &format!(
                        "connection refused by the vsock allow-list ({n} since the last line)"
                    ),
                );
            }
        }
        ok
    }

    pub fn handle(&self, peer_cid: u32, port: u32, line: &[u8], payload: &[u8]) -> Outcome {
        let now = now();
        let (from, party) = {
            let st = self.st.lock().unwrap();
            match st.cids.get(&peer_cid) {
                Some(id) => (id.clone(), st.domains.get(id).cloned()),
                None => {
                    drop(st);
                    let _ = self.audit.append(
                        "service",
                        &format!("cid:{peer_cid}"),
                        "",
                        "",
                        "deny",
                        "unknown-peer",
                        "CID belongs to no domain",
                    );
                    return Outcome::Denied("unknown peer");
                }
            }
        };
        let party = party.expect("domain of a known CID");
        if !self.deliver.running(&from) {
            let _ = self.audit.append(
                "service",
                &from,
                "",
                "",
                "deny",
                "not-running",
                "the domain that owns this CID is not running: the CID was borrowed",
            );
            return Outcome::Denied("unknown peer");
        }
        let req = match parse_request(line, payload) {
            Ok(r) => r,
            Err(Malformed(m)) => {
                let _ = self
                    .audit
                    .append("service", &from, "", "", "deny", "validation", &m);
                return Outcome::Denied("malformed request");
            }
        };
        if ServiceKind::from_port(port) != Some(req.kind()) {
            let _ = self.audit.append(
                "service",
                &from,
                req.to(),
                req.kind().as_str(),
                "deny",
                "validation",
                "operation does not match the vsock port",
            );
            return Outcome::Denied("malformed request");
        }
        let mut st = self.st.lock().unwrap();
        {
            let r = st.recent.entry(peer_cid).or_default();
            while r.front().is_some_and(|t| now.saturating_sub(*t) >= 60) {
                r.pop_front();
            }
            if r.len() >= RATE_PER_MIN {
                drop(st);
                let _ = self.audit.append(
                    "service",
                    &from,
                    req.to(),
                    req.kind().as_str(),
                    "deny",
                    "rate-limit",
                    "too many requests in a minute",
                );
                return Outcome::Denied("rate limit");
            }
            r.push_back(now);
        }
        let to = req.to().to_string();
        let Some(to_party) = st.domains.get(&to).cloned() else {
            drop(st);
            let _ = self.audit.append(
                "service",
                &from,
                &to,
                req.kind().as_str(),
                "deny",
                "validation",
                "target is not a domain",
            );
            return Outcome::Denied("denied by policy");
        };
        if to == from {
            drop(st);
            let _ = self.audit.append(
                "service",
                &from,
                &to,
                req.kind().as_str(),
                "deny",
                "validation",
                "source and target are the same",
            );
            return Outcome::Denied("denied by policy");
        }
        let (dec, line_no) = st.compiled.decide(&from, &to, req.kind());
        let via = if line_no.is_some() {
            "policy"
        } else {
            "default"
        };
        match dec {
            Decision::Deny => {
                drop(st);
                let _ =
                    self.audit
                        .append("service", &from, &to, req.kind().as_str(), "deny", via, "");
                Outcome::Denied("denied by policy")
            }
            Decision::Allow => {
                drop(st);
                // the decision is written BEFORE anything is delivered: a log that cannot be written (disk full, read-only)
                // means nothing is passed on
                if self
                    .audit
                    .append(
                        "service",
                        &from,
                        &to,
                        req.kind().as_str(),
                        "allow",
                        via,
                        "delivering",
                    )
                    .is_err()
                {
                    return Outcome::Denied("denied by policy");
                }
                let r = self.deliver.deliver(&from, &to, &req);
                let _ = self.audit.append(
                    "delivery",
                    &from,
                    &to,
                    req.kind().as_str(),
                    if r.is_ok() { "allow" } else { "deny" },
                    via,
                    &match &r {
                        Ok(n) => n.clone(),
                        Err(e) => e.clone(),
                    },
                );
                match r {
                    Ok(_) => Outcome::Delivered,
                    Err(e) => Outcome::Failed(e),
                }
            }
            Decision::Ask => {
                let bytes = payload.len();
                let mine = st.pending.iter().filter(|p| p.from_cid == peer_cid).count();
                let total: usize = st.pending.iter().map(|p| p.bytes).sum();
                if mine >= MAX_PENDING_PER_DOMAIN || total + bytes > MAX_PENDING_BYTES {
                    drop(st);
                    let _ = self.audit.append(
                        "service",
                        &from,
                        &to,
                        req.kind().as_str(),
                        "deny",
                        "rate-limit",
                        "too many unanswered prompts",
                    );
                    return Outcome::Denied("too many pending requests");
                }
                let st_to_cid = st.cids.iter().find(|(_, d)| **d == to).map(|(c, _)| *c);
                let id = uuid::Uuid::new_v4().simple().to_string();
                let (summary, preview) = preview_of(&req);
                let view = AskView {
                    id: id.clone(),
                    from: party,
                    to: to_party,
                    kind: req.kind(),
                    summary,
                    preview,
                    created: now,
                    expires: now + ASK_TTL_SECS,
                };
                st.pending.push(Pending {
                    view,
                    from_cid: peer_cid,
                    to_cid: st_to_cid,
                    req,
                    bytes,
                });
                drop(st);
                let _ = self.audit.append(
                    "ask-created",
                    &from,
                    &to,
                    ServiceKind::from_port(port)
                        .map(|k| k.as_str())
                        .unwrap_or(""),
                    "ask",
                    via,
                    &id,
                );
                Outcome::Pending(id)
            }
        }
    }

    pub fn audit_log(&self) -> &AuditLog {
        &self.audit
    }

    /// Prompts waiting for the user. Expired ones are dropped (and audited as denied).
    pub fn asks(&self) -> Vec<AskView> {
        self.expire();
        self.st
            .lock()
            .unwrap()
            .pending
            .iter()
            .map(|p| p.view.clone())
            .collect()
    }

    pub fn expire(&self) {
        let now = now();
        let gone: Vec<Pending> = {
            let mut st = self.st.lock().unwrap();
            let (keep, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut st.pending)
                .into_iter()
                .partition(|p| p.view.expires > now);
            st.pending = keep;
            gone
        };
        for p in gone {
            let _ = self.audit.append(
                "ask-expired",
                &p.view.from.id,
                &p.view.to.id,
                p.view.kind.as_str(),
                "deny",
                "user",
                &p.view.id,
            );
        }
    }

    /// The user's answer, relayed by the API (RBAC checked there). The policy is consulted again: a policy that was tightened
    /// while the prompt was open wins over the click.
    pub fn answer(&self, id: &str, allow: bool, who: &str) -> Result<Outcome, String> {
        self.expire();
        let p = {
            let mut st = self.st.lock().unwrap();
            let i = st
                .pending
                .iter()
                .position(|p| p.view.id == id)
                .ok_or("no such prompt (already answered or expired)")?;
            st.pending.remove(i)
        };
        let (from, to, k) = (p.view.from.id.clone(), p.view.to.id.clone(), p.view.kind);
        let now_dec = self.st.lock().unwrap().compiled.decide(&from, &to, k).0;
        if !allow || now_dec == Decision::Deny {
            let why = if allow {
                "policy changed while the prompt was open"
            } else {
                ""
            };
            let _ = self.audit.append(
                "ask-answered",
                &from,
                &to,
                k.as_str(),
                "deny",
                "user",
                &format!("{id} by {who} {why}"),
            );
            return Ok(Outcome::Denied(if allow {
                "policy changed"
            } else {
                "denied by user"
            }));
        }
        let r = self.deliver.deliver(&from, &to, &p.req);
        let _ = self.audit.append(
            "ask-answered",
            &from,
            &to,
            k.as_str(),
            if r.is_ok() { "allow" } else { "deny" },
            "user",
            &format!(
                "{id} by {who} {}",
                match &r {
                    Ok(n) => n.clone(),
                    Err(e) => e.clone(),
                }
            ),
        );
        Ok(match r {
            Ok(_) => Outcome::Delivered,
            Err(e) => Outcome::Failed(e),
        })
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

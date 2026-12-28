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
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

pub const MAX_HEADER: usize = 4096;
pub const MAX_TEXT: usize = 1 << 20;
pub const MAX_FILE: usize = 64 << 20;
pub const MAX_URL: usize = 2048;
pub const MAX_PENDING_PER_DOMAIN: usize = 4;
pub const MAX_PENDING_BYTES: usize = 128 << 20;
pub const ASK_TTL_SECS: u64 = 120;
pub const RATE_PER_MIN: usize = 30;
/// Connections one domain may hold open at the same time, over all ports (the listener's own cap is per port).
pub const MAX_CONN_PER_DOMAIN: usize = 4;
/// A refusal of the same kind from the same CID is written to the audit log once per this many seconds, with a count.
pub const AUDIT_COALESCE_SECS: u64 = 10;
/// Refusal lines written per `AUDIT_BUDGET_SECS` over ALL senders; the rest are counted and summed up in one line.
pub const AUDIT_BUDGET: u32 = 30;
/// Payload bytes the broker holds at once for requests whose bytes are still arriving (all domains together).
pub const MAX_INFLIGHT_BYTES: usize = 256 << 20;
/// ... and what one domain may have arriving at once (so that it cannot take the whole share of the others).
pub const MAX_INFLIGHT_PER_DOMAIN: usize = 64 << 20;
/// The window of the audit budget.
pub const AUDIT_BUDGET_SECS: u64 = 60;
/// Bytes of unanswered prompts of one domain.
pub const MAX_PENDING_BYTES_PER_DOMAIN: usize = 64 << 20;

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
    /// The same, for a caller that must not hold a thread while it waits (a guest that is slow to answer): the default
    /// runs `deliver`; an implementation that can wait without a thread overrides it.
    fn deliver_async<'a>(
        &'a self,
        from: &'a str,
        to: &'a str,
        req: &'a Request,
    ) -> DeliverFuture<'a> {
        let r = self.deliver(from, to, req);
        Box::pin(async move { r })
    }
}

pub type DeliverFuture<'a> = Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;

/// What is left to do after the decision: the delivery (which can take a long time and is done without holding a
/// thread), then `finish` writes what happened.
#[derive(Debug)]
pub struct Job {
    pub from: String,
    pub to: String,
    pub req: Request,
    via: &'static str,
    /// `Some((prompt id, who answered))` for a delivery after a click, `None` for a plain `allow`
    ask: Option<(String, String)>,
}

pub enum Step {
    Done(Outcome),
    Deliver(Job),
}

/// Held by a connection; frees its place when dropped.
pub struct ConnGuard {
    open: Arc<Mutex<BTreeMap<u32, usize>>>,
    cid: u32,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        let mut o = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = o.get_mut(&self.cid) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                o.remove(&self.cid);
            }
        }
    }
}

type Follower = Box<dyn Fn(&str, &[DomainView]) -> Option<(String, Compiled)> + Send + Sync>;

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
    /// last time a refusal of this CID and kind was written to the audit log, and how many were refused since
    limited: BTreeMap<(u32, &'static str), (u64, u32)>,
    /// the domain list of the last `update` (the policy is compiled again against it when the policy file changes)
    views: Vec<DomainView>,
    /// which version of the policy file `compiled` was made from (see `follow_store`); empty = not known
    generation: String,
    /// counts every `update_with`: a `follow` that started before one may not write its (older) result back
    epoch: u64,
    /// (start of the window, lines written in it, refusals not written in it)
    budget: (u64, u32, u32),
}

/// Deliveries that run at once (all domains), and per sending domain: a delivery outlives the connection that asked, so what
/// it holds (the payload, a link to the target) is counted.
pub const MAX_DELIVERIES: usize = 16;
pub const MAX_DELIVERIES_PER_DOMAIN: usize = 4;

/// A place for one delivery of one sending domain; given back when dropped.
pub struct DeliverySlot {
    list: Arc<Mutex<Vec<String>>>,
    from: String,
}

impl Drop for DeliverySlot {
    fn drop(&mut self) {
        let mut l = self.list.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = l.iter().position(|d| *d == self.from) {
            l.swap_remove(i);
        }
    }
}

/// Payload bytes reserved while a request's body arrives; given back when dropped.
pub struct Reserve {
    inflight: Arc<Mutex<(usize, BTreeMap<u32, usize>)>>,
    cid: u32,
    bytes: usize,
}

impl std::fmt::Debug for Reserve {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Reserve({})", self.bytes)
    }
}

impl Drop for Reserve {
    fn drop(&mut self) {
        let mut n = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
        n.0 = n.0.saturating_sub(self.bytes);
        if let Some(c) = n.1.get_mut(&self.cid) {
            *c = c.saturating_sub(self.bytes);
            if *c == 0 {
                n.1.remove(&self.cid);
            }
        }
    }
}

pub struct Broker<D: Deliver> {
    st: Mutex<State>,
    audit: AuditLog,
    deliver: D,
    open: Arc<Mutex<BTreeMap<u32, usize>>>,
    inflight: Arc<Mutex<(usize, BTreeMap<u32, usize>)>>,
    deliveries: Arc<Mutex<Vec<String>>>,
    follower: Mutex<Option<Follower>>,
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
                limited: BTreeMap::new(),
                views: vec![],
                generation: String::new(),
                epoch: 0,
                budget: (0, 0, 0),
            }),
            audit,
            deliver,
            open: Arc::new(Mutex::new(BTreeMap::new())),
            inflight: Arc::new(Mutex::new((0, BTreeMap::new()))),
            deliveries: Arc::new(Mutex::new(Vec::new())),
            follower: Mutex::new(None),
        };
        b.update(compiled, domains);
        b
    }

    /// Swap in a new policy/domain list (atomic from the broker's point of view). Pending asks are re-checked when answered.
    pub fn update(&self, compiled: Compiled, domains: &[DomainView]) {
        self.update_with(compiled, domains, String::new());
    }

    /// `generation`: the version of the policy file that `compiled` was made from (empty = not known), see `follow_store`.
    pub fn update_with(&self, compiled: Compiled, domains: &[DomainView], generation: String) {
        self.update_inner(compiled, domains, generation, None);
    }

    /// `only_at`: write only when no other update happened since that epoch (a `follow` that raced with an `update`).
    fn update_inner(
        &self,
        compiled: Compiled,
        domains: &[DomainView],
        generation: String,
        only_at: Option<u64>,
    ) {
        let mut st = self.st.lock().unwrap_or_else(|e| e.into_inner());
        if only_at.is_some_and(|e| e != st.epoch) {
            return;
        }
        st.epoch += 1;
        st.compiled = compiled;
        st.views = domains.to_vec();
        st.generation = generation;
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

    /// Follow the policy file on disk: a change made by another process (the `horcrux policy apply` on the console) is in
    /// the broker's decisions from the next request on, not from the next watchdog round. Before every decision the
    /// broker asks the store which version of the file is active (one small file); when it differs from the version the
    /// broker's rules were made from, the active file is compiled again against the broker's own domain list.
    pub fn follow_store<N: crate::store::Nft + Send + Sync + 'static>(
        &self,
        store: crate::store::Store<N>,
    ) {
        let f: Follower = Box::new(move |have, doms| {
            let g = store.generation();
            if g == have {
                return None;
            }
            Some((g, store.effective(doms).0))
        });
        *self.follower.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    fn follow(&self) {
        let (have, views, epoch) = {
            let st = self.st.lock().unwrap_or_else(|e| e.into_inner());
            (st.generation.clone(), st.views.clone(), st.epoch)
        };
        let changed = {
            let f = self.follower.lock().unwrap_or_else(|e| e.into_inner());
            match f.as_ref() {
                Some(f) => f(&have, &views),
                None => return,
            }
        };
        if let Some((g, c)) = changed {
            self.update_inner(c, &views, g, Some(epoch));
        }
    }

    /// One audit line per CID and kind of refusal per `AUDIT_COALESCE_SECS` (with the count of those since the last line):
    /// whatever a guest can make the host refuse, it cannot make the host write at the rate it sends.
    #[allow(clippy::too_many_arguments)]
    fn audit_limited(
        &self,
        cid: u32,
        reason: &'static str,
        kind: &str,
        from: &str,
        to: &str,
        service: &str,
        via: &str,
        detail: &str,
    ) {
        let t = now();
        let (n, summary) = {
            let mut st = self.st.lock().unwrap_or_else(|e| e.into_inner());
            if st.limited.len() > 4096 {
                st.limited.clear();
            }
            // the budget over ALL senders: many CIDs (or one that cycles through them) cannot write more than this many
            // lines per window, so they cannot push the history out through rotation either
            let mut summary = 0;
            if t.saturating_sub(st.budget.0) >= AUDIT_BUDGET_SECS {
                summary = st.budget.2;
                st.budget = (t, 0, 0);
            }
            let e = st.limited.entry((cid, reason)).or_insert((0, 0));
            e.1 += 1;
            if e.0 != 0 && t.saturating_sub(e.0) < AUDIT_COALESCE_SECS {
                drop(st);
                self.audit_summary(summary);
                return;
            }
            let n = e.1;
            *e = (t, 0);
            if st.budget.1 >= AUDIT_BUDGET {
                st.budget.2 += 1;
                drop(st);
                self.audit_summary(summary);
                return;
            }
            st.budget.1 += 1;
            (n, summary)
        };
        self.audit_summary(summary);
        let d = if n > 1 {
            format!("{detail} ({n} since the last line)")
        } else {
            detail.to_string()
        };
        let _ = self.audit.append(kind, from, to, service, "deny", via, &d);
    }

    fn audit_summary(&self, n: u32) {
        if n > 0 {
            let _ = self.audit.append(
                "vsock",
                "",
                "host",
                "",
                "deny",
                "rate-limit",
                &format!("{n} more refusal(s) were not written down (audit budget of {AUDIT_BUDGET} lines per {AUDIT_BUDGET_SECS} s)"),
            );
        }
    }

    /// May this CID connect to this port at all? (checked at accept(), before reading a byte)
    pub fn allow_connect(&self, cid: u32, port: u32) -> bool {
        self.follow();
        let st = self.st.lock().unwrap_or_else(|e| e.into_inner());
        let owner = st.cids.get(&cid).cloned();
        let ok = owner
            .as_deref()
            .and_then(|_| st.compiled.vsock_for_cid(cid))
            .is_some_and(|v| v.ports.contains(&port));
        drop(st);
        // the owner of the CID must be running, else somebody else borrowed a free CID
        let ok = ok && owner.as_deref().is_some_and(|d| self.deliver.running(d));
        if !ok {
            self.audit_limited(
                cid,
                "vsock",
                "vsock",
                &format!("cid:{cid}"),
                "host",
                &format!("port:{port}"),
                "policy",
                "connection refused by the vsock allow-list",
            );
        }
        ok
    }

    /// A place for one more connection of this CID's domain (at most `MAX_CONN_PER_DOMAIN` at a time, over all ports), or
    /// `None`: one domain that opens connections without sending anything cannot use up the listener for the others.
    pub fn admit(&self, cid: u32) -> Option<ConnGuard> {
        let mut o = self.open.lock().unwrap_or_else(|e| e.into_inner());
        let n = o.entry(cid).or_insert(0);
        if *n >= MAX_CONN_PER_DOMAIN {
            drop(o);
            self.audit_limited(
                cid,
                "conn-cap",
                "vsock",
                &format!("cid:{cid}"),
                "host",
                "",
                "rate-limit",
                "too many open connections of this domain",
            );
            return None;
        }
        *n += 1;
        Some(ConnGuard {
            open: self.open.clone(),
            cid,
        })
    }

    /// The decision on sender, target and kind, from the header alone: called once the header line is in, BEFORE the payload
    /// is read. `Err` = answer this and read nothing more (no buffer, no 60 s wait for bytes that will be refused anyway).
    ///
    /// Also checks, from the header's size, that the answer could be kept: a prompt would not fit in the sender's (or the
    /// host's) share of pending bytes, or too many bytes are already arriving. The returned `Reserve` holds the announced
    /// size until it is dropped (keep it until the request is over).
    pub fn precheck(&self, peer_cid: u32, port: u32, line: &[u8]) -> Result<Reserve, Outcome> {
        self.follow();
        let g = self.gate(peer_cid, port, line, true)?;
        if g.dec == Decision::Ask {
            self.room_for_prompt(peer_cid, &g.from, &g.to, g.kind, g.size as usize)?;
        }
        let size = g.size as usize;
        let mut n = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
        let mine = n.1.get(&peer_cid).copied().unwrap_or(0);
        if n.0 + size > MAX_INFLIGHT_BYTES || mine + size > MAX_INFLIGHT_PER_DOMAIN {
            drop(n);
            self.audit_limited(
                peer_cid,
                "inflight",
                "service",
                &g.from,
                &g.to,
                g.kind.as_str(),
                "rate-limit",
                "too many bytes are arriving at once",
            );
            return Err(Outcome::Denied("busy"));
        }
        n.0 += size;
        *n.1.entry(peer_cid).or_insert(0) += size;
        Ok(Reserve {
            inflight: self.inflight.clone(),
            cid: peer_cid,
            bytes: size,
        })
    }

    fn room_for_prompt(
        &self,
        peer_cid: u32,
        from: &str,
        to: &str,
        kind: ServiceKind,
        bytes: usize,
    ) -> Result<(), Outcome> {
        let st = self.st.lock().unwrap_or_else(|e| e.into_inner());
        let mine = st.pending.iter().filter(|p| p.from_cid == peer_cid).count();
        let mine_bytes: usize = st
            .pending
            .iter()
            .filter(|p| p.from_cid == peer_cid)
            .map(|p| p.bytes)
            .sum();
        let total: usize = st.pending.iter().map(|p| p.bytes).sum();
        if mine >= MAX_PENDING_PER_DOMAIN
            || mine_bytes + bytes > MAX_PENDING_BYTES_PER_DOMAIN
            || total + bytes > MAX_PENDING_BYTES
        {
            drop(st);
            self.audit_limited(
                peer_cid,
                "pending",
                "service",
                from,
                to,
                kind.as_str(),
                "rate-limit",
                "too many unanswered prompts",
            );
            return Err(Outcome::Denied("too many pending requests"));
        }
        Ok(())
    }

    /// Everything that can be refused from the header. `count`: this request counts against the per-minute limit.
    fn gate(&self, peer_cid: u32, port: u32, line: &[u8], count: bool) -> Result<Gate, Outcome> {
        let now = now();
        let (from, party) = {
            let st = self.st.lock().unwrap_or_else(|e| e.into_inner());
            match st.cids.get(&peer_cid) {
                Some(id) => (id.clone(), st.domains.get(id).cloned()),
                None => {
                    drop(st);
                    self.audit_limited(
                        peer_cid,
                        "unknown-peer",
                        "service",
                        &format!("cid:{peer_cid}"),
                        "",
                        "",
                        "unknown-peer",
                        "CID belongs to no domain",
                    );
                    return Err(Outcome::Denied("unknown peer"));
                }
            }
        };
        let Some(party) = party else {
            return Err(Outcome::Denied("unknown peer"));
        };
        if !self.deliver.running(&from) {
            self.audit_limited(
                peer_cid,
                "not-running",
                "service",
                &from,
                "",
                "",
                "not-running",
                "the domain that owns this CID is not running: the CID was borrowed",
            );
            return Err(Outcome::Denied("unknown peer"));
        }
        // the rate limit comes BEFORE anything that writes a line: a flood of garbage costs the sender its minute, not the
        // host's disk
        if count {
            let mut st = self.st.lock().unwrap_or_else(|e| e.into_inner());
            let r = st.recent.entry(peer_cid).or_default();
            while r.front().is_some_and(|t| now.saturating_sub(*t) >= 60) {
                r.pop_front();
            }
            if r.len() >= RATE_PER_MIN {
                drop(st);
                self.audit_limited(
                    peer_cid,
                    "rate",
                    "service",
                    &from,
                    "",
                    "",
                    "rate-limit",
                    "too many requests in a minute",
                );
                return Err(Outcome::Denied("rate limit"));
            }
            r.push_back(now);
            if st.recent.len() > 4096 {
                st.recent.retain(|_, q| !q.is_empty());
            }
        }
        let malformed = |why: &str| {
            self.audit_limited(
                peer_cid,
                "malformed",
                "service",
                &from,
                "",
                "",
                "validation",
                why,
            );
            Outcome::Denied("malformed request")
        };
        let h = header(line).map_err(|m| malformed(&m.0))?;
        let kind = kind_of(&h.op).map_err(|m| malformed(&m.0))?;
        check_size(kind, h.size).map_err(|m| malformed(&m.0))?;
        if !valid_target(&h.to) {
            return Err(malformed("target is not a domain id"));
        }
        if ServiceKind::from_port(port) != Some(kind) {
            return Err(malformed("operation does not match the vsock port"));
        }
        let to = h.to;
        let denied = |via: &str, detail: &str| {
            let _ = self
                .audit
                .append("service", &from, &to, kind.as_str(), "deny", via, detail);
            Outcome::Denied("denied by policy")
        };
        let st = self.st.lock().unwrap_or_else(|e| e.into_inner());
        let Some(to_party) = st.domains.get(&to).cloned() else {
            drop(st);
            return Err(denied("validation", "target is not a domain"));
        };
        if to == from {
            drop(st);
            return Err(denied("validation", "source and target are the same"));
        }
        let (dec, line_no) = st.compiled.decide(&from, &to, kind);
        drop(st);
        let via = if line_no.is_some() {
            "policy"
        } else {
            "default"
        };
        if dec == Decision::Deny {
            return Err(denied(via, ""));
        }
        Ok(Gate {
            from,
            party,
            to,
            to_party,
            kind,
            dec,
            via,
            size: h.size,
        })
    }

    /// The whole request, decided and (when allowed) delivered on THIS thread. Tests and callers that can block use it; the
    /// server uses `precheck`, `begin_prechecked` and `deliver_async`, so that no thread waits for a guest.
    pub fn handle(&self, peer_cid: u32, port: u32, line: &[u8], payload: &[u8]) -> Outcome {
        self.follow();
        match self.begin_inner(peer_cid, port, line, payload, true) {
            Step::Done(o) => o,
            Step::Deliver(j) => {
                let r = self.deliver.deliver(&j.from, &j.to, &j.req);
                self.finish(j, r)
            }
        }
    }

    /// The decision for a request whose header `precheck` already passed: validates the payload, decides again (the policy
    /// may have changed while the bytes arrived) and either answers or hands back the delivery to do.
    pub fn begin_prechecked(&self, peer_cid: u32, port: u32, line: &[u8], payload: &[u8]) -> Step {
        self.follow();
        self.begin_inner(peer_cid, port, line, payload, false)
    }

    fn begin_inner(
        &self,
        peer_cid: u32,
        port: u32,
        line: &[u8],
        payload: &[u8],
        count: bool,
    ) -> Step {
        let g = match self.gate(peer_cid, port, line, count) {
            Ok(g) => g,
            Err(o) => return Step::Done(o),
        };
        let Gate {
            from,
            party,
            to,
            to_party,
            kind,
            dec,
            via,
            ..
        } = g;
        let req = match parse_request(line, payload) {
            Ok(r) => r,
            Err(Malformed(m)) => {
                self.audit_limited(
                    peer_cid,
                    "malformed",
                    "service",
                    &from,
                    "",
                    "",
                    "validation",
                    &m,
                );
                return Step::Done(Outcome::Denied("malformed request"));
            }
        };
        match dec {
            Decision::Deny => Step::Done(Outcome::Denied("denied by policy")),
            Decision::Allow => {
                // the decision is written BEFORE anything is delivered: a log that cannot be written (disk full, read-only)
                // means nothing is passed on
                if self
                    .audit
                    .append(
                        "service",
                        &from,
                        &to,
                        kind.as_str(),
                        "allow",
                        via,
                        "delivering",
                    )
                    .is_err()
                {
                    return Step::Done(Outcome::Denied("denied by policy"));
                }
                Step::Deliver(Job {
                    from,
                    to,
                    req,
                    via,
                    ask: None,
                })
            }
            Decision::Ask => {
                let bytes = payload.len();
                if let Err(o) = self.room_for_prompt(peer_cid, &from, &to, kind, bytes) {
                    return Step::Done(o);
                }
                let (st_to_cid, view) = {
                    let st = self.st.lock().unwrap_or_else(|e| e.into_inner());
                    let c = st.cids.iter().find(|(_, d)| **d == to).map(|(c, _)| *c);
                    let id = uuid::Uuid::new_v4().simple().to_string();
                    let (summary, preview) = preview_of(&req);
                    let t = now();
                    (
                        c,
                        AskView {
                            id,
                            from: party,
                            to: to_party,
                            kind,
                            summary,
                            preview,
                            created: t,
                            expires: t + ASK_TTL_SECS,
                        },
                    )
                };
                let id = view.id.clone();
                // the question is written down BEFORE it can be answered; a log that cannot be written means no prompt
                if self
                    .audit
                    .append("ask-created", &from, &to, kind.as_str(), "ask", via, &id)
                    .is_err()
                {
                    return Step::Done(Outcome::Denied("denied by policy"));
                }
                let mut st = self.st.lock().unwrap_or_else(|e| e.into_inner());
                // while the line was written the domains may have changed (`update` drops what it sees; this one was not in the
                // list yet) and other requests may have taken the room: look at both again, under the same lock as the push
                let mine = st.pending.iter().filter(|p| p.from_cid == peer_cid).count();
                let mine_bytes: usize = st
                    .pending
                    .iter()
                    .filter(|p| p.from_cid == peer_cid)
                    .map(|p| p.bytes)
                    .sum();
                let total: usize = st.pending.iter().map(|p| p.bytes).sum();
                let same = st.cids.get(&peer_cid) == Some(&view.from.id)
                    && st.domains.get(&view.from.id).map(|x| &x.label) == Some(&view.from.label)
                    && st.domains.get(&view.to.id).map(|x| &x.label) == Some(&view.to.label)
                    && st_to_cid.is_none_or(|c| st.cids.get(&c) == Some(&view.to.id));
                if !same
                    || mine >= MAX_PENDING_PER_DOMAIN
                    || mine_bytes + bytes > MAX_PENDING_BYTES_PER_DOMAIN
                    || total + bytes > MAX_PENDING_BYTES
                {
                    drop(st);
                    // the line `ask-created` is already in the log: say that the question never existed
                    let _ = self.audit.append(
                        "ask-dropped",
                        &from,
                        &to,
                        kind.as_str(),
                        "deny",
                        "domains",
                        &format!("{id}: a domain changed or the room was gone while the question was written down"),
                    );
                    return Step::Done(Outcome::Denied("too many pending requests"));
                }
                st.pending.push(Pending {
                    view,
                    from_cid: peer_cid,
                    to_cid: st_to_cid,
                    req,
                    bytes,
                });
                drop(st);
                Step::Done(Outcome::Pending(id))
            }
        }
    }

    /// A place for a delivery of `from` (`None`: too many are running; answer the job as failed, `finish` writes it down).
    pub fn delivery_slot(&self, from: &str) -> Option<DeliverySlot> {
        let mut l = self.deliveries.lock().unwrap_or_else(|e| e.into_inner());
        if l.len() >= MAX_DELIVERIES
            || l.iter().filter(|d| *d == from).count() >= MAX_DELIVERIES_PER_DOMAIN
        {
            return None;
        }
        l.push(from.to_string());
        Some(DeliverySlot {
            list: self.deliveries.clone(),
            from: from.to_string(),
        })
    }

    /// Delivers a job without holding a thread while the guest is slow.
    pub async fn deliver_async(&self, job: &Job) -> Result<String, String> {
        self.deliver
            .deliver_async(&job.from, &job.to, &job.req)
            .await
    }

    /// Writes what the delivery did and turns it into the answer for the sender (or the user's click).
    pub fn finish(&self, job: Job, r: Result<String, String>) -> Outcome {
        let kind = job.req.kind();
        let note = match &r {
            Ok(n) => n.clone(),
            Err(e) => e.clone(),
        };
        match &job.ask {
            None => {
                let _ = self.audit.append(
                    "delivery",
                    &job.from,
                    &job.to,
                    kind.as_str(),
                    if r.is_ok() { "allow" } else { "deny" },
                    job.via,
                    &note,
                );
            }
            Some((id, who)) => {
                let _ = self.audit.append(
                    "ask-delivery",
                    &job.from,
                    &job.to,
                    kind.as_str(),
                    if r.is_ok() { "allow" } else { "deny" },
                    "user",
                    &format!("{id} by {who} {note}"),
                );
            }
        }
        match r {
            Ok(_) => Outcome::Delivered,
            Err(e) => Outcome::Failed(e),
        }
    }

    pub fn audit_log(&self) -> &AuditLog {
        &self.audit
    }

    /// Prompts waiting for the user. Expired ones are dropped (and audited as denied).
    pub fn asks(&self) -> Vec<AskView> {
        self.follow();
        self.expire();
        self.st
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending
            .iter()
            .map(|p| p.view.clone())
            .collect()
    }

    pub fn expire(&self) {
        let now = now();
        // the summary of a flood that has stopped is written by the next round, not only by the next refusal
        let summary = {
            let mut st = self.st.lock().unwrap_or_else(|e| e.into_inner());
            if st.budget.2 > 0 && now.saturating_sub(st.budget.0) >= AUDIT_BUDGET_SECS {
                let n = st.budget.2;
                st.budget = (now, 0, 0);
                n
            } else {
                0
            }
        };
        self.audit_summary(summary);
        let gone: Vec<Pending> = {
            let mut st = self.st.lock().unwrap_or_else(|e| e.into_inner());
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
    /// while the prompt was open wins over the click. The delivery of an allowed answer is handed back (`Step::Deliver`).
    pub fn begin_answer(&self, id: &str, allow: bool, who: &str) -> Result<Step, String> {
        self.follow();
        self.expire();
        let p = {
            let mut st = self.st.lock().unwrap_or_else(|e| e.into_inner());
            let i = st
                .pending
                .iter()
                .position(|p| p.view.id == id)
                .ok_or("no such prompt (already answered or expired)")?;
            st.pending.remove(i)
        };
        let (from, to, k) = (p.view.from.id.clone(), p.view.to.id.clone(), p.view.kind);
        let now_dec = self
            .st
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .compiled
            .decide(&from, &to, k)
            .0;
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
            return Ok(Step::Done(Outcome::Denied(if allow {
                "policy changed"
            } else {
                "denied by user"
            })));
        }
        // the click is written down BEFORE anything is delivered; a log that cannot be written means nothing is passed on
        if self
            .audit
            .append(
                "ask-answered",
                &from,
                &to,
                k.as_str(),
                "allow",
                "user",
                &format!("{id} by {who} delivering"),
            )
            .is_err()
        {
            return Ok(Step::Done(Outcome::Denied("denied by policy")));
        }
        Ok(Step::Deliver(Job {
            from,
            to,
            req: p.req,
            via: "user",
            ask: Some((id.to_string(), who.to_string())),
        }))
    }

    pub fn answer(&self, id: &str, allow: bool, who: &str) -> Result<Outcome, String> {
        Ok(match self.begin_answer(id, allow, who)? {
            Step::Done(o) => o,
            Step::Deliver(j) => {
                let r = self.deliver.deliver(&j.from, &j.to, &j.req);
                self.finish(j, r)
            }
        })
    }
}

/// What the header alone decided.
struct Gate {
    from: String,
    party: Party,
    to: String,
    to_party: Party,
    kind: ServiceKind,
    dec: Decision,
    via: &'static str,
    size: u64,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

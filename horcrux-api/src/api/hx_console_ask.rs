//! The gate between the console viewer (the owner's screen) and a domain: what may be copied or moved, decided by the policy engine
//! (`desktop` party, `horcrux_policy::desktop`), asked of the owner in a dialog the node draws, and written to the policy audit chain.
//! Installed once at start (`spawn`); a VM that is not a domain is not gated.
use crate::error::ApiError;
use crate::middleware::auth::AuthUser;
use crate::AppState;
use axum::{
    extract::{Path, State},
    Extension, Json,
};
use horcrux_policy::audit::AuditLog;
use horcrux_policy::desktop::{decide, Way};
use horcrux_policy::paths::Paths;
use horcrux_policy::store::{RealNft, Store};
use horcrux_policy::{parse, Decision, Policy, ServiceKind};
use horcrux_vm::console::hxc::frame_guard::{
    self as fg, AskRequest, DesktopGate, Dir, Kind, Verdict,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// A question waits this long for an answer, then it is a no.
const ASK_TTL: Duration = Duration::from_secs(120);
const MAX_PENDING: usize = 16;
const MAX_PENDING_PER_VM: usize = 4;

#[derive(Clone)]
struct Dom {
    name: String,
    /// Trust colour name of the signed label (`blue`, `black`, ...). An unverified record counts as red.
    label: String,
}

struct Pending {
    vm_id: String,
    dir: Dir,
    kind: Kind,
    tx: oneshot::Sender<bool>,
    at: Instant,
}

/// A guest the migration (`horcrux role migrate`) adopted as a domain. Until the domain code writes a signed record for an adopted
/// guest (`domain::adopt`), the host's own migrate manifest (`/var/lib/horcrux/migrate/manifest.json`, written by root only, never
/// reachable from a guest) is where the owner's choice of class and label is recorded; the viewer draws that. A signed
/// record, when there is one, always wins (see `hx_console::page`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adopted {
    pub vm_id: String,
    pub name: String,
    pub class: horcrux_common::domain::Class,
    pub trust: horcrux_common::domain::Trust,
    pub text: String,
}

fn from_str<T: serde::de::DeserializeOwned>(s: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(s.to_string())).ok()
}

/// The guests the manifest at `path` says are adopted right now (phase `adopted`; after the way back there are none).
/// A manifest that cannot be read or does not parse gives none; so does one with a class or colour this version does not know.
pub fn adopted_guests_at(path: &std::path::Path) -> Vec<Adopted> {
    use horcrux_convert::migrate::manifest::Manifest;
    let Ok(t) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(m) = serde_json::from_str::<Manifest>(&t) else {
        return Vec::new();
    };
    if m.phase != "adopted" {
        return Vec::new();
    }
    m.guests
        .into_iter()
        .filter(|g| g.adopted && g.becomes == "domain")
        .filter_map(|g| {
            Some(Adopted {
                vm_id: g.id,
                name: g.name,
                class: from_str(&g.class)?,
                trust: from_str(&g.trust)?,
                text: g.text,
            })
        })
        .collect()
}

pub fn adopted_guests() -> Vec<Adopted> {
    adopted_guests_at(std::path::Path::new(
        horcrux_convert::migrate::manifest::MANIFEST,
    ))
}

/// The label the viewer draws for an adopted guest (no signature: the record is the host's own root-only manifest).
pub fn adopted_label(vm_id: &str) -> Option<horcrux_common::domain::SignedLabel> {
    label_of(adopted_guests(), vm_id)
}

fn label_of(all: Vec<Adopted>, vm_id: &str) -> Option<horcrux_common::domain::SignedLabel> {
    let a = all.into_iter().find(|a| a.vm_id == vm_id)?;
    Some(horcrux_common::domain::SignedLabel {
        domain_id: a.vm_id,
        name: a.name,
        class: a.class,
        trust: a.trust,
        colour: a.trust.colour().into(),
        on_colour: a.trust.on_colour().into(),
        text: a.text,
        sig: String::new(),
        verified: true,
    })
}

pub struct ApiGate {
    doms: RwLock<HashMap<String, Dom>>,
    pending: Mutex<HashMap<String, Pending>>,
    /// Only `active_text()` is used (read-only): the policy that `horcrux policy apply` made active.
    store: Store<RealNft>,
    #[cfg(test)]
    state: std::path::PathBuf,
    audit: AuditLog,
}

static GATE: OnceLock<Arc<ApiGate>> = OnceLock::new();

fn kind_of(k: Kind) -> ServiceKind {
    match k {
        Kind::Clipboard => ServiceKind::Clipboard,
        Kind::File => ServiceKind::File,
    }
}

impl ApiGate {
    fn new(root: &std::path::Path) -> Self {
        let p = Paths::under(root);
        ApiGate {
            doms: RwLock::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            #[cfg(test)]
            state: p.state.clone(),
            store: Store::new(&p.state, RealNft, AuditLog::new(&p.audit)),
            audit: AuditLog::new(&p.audit),
        }
    }

    /// The active policy; a missing file is the empty policy (everything denied), a file that does not parse too (fail closed).
    fn policy(&self) -> Policy {
        parse(&self.store.active_text()).unwrap_or_default()
    }

    fn dom(&self, vm_id: &str) -> Option<Dom> {
        self.doms.read().ok()?.get(vm_id).cloned()
    }

    fn decision(&self, d: &Dom, dir: Dir, kind: Kind) -> Decision {
        let way = if dir == Dir::Out { Way::Out } else { Way::In };
        decide(&self.policy(), &d.name, &d.label, way, kind_of(kind))
    }

    #[allow(clippy::too_many_arguments)] // one flat audit record, the call sites read as a table
    fn audit(
        &self,
        d: &Dom,
        dir: Dir,
        kind: Kind,
        kind_ev: &str,
        decision: &str,
        via: &str,
        detail: &str,
    ) {
        let (from, to) = if dir == Dir::Out {
            (d.name.as_str(), "desktop")
        } else {
            ("desktop", d.name.as_str())
        };
        let _ = self
            .audit
            .append(kind_ev, from, to, kind.as_str(), decision, via, detail);
    }

    pub async fn refresh(&self, state: &AppState) {
        let store = crate::db::config_store::ConfigStore::new(&state.database);
        let Ok(list) = crate::domain::list(&store).await else {
            return; // keep the last snapshot; a database that cannot be read must not turn domains into "not a domain"
        };
        let key = crate::domain::key();
        let mut m = HashMap::new();
        for a in adopted_guests() {
            m.insert(
                a.vm_id,
                Dom {
                    name: a.name,
                    label: a.trust.as_str().to_string(),
                },
            );
        }
        for d in list {
            let verified = key.as_ref().is_some_and(|k| k.verify(&d));
            let label = if verified {
                d.label.trust.as_str().to_string()
            } else {
                "red".to_string()
            };
            m.insert(
                d.vm_id.clone(),
                Dom {
                    name: d.name.clone(),
                    label,
                },
            );
        }
        if let Ok(mut w) = self.doms.write() {
            *w = m;
        }
    }

    fn expire(&self) {
        let mut p = self.pending.lock().unwrap();
        let dead: Vec<String> = p
            .iter()
            .filter(|(_, x)| x.at.elapsed() >= ASK_TTL)
            .map(|(k, _)| k.clone())
            .collect();
        for k in dead {
            if let Some(x) = p.remove(&k) {
                if let Some(d) = self.dom(&x.vm_id) {
                    self.audit(
                        &d,
                        x.dir,
                        x.kind,
                        "ask-expired",
                        "deny",
                        "user",
                        "nobody answered",
                    );
                }
            }
        }
    }

    /// The owner's answer. The policy is checked AGAIN: a policy tightened while the question was open wins over a click.
    pub fn answer(
        &self,
        vm_id: &str,
        id: &str,
        allow: bool,
        who: &str,
    ) -> Result<&'static str, &'static str> {
        self.expire();
        let p = {
            let mut g = self.pending.lock().unwrap();
            match g.get(id) {
                Some(x) if x.vm_id == vm_id => g.remove(id),
                _ => None,
            }
        };
        let Some(p) = p else {
            return Err("no such question");
        };
        let d = self.dom(&p.vm_id);
        let still = d.as_ref().map(|d| self.decision(d, p.dir, p.kind));
        let ok = allow && matches!(still, Some(Decision::Ask | Decision::Allow));
        if let Some(d) = &d {
            let via = if allow && !ok { "policy" } else { "user" };
            self.audit(
                d,
                p.dir,
                p.kind,
                "ask-answered",
                if ok { "allow" } else { "deny" },
                via,
                who,
            );
        }
        let _ = p.tx.send(ok);
        Ok(if ok { "allowed" } else { "denied" })
    }

    pub fn pending_for(&self, vm_id: &str) -> usize {
        self.pending
            .lock()
            .unwrap()
            .values()
            .filter(|x| x.vm_id == vm_id)
            .count()
    }
}

impl DesktopGate for ApiGate {
    fn verdict(&self, vm_id: &str, dir: Dir, kind: Kind) -> Option<Verdict> {
        let d = self.dom(vm_id)?;
        Some(match self.decision(&d, dir, kind) {
            Decision::Allow => Verdict::Allow,
            Decision::Ask => Verdict::Ask,
            Decision::Deny => Verdict::Deny,
        })
    }

    fn ask(&self, a: AskRequest) -> Result<(String, oneshot::Receiver<bool>), String> {
        self.expire();
        let d = self.dom(&a.vm_id).ok_or("not a domain")?;
        let mut g = self.pending.lock().unwrap();
        if g.len() >= MAX_PENDING
            || g.values().filter(|x| x.vm_id == a.vm_id).count() >= MAX_PENDING_PER_VM
        {
            drop(g);
            self.audit(
                &d,
                a.dir,
                a.kind,
                "ask-created",
                "deny",
                "rate-limit",
                "too many open questions",
            );
            return Err("too many open questions".into());
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let (tx, rx) = oneshot::channel();
        g.insert(
            id.clone(),
            Pending {
                vm_id: a.vm_id.clone(),
                dir: a.dir,
                kind: a.kind,
                tx,
                at: Instant::now(),
            },
        );
        drop(g);
        // the content is never written to the audit log, only its size class
        self.audit(
            &d,
            a.dir,
            a.kind,
            "ask-created",
            "ask",
            "policy",
            &a.summary,
        );
        Ok((id, rx))
    }

    fn note(&self, vm_id: &str, dir: Dir, kind: Kind, verdict: Verdict, bytes: usize) {
        if let Some(d) = self.dom(vm_id) {
            let dec = if verdict == Verdict::Allow {
                "allow"
            } else {
                "deny"
            };
            self.audit(
                &d,
                dir,
                kind,
                "viewer",
                dec,
                "policy",
                &format!("{bytes} bytes"),
            );
        }
    }
}

pub fn gate() -> Option<Arc<ApiGate>> {
    GATE.get().cloned()
}

/// Install the gate (always: a host without domains answers "not a domain" for every VM and gates nothing) and keep its domain
/// snapshot fresh. The page render and ticket path also refresh it, so a domain is known before its first viewer opens.
pub fn spawn(state: Arc<AppState>) {
    let g = GATE
        .get_or_init(|| Arc::new(ApiGate::new(std::path::Path::new("/"))))
        .clone();
    fg::set_gate(Some(g.clone()));
    tokio::spawn(async move {
        loop {
            g.refresh(&state).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
}

#[derive(serde::Deserialize)]
pub struct AnswerBody {
    answer: String,
}

/// `POST /api/console/:vm_id/hxc/asks/:id` `{"answer":"allow"|"deny"}`: the viewer page of that VM (VM.Console on it) answers.
pub async fn answer(
    State(_state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path((vm_id, id)): Path<(String, String)>,
    Json(b): Json<AnswerBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let allow = match b.answer.as_str() {
        "allow" => true,
        "deny" => false,
        _ => {
            return Err(ApiError::BadRequest(
                "answer is \"allow\" or \"deny\"".into(),
            ))
        }
    };
    if id.len() > 64 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(ApiError::BadRequest("bad question id".into()));
    }
    let g = gate().ok_or_else(|| ApiError::NotFound("no such question".into()))?;
    match g.answer(&vm_id, &id, allow, &format!("api:{}", user.username)) {
        Ok(r) => Ok(Json(serde_json::json!({ "result": r }))),
        Err(e) => Err(ApiError::NotFound(e.into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active_file(g: &ApiGate) -> std::path::PathBuf {
        g.state.join("active.toml")
    }

    fn gate_with(policy: &str) -> (tempfile::TempDir, ApiGate) {
        let d = tempfile::tempdir().unwrap();
        let g = ApiGate::new(d.path());
        std::fs::create_dir_all(active_file(&g).parent().unwrap()).unwrap();
        std::fs::write(active_file(&g), policy).unwrap();
        g.doms.write().unwrap().insert(
            "vmw".into(),
            Dom {
                name: "work".into(),
                label: "blue".into(),
            },
        );
        g.doms.write().unwrap().insert(
            "vmv".into(),
            Dom {
                name: "vault".into(),
                label: "black".into(),
            },
        );
        (d, g)
    }
    fn req(vm: &str, dir: Dir, kind: Kind) -> AskRequest {
        AskRequest {
            vm_id: vm.into(),
            dir,
            kind,
            summary: "text, 3 characters".into(),
            preview: "abc".into(),
        }
    }
    const P: &str = "version = 1\n[[rule]]\nfrom = \"work\"\nto = \"desktop\"\nclipboard = \"ask\"\n[[rule]]\nfrom = \"desktop\"\nto = \"work\"\nclipboard = \"allow\"\n";

    #[test]
    fn verdicts_come_from_the_active_policy_and_a_plain_vm_is_not_gated() {
        let (_d, g) = gate_with(P);
        assert_eq!(
            g.verdict("vmw", Dir::Out, Kind::Clipboard),
            Some(Verdict::Ask)
        );
        assert_eq!(
            g.verdict("vmw", Dir::In, Kind::Clipboard),
            Some(Verdict::Allow)
        );
        assert_eq!(g.verdict("vmw", Dir::In, Kind::File), Some(Verdict::Deny));
        assert_eq!(
            g.verdict("vmv", Dir::In, Kind::Clipboard),
            Some(Verdict::Deny)
        );
        assert_eq!(g.verdict("plain", Dir::Out, Kind::Clipboard), None);
    }

    #[test]
    fn no_policy_or_a_broken_one_denies() {
        let (_d, g) = gate_with("this is not toml [[[");
        assert_eq!(
            g.verdict("vmw", Dir::In, Kind::Clipboard),
            Some(Verdict::Deny)
        );
        std::fs::remove_file(active_file(&g)).unwrap();
        assert_eq!(
            g.verdict("vmw", Dir::Out, Kind::Clipboard),
            Some(Verdict::Deny)
        );
    }

    #[tokio::test]
    async fn ask_answer_allow_deny_and_the_wrong_vm() {
        let (_d, g) = gate_with(P);
        let (id, rx) = g.ask(req("vmw", Dir::Out, Kind::Clipboard)).unwrap();
        assert_eq!(
            g.answer("vmv", &id, true, "t"),
            Err("no such question"),
            "another VM's viewer cannot answer it"
        );
        assert_eq!(g.answer("vmw", "ffff", true, "t"), Err("no such question"));
        assert_eq!(g.answer("vmw", &id, true, "u"), Ok("allowed"));
        assert!(rx.await.unwrap());
        assert_eq!(
            g.answer("vmw", &id, true, "u"),
            Err("no such question"),
            "an answer counts once"
        );
        let (id, rx) = g.ask(req("vmw", Dir::Out, Kind::Clipboard)).unwrap();
        assert_eq!(g.answer("vmw", &id, false, "u"), Ok("denied"));
        assert!(!rx.await.unwrap());
    }

    #[tokio::test]
    async fn a_policy_tightened_while_the_question_is_open_wins_over_the_click() {
        let (_d, g) = gate_with(P);
        let (id, rx) = g.ask(req("vmw", Dir::Out, Kind::Clipboard)).unwrap();
        std::fs::write(active_file(&g), "version = 1\n").unwrap();
        assert_eq!(g.answer("vmw", &id, true, "u"), Ok("denied"));
        assert!(!rx.await.unwrap());
    }

    #[tokio::test]
    async fn questions_are_capped_and_the_audit_chain_holds_no_content() {
        let (_d, g) = gate_with(P);
        let mut keep = vec![];
        for _ in 0..MAX_PENDING_PER_VM {
            keep.push(g.ask(req("vmw", Dir::Out, Kind::Clipboard)).unwrap());
        }
        assert!(
            g.ask(req("vmw", Dir::Out, Kind::Clipboard)).is_err(),
            "per VM cap"
        );
        assert_eq!(g.pending_for("vmw"), MAX_PENDING_PER_VM);
        assert!(
            g.ask(req("plain", Dir::Out, Kind::Clipboard)).is_err(),
            "not a domain"
        );
        g.note("vmw", Dir::In, Kind::Clipboard, Verdict::Allow, 12);
        let ev = g.audit.read(100, 0).unwrap();
        assert!(ev
            .iter()
            .any(|e| e.kind == "ask-created" && e.from == "work" && e.to == "desktop"));
        assert!(ev.iter().any(|e| e.kind == "viewer"
            && e.from == "desktop"
            && e.to == "work"
            && e.detail == "12 bytes"));
        assert!(
            ev.iter().all(|e| !e.detail.contains("abc")),
            "the text itself is never logged"
        );
        assert!(g.audit.verify().is_ok(), "hash chain holds");
    }

    fn manifest(phase: &str, guests: &str) -> String {
        format!(
            r#"{{"schema_version":1,"id":"m1","created":1,"updated":2,"host":"h","phase":"{phase}",
            "counts":{{"guests":3,"backup_jobs":0,"snapshot_schedules":0,"firewall_rules":0,"users":1,"guest_digest":"x"}},
            "guests":[{guests}]}}"#
        )
    }
    fn guest(
        id: &str,
        becomes: &str,
        class: &str,
        trust: &str,
        text: &str,
        adopted: bool,
    ) -> String {
        format!(
            r#"{{"id":"{id}","name":"{id}","becomes":"{becomes}","class":"{class}","trust":"{trust}","text":"{text}","zone":"untrusted",
            "adopted":{adopted},"orig_nets":[]}}"#
        )
    }

    #[test]
    fn an_adopted_guest_gets_the_label_its_owner_chose_and_nothing_else_does() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("manifest.json");
        let gs = [
            guest("web", "domain", "untrusted", "red", "UNTRUSTED", true),
            guest("db", "domain", "work", "blue", "WORK", true),
            guest("kept", "server", "work", "blue", "WORK", true), // kept as a server workload: no label
            guest("pending", "domain", "work", "blue", "WORK", false), // chosen but not adopted yet
            guest("odd", "domain", "nonsense", "blue", "WORK", true), // a class this version does not know
        ]
        .join(",");
        std::fs::write(&f, manifest("adopted", &gs)).unwrap();
        let a = adopted_guests_at(&f);
        let ids: Vec<&str> = a.iter().map(|a| a.vm_id.as_str()).collect();
        assert_eq!(ids, ["web", "db"], "{a:?}");
        let l = label_of(a.clone(), "db").unwrap();
        assert_eq!((l.text.as_str(), l.colour.as_str()), ("WORK", "#1565c0"));
        assert!(l.verified && l.sig.is_empty());
        assert_eq!(label_of(a.clone(), "web").unwrap().colour, "#c62828");
        assert!(label_of(a, "kept").is_none());
        // the way back, a manifest not yet adopted, a damaged or a missing one: no labels
        std::fs::write(&f, manifest("back", &gs)).unwrap();
        assert!(adopted_guests_at(&f).is_empty());
        std::fs::write(&f, manifest("prepared", &gs)).unwrap();
        assert!(adopted_guests_at(&f).is_empty());
        std::fs::write(&f, "{not json").unwrap();
        assert!(adopted_guests_at(&f).is_empty());
        assert!(adopted_guests_at(&d.path().join("none.json")).is_empty());
    }
}

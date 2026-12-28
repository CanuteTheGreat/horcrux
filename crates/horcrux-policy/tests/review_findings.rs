//! Hostile tests for the open findings of docs/OCCLUMENCY-REVIEW.md (2, 3, 5, 7, 8): each one does what an attacker, or a
//! plain failure, would do and fails on the code as it was before this lane.
mod common;
use common::*;
use horcrux_policy::audit::AuditLog;
use horcrux_policy::broker::*;
use horcrux_policy::store::*;
use horcrux_policy::*;
use std::sync::{Arc, Mutex};

fn append_n(a: &AuditLog, n: usize) {
    for i in 0..n {
        a.append(
            "service",
            "work",
            "personal",
            "clipboard",
            "deny",
            "policy",
            &format!("n{i}"),
        )
        .unwrap();
    }
}

// ----- finding 3: the anchor -----

#[test]
fn dropped_last_lines_are_detected() {
    let d = tempfile::tempdir().unwrap();
    let a = AuditLog::new(d.path().join("audit.jsonl"));
    append_n(&a, 6);
    assert!(a.verify().is_ok());
    // somebody cuts off the last two lines: the chain of what is left is perfect
    let t = std::fs::read_to_string(a.path()).unwrap();
    let keep: Vec<&str> = t.lines().take(4).collect();
    std::fs::write(a.path(), format!("{}\n", keep.join("\n"))).unwrap();
    let e = a.verify().unwrap_err();
    assert!(e.0.contains("anchor"), "{e}");
}

#[test]
fn a_missing_log_is_not_a_good_log() {
    let d = tempfile::tempdir().unwrap();
    let a = AuditLog::new(d.path().join("audit.jsonl"));
    append_n(&a, 3);
    std::fs::remove_file(a.path()).unwrap();
    let e = a.verify().unwrap_err();
    assert!(e.0.contains("missing"), "{e}");
    // a log that never existed is fine (nothing was ever written)
    let fresh = AuditLog::new(d.path().join("never.jsonl"));
    assert_eq!(fresh.verify().unwrap(), 0);
}

#[test]
fn a_deleted_or_edited_anchor_is_detected() {
    let d = tempfile::tempdir().unwrap();
    let a = AuditLog::new(d.path().join("audit.jsonl"));
    append_n(&a, 3);
    let anchor = d.path().join("audit.jsonl.anchor");
    let good = std::fs::read_to_string(&anchor).unwrap();
    // edited: the head says an earlier line (what an attacker who cut lines would want)
    std::fs::write(&anchor, good.replace("\"head_seq\":3", "\"head_seq\":2")).unwrap();
    assert!(
        a.verify().is_err(),
        "an anchor that does not carry its signature"
    );
    // deleted
    std::fs::remove_file(&anchor).unwrap();
    assert!(a.verify().is_err());
}

#[test]
fn the_next_append_writes_down_what_was_cut_and_goes_on() {
    let d = tempfile::tempdir().unwrap();
    let a = AuditLog::new(d.path().join("audit.jsonl"));
    append_n(&a, 5);
    let t = std::fs::read_to_string(a.path()).unwrap();
    let keep: Vec<&str> = t.lines().take(3).collect();
    std::fs::write(a.path(), format!("{}\n", keep.join("\n"))).unwrap();
    a.append(
        "service",
        "work",
        "personal",
        "clipboard",
        "allow",
        "policy",
        "later",
    )
    .unwrap();
    let ev = a.read(100, 0).unwrap();
    assert!(
        ev.iter().any(|e| e.kind == "audit-integrity"),
        "the cut is recorded IN the log: {ev:?}"
    );
    let r = a.verify_report();
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert_eq!(r.integrity_events, 1, "and stays visible");
}

#[test]
fn unreadable_lines_are_reported_not_skipped() {
    let d = tempfile::tempdir().unwrap();
    let a = AuditLog::new(d.path().join("audit.jsonl"));
    append_n(&a, 4);
    let t = std::fs::read(a.path()).unwrap();
    // a line that is not UTF-8, in the middle: the old reader stopped there and hid everything after it
    let mut out = vec![];
    for (i, l) in t
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .enumerate()
    {
        out.extend_from_slice(l);
        out.push(b'\n');
        if i == 1 {
            out.extend_from_slice(b"\xff\xfe not an event\n");
        }
    }
    std::fs::write(a.path(), out).unwrap();
    let (ev, bad) = a.read_report(100, 0).unwrap();
    assert_eq!(bad, 1);
    assert_eq!(ev.len(), 4, "the lines after the bad one are still read");
    let r = a.verify_report();
    assert_eq!(r.unreadable.len(), 1);
    assert!(!r.problems.is_empty());
    assert!(a.verify().is_err());
}

#[test]
fn the_anchor_and_key_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let a = AuditLog::new(d.path().join("audit.jsonl"));
    append_n(&a, 1);
    for f in ["audit.jsonl.anchor", "audit.jsonl.key"] {
        let m = std::fs::metadata(d.path().join(f))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(m, 0o600, "{f}");
    }
}

#[test]
fn a_log_from_before_the_anchor_is_adopted_not_refused() {
    let d = tempfile::tempdir().unwrap();
    // the old format: chained lines and nothing else
    let old = AuditLog::new(d.path().join("old.jsonl"));
    append_n(&old, 3);
    for f in ["old.jsonl.anchor", "old.jsonl.key", "old.jsonl.lock"] {
        let _ = std::fs::remove_file(d.path().join(f));
    }
    let a = AuditLog::new(d.path().join("old.jsonl"));
    assert_eq!(
        a.verify().unwrap(),
        3,
        "an unanchored log verifies as a chain"
    );
    a.append(
        "service",
        "work",
        "personal",
        "clipboard",
        "deny",
        "policy",
        "x",
    )
    .unwrap();
    assert!(a
        .read(100, 0)
        .unwrap()
        .iter()
        .any(|e| e.kind == "anchor-start"));
    assert!(a.verify().is_ok());
    // from now on a cut is seen
    let t = std::fs::read_to_string(a.path()).unwrap();
    let keep: Vec<&str> = t.lines().take(3).collect();
    std::fs::write(a.path(), format!("{}\n", keep.join("\n"))).unwrap();
    assert!(a.verify().is_err());
}

// ----- finding 2: size limit and rotation that keeps the chain -----

#[test]
fn the_log_has_a_size_limit_and_rotation_keeps_the_chain() {
    let d = tempfile::tempdir().unwrap();
    let a = AuditLog::with_limits(d.path().join("audit.jsonl"), 2000, 3);
    append_n(&a, 200);
    assert!(a.verify().is_ok(), "{:?}", a.verify_report().problems);
    // bounded: the live file and at most 3 rotated ones, each a little over the limit at most
    let mut total = 0u64;
    let mut files = 0;
    for e in std::fs::read_dir(d.path()).unwrap().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with("audit.jsonl")
            && !n.ends_with(".anchor")
            && !n.ends_with(".key")
            && !n.ends_with(".lock")
        {
            files += 1;
            total += e.metadata().unwrap().len();
        }
    }
    assert!(files <= 4, "{files} files");
    assert!(total < 4 * 2600, "{total} bytes");
    // the sequence goes on over the rotation, the newest events are all there
    let ev = a.read(1000, 0).unwrap();
    assert_eq!(ev.last().unwrap().seq, 200);
    assert!(ev.windows(2).all(|w| w[1].seq == w[0].seq + 1));
    // removing a rotated file by hand is not retention: it is noticed
    std::fs::remove_file(d.path().join("audit.jsonl.2")).unwrap();
    assert!(a.verify().is_err());
}

#[test]
fn cutting_the_end_after_a_rotation_is_still_detected() {
    let d = tempfile::tempdir().unwrap();
    let a = AuditLog::with_limits(d.path().join("audit.jsonl"), 1500, 2);
    append_n(&a, 40);
    assert!(a.verify().is_ok());
    let t = std::fs::read_to_string(a.path()).unwrap();
    let mut keep: Vec<&str> = t.lines().collect();
    keep.pop();
    std::fs::write(a.path(), format!("{}\n", keep.join("\n"))).unwrap();
    assert!(a.verify().is_err());
}

#[test]
fn two_writers_on_one_log_do_not_fork_the_chain() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("audit.jsonl");
    let mut hs = vec![];
    for t in 0..4 {
        let p = p.clone();
        hs.push(std::thread::spawn(move || {
            let a = AuditLog::with_limits(p, 3000, 4);
            for i in 0..40 {
                a.append(
                    "service",
                    "work",
                    "personal",
                    "clipboard",
                    "deny",
                    "policy",
                    &format!("{t}-{i}"),
                )
                .unwrap();
            }
        }));
    }
    for h in hs {
        h.join().unwrap();
    }
    let a = AuditLog::with_limits(p, 3000, 4);
    assert!(a.verify().is_ok(), "{:?}", a.verify_report().problems);
    assert_eq!(a.verify_report().head_seq, 160);
}

#[test]
fn verifying_while_others_append_and_rotate_never_reports_a_phantom_problem() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("audit.jsonl");
    // the first line exists before the readers start (a log that was never written has nothing to verify)
    AuditLog::with_limits(&p, 1500, 3)
        .append(
            "service",
            "work",
            "personal",
            "clipboard",
            "deny",
            "policy",
            "first",
        )
        .unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut hs = vec![];
    for t in 0..2 {
        let (p, stop) = (p.clone(), stop.clone());
        hs.push(std::thread::spawn(move || {
            let a = AuditLog::with_limits(p, 1500, 3);
            let mut i = 0;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                a.append(
                    "service",
                    "work",
                    "personal",
                    "clipboard",
                    "deny",
                    "policy",
                    &format!("{t}-{i}"),
                )
                .unwrap();
                i += 1;
            }
        }));
    }
    let a = AuditLog::with_limits(&p, 1500, 3);
    for _ in 0..300 {
        let r = a.verify_report();
        assert!(r.problems.is_empty(), "{:?}", r.problems);
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for h in hs {
        h.join().unwrap();
    }
    assert!(a.verify().is_ok());
}

// ----- finding 2: rate limit before writing -----

#[derive(Default)]
struct Sink(Mutex<Vec<String>>);
impl Deliver for &Sink {
    fn deliver(&self, _from: &str, to: &str, _r: &Request) -> Result<String, String> {
        self.0.lock().unwrap().push(to.into());
        Ok(String::new())
    }
}

fn broker<'a>(d: &tempfile::TempDir, sink: &'a Sink) -> Broker<&'a Sink> {
    Broker::new(
        compiled(),
        &domains(),
        AuditLog::new(d.path().join("audit.jsonl")),
        sink,
    )
}

fn hdr(op: &str, to: &str, size: usize, extra: &str) -> Vec<u8> {
    format!("{{\"op\":\"{op}\",\"to\":\"{to}\",\"size\":{size}{extra}}}\n").into_bytes()
}

#[test]
fn a_flood_of_garbage_writes_a_few_lines_not_a_few_thousand() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let b = broker(&d, &sink);
    for i in 0..2000 {
        // malformed in several ways, from a running domain with a valid CID
        let line: Vec<u8> = match i % 4 {
            0 => b"not json\n".to_vec(),
            1 => hdr("copy", "personal", 9999999, ""),
            2 => hdr("rm", "personal", 0, ""),
            _ => hdr("copy", "../x", 1, ""),
        };
        let _ = b.handle(10, PORT_COPY, &line, b"");
    }
    let lines = b.audit_log().read(10_000, 0).unwrap().len();
    assert!(
        lines <= 12,
        "2000 garbage requests wrote {lines} audit lines"
    );
    // and the rate limit still answers
    assert_eq!(
        b.handle(10, PORT_COPY, b"not json\n", b""),
        Outcome::Denied("rate limit")
    );
}

#[test]
fn an_unknown_peer_flood_is_coalesced_too() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let b = broker(&d, &sink);
    for _ in 0..500 {
        let _ = b.handle(
            4242,
            PORT_URL,
            &hdr("url", "personal", 0, ",\"url\":\"https://a.example/\""),
            b"",
        );
    }
    assert!(b.audit_log().read(10_000, 0).unwrap().len() <= 3);
}

// ----- finding 8: a cap per domain, and the decision before the payload -----

#[test]
fn one_domain_cannot_hold_more_than_its_connections() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let b = broker(&d, &sink);
    let held: Vec<_> = (0..MAX_CONN_PER_DOMAIN)
        .map(|_| b.admit(10).expect("within the cap"))
        .collect();
    assert!(b.admit(10).is_none(), "the cap is per domain");
    assert!(b.admit(11).is_some(), "another domain still gets a place");
    drop(held);
    assert!(
        b.admit(10).is_some(),
        "places come back when connections end"
    );
}

#[test]
fn the_decision_on_sender_target_and_kind_comes_from_the_header_alone() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let b = broker(&d, &sink);
    // work -> vault: no rule; personal is not allowed to send files at all; a header that claims 60 MiB
    let big = |to: &str| {
        hdr(
            "file",
            to,
            60 << 20,
            &format!(",\"name\":\"a.bin\",\"sha256\":\"{}\"", "0".repeat(64)),
        )
    };
    assert!(matches!(
        b.precheck(10, PORT_FILE, &big("vault")),
        Err(Outcome::Denied(_))
    ));
    assert!(matches!(
        b.precheck(11, PORT_FILE, &big("work")),
        Err(Outcome::Denied(_))
    ));
    // wrong port for the kind, unknown target, the sender itself, a size over the limit: all before any payload
    assert!(b.precheck(10, PORT_COPY, &big("personal")).is_err());
    assert!(b
        .precheck(10, PORT_COPY, &hdr("copy", "nobody", 5, ""))
        .is_err());
    assert!(b
        .precheck(10, PORT_COPY, &hdr("copy", "work", 5, ""))
        .is_err());
    assert!(b
        .precheck(10, PORT_COPY, &hdr("copy", "personal", 1 << 30, ""))
        .is_err());
    assert!(b
        .precheck(77, PORT_COPY, &hdr("copy", "personal", 5, ""))
        .is_err());
    // what the policy allows or asks goes on to the payload
    assert!(b
        .precheck(
            10,
            PORT_URL,
            &hdr("url", "personal", 0, ",\"url\":\"https://example.org/\"")
        )
        .is_ok());
    assert!(b
        .precheck(10, PORT_COPY, &hdr("copy", "personal", 5, ""))
        .is_ok());
}

// ----- finding 7: a change by the command line reaches the broker at once -----

#[derive(Default)]
struct Kernel {
    table: Mutex<Option<String>>,
}
#[derive(Clone)]
struct K(Arc<Kernel>);
impl Nft for K {
    fn check(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn apply(&self, r: &str) -> Result<(), String> {
        *self.0.table.lock().unwrap() = Some(r.to_string());
        Ok(())
    }
    fn remove(&self) -> Result<(), String> {
        *self.0.table.lock().unwrap() = None;
        Ok(())
    }
    fn stamp(&self) -> Result<Option<String>, String> {
        Ok(self.0.table.lock().unwrap().as_deref().and_then(stamp_in))
    }
    fn listing(&self) -> Result<Option<String>, String> {
        Ok(self.0.table.lock().unwrap().clone())
    }
}

#[test]
fn a_change_made_by_the_command_line_is_in_the_next_decision() {
    let d = tempfile::tempdir().unwrap();
    let k = Arc::new(Kernel::default());
    let sink = Sink::default();
    // the manager: a broker that holds the rules of an EMPTY policy (everything denied)
    let state = d.path().join("policy");
    let manager_store = Store::new(
        &state,
        K(k.clone()),
        AuditLog::new(d.path().join("audit.jsonl")),
    );
    let b = Broker::new(
        manager_store.effective(&domains()).0,
        &domains(),
        AuditLog::new(d.path().join("audit.jsonl")),
        &sink,
    );
    b.follow_store(Store::new(
        &state,
        K(k.clone()),
        AuditLog::new(d.path().join("audit.jsonl")),
    ));
    let url = hdr("url", "personal", 0, ",\"url\":\"https://example.org/\"");
    assert_eq!(
        b.handle(10, PORT_URL, &url, b""),
        Outcome::Denied("denied by policy")
    );
    // the owner runs `horcrux policy apply` on the console: ANOTHER process with its own Store on the same state dir
    let cli = Store::new(
        &state,
        K(k.clone()),
        AuditLog::new(d.path().join("audit.jsonl")),
    );
    cli.apply(SAMPLE, &domains(), true, None, "cli:root")
        .unwrap();
    // no watchdog round, no refresh: the very next request is decided by the new file
    assert_eq!(b.handle(10, PORT_URL, &url, b""), Outcome::Delivered);
    // and the same for a tightening: undo
    cli.undo(&domains(), true, "cli:root").unwrap();
    assert_eq!(
        b.handle(10, PORT_URL, &url, b""),
        Outcome::Denied("denied by policy")
    );
}

// ----- finding 5: one edited rule, not only a flush -----

#[test]
fn a_single_edited_rule_in_the_kernel_is_detected_and_put_right() {
    let d = tempfile::tempdir().unwrap();
    let k = Arc::new(Kernel::default());
    let s = Store::new(
        d.path().join("policy"),
        K(k.clone()),
        AuditLog::new(d.path().join("audit.jsonl")),
    );
    s.apply(SAMPLE, &domains(), true, None, "t").unwrap();
    let good = k.table.lock().unwrap().clone().unwrap();
    assert_eq!(s.ensure(&domains()).unwrap(), Ensured::Unchanged);
    assert!(s.enforced(&domains()).unwrap());
    // somebody with CAP_NET_ADMIN deletes ONE drop rule and leaves the table, its chains and its stamp as they were
    let victim = good
        .lines()
        .find(|l| l.contains("spoofed MAC"))
        .expect("a spoof rule in the ruleset")
        .to_string();
    let edited = good.replacen(&format!("{victim}\n"), "", 1);
    assert_ne!(edited, good);
    *k.table.lock().unwrap() = Some(edited);
    assert!(
        stamp_in(k.table.lock().unwrap().as_deref().unwrap()).is_some(),
        "the stamp is still there"
    );
    assert!(
        !s.enforced(&domains()).unwrap(),
        "read-only look says: not as loaded"
    );
    assert_eq!(s.ensure(&domains()).unwrap(), Ensured::Loaded);
    assert_eq!(
        k.table.lock().unwrap().as_deref(),
        Some(good.as_str()),
        "put right"
    );
    assert!(s.enforced(&domains()).unwrap());
    let ev = AuditLog::new(d.path().join("audit.jsonl"))
        .read(100, 0)
        .unwrap();
    assert!(ev.iter().any(|e| e.kind == "kernel-edited"), "{ev:?}");
    // a rule ADDED in place (an accept) is the same
    let added = format!("{good}\n    iifname \"tapwork\" accept\n");
    *k.table.lock().unwrap() = Some(added);
    assert_eq!(s.ensure(&domains()).unwrap(), Ensured::Loaded);
    assert_eq!(k.table.lock().unwrap().as_deref(), Some(good.as_str()));
}

#[test]
fn the_listing_ignores_counters_that_change_by_themselves() {
    let a = "table bridge hx_policy {\n  chain c {\n    iifname \"x\" counter packets 12 bytes 3456 drop # handle 5\n  }\n}\n";
    let b = "table bridge hx_policy {\n  chain c {\n    iifname \"x\" counter packets 99999 bytes 1 drop # handle 5\n  }\n}\n";
    assert_eq!(normalise_listing(a), normalise_listing(b));
    let c = a.replace("drop", "accept");
    assert_ne!(normalise_listing(a), normalise_listing(&c));
}

// ----- second look: what the fresh reviewer found in the first version of this lane -----

fn break_the_log_lock(dir: &std::path::Path) {
    // an append takes the lock file; a directory in its place makes every append fail, also for root
    let l = dir.join("audit.jsonl.lock");
    let _ = std::fs::remove_file(&l);
    std::fs::create_dir(&l).unwrap();
}

#[test]
fn many_distinct_senders_cannot_push_the_history_out_of_the_log() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let b = broker(&d, &sink);
    for cid in 1000..6000u32 {
        let _ = b.handle(
            cid,
            PORT_URL,
            &hdr("url", "personal", 0, ",\"url\":\"https://a.example/\""),
            b"",
        );
    }
    let lines = b.audit_log().read(10_000, 0).unwrap().len();
    assert!(
        lines <= AUDIT_BUDGET as usize + 2,
        "5000 different CIDs wrote {lines} audit lines"
    );
}

#[test]
fn a_log_that_cannot_be_written_means_no_prompt_and_no_delivery_after_a_click() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let b = broker(&d, &sink);
    let Outcome::Pending(id) = b.handle(10, PORT_COPY, &hdr("copy", "personal", 5, ""), b"hello")
    else {
        panic!("a prompt")
    };
    break_the_log_lock(d.path());
    // the click cannot be recorded: nothing is delivered
    assert_eq!(
        b.answer(&id, true, "root").unwrap(),
        Outcome::Denied("denied by policy")
    );
    assert!(
        sink.0.lock().unwrap().is_empty(),
        "nothing reached the target"
    );
    // and a new question that cannot be recorded is not asked at all
    assert!(matches!(
        b.handle(10, PORT_COPY, &hdr("copy", "personal", 5, ""), b"hello"),
        Outcome::Denied(_)
    ));
    assert!(b.asks().is_empty());
}

#[test]
fn the_size_in_the_header_is_checked_against_the_room_before_the_payload() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let b = broker(&d, &sink);
    // the sender fills its places with prompts
    for _ in 0..MAX_PENDING_PER_DOMAIN {
        assert!(matches!(
            b.handle(10, PORT_COPY, &hdr("copy", "personal", 5, ""), b"hello"),
            Outcome::Pending(_)
        ));
    }
    // the next one is refused from its header: its bytes are not even asked for
    assert!(matches!(
        b.precheck(10, PORT_COPY, &hdr("copy", "personal", 5, "")),
        Err(Outcome::Denied(_))
    ));
}

#[test]
fn bytes_that_are_arriving_are_capped_over_all_domains() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let p = parse("version = 1\n[[rule]]\nfrom = \"work\"\nto = \"personal\"\nfile = \"allow\"\n[[rule]]\nfrom = \"web\"\nto = \"personal\"\nfile = \"allow\"\n").unwrap();
    let b = Broker::new(
        compile(&p, &domains()).unwrap(),
        &domains(),
        AuditLog::new(d.path().join("audit.jsonl")),
        &sink,
    );
    let big = hdr(
        "file",
        "personal",
        60 << 20,
        &format!(",\"name\":\"a.bin\",\"sha256\":\"{}\"", "0".repeat(64)),
    );
    let mut held = vec![];
    let mut refused = 0;
    for i in 0..8 {
        let cid = if i % 2 == 0 { 10 } else { 12 };
        match b.precheck(cid, PORT_FILE, &big) {
            Ok(r) => held.push(r),
            Err(o) => {
                assert_eq!(o, Outcome::Denied("busy"));
                refused += 1;
            }
        }
    }
    assert!(refused > 0, "60 MiB x 8 are not all in flight at once");
    assert!(held.len() * (60 << 20) <= MAX_INFLIGHT_BYTES);
    // finished requests give their bytes back
    held.clear();
    assert!(b.precheck(10, PORT_FILE, &big).is_ok());
}

#[test]
fn one_domain_cannot_use_up_the_arriving_bytes_of_the_others() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let p = parse("version = 1\n[[rule]]\nfrom = \"work\"\nto = \"personal\"\nfile = \"allow\"\n[[rule]]\nfrom = \"web\"\nto = \"personal\"\nfile = \"allow\"\n").unwrap();
    let b = Broker::new(
        compile(&p, &domains()).unwrap(),
        &domains(),
        AuditLog::new(d.path().join("audit.jsonl")),
        &sink,
    );
    let big = hdr(
        "file",
        "personal",
        60 << 20,
        &format!(",\"name\":\"a.bin\",\"sha256\":\"{}\"", "0".repeat(64)),
    );
    // `work` announces 60 MiB and sends nothing, again and again, from as many connections as it may have
    let mut held = vec![];
    for _ in 0..MAX_CONN_PER_DOMAIN {
        if let Ok(r) = b.precheck(10, PORT_FILE, &big) {
            held.push(r);
        }
    }
    assert_eq!(held.len(), 1, "one domain gets one such request in flight");
    assert!(
        b.precheck(12, PORT_FILE, &big).is_ok(),
        "another domain still gets its place"
    );
}

fn store_with_kernel(d: &tempfile::TempDir) -> (Store<K>, Arc<Kernel>) {
    let k = Arc::new(Kernel::default());
    let s = Store::new(
        d.path().join("policy"),
        K(k.clone()),
        AuditLog::new(d.path().join("audit.jsonl")),
    );
    (s, k)
}

#[test]
fn a_policy_that_could_not_be_saved_is_not_what_the_watchdog_enforces_afterwards() {
    let d = tempfile::tempdir().unwrap();
    let (s, _k) = store_with_kernel(&d);
    let state = d.path().join("policy");
    std::fs::create_dir_all(&state).unwrap();
    // the last file of a change cannot be written
    std::fs::create_dir(state.join("meta.json")).unwrap();
    let before = s.active_text();
    assert!(s.apply(SAMPLE, &domains(), true, None, "root").is_err());
    assert_eq!(
        s.active_text(),
        before,
        "the old file is still the active one"
    );
    assert!(
        !state.join("active.toml").exists()
            || std::fs::read_to_string(state.join("active.toml")).unwrap() == before
    );
    let leftovers: Vec<_> = std::fs::read_dir(state.join("history"))
        .map(|r| r.flatten().collect())
        .unwrap_or_default();
    assert!(
        leftovers.is_empty(),
        "no history file of a change that was not made"
    );
}

#[test]
fn a_policy_change_that_cannot_be_recorded_is_not_made() {
    let d = tempfile::tempdir().unwrap();
    let (s, k) = store_with_kernel(&d);
    // one line first so the lock file exists, then the log breaks
    s.apply("version = 1\n", &domains(), true, None, "root")
        .unwrap();
    let kernel_before = k.table.lock().unwrap().clone();
    break_the_log_lock(d.path());
    assert!(s.apply(SAMPLE, &domains(), true, None, "root").is_err());
    assert_eq!(
        *k.table.lock().unwrap(),
        kernel_before,
        "the kernel was not touched"
    );
}

#[test]
fn a_half_written_last_line_is_explained_by_the_note_the_next_append_writes() {
    let d = tempfile::tempdir().unwrap();
    let a = AuditLog::new(d.path().join("audit.jsonl"));
    append_n(&a, 3);
    // a crash in the middle of a write
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(a.path())
            .unwrap();
        f.write_all(b"{\"seq\":4,\"ts\":17").unwrap();
    }
    append_n(&a, 2);
    let r = a.verify_report();
    assert!(
        r.problems.is_empty(),
        "{:?}\n{}",
        r.problems,
        std::fs::read_to_string(a.path()).unwrap()
    );
    assert_eq!(
        r.unreadable.len(),
        1,
        "the torn line is still counted and shown"
    );
    assert!(a
        .read(100, 0)
        .unwrap()
        .iter()
        .any(|e| e.kind == "audit-integrity"));
}

#[test]
fn a_deleted_key_with_its_anchor_still_there_is_not_a_good_log() {
    let d = tempfile::tempdir().unwrap();
    let a = AuditLog::new(d.path().join("audit.jsonl"));
    append_n(&a, 3);
    std::fs::remove_file(d.path().join("audit.jsonl.key")).unwrap();
    assert!(a.verify().is_err(), "an anchor nobody can check");
}

#[test]
fn a_hand_removed_oldest_file_is_written_down_by_the_next_append() {
    let d = tempfile::tempdir().unwrap();
    let a = AuditLog::with_limits(d.path().join("audit.jsonl"), 1500, 3);
    append_n(&a, 60);
    std::fs::remove_file(d.path().join("audit.jsonl.3")).unwrap();
    assert!(a.verify().is_err());
    append_n(&a, 1);
    assert!(a
        .read(1000, 0)
        .unwrap()
        .iter()
        .any(|e| e.kind == "audit-integrity"));
    assert!(a.verify().is_ok(), "{:?}", a.verify_report().problems);
}

#[test]
fn deliveries_that_outlive_their_connection_are_counted_per_domain_and_overall() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let b = broker(&d, &sink);
    let mine: Vec<_> = (0..MAX_DELIVERIES_PER_DOMAIN)
        .map(|_| b.delivery_slot("work").expect("within the share"))
        .collect();
    assert!(b.delivery_slot("work").is_none(), "the share of one domain");
    assert!(
        b.delivery_slot("personal").is_some(),
        "others still deliver"
    );
    drop(mine);
    assert!(b.delivery_slot("work").is_some(), "slots come back");
    let mut held = vec![];
    for i in 0..MAX_DELIVERIES {
        held.push(b.delivery_slot(&format!("d{}", i % 8)));
    }
    assert!(
        held.iter().filter(|s| s.is_some()).count() <= MAX_DELIVERIES,
        "never more than the overall cap"
    );
    assert!(b.delivery_slot("zz").is_none());
}

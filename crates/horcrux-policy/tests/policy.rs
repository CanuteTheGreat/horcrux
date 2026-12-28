mod common;
use common::*;
use horcrux_policy::audit::AuditLog;
use horcrux_policy::broker::*;
use horcrux_policy::diff::*;
use horcrux_policy::store::*;
use horcrux_policy::*;
use std::sync::Mutex;

fn err_text(r: Result<Policy, Vec<Diagnostic>>) -> String {
    r.unwrap_err()
        .iter()
        .map(|d| d.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn sample_compiles_and_default_is_deny() {
    let c = compiled();
    assert_eq!(
        c.decide("work", "personal", ServiceKind::Clipboard).0,
        Decision::Ask
    );
    assert_eq!(
        c.decide("work", "personal", ServiceKind::File).0,
        Decision::Deny
    );
    assert_eq!(
        c.decide("work", "personal", ServiceKind::Url).0,
        Decision::Allow
    );
    // not named = denied, in both directions
    assert_eq!(
        c.decide("personal", "work", ServiceKind::Clipboard).0,
        Decision::Deny
    );
    assert_eq!(
        c.decide("web", "work", ServiceKind::Clipboard).0,
        Decision::Deny
    );
    assert!(c.nft.contains("default deny between domains"));
    assert!(c.nft.contains(
        "iifname \"tapwork\" oifname \"tapnet0\" ether type ip ip protocol tcp tcp dport 443"
    ));
    // web is on another bridge: its net rules use its own port
    assert!(c.nft.contains("iifname \"tapweb\" oifname \"tapnet1\""));
    // nothing in the ruleset lets work reach web
    assert!(!c.nft.contains("iifname \"tapwork\" oifname \"tapweb\""));
    // vsock: only domains with a service as source, only the ports they need
    assert_eq!(
        c.vsock.iter().find(|v| v.domain == "work").unwrap().ports,
        vec![PORT_COPY, PORT_URL]
    );
    assert_eq!(
        c.vsock.iter().find(|v| v.domain == "vault").unwrap().ports,
        vec![PORT_COPY]
    );
    assert!(c
        .vsock
        .iter()
        .all(|v| v.domain != "web" && v.domain != "personal"));
}

#[test]
fn empty_policy_denies_everything() {
    let c = compile(&parse("version = 1\n").unwrap(), &domains()).unwrap();
    assert!(c.net.is_empty() && c.services.is_empty() && c.vsock.is_empty());
    assert!(c.nft.contains("default deny between domains"));
    assert!(!c.nft.contains("accept comment \"L"));
}

#[test]
fn bad_files_are_refused_with_lines() {
    for (text, needle) in [
        ("version = 2\n", "not supported"),
        ("", "missing `version = 1`"),
        ("version = 1\nfoo = 3\n", "unknown top-level key"),
        ("version = 1\n[[rule]]\nfrom = \"a\"\n", "needs both"),
        (
            "version = 1\n[[rule]]\nfrom = \"a\"\nto = \"b\"\nclipboard = \"maybe\"\n",
            "must be \"allow\"",
        ),
        (
            "version = 1\n[[rule]]\nfrom = \"a\"\nto = \"b\"\nallow = [\"gopher\"]\n",
            "unknown network service",
        ),
        (
            "version = 1\n[[rule]]\nfrom = \"a\"\nto = \"b\"\nallow = [\"tcp:0\"]\n",
            "unknown network service",
        ),
        (
            "version = 1\n[[rule]]\nfrom = \"a\"\nto = \"b\"\nallow = [\"tcp:70000\"]\n",
            "unknown network service",
        ),
        (
            "version = 1\n[[rule]]\nfrom = \"A B\"\nto = \"b\"\n",
            "not a domain id",
        ),
        (
            "version = 1\n[[rule]]\nfrom = \"a\"\nto = \"b\"\nbogus = 1\n",
            "unknown key",
        ),
        (
            "version = 1\n[defaults]\ndefault = \"allow\"\n",
            "cannot be changed",
        ),
        ("version = 1\n[[rule]\n", "not valid TOML"),
        ("version = 1\n\0", "NUL"),
    ] {
        let e = err_text(parse(text));
        assert!(e.contains(needle), "{text:?} -> {e}");
    }
    let e = err_text(parse(
        "version = 1\n\n[[rule]]\nfrom = \"a\"\nto = \"b\"\nallow = [\"gopher\"]\n",
    ));
    assert!(e.starts_with("line 3:"), "{e}");
    assert!(parse(&"a".repeat(parse::MAX_BYTES + 1)).is_err());
}

mod parse {
    pub use horcrux_policy::parse::*;
}

fn comp(text: &str) -> Result<Compiled, String> {
    compile(&parse(text).map_err(|e| format!("{e:?}"))?, &domains()).map_err(|e| {
        e.iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })
}

#[test]
fn semantic_refusals() {
    for (rule, needle) in [
        (
            "from=\"ghost\"\nto=\"work\"\nallow=[\"dns\"]",
            "unknown domain",
        ),
        ("from=\"work\"\nto=\"vault\"\nclipboard=\"allow\"", "vault"),
        ("from=\"work\"\nto=\"vault\"\nallow=[\"ssh\"]", "vault"),
        (
            "from=\"vault\"\nto=\"work\"\nfile=\"ask\"",
            "never sends files",
        ),
        ("from=\"vault\"\nto=\"net\"\nallow=[\"dns\"]", "vault"),
        (
            "from=\"net\"\nto=\"work\"\nallow=[\"ssh\"]",
            "cannot start connections",
        ),
        (
            "from=\"work\"\nto=\"net\"\nclipboard=\"allow\"",
            "cannot target `net`",
        ),
        (
            "from=\"work\"\nto=\"work\"\nclipboard=\"allow\"",
            "both work",
        ),
    ] {
        let e = comp(&format!("version=1\n[[rule]]\n{rule}\n")).unwrap_err();
        assert!(e.contains(needle), "{rule} -> {e}");
    }
    // explicit "nothing in" is fine
    comp("version=1\n[[rule]]\nfrom=\"*\"\nto=\"vault\"\nallow=[]\n").unwrap();
}

#[test]
fn wildcards_skip_the_vault_and_specific_beats_general() {
    let c = comp("version=1\n[[rule]]\nfrom=\"*\"\nto=\"*\"\nclipboard=\"ask\"\n\n[[rule]]\nfrom=\"work\"\nto=\"personal\"\nclipboard=\"deny\"\n").unwrap();
    assert_eq!(
        c.decide("work", "personal", ServiceKind::Clipboard).0,
        Decision::Deny
    );
    assert_eq!(
        c.decide("personal", "work", ServiceKind::Clipboard).0,
        Decision::Ask
    );
    assert_eq!(
        c.decide("work", "vault", ServiceKind::Clipboard).0,
        Decision::Deny,
        "wildcard never reaches the vault"
    );
    assert_eq!(
        c.decide("work", "net", ServiceKind::Clipboard).0,
        Decision::Deny
    );
    let e = comp("version=1\n[[rule]]\nfrom=\"work\"\nto=\"personal\"\nclipboard=\"deny\"\n[[rule]]\nfrom=\"work\"\nto=\"personal\"\nclipboard=\"allow\"\n").unwrap_err();
    assert!(e.contains("disagree"), "{e}");
}

#[test]
fn label_selectors() {
    let c = comp("version=1\n[[rule]]\nfrom=\"label:red\"\nto=\"net\"\nallow=[\"dns\"]\n").unwrap();
    assert!(c.net.iter().all(|n| n.from == "web" && n.to == "net"));
    assert_eq!(c.net.len(), 1);
}

#[test]
fn bad_domain_list_is_refused() {
    let mut d = domains();
    d[1].taps[0].mac = d[0].taps[0].mac.clone();
    assert!(compile(&Policy::default(), &d).unwrap_err()[0]
        .message
        .contains("MAC"));
    let mut d = domains();
    d[3].taps
        .push(tap("tapv", "52:54:00:00:09:09", None, "hxwork"));
    assert!(compile(&Policy::default(), &d).unwrap_err()[0]
        .message
        .contains("vault"));
    let mut d = domains();
    d[0].taps[0].ifname = "a\"b; drop".into();
    assert!(
        compile(&Policy::default(), &d).is_err(),
        "no nft injection through an interface name"
    );
    let mut d = domains();
    d[0].vsock_cid = Some(2);
    assert!(compile(&Policy::default(), &d).is_err());
    let mut d = domains();
    d[1].vsock_cid = Some(10);
    assert!(compile(&Policy::default(), &d).is_err());
}

#[test]
fn preview_and_confirmation_for_red() {
    let old = compile(&Policy::default(), &domains()).unwrap();
    let new = compiled();
    let ch = diff(&old, &new);
    assert!(ch
        .iter()
        .any(|c| c.what == "network" && c.from == "work" && c.detail.contains("https")));
    assert!(ch
        .iter()
        .any(|c| c.from == "web" && c.loosens && c.involves_red));
    assert!(needs_confirmation(&ch));
    // tightening needs none
    let back = diff(&new, &old);
    assert!(!needs_confirmation(&back) && back.iter().all(|c| !c.loosens));
    assert!(diff(&new, &new).is_empty());
}

// ----- store -----
#[derive(Default)]
struct FakeNft {
    /// the ruleset "in the kernel" (what the last successful apply loaded)
    kernel: Mutex<Option<String>>,
    log: Mutex<Vec<String>>,
    fail_check: Mutex<bool>,
    fail_apply: Mutex<bool>,
}
impl Nft for &FakeNft {
    fn check(&self, r: &str) -> Result<(), String> {
        if *self.fail_check.lock().unwrap() {
            return Err("syntax error".into());
        }
        self.log.lock().unwrap().push(format!("check {}", r.len()));
        Ok(())
    }
    fn apply(&self, r: &str) -> Result<(), String> {
        if *self.fail_apply.lock().unwrap() {
            return Err("netlink error".into());
        }
        self.log.lock().unwrap().push(format!("apply {}", r.len()));
        *self.kernel.lock().unwrap() = Some(r.to_string());
        Ok(())
    }
    fn remove(&self) -> Result<(), String> {
        self.log.lock().unwrap().push("remove".into());
        *self.kernel.lock().unwrap() = None;
        Ok(())
    }
    fn stamp(&self) -> Result<Option<String>, String> {
        Ok(self
            .kernel
            .lock()
            .unwrap()
            .as_deref()
            .and_then(horcrux_policy::store::stamp_in))
    }
}

fn store<'a>(d: &tempfile::TempDir, n: &'a FakeNft) -> Store<&'a FakeNft> {
    Store::new(
        d.path().join("policy"),
        n,
        AuditLog::new(d.path().join("audit.jsonl")),
    )
}

#[test]
fn apply_undo_and_bad_file_keeps_old() {
    let d = tempfile::tempdir().unwrap();
    let n = FakeNft::default();
    let s = store(&d, &n);
    let doms = domains();
    s.apply(SAMPLE, &doms, true, None, "tester").unwrap();
    assert_eq!(s.active_text(), SAMPLE);
    let before = n.log.lock().unwrap().len();
    // a wrong file: refused, nothing applied, old text active
    let e = s
        .apply(
            "version = 1\n[[rule]]\nfrom=\"ghost\"\nto=\"work\"\nallow=[\"dns\"]\n",
            &doms,
            true,
            None,
            "tester",
        )
        .unwrap_err();
    assert!(matches!(e, ApplyError::Refused(_)));
    assert_eq!(s.active_text(), SAMPLE);
    assert_eq!(n.log.lock().unwrap().len(), before, "nft not even asked");
    // nft says no (check): old stays
    *n.fail_check.lock().unwrap() = true;
    assert!(matches!(
        s.apply("version = 1\n", &doms, true, None, "t"),
        Err(ApplyError::Failed(_))
    ));
    *n.fail_check.lock().unwrap() = false;
    assert_eq!(s.active_text(), SAMPLE);
    // nft says no (apply)
    *n.fail_apply.lock().unwrap() = true;
    assert!(matches!(
        s.apply("version = 1\n", &doms, true, None, "t"),
        Err(ApplyError::Failed(_))
    ));
    *n.fail_apply.lock().unwrap() = false;
    assert_eq!(s.active_text(), SAMPLE);
    assert_eq!(s.meta().unwrap().version, 1);
    // second version, then undo
    let v2 = "version = 1\n[[rule]]\nfrom=\"work\"\nto=\"net\"\nallow=[\"dns\"]\n";
    s.apply(v2, &doms, true, None, "tester").unwrap();
    assert_eq!(s.active_text(), v2);
    s.undo(&doms, true, "tester").unwrap();
    assert_eq!(s.active_text(), SAMPLE);
    assert_eq!(s.meta().unwrap().version, 3);
    // undo of the undo goes forward again
    s.undo(&doms, true, "tester").unwrap();
    assert_eq!(s.active_text(), v2);
    // audit chain intact and refusals are in it
    let ev = s.audit.read(100, 0).unwrap();
    assert!(ev
        .iter()
        .any(|e| e.kind == "refused" && e.detail.contains("ghost")));
    assert!(ev.iter().any(|e| e.kind == "undo"));
    assert!(s.audit.verify().is_ok());
}

#[test]
fn stale_and_confirmation() {
    let d = tempfile::tempdir().unwrap();
    let n = FakeNft::default();
    let s = store(&d, &n);
    let doms = domains();
    // loosening a red domain without confirmation is refused, with the changes listed
    match s.apply(SAMPLE, &doms, false, None, "t") {
        Err(ApplyError::NeedsConfirmation(c)) => assert!(!c.is_empty()),
        o => panic!("{o:?}"),
    }
    assert!(s.meta().is_none());
    s.apply(SAMPLE, &doms, true, None, "t").unwrap();
    assert!(matches!(
        s.apply("version = 1\n", &doms, true, Some("deadbeef"), "t"),
        Err(ApplyError::Stale { .. })
    ));
    // tightening needs no confirmation
    s.apply("version = 1\n", &doms, false, Some(&s.active_sha()), "t")
        .unwrap();
}

#[test]
fn audit_chain_detects_edits() {
    let d = tempfile::tempdir().unwrap();
    let a = AuditLog::new(d.path().join("a.jsonl"));
    for i in 0..5 {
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
    assert_eq!(a.verify(), Ok(5));
    let t = std::fs::read_to_string(a.path())
        .unwrap()
        .replace("\"deny\"", "\"allow\"");
    std::fs::write(a.path(), t).unwrap();
    assert!(a.verify().is_err());
    // guest controlled text cannot forge a second line
    let b = AuditLog::new(d.path().join("b.jsonl"));
    b.append(
        "service",
        "x\n{\"seq\":99}",
        "y",
        "",
        "deny",
        "policy",
        "a\nb",
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(b.path()).unwrap().lines().count(),
        1
    );
}

// ----- broker -----
#[derive(Default)]
struct Sink(Mutex<Vec<(String, String)>>);
impl Deliver for &Sink {
    fn deliver(&self, _from: &str, to: &str, r: &Request) -> Result<String, String> {
        self.0
            .lock()
            .unwrap()
            .push((to.into(), format!("{:?}", r.kind())));
        Ok(String::new())
    }
}

fn hdr(op: &str, to: &str, size: usize, extra: &str) -> Vec<u8> {
    format!("{{\"op\":\"{op}\",\"to\":\"{to}\",\"size\":{size}{extra}}}\n").into_bytes()
}

fn broker<'a>(d: &tempfile::TempDir, sink: &'a Sink) -> Broker<&'a Sink> {
    Broker::new(
        compiled(),
        &domains(),
        AuditLog::new(d.path().join("audit.jsonl")),
        sink,
    )
}

#[test]
fn ask_flow_host_draws_labels_and_policy_wins_on_answer() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let b = broker(&d, &sink);
    // work -> personal clipboard = ask
    let out = b.handle(10, PORT_COPY, &hdr("copy", "personal", 5, ""), b"hello");
    let Outcome::Pending(id) = out else {
        panic!("{out:?}")
    };
    assert!(
        sink.0.lock().unwrap().is_empty(),
        "nothing delivered before the answer"
    );
    let asks = b.asks();
    assert_eq!(asks.len(), 1);
    // labels come from the host record, not from anything the guest wrote
    assert_eq!(
        (asks[0].from.label.as_str(), asks[0].to.label.as_str()),
        ("blue", "green")
    );
    assert_eq!(asks[0].from.id, "work");
    // allow -> delivered once; a second answer fails
    assert_eq!(b.answer(&id, true, "admin").unwrap(), Outcome::Delivered);
    assert_eq!(sink.0.lock().unwrap().len(), 1);
    assert!(b.answer(&id, true, "admin").is_err());
    // deny -> nothing
    let Outcome::Pending(id2) = b.handle(10, PORT_COPY, &hdr("copy", "personal", 1, ""), b"x")
    else {
        panic!()
    };
    assert_eq!(
        b.answer(&id2, false, "admin").unwrap(),
        Outcome::Denied("denied by user")
    );
    assert_eq!(sink.0.lock().unwrap().len(), 1);
    // policy tightened while a prompt is open: the click does not win
    let Outcome::Pending(id3) = b.handle(10, PORT_COPY, &hdr("copy", "personal", 1, ""), b"y")
    else {
        panic!()
    };
    b.update(compile(&Policy::default(), &domains()).unwrap(), &domains());
    assert_eq!(
        b.answer(&id3, true, "admin").unwrap(),
        Outcome::Denied("policy changed")
    );
    assert_eq!(sink.0.lock().unwrap().len(), 1);
    assert!(b.audit_log().verify().is_ok());
}

#[test]
fn allow_deny_default_and_unknown_peer() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let b = broker(&d, &sink);
    let url = |u: &str| hdr("url", "personal", 0, &format!(",\"url\":\"{u}\""));
    assert_eq!(
        b.handle(10, PORT_URL, &url("https://example.org/x"), b""),
        Outcome::Delivered
    );
    // file: explicit deny
    let f = hdr(
        "file",
        "personal",
        2,
        &format!(",\"name\":\"a.txt\",\"sha256\":\"{}\"", sha(b"hi")),
    );
    assert!(matches!(
        b.handle(10, PORT_FILE, &f, b"hi"),
        Outcome::Denied(_)
    ));
    // personal -> work: nothing named
    assert!(matches!(
        b.handle(11, PORT_COPY, &hdr("copy", "work", 1, ""), b"x"),
        Outcome::Denied(_)
    ));
    // unknown CID (a guest that is not a domain, or a spoof of a CID is impossible: the kernel sets it)
    assert_eq!(
        b.handle(77, PORT_URL, &url("https://example.org/"), b""),
        Outcome::Denied("unknown peer")
    );
    // the vault may be asked to copy to work but never receives
    assert!(matches!(
        b.handle(13, PORT_COPY, &hdr("copy", "work", 1, ""), b"p"),
        Outcome::Pending(_)
    ));
    assert!(matches!(
        b.handle(10, PORT_COPY, &hdr("copy", "vault", 1, ""), b"p"),
        Outcome::Denied(_)
    ));
    // port/op mismatch
    assert!(matches!(
        b.handle(10, PORT_COPY, &url("https://example.org/"), b""),
        Outcome::Denied(_)
    ));
    // the allow-list at accept()
    assert!(b.allow_connect(10, PORT_URL));
    assert!(
        !b.allow_connect(10, PORT_FILE),
        "work has file = deny: the port stays closed to it"
    );
    assert!(!b.allow_connect(12, PORT_COPY), "web has no service at all");
    assert!(!b.allow_connect(999, PORT_COPY));
    let ev = b.audit_events();
    assert!(ev.iter().any(|e| e.via == "unknown-peer"));
    assert!(ev.iter().any(|e| e.kind == "vsock" && e.decision == "deny"));
}

fn sha(b: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(b))
}

trait Events {
    fn audit_events(&self) -> Vec<horcrux_policy::audit::Event>;
}
impl<D: Deliver> Events for Broker<D> {
    fn audit_events(&self) -> Vec<horcrux_policy::audit::Event> {
        self.audit_log().read(1000, 0).unwrap()
    }
}

#[test]
fn malformed_requests() {
    let long = "a".repeat(300);
    let sh = sha(b"");
    let cases: Vec<(Vec<u8>, &[u8])> = vec![
        (b"not json\n".to_vec(), b""),
        (hdr("copy", "personal", 3, ",\"extra\":1"), b"abc"),
        (hdr("copy", "personal", 4, ""), b"abc"),
        (hdr("copy", "personal", 0, ""), b""),
        (hdr("copy", "Personal", 1, ""), b"a"),
        (hdr("copy", "../etc", 1, ""), b"a"),
        (hdr("copy", "personal", 2, ""), &[0xff, 0xfe]),
        (hdr("copy", "personal", 2, ""), b"a\0"),
        (hdr("rm", "personal", 0, ""), b""),
        (
            hdr("url", "personal", 0, ",\"url\":\"javascript:alert(1)\""),
            b"",
        ),
        (
            hdr(
                "url",
                "personal",
                0,
                ",\"url\":\"https://trusted.example@evil.example/\"",
            ),
            b"",
        ),
        (hdr("url", "personal", 0, ",\"url\":\"https://a b/\""), b""),
        (
            hdr("url", "personal", 0, ",\"url\":\"https://\\u202e/\""),
            b"",
        ),
        (hdr("url", "personal", 3, ",\"url\":\"https://a/\""), b"abc"),
        (
            hdr(
                "file",
                "personal",
                0,
                &format!(",\"name\":\"../x\",\"sha256\":\"{sh}\""),
            ),
            b"",
        ),
        (
            hdr(
                "file",
                "personal",
                0,
                &format!(",\"name\":\"a/b\",\"sha256\":\"{sh}\""),
            ),
            b"",
        ),
        (
            hdr(
                "file",
                "personal",
                0,
                &format!(",\"name\":\"..\",\"sha256\":\"{sh}\""),
            ),
            b"",
        ),
        (
            hdr(
                "file",
                "personal",
                0,
                &format!(",\"name\":\"\",\"sha256\":\"{sh}\""),
            ),
            b"",
        ),
        (
            hdr(
                "file",
                "personal",
                0,
                &format!(",\"name\":\"{long}\",\"sha256\":\"{sh}\""),
            ),
            b"",
        ),
        (
            hdr(
                "file",
                "personal",
                0,
                &format!(",\"name\":\"cod\\u202egpj.exe\",\"sha256\":\"{sh}\""),
            ),
            b"",
        ),
        (
            hdr(
                "file",
                "personal",
                0,
                &format!(",\"name\":\"a\\u0000b\",\"sha256\":\"{sh}\""),
            ),
            b"",
        ),
        (
            hdr(
                "file",
                "personal",
                0,
                &format!(",\"name\":\"CON.txt\",\"sha256\":\"{sh}\""),
            ),
            b"",
        ),
        (
            hdr(
                "file",
                "personal",
                0,
                &format!(",\"name\":\"-rf\",\"sha256\":\"{sh}\""),
            ),
            b"",
        ),
        (
            hdr(
                "file",
                "personal",
                0,
                ",\"name\":\"ok.txt\",\"sha256\":\"00\"",
            ),
            b"",
        ),
        (
            hdr(
                "file",
                "personal",
                1,
                &format!(",\"name\":\"ok.txt\",\"sha256\":\"{sh}\""),
            ),
            b"x",
        ),
        (hdr("file", "personal", 0, ",\"name\":\"ok.txt\""), b""),
        (
            hdr(
                "file",
                "personal",
                99999999999,
                &format!(",\"name\":\"ok.txt\",\"sha256\":\"{sh}\""),
            ),
            b"",
        ),
        (vec![b'{'; MAX_HEADER + 1], b""),
        (
            b"{\"op\":\"copy\",\"to\":\"x\",\"size\":1}\n{\"op\":\"copy\"}\n".to_vec(),
            b"a",
        ),
    ];
    for (h, p) in cases {
        assert!(
            parse_request(&h, p).is_err(),
            "{:?}",
            String::from_utf8_lossy(&h[..h.len().min(120)])
        );
    }
    assert!(parse_request(&hdr("copy", "personal", 2, ""), "é".as_bytes()).is_ok());
    assert!(parse_request(
        &hdr(
            "file",
            "personal",
            0,
            &format!(",\"name\":\"ok.txt\",\"sha256\":\"{sh}\"")
        ),
        b""
    )
    .is_ok());
    assert!(parse_header(&hdr("copy", "x", 99_999_999, "")).is_err());
}

#[test]
fn rate_limit_and_pending_caps() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let b = broker(&d, &sink);
    let mut pend = 0;
    let mut denied = 0;
    for _ in 0..50 {
        match b.handle(10, PORT_COPY, &hdr("copy", "personal", 1, ""), b"x") {
            Outcome::Pending(_) => pend += 1,
            Outcome::Denied(_) => denied += 1,
            o => panic!("{o:?}"),
        }
    }
    assert_eq!(
        pend, MAX_PENDING_PER_DOMAIN,
        "a hostile guest cannot pile up prompts"
    );
    assert_eq!(denied, 50 - MAX_PENDING_PER_DOMAIN);
}

#[test]
fn eui64_matches_kernel_rule() {
    // RFC 4291 example: 34:56:78:9a:bc:de -> fe80::3656:78ff:fe9a:bcde
    assert_eq!(
        compile::eui64_link_local("34:56:78:9a:bc:de").unwrap(),
        "fe80::3656:78ff:fe9a:bcde"
    );
    assert_eq!(
        compile::eui64_link_local("52:54:00:12:34:56").unwrap(),
        "fe80::5054:ff:fe12:3456"
    );
}

/// With OCC_DUMP=<dir>: write the rulesets so CI/dev can feed them to `nft -c` (the real kernel check lives in the e2e script).
#[test]
fn dump_rulesets_for_nft_check() {
    let Ok(dir) = std::env::var("OCC_DUMP") else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in [
        ("sample", SAMPLE.to_string()),
        ("empty", "version = 1\n".to_string()),
        ("v6", SAMPLE.replace("[defaults]", "[defaults]\nipv6 = \"eui64\"")),
        ("ports", "version=1\n[[rule]]\nfrom=\"work\"\nto=\"net\"\nallow=[\"icmp\",\"ntp\",\"ssh\",\"tcp:8080\",\"udp:5000\"]\n".to_string()),
    ] {
        let c = compile(&parse(&text).unwrap(), &domains()).unwrap();
        std::fs::write(format!("{dir}/{name}.nft"), &c.nft).unwrap();
    }
    let none: Vec<DomainView> = vec![];
    std::fs::write(
        format!("{dir}/nodomains.nft"),
        compile(&Policy::default(), &none).unwrap().nft,
    )
    .unwrap();
}

// ----- the rules follow the domains (ensure / enforced) -----
#[test]
fn ensure_loads_once_heals_a_flush_and_follows_the_domain_list() {
    use horcrux_policy::store::Ensured;
    let d = tempfile::tempdir().unwrap();
    let n = FakeNft::default();
    let s = store(&d, &n);
    let doms = domains();
    s.apply(SAMPLE, &doms, true, None, "t").unwrap();
    // the apply put the rules in: nothing to do
    assert!(s.enforced(&doms).unwrap());
    assert_eq!(s.ensure(&doms).unwrap(), Ensured::Unchanged);
    let loads = n
        .log
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.starts_with("apply"))
        .count();
    assert_eq!(s.ensure(&doms).unwrap(), Ensured::Unchanged);
    assert_eq!(
        n.log
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.starts_with("apply"))
            .count(),
        loads,
        "no reload when nothing changed"
    );
    // somebody flushed the kernel table: not enforced, ensure puts it back and says so
    *n.kernel.lock().unwrap() = None;
    assert!(!s.enforced(&doms).unwrap());
    assert_eq!(s.ensure(&doms).unwrap(), Ensured::Loaded);
    assert!(s.enforced(&doms).unwrap());
    // a NEW domain: the old rules are no longer the right rules (its port is unknown) until ensure runs
    let mut more = doms.clone();
    more.push(dom(
        "newdom",
        "blue",
        vec![tap("tapnew0", "52:54:00:aa:00:99", None, "hxz-work")],
        Some(4242),
    ));
    assert!(
        !s.enforced(&more).unwrap(),
        "a domain that is not in the loaded rules must show as not enforced"
    );
    assert_eq!(s.ensure(&more).unwrap(), Ensured::Loaded);
    assert!(n
        .kernel
        .lock()
        .unwrap()
        .as_deref()
        .unwrap()
        .contains("tapnew0"));
    // the domain is deleted again: its port is gone from the rules in the same call
    assert_eq!(s.ensure(&doms).unwrap(), Ensured::Loaded);
    assert!(!n
        .kernel
        .lock()
        .unwrap()
        .as_deref()
        .unwrap()
        .contains("tapnew0"));
}

#[test]
fn a_policy_that_names_a_deleted_domain_becomes_default_deny_not_old_rules_and_not_no_rules() {
    use horcrux_policy::store::Ensured;
    let d = tempfile::tempdir().unwrap();
    let n = FakeNft::default();
    let s = store(&d, &n);
    let doms = domains();
    s.apply(SAMPLE, &doms, true, None, "t").unwrap();
    // `personal` is deleted (or renamed): SAMPLE names it
    let fewer: Vec<_> = doms
        .iter()
        .filter(|x| x.id != "personal")
        .cloned()
        .collect();
    assert!(fewer.len() < doms.len());
    match s.ensure(&fewer).unwrap() {
        Ensured::DefaultDeny(why) => assert!(why.contains("personal"), "{why}"),
        other => panic!("{other:?}"),
    }
    let k = n.kernel.lock().unwrap().clone().unwrap();
    // the default-deny rules still carry the anti-spoofing rules of the domains that are left and allow nothing between them
    assert!(k.contains("spoofed MAC"));
    assert!(
        !k.contains("comment \"L"),
        "no rule of the old policy survives: {k}"
    );
    assert!(s.enforced(&fewer).unwrap());
    // asking again changes nothing and keeps saying why
    assert!(matches!(s.ensure(&fewer).unwrap(), Ensured::DefaultDeny(_)));
}

#[test]
fn ensure_refuses_to_say_yes_when_the_kernel_cannot_be_read() {
    struct Blind;
    impl Nft for Blind {
        fn check(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn apply(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn remove(&self) -> Result<(), String> {
            Ok(())
        }
        // stamp(): the trait default = cannot be read back
    }
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(
        d.path().join("policy"),
        Blind,
        AuditLog::new(d.path().join("a.jsonl")),
    );
    assert!(s.ensure(&domains()).is_err());
    assert!(s.enforced(&domains()).is_err());
}

#[test]
fn two_stores_on_one_state_dir_take_turns() {
    // the manager and `horcrux policy` on the console are different processes with the same state dir: the lock file exists and is
    // released after each call (a second call right after would block forever otherwise)
    let d = tempfile::tempdir().unwrap();
    let n = FakeNft::default();
    let a = store(&d, &n);
    let b = store(&d, &n);
    a.ensure(&domains()).unwrap();
    b.ensure(&domains()).unwrap();
    a.reapply(&domains()).unwrap();
    assert!(d.path().join("policy/apply.lock").exists());
}

// ----- a borrowed CID -----
struct Liveness {
    inner: Sink,
    stopped: Mutex<Vec<String>>,
}
impl Deliver for &Liveness {
    fn deliver(&self, from: &str, to: &str, r: &Request) -> Result<String, String> {
        (&self.inner).deliver(from, to, r)
    }
    fn running(&self, domain: &str) -> bool {
        !self.stopped.lock().unwrap().iter().any(|d| d == domain)
    }
}

#[test]
fn a_cid_of_a_domain_that_is_not_running_gets_nothing() {
    // A compromised QEMU can open /dev/vhost-vsock and claim the CID of a domain that is stopped (a free CID). The peer CID the
    // kernel reports is then the stopped domain's. The broker asks the host's process table: no running domain, no request.
    let d = tempfile::tempdir().unwrap();
    let live = Liveness {
        inner: Sink::default(),
        stopped: Mutex::new(vec![]),
    };
    let b = Broker::new(
        compiled(),
        &domains(),
        AuditLog::new(d.path().join("a.jsonl")),
        &live,
    );
    let url = hdr("url", "personal", 0, ",\"url\":\"https://example.org/x\"");
    assert!(b.allow_connect(10, PORT_URL));
    assert_eq!(b.handle(10, PORT_URL, &url, b""), Outcome::Delivered);
    live.stopped.lock().unwrap().push("work".into());
    assert!(!b.allow_connect(10, PORT_URL), "refused at accept()");
    assert_eq!(
        b.handle(10, PORT_URL, &url, b""),
        Outcome::Denied("unknown peer")
    );
    assert_eq!(
        live.inner.0.lock().unwrap().len(),
        1,
        "nothing was delivered for the borrowed CID"
    );
    let ev = b.audit_log().read(50, 0).unwrap();
    assert!(
        ev.iter().any(|e| e.via == "not-running"),
        "and it is in the audit log"
    );
    assert!(b.audit_log().verify().is_ok());
}

// ----- review findings -----
#[test]
fn a_question_is_dropped_when_a_domain_it_names_changes() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let b = broker(&d, &sink);
    let Outcome::Pending(_) = b.handle(10, PORT_COPY, &hdr("copy", "personal", 5, ""), b"hello")
    else {
        panic!("not pending")
    };
    // the same domains again: the question stays
    b.update(compiled(), &domains());
    assert_eq!(b.asks().len(), 1);
    // `personal` relabelled: the owner was asked about a green domain, the click would reach something else
    let mut doms = domains();
    for x in doms.iter_mut() {
        if x.id == "personal" {
            x.label = "red".into();
        }
    }
    b.update(compile(&parse(SAMPLE).unwrap(), &doms).unwrap(), &doms);
    assert!(b.asks().is_empty(), "the old question is gone");
    let ev = b.audit_log().read(50, 0).unwrap();
    assert!(ev.iter().any(|e| e.kind == "ask-dropped"));
    // and a domain that was deleted and recreated under the same name with another CID
    let Outcome::Pending(_) = b.handle(10, PORT_COPY, &hdr("copy", "personal", 5, ""), b"hello")
    else {
        panic!("not pending")
    };
    let mut doms2 = doms.clone();
    for x in doms2.iter_mut() {
        if x.id == "personal" {
            x.vsock_cid = Some(77);
        }
    }
    b.update(compile(&parse(SAMPLE).unwrap(), &doms2).unwrap(), &doms2);
    assert!(
        b.asks().is_empty(),
        "a new CID under the same name is another domain"
    );
}

#[test]
fn nothing_is_delivered_when_the_decision_cannot_be_written_down() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("not-a-dir"), b"x").unwrap();
    let sink = Sink::default();
    let b = Broker::new(
        compiled(),
        &domains(),
        AuditLog::new(d.path().join("not-a-dir/audit.jsonl")),
        &sink,
    );
    let url = hdr("url", "personal", 0, ",\"url\":\"https://example.org/x\"");
    assert_eq!(
        b.handle(10, PORT_URL, &url, b""),
        Outcome::Denied("denied by policy")
    );
    assert!(
        sink.0.lock().unwrap().is_empty(),
        "an allow whose audit line cannot be written delivers nothing"
    );
}

#[test]
fn a_refused_connection_loop_is_one_audit_line_not_thousands() {
    let d = tempfile::tempdir().unwrap();
    let sink = Sink::default();
    let b = broker(&d, &sink);
    for _ in 0..500 {
        assert!(!b.allow_connect(4242, PORT_COPY));
    }
    let n = b
        .audit_log()
        .read(1000, 0)
        .unwrap()
        .iter()
        .filter(|e| e.kind == "vsock")
        .count();
    assert_eq!(n, 1, "one line per CID per 10 s");
}

#[test]
fn the_audit_log_appends_without_rereading_it_and_the_chain_still_verifies() {
    let d = tempfile::tempdir().unwrap();
    let a = AuditLog::new(d.path().join("a.jsonl"));
    for i in 0..300 {
        a.append(
            "service",
            "work",
            "personal",
            "url",
            "allow",
            "policy",
            &format!("{i} {}", "x".repeat(250)),
        )
        .unwrap();
    }
    assert_eq!(a.verify().unwrap(), 300);
    let ev = a.read(1, 0).unwrap();
    assert_eq!(ev.last().unwrap().seq, 300);
}

/// The kernel is changed by the privileged helper, which takes only a ruleset of a strict shape: what this crate generates must be one.
#[test]
fn compiled_rulesets_are_accepted_by_the_helpers_script_check() {
    let c = compiled();
    let t = horcrux_helper::proto::nft_script_tables(&c.nft)
        .unwrap_or_else(|e| panic!("the helper would refuse our ruleset: {e}"));
    assert!(t.iter().all(|(_, n)| n == "hx_policy"), "{t:?}");
    let none = horcrux_policy::compile(&Policy::default(), &[]).unwrap();
    assert!(horcrux_helper::proto::nft_script_tables(&none.nft).is_ok());
    assert!(horcrux_helper::proto::NftScript::new(&format!(
        "table bridge {t}\ndelete table bridge {t}\n",
        t = horcrux_policy::compile::TABLE
    ))
    .is_ok());
}

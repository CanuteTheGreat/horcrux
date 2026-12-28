//! Finding 5 against a REAL kernel: one rule of the policy table is deleted, one is inserted, with `nft` itself, while the
//! table, its chains and its stamp stay as they were. The watchdog's `Store::ensure` must see it and load the rules again.
//! (A flush was already caught: a table without a drop rule does not count.)
//!
//! Needs root and `nft` (a privileged sibling container with its own network namespace, see occ_review_nft.sh). Without them
//! the test prints SKIP, unless HX_POLICY_REQUIRE_NETNS=1 (CI), where a skip fails.
mod common;
use common::*;
use horcrux_policy::audit::AuditLog;
use horcrux_policy::store::{normalise_listing, Ensured, Nft, RealNft, Store};
use std::process::Command;

fn nft(args: &[&str]) -> String {
    let o = Command::new("nft").args(args).output().expect("nft runs");
    assert!(
        o.status.success(),
        "nft {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// (chain, handle, line) of every rule of the table that carries `needle`.
fn rules_with(needle: &str) -> Vec<(String, u64, String)> {
    let text = nft(&["-a", "list", "table", "bridge", "hx_policy"]);
    let mut chain = String::new();
    let mut out = vec![];
    for l in text.lines() {
        let t = l.trim();
        if let Some(c) = t.strip_prefix("chain ") {
            chain = c.split_whitespace().next().unwrap_or("").to_string();
        } else if t.contains(needle) {
            if let Some(h) = t
                .rsplit("# handle ")
                .next()
                .and_then(|h| h.trim().parse::<u64>().ok())
            {
                out.push((chain.clone(), h, t.to_string()));
            }
        }
    }
    out
}

#[test]
fn one_edited_rule_in_the_real_kernel_is_found_and_put_right() {
    let root = Command::new("id")
        .arg("-u")
        .output()
        .map(|o| o.stdout == b"0\n")
        .unwrap_or(false);
    let have_nft = Command::new("nft").arg("--version").output().is_ok();
    if !(root
        && have_nft
        && Command::new("nft")
            .args(["list", "tables"])
            .output()
            .is_ok_and(|o| o.status.success()))
    {
        assert!(
            std::env::var("HX_POLICY_REQUIRE_NETNS").is_err(),
            "root and a working nft are required here"
        );
        eprintln!("SKIP: needs root and nft");
        return;
    }
    let _ = RealNft.remove();
    let d = tempfile::tempdir().unwrap();
    let s = Store::new(
        d.path().join("policy"),
        RealNft,
        AuditLog::new(d.path().join("audit.jsonl")),
    );
    let doms = domains();
    s.apply(SAMPLE, &doms, true, None, "test").unwrap();
    assert_eq!(
        s.ensure(&doms).unwrap(),
        Ensured::Unchanged,
        "counters moving is not an edit"
    );
    assert!(s.enforced(&doms).unwrap());
    let before = normalise_listing(&nft(&["list", "table", "bridge", "hx_policy"]));

    // 1. one rule deleted
    let spoof = rules_with("spoofed MAC");
    let (chain, handle, _) = spoof.first().expect("a spoofed-MAC rule").clone();
    nft(&[
        "delete",
        "rule",
        "bridge",
        "hx_policy",
        &chain,
        "handle",
        &handle.to_string(),
    ]);
    assert!(
        RealNft.stamp().unwrap().is_some(),
        "the table still counts as ours: it has its stamp and other drop rules"
    );
    assert!(
        !s.enforced(&doms).unwrap(),
        "but the listing is not what was loaded"
    );
    assert_eq!(s.ensure(&doms).unwrap(), Ensured::Loaded);
    assert_eq!(
        normalise_listing(&nft(&["list", "table", "bridge", "hx_policy"])),
        before
    );
    assert!(s.enforced(&doms).unwrap());

    // 2. one rule inserted at the top of a chain: an accept for everything
    let chain = rules_with("default deny between domains")
        .first()
        .expect("default deny rule")
        .0
        .clone();
    nft(&["insert", "rule", "bridge", "hx_policy", &chain, "accept"]);
    assert!(!s.enforced(&doms).unwrap());
    assert_eq!(s.ensure(&doms).unwrap(), Ensured::Loaded);
    assert_eq!(
        normalise_listing(&nft(&["list", "table", "bridge", "hx_policy"])),
        before
    );

    // 3. one rule REPLACED by one that accepts (same place, same chain)
    let (chain, handle, _) = rules_with("spoofed MAC").first().unwrap().clone();
    nft(&[
        "replace",
        "rule",
        "bridge",
        "hx_policy",
        &chain,
        "handle",
        &handle.to_string(),
        "accept",
    ]);
    assert!(!s.enforced(&doms).unwrap());
    assert_eq!(s.ensure(&doms).unwrap(), Ensured::Loaded);
    assert_eq!(
        normalise_listing(&nft(&["list", "table", "bridge", "hx_policy"])),
        before
    );

    // every repair is in the audit log
    let ev = AuditLog::new(d.path().join("audit.jsonl"))
        .read(100, 0)
        .unwrap();
    assert_eq!(
        ev.iter().filter(|e| e.kind == "kernel-edited").count(),
        3,
        "{ev:?}"
    );
    let _ = RealNft.remove();
    println!("ok: edited, inserted and replaced rules were found and put right");
}

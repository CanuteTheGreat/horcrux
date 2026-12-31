//! The root-only local admin socket serves every request the `horcrux` CLI
//! makes (root on the host prefers the socket over HTTPS + login).
//!
//! The request list is DERIVED from the CLI's own source: every `"/api/..."`
//! literal in `horcrux-cli/src` (outside its `#[cfg(test)]` modules) is a
//! request, with the HTTP method of the `api.get/post/put/delete/...` call it
//! sits in (unknown when a helper builds the path). Each one is probed over
//! the unix socket of a real server with a method no route has (`PURGE`):
//! a path that exists answers 405 with an `Allow` header, a path the
//! server does not have answers the JSON 404 `ROUTE_NOT_FOUND`. Nothing is
//! executed, so no host is touched. A new CLI command that calls a route the
//! socket (or the API at all) lacks fails here, without anybody listing it.
//!
//! Exception: `horcrux auth ...` is about the login itself and stays on HTTPS
//! (`commands/auth.rs`; the CLI's `served` rule in main.rs says the same).

use crate::support::*;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Features whose routes the CLI uses; the whole table is only there when
/// the server is built with all of them (CI builds `--all-features`).
const ALL_FEATURES: bool = cfg!(all(
    feature = "nas",
    feature = "kubernetes",
    feature = "ldap",
    feature = "kerberos",
    feature = "ad",
    feature = "s3-gateway",
    feature = "iscsi-target"
));

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CliRequest {
    pub file: String,
    pub line: usize,
    /// `GET`, `POST`... or `?` when a helper builds the path.
    pub method: String,
    pub path: String,
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// The method of the call that precedes the literal at `at`, if any.
fn method_before(src: &str, at: usize) -> &'static str {
    let head = &src[at.saturating_sub(160)..at];
    let head = head.trim_end();
    let head = head
        .strip_suffix("&format!(")
        .or_else(|| head.strip_suffix("format!("))
        .unwrap_or(head)
        .trim_end();
    let head = head.strip_suffix('&').unwrap_or(head).trim_end();
    let Some(head) = head.strip_suffix('(') else {
        return "?";
    };
    // `.post::<T, _>(` -> strip the turbofish
    let head = match head.rfind("::<") {
        Some(i) if head.ends_with('>') => &head[..i],
        _ => head,
    };
    for (name, m) in [
        ("patch_empty", "PATCH"),
        ("post_empty", "POST"),
        ("post", "POST"),
        ("get", "GET"),
        ("put", "PUT"),
        ("delete", "DELETE"),
    ] {
        if head.ends_with(&format!(".{name}")) || head.ends_with(&format!("::{name}")) {
            return m;
        }
    }
    "?"
}

pub fn cli_requests() -> Vec<CliRequest> {
    requests_in("../horcrux-cli/src")
}

/// Every `"/api/..."` literal under `rel` (a source directory of one of the
/// doors to the API), outside `#[cfg(test)]` modules.
pub fn requests_in(rel: &str) -> Vec<CliRequest> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    let mut files = Vec::new();
    rs_files(&root, &mut files);
    files.sort();
    let mut out = BTreeSet::new();
    for f in files {
        let rel = f.strip_prefix(&root).unwrap().to_string_lossy().to_string();
        let src = std::fs::read_to_string(&f).unwrap();
        let src = match src.find("#[cfg(test)]") {
            Some(i) => &src[..i],
            None => &src[..],
        };
        let mut from = 0;
        while let Some(i) = src[from..].find("\"/api") {
            let start = from + i + 1;
            let Some(len) = src[start..].find('"') else {
                break;
            };
            let lit = &src[start..start + len];
            from = start + len + 1;
            // prose, the generic `horcrux api <path>` prefix, or a path built
            // from a constant (`/api{BASE}/...`) that a scan cannot resolve
            if lit.contains(char::is_whitespace)
                || lit == "/api/"
                || lit == "/api"
                || lit.starts_with("/api{")
            {
                continue; // prose, or the generic `horcrux api <path>` prefix
            }
            out.insert(CliRequest {
                file: rel.clone(),
                line: src[..start].matches('\n').count() + 1,
                method: method_before(src, start - 1).to_string(),
                path: lit.to_string(),
            });
        }
    }
    out.into_iter().collect()
}

/// `/api/vms/{}/start{}?x={}` -> candidate concrete paths. The query is
/// dropped; a placeholder glued to other text (`start{}`) is a query or
/// suffix the CLI appends and is dropped too; a placeholder that is a whole
/// segment is an id, or, where the CLI builds the kind or the action from a
/// variable (`/api/{}/{}/save-state`, `/api/console/{}/{}`), one of a few
/// known words. The first candidate the server has wins.
fn concrete(path: &str) -> Vec<String> {
    const WORDS: [&str; 10] = [
        "probe-id",
        "vms",
        "containers",
        "vnc",
        "serial",
        "enable",
        "disable",
        "start",
        "stop",
        "restart",
    ];
    let path = path.split('?').next().unwrap();
    let segs: Vec<&str> = path.split('/').collect();
    let whole = |s: &str| s.starts_with('{') && s.ends_with('}') && s.matches('{').count() == 1;
    let holes: Vec<usize> = (0..segs.len()).filter(|i| whole(segs[*i])).collect();
    let mut res = Vec::new();
    let combos = WORDS.len().pow(holes.len() as u32);
    for n in 0..combos {
        let mut v: Vec<String> = segs
            .iter()
            .map(|s| {
                // glued placeholders: drop them
                let mut o = String::new();
                let mut depth = 0;
                for c in s.chars() {
                    match c {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        c if depth == 0 => o.push(c),
                        _ => {}
                    }
                }
                o
            })
            .collect();
        let mut k = n;
        for h in &holes {
            v[*h] = WORDS[k % WORDS.len()].to_string();
            k /= WORDS.len();
        }
        res.push(v.join("/").trim_end_matches('/').to_string());
    }
    res
}

/// Served = the path exists (405 + Allow) and, when the CLI's call names a
/// method, that method is allowed. `None` = served, else why not.
async fn probe(c: &reqwest::Client, base: &str, r: &CliRequest) -> Option<String> {
    let purge = reqwest::Method::from_bytes(b"PURGE").unwrap();
    let mut last = String::new();
    for p in concrete(&r.path) {
        let resp = match c.request(purge.clone(), format!("{base}{p}")).send().await {
            Ok(r) => r,
            Err(e) => return Some(format!("transport error on {p}: {e}")),
        };
        let status = resp.status().as_u16();
        let allow = resp
            .headers()
            .get("allow")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if status == 404 && body["error"] == "ROUTE_NOT_FOUND" {
            last = format!("{p}: the socket has no such route ({})", body["message"]);
            continue;
        }
        if status == 405 {
            if r.method == "?" || allow.split(',').any(|m| m.trim() == r.method) {
                return None;
            }
            last = format!(
                "{p}: exists, but only for [{allow}], the CLI sends {}",
                r.method
            );
            continue;
        }
        // Anything else (a 404 NOT_FOUND from a handler, ...) means a handler
        // ran for PURGE: the route is a catch-all; it serves the request.
        return None;
    }
    Some(last)
}

fn socket_client(sock: &Path) -> reqwest::Client {
    reqwest::Client::builder()
        .unix_socket(sock)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .unwrap()
}

async fn server_with_socket(name: &str) -> (Server, PathBuf) {
    let dir = scratch(name);
    let sock = dir.join("admin.sock");
    let mut s = Server::new(&dir)
        .env("HORCRUX_ADMIN_SOCKET", &sock.to_string_lossy())
        .env("HORCRUX_HTTP_REDIRECT_PORT", "0");
    s.start();
    s.wait_healthy().await;
    for _ in 0..40 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    assert!(sock.exists(), "no admin socket:\n{}", s.log_text());
    (s, sock)
}

#[test]
fn the_request_list_is_derived_from_the_cli_source() {
    let reqs = cli_requests();
    assert!(reqs.len() >= 50, "found only {} CLI requests", reqs.len());
    for (m, p) in [
        ("POST", "/api/vms/{}/shutdown"),
        ("POST", "/api/vms/{}/reboot"),
        ("POST", "/api/vms/{}/guest-exec"),
        ("POST", "/api/vms/{}/stop"),
    ] {
        assert!(
            reqs.iter().any(|r| r.method == m && r.path == p),
            "{m} {p} not found among {} requests",
            reqs.len()
        );
    }
}

#[tokio::test]
async fn every_cli_request_is_served_over_the_local_socket() {
    if !ALL_FEATURES {
        eprintln!("skipped: needs a server built with --all-features (CI does)");
        return;
    }
    let (_s, sock) = server_with_socket("sockparity").await;
    let c = socket_client(&sock);
    let mut missing = Vec::new();
    let mut checked = 0;
    let mut table = Vec::new();
    for r in cli_requests() {
        // `horcrux auth` is the login itself: HTTPS only (see the module doc).
        if r.file == "commands/auth.rs" {
            continue;
        }
        checked += 1;
        let why = probe(&c, "http://localhost", &r).await;
        table.push(serde_json::json!({
            "file": r.file, "line": r.line, "method": r.method, "path": r.path,
            "served_over_socket": why.is_none(),
        }));
        if let Some(why) = why {
            missing.push(format!(
                "{}:{} {} {} -> {}",
                r.file, r.line, r.method, r.path, why
            ));
        }
    }
    // The table of every request and whether the socket serves it (for docs).
    if let Ok(out) = std::env::var("HX_SOCKET_PARITY_TABLE") {
        std::fs::write(out, serde_json::to_string_pretty(&table).unwrap()).unwrap();
    }
    assert!(checked >= 50, "only {checked} requests probed");
    assert!(
        missing.is_empty(),
        "CLI requests the local admin socket does not serve ({} of {checked}):\n{}",
        missing.len(),
        missing.join("\n")
    );
}

#[tokio::test]
async fn unknown_route_and_unknown_vm_have_distinct_404s() {
    let (s, sock) = server_with_socket("sock404").await;
    let c = socket_client(&sock);
    // unknown route over the socket
    let r = c
        .post("http://localhost/api/vms/x/no-such-action")
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let b: Value = r.json().await.unwrap();
    assert_eq!(b["error"], "ROUTE_NOT_FOUND");
    assert!(b["message"]
        .as_str()
        .unwrap()
        .contains("does not offer POST /api/vms/x/no-such-action"));
    // unknown VM over the socket: names the VM
    let r = c
        .post("http://localhost/api/vms/ghost-vm/shutdown")
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let b: Value = r.json().await.unwrap();
    assert_eq!(b["error"], "NOT_FOUND");
    assert!(b["message"].as_str().unwrap().contains("ghost-vm"), "{b}");
    // unknown route over HTTPS says so too (a POST used to get the file server's 405)
    let api = s.api().await;
    let (st, b) = api
        .post("/vms/x/no-such-action", serde_json::json!({}))
        .await;
    assert_eq!(st, 404, "{b}");
    assert_eq!(b["error"], "ROUTE_NOT_FOUND", "{b}");
}

#[tokio::test]
async fn socket_is_mode_0600_and_calls_are_attributed_to_local_root() {
    use std::os::unix::fs::PermissionsExt;
    let (s, sock) = server_with_socket("sockwho").await;
    let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let c = socket_client(&sock);
    // an admin-only route, no login
    let r = c.get("http://localhost/api/users").send().await.unwrap();
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
    // the access log (read over HTTPS as admin) names the caller
    let api = s.api().await;
    let (st, b) = api.get("/access-log?limit=50").await;
    assert_eq!(st, 200, "{b}");
    assert!(
        b.to_string().contains("root@local-socket"),
        "access log does not name the socket caller: {b}"
    );
}

/// Other doors to the API: the web UI and the Terraform provider call only
/// routes the server has (any method named at the call must be allowed).
/// Known gaps are listed with the reason; a NEW gap fails, and so does a gap
/// that was fixed but is still listed.
#[tokio::test]
async fn web_ui_and_terraform_provider_call_only_routes_that_exist() {
    if !ALL_FEATURES {
        eprintln!("skipped: needs a server built with --all-features (CI does)");
        return;
    }
    // "METHOD /path" as written in the source -> why it is missing.
    const KNOWN_GAPS: &[(&str, &str)] = &[
        // Terraform provider: resources whose routes were never written
        // (storage pools were pointed at /api/storage/pools; found 2026-12-28).
        (
            "/api/networks",
            "no generic network resource; the API has /api/network/bridges, vlans, bonds",
        ),
        ("/api/networks/{}", "same"),
        (
            "/api/firewall/rules/{}",
            "rules can be listed, added and deleted; there is no read of one rule",
        ),
        (
            "/api/firewall/apply",
            "applying is /api/firewall/:scope/apply",
        ),
        // Web UI, NAS pages
        (
            "/api/nas/directory/ldap/test",
            "the UI sends GET, the route is POST with a server",
        ),
        (
            "/api/nas/directory/ad/trust/test",
            "the route is POST /api/nas/directory/ad/test-trust",
        ),
        (
            "/api/nas/datasets",
            "datasets are read per pool or by id, not as one list",
        ),
    ];
    // Both doors talk HTTPS (login, certificates, OIDC are not on the socket).
    let dir = scratch("sockdoors");
    let mut s = Server::new(&dir).env("HORCRUX_HTTP_REDIRECT_PORT", "0");
    s.start();
    s.wait_healthy().await;
    let api = s.api().await;
    let origin = api.base.trim_end_matches("/api").to_string();
    let c = reqwest::Client::builder()
        .add_root_certificate(
            reqwest::Certificate::from_pem(&std::fs::read(dir.join("ssl/ca.pem")).unwrap())
                .unwrap(),
        )
        .default_headers(reqwest::header::HeaderMap::from_iter([(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", api.token).parse().unwrap(),
        )]))
        .build()
        .unwrap();
    let mut found = Vec::new();
    // the web UI is four crates (docs/design/ui-crate-split.md): the requests are in base (api.rs), pages and v2
    for (door, dirs) in [
        ("terraform", &["../terraform-provider-horcrux/src"][..]),
        (
            "web-ui",
            &[
                "horcrux-ui/src",
                "horcrux-ui/crates/base/src",
                "horcrux-ui/crates/pages/src",
                "horcrux-ui/crates/v2/src",
            ][..],
        ),
    ] {
        let reqs: Vec<_> = dirs.iter().flat_map(|d| requests_in(d)).collect();
        assert!(
            reqs.len() >= 20,
            "{door}: only {} requests found",
            reqs.len()
        );
        for r in reqs {
            if let Some(why) = probe(&c, &origin, &r).await {
                found.push((
                    format!("{} {}", r.method, r.path),
                    format!("{door} {}:{} {why}", r.file, r.line),
                ));
            }
        }
    }
    let new: Vec<_> = found
        .iter()
        .filter(|(k, _)| !KNOWN_GAPS.iter().any(|(g, _)| k.ends_with(*g)))
        .map(|(_, v)| v.clone())
        .collect();
    let stale: Vec<_> = KNOWN_GAPS
        .iter()
        .filter(|(g, _)| !found.iter().any(|(k, _)| k.ends_with(*g)))
        .map(|(g, _)| g.to_string())
        .collect();
    assert!(
        new.is_empty(),
        "routes called by the web UI / Terraform provider that the server does not have:\n{}",
        new.join("\n")
    );
    assert!(
        stale.is_empty(),
        "KNOWN_GAPS entries that are fixed now, remove them: {stale:?}"
    );
}

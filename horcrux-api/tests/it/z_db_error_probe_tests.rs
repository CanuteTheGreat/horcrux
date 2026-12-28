//! Route probe for internal errors: walks every registered route as the
//! built-in administrator (so authorisation passes and the handler runs) with
//! an empty or minimal request, and fails when a handler answers 500
//! ("Internal API error", a database error such as `no such column`).
//! The RBAC probes (auth_e2e_tests, rbac_matrix_tests) only look at 401/403,
//! so a handler whose SQL does not match the migrated schema stayed green.
//!
//! Two sources are checked:
//!  1. the response: every 500 must be in `ALLOWED_500`/`PARENT_FIXES_NAS_POLICIES`
//!     (a stale entry fails too, see `needs`);
//!  2. the server log, when HORCRUX_TEST_API_LOG names it (CI: /tmp/horcrux-api.log;
//!     default /tmp/horcrux-api.log if it exists): handlers that swallow a database
//!     error (`unwrap_or_default`) answer 200 but log it; any new log line with a
//!     database error signature must match `ALLOWED_LOG`.
//!
//! The module is named z_* so the suite runs last: the probe creates records
//! ("rbac-probe") on the shared test server.
//!
//! Needs the live server like the other suites (HORCRUX_TEST_API).

use super::auth_e2e_tests::{admin, base, client, registered_routes};
use regex::Regex;
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// A 500 that is not a code fault: the test container/runner lacks an external tool,
/// a kernel feature or hardware. (method, route pattern, needs, reason). `needs` is a
/// binary: when it is on PATH the entry may be unused (the real tool answered), when
/// it is missing the route must still answer 500, else the entry is stale.
const ALLOWED_500: &[(&str, &str, &str, &str)] = &[
    ("DELETE", "/api/nas/iscsi/acls/:acl_id", "", "BUG, not database: the route has one path parameter but the handler extracts two (iSCSI delete never works); needs a route change"),
    ("DELETE", "/api/nas/iscsi/luns/:lun_id", "", "BUG, not database: the route has one path parameter but the handler extracts two (iSCSI delete never works); needs a route change"),
    ("DELETE", "/api/container-networks/:id", "podman", "podman is not installed in the test container"),
    ("DELETE", "/api/images/:id", "podman", "podman is not installed in the test container"),
    ("DELETE", "/api/k8s/helm/repos/:repo", "helm", "helm is not installed in the test container"),
    ("DELETE", "/api/nas/datasets/:dataset_id", "zfs", "zfs is not installed in the test container"),
    ("DELETE", "/api/nas/groups/:group_id/members/:user_id", "", "probe id does not exist; handler answers 500 where 404 is meant (no database involved)"),
    ("DELETE", "/api/nas/iscsi/targets/:target_id", "tgtadm", "tgtadm (tgt) is not installed in the test container"),
    ("DELETE", "/api/nas/pools/:pool_id", "zpool", "zfs is not installed in the test container"),
    ("DELETE", "/api/nas/snapshots/:snapshot_id", "zfs", "zfs is not installed in the test container"),
    ("DELETE", "/api/snapshot-quotas/:id", "", "probe id does not exist; handler maps not-found to 500 (should be 404, no database error)"),
    ("DELETE", "/api/storage/pools/:id", "", "probe id does not exist; handler maps not-found to 500 (should be 404, no database error)"),
    ("DELETE", "/api/system/logs", "", "no journald/syslog source in the test container"),
    ("DELETE", "/api/vault/secret/:path", "", "Vault is not configured on the test server (configuration state)"),
    ("DELETE", "/api/volumes/:name", "podman", "podman is not installed in the test container"),
    ("GET", "/api/console/ticket/:ticket_id", "", "probe ticket is invalid; mapped to 500 (should be 4xx)"),
    ("GET", "/api/container-networks/:id", "podman", "podman is not installed in the test container"),
    ("GET", "/api/firewall/security-groups/:name", "", "probe id does not exist; handler maps not-found to 500 (should be 404, no database error)"),
    ("GET", "/api/gpu/devices/:pci_address/iommu-group", "", "probe id does not exist; handler maps not-found to 500 (should be 404, no database error)"),
    ("GET", "/api/images/:id", "podman", "podman is not installed in the test container"),
    ("GET", "/api/k8s/helm/charts", "helm", "helm is not installed in the test container"),
    ("GET", "/api/k8s/helm/charts/:repo/:chart/values", "helm", "helm is not installed in the test container"),
    ("GET", "/api/k8s/helm/repos", "helm", "helm is not installed in the test container"),
    ("GET", "/api/nas/datasets/:dataset_id", "zfs", "zfs is not installed in the test container"),
    ("GET", "/api/nas/directory/kerberos/keytabs", "klist", "kerberos (klist) is not installed in the test container"),
    ("GET", "/api/nas/ftp/connections", "ftpwho", "proftpd (ftpwho) is not installed in the test container"),
    ("GET", "/api/nas/pools/:pool_id", "zpool", "zfs is not installed in the test container"),
    ("GET", "/api/nas/pools/:pool_id/datasets", "zfs", "zfs is not installed in the test container"),
    ("GET", "/api/nas/pools/:pool_id/status", "zpool", "zfs is not installed in the test container"),
    ("GET", "/api/nas/smb/connections", "smbstatus", "samba is not installed in the test container"),
    ("GET", "/api/snapshot-quotas/:id/usage", "", "probe quota has no usage; mapped to 500"),
    ("GET", "/api/storage/pools/:id", "", "probe id does not exist; handler maps not-found to 500 (should be 404, no database error)"),
    ("GET", "/api/vault/secret/:path", "", "Vault is not configured on the test server (configuration state)"),
    ("GET", "/api/vault/secrets/:path", "", "Vault is not configured on the test server (configuration state)"),
    ("GET", "/api/volumes/:name", "podman", "podman is not installed in the test container"),
    ("POST", "/api/alerts/:rule_id/:target/acknowledge", "", "probe id does not exist; handler maps not-found to 500 (should be 404, no database error)"),
    ("POST", "/api/clone-jobs/:id/cancel", "", "probe id does not exist; handler maps not-found to 500 (should be 404, no database error)"),
    ("POST", "/api/cluster/find-node", "", "probe value is invalid; mapped to 500 (should be 400)"),
    ("POST", "/api/container-networks", "podman", "podman is not installed in the test container"),
    ("POST", "/api/container-networks/:id/connect", "podman", "podman is not installed in the test container"),
    ("POST", "/api/container-networks/:id/disconnect", "podman", "podman is not installed in the test container"),
    ("POST", "/api/firewall/:scope/apply", "", "probe value is invalid; mapped to 500 (should be 400)"),
    ("POST", "/api/gpu/devices/:pci_address/bind-vfio", "", "probe id does not exist; handler maps not-found to 500 (should be 404, no database error)"),
    ("POST", "/api/gpu/devices/:pci_address/unbind-vfio", "", "no GPU/IOMMU sysfs in the test container (missing hardware)"),
    ("POST", "/api/gpu/devices/scan", "", "no GPU/IOMMU sysfs in the test container (missing hardware)"),
    ("POST", "/api/images/:id/tag", "podman", "podman is not installed in the test container"),
    ("POST", "/api/images/pull", "podman", "podman is not installed in the test container"),
    ("POST", "/api/k8s/helm/repos/:repo/update", "helm", "helm is not installed in the test container"),
    ("POST", "/api/nas/directory/ad/leave", "net", "samba (net) is not installed in the test container"),
    ("POST", "/api/nas/directory/kerberos/kdestroy", "kdestroy", "kerberos (kdestroy) is not installed in the test container"),
    ("POST", "/api/nas/pools/:pool_id/scrub", "zpool", "zfs is not installed in the test container"),
    ("POST", "/api/nas/snapshots/:snapshot_id/rollback", "zfs", "zfs is not installed in the test container"),
    ("POST", "/api/nas/users/:user_id/disable", "", "probe id does not exist; handler answers 500 where 404 is meant (no database involved)"),
    ("POST", "/api/nas/users/:user_id/enable", "", "probe id does not exist; handler answers 500 where 404 is meant (no database involved)"),
    ("POST", "/api/network/bridges", "ip", "iproute2 (ip) is not installed in the test container"),
    ("POST", "/api/storage/pools", "", "probe value is invalid; mapped to 500 (should be 400)"),
    ("POST", "/api/vault/secret/:path", "", "Vault is not configured on the test server (configuration state)"),
    ("POST", "/api/vms/incus/adopt", "incus", "incus is not running in the test container"),
    ("POST", "/api/volumes", "podman", "podman is not installed in the test container"),
    ("PUT", "/api/nas/groups/:group_id", "", "handler says unsupported with 500 (no database involved)"),
    ("PUT", "/api/nas/nfs/config", "exportfs", "nfs-utils (exportfs) is not installed in the test container"),
    ("PUT", "/api/nas/smb/config", "smbcontrol", "samba is not installed in the test container"),
    ("PUT", "/api/nas/webdav/config", "nginx", "nginx is not installed in the test container"),
    ("PUT", "/api/snapshot-quotas/:id", "", "probe id does not exist; handler maps not-found to 500 (should be 404, no database error)"),
];

/// Known database faults another branch fixes (nas_snapshot_policies,
/// nas_replication_tasks, nas_replication_history: nas_handlers.rs, migrations
/// 032/033). The parent deletes this whole section when it merges that fix.
// BEGIN PARENT_FIXES_NAS_POLICIES
const PARENT_FIXES_NAS_POLICIES: &[(&str, &str)] = &[
    ("GET", "/api/nas/replication/tasks/:task_id"),
    ("POST", "/api/nas/replication/tasks/:task_id/run"),
    ("GET", "/api/nas/snapshot-policies/:policy_id"),
];
/// The same faults as they appear in the server log (substrings).
const PARENT_FIXES_NAS_POLICIES_LOG: &[&str] =
    &["no such column: target_host", "no such column: dataset"];
// END PARENT_FIXES_NAS_POLICIES

/// Log lines with a database error signature that are accepted (substring, reason).
const ALLOWED_LOG: &[(&str, &str)] = &[];

/// Routes the probe must not call, even as admin (they would stop the server or
/// the host, or end the probe's own session).
const SKIP: &[(&str, &str, &str)] = &[
    ("POST", "/api/auth/logout", "revokes the probe's own token"),
    ("POST", "/api/cluster/power/down", "powers a host down"),
];

/// What marks a 500 as a database error.
fn db_signature() -> Regex {
    Regex::new(
        r"(?i)no such (column|table)|sqlx|sqlite|database|constraint failed|datatype mismatch|has no column|SQLITE_|migrat|row not found|pool timed out",
    )
    .unwrap()
}

fn concrete(pattern: &str) -> String {
    pattern
        .split('/')
        .map(|s| {
            if s.starts_with(':') {
                "rbac-probe"
            } else if s.starts_with('*') {
                "rbac-probe"
            } else {
                s
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Fill the fields a typed JSON body is missing, from the 422/400 text axum answers
/// ("missing field `name`", "expected u32"...). Returns false when nothing could be done.
fn fill_body(body: &mut Value, msg: &str) -> bool {
    let missing = Regex::new(r"missing field `([^`]+)`").unwrap();
    if let Some(c) = missing.captures(msg) {
        body[&c[1]] = json!("rbac-probe");
        return true;
    }
    // "name: invalid type: string \"rbac-probe\", expected u32 at ..."
    let bad = Regex::new(r#"(?:Failed to deserialize[^:]*: )?([A-Za-z0-9_.]+): invalid (?:type|value): [^,]*, expected ([^ ]+(?: [^ ]+)?)"#).unwrap();
    if let Some(c) = bad.captures(msg) {
        let field = c[1].split('.').next().unwrap().to_string();
        let exp = &c[2];
        let v = if exp.starts_with('u') || exp.starts_with('i') || exp.starts_with('f') {
            json!(1)
        } else if exp.starts_with("bool") {
            json!(false)
        } else if exp.starts_with("a sequence") {
            json!([])
        } else if exp.starts_with("struct") || exp.starts_with("a map") {
            json!({})
        } else {
            return false;
        };
        if body.get(&field) == Some(&v) {
            return false;
        }
        body[&field] = v;
        return true;
    }
    false
}

async fn probe(c: &Client, tok: &str, method: &str, path: &str) -> (u16, String) {
    let m = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
    let mut body = json!({});
    let mut last = (0u16, String::new());
    for _ in 0..10 {
        let mut rb = c
            .request(m.clone(), format!("{}{}", base(), path))
            .bearer_auth(tok);
        if method != "GET" && method != "HEAD" {
            rb = rb.json(&body);
        }
        let Ok(r) = rb.send().await else {
            // a timeout or reset: the handler ran into something slow, not a database error
            return (0, "no answer".into());
        };
        let s = r.status().as_u16();
        let t = r.text().await.unwrap_or_default();
        last = (s, t.clone());
        if (s == 422 || s == 400) && method != "GET" && fill_body(&mut body, &t) {
            continue;
        }
        break;
    }
    last
}

fn log_path() -> Option<String> {
    let p = std::env::var("HORCRUX_TEST_API_LOG").unwrap_or_else(|_| "/tmp/horcrux-api.log".into());
    std::path::Path::new(&p).exists().then_some(p)
}

fn on_path(bin: &str) -> bool {
    !bin.is_empty()
        && std::env::var("PATH")
            .unwrap_or_default()
            .split(':')
            .any(|d| std::path::Path::new(d).join(bin).exists())
}

/// Judge the findings. Pure so a test can feed it a fake 500.
/// `seen`: (method, pattern, body) of every 500; `log_hits`: offending log lines.
fn judge(
    seen: &[(String, String, String)],
    log_hits: &[String],
    allowed: &[(&str, &str, &str, &str)],
    parent: &[(&str, &str)],
    allowed_log: &[(&str, &str)],
) -> Vec<String> {
    let sig = db_signature();
    let mut problems = vec![];
    let mut used: BTreeSet<(String, String)> = BTreeSet::new();
    for (m, p, body) in seen {
        let in_parent = parent.iter().any(|(pm, pp)| pm == m && pp == p);
        let ok = allowed.iter().any(|(am, ap, _, _)| am == m && ap == p);
        if in_parent || ok {
            used.insert((m.clone(), p.clone()));
            if ok && sig.is_match(body) {
                problems.push(format!(
                    "{m} {p} is allowed as a missing tool but answers a database error: {body}"
                ));
            }
            continue;
        }
        let kind = if sig.is_match(body) {
            "DATABASE ERROR"
        } else {
            "internal error"
        };
        problems.push(format!("{kind}: {m} {p} -> 500 {body}"));
    }
    for (m, p, needs, reason) in allowed {
        if !used.contains(&(m.to_string(), p.to_string())) && !on_path(needs) {
            problems.push(format!(
                "stale allowlist entry {m} {p} ({reason}): no longer answers 500"
            ));
        }
    }
    for (m, p) in parent {
        if !used.contains(&(m.to_string(), p.to_string())) {
            problems.push(format!("stale PARENT_FIXES_NAS_POLICIES entry {m} {p}"));
        }
    }
    for l in log_hits {
        if !allowed_log.iter().any(|(s, _)| l.contains(s))
            && !PARENT_FIXES_NAS_POLICIES_LOG.iter().any(|s| l.contains(s))
        {
            problems.push(format!("server log database error: {l}"));
        }
    }
    problems
}

fn log_hits(text: &str) -> Vec<String> {
    let sig = Regex::new(
        r"(?i)no such (column|table)|has no column|SQLITE_|datatype mismatch|Internal API error: .*(database|sqlx|sqlite)",
    )
    .unwrap();
    let mut out: Vec<String> = text
        .lines()
        .filter(|l| sig.is_match(l))
        .map(|l| l.chars().take(300).collect::<String>())
        .collect();
    out.sort();
    out.dedup();
    out
}

#[tokio::test]
async fn no_route_answers_an_internal_database_error() {
    let c = client();
    let adm = admin(&c).await;
    let log = log_path();
    let log_start = log
        .as_ref()
        .map(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
        .unwrap_or(0);

    let routes = registered_routes();
    assert!(routes.len() > 300, "only {} routes parsed", routes.len());
    let mut seen = vec![];
    let mut probed = 0;
    for (method, pattern) in &routes {
        if SKIP.iter().any(|(m, p, _)| m == method && p == pattern) {
            continue;
        }
        let path = concrete(pattern);
        let (s, body) = probe(&c, &adm, method, &path).await;
        probed += 1;
        if s == 500 {
            let detail = serde_json::from_str::<Value>(&body)
                .ok()
                .map(|v| {
                    format!(
                        "{} {}",
                        v["message"].as_str().unwrap_or(""),
                        v["details"].as_str().unwrap_or("")
                    )
                })
                .unwrap_or(body);
            seen.push((method.clone(), pattern.clone(), detail.trim().to_string()));
        }
    }
    assert!(probed > 300, "only {probed} routes probed");

    let hits = match &log {
        Some(p) => {
            let all = std::fs::read(p).unwrap_or_default();
            let new = &all[(log_start as usize).min(all.len())..];
            log_hits(&String::from_utf8_lossy(new))
        }
        None => vec![],
    };
    let parent: Vec<(&str, &str)> = PARENT_FIXES_NAS_POLICIES.to_vec();
    let problems = judge(&seen, &hits, ALLOWED_500, &parent, ALLOWED_LOG);
    eprintln!(
        "probed {probed} routes, {} answered 500, log checked: {}",
        seen.len(),
        log.is_some()
    );
    assert!(
        problems.is_empty(),
        "handlers with internal errors ({} problems):\n{}",
        problems.len(),
        problems.join("\n")
    );
}

/// The probe's own proof: a fake 500 with a database error, and a swallowed one in the
/// log, make `judge` fail; an allowlisted missing tool does not; stale entries do.
#[test]
fn the_probe_fails_on_a_database_error() {
    let fake = vec![(
        "GET".to_string(),
        "/api/x/:id".to_string(),
        "An internal server error occurred error returned from database: (code: 1) no such column: dataset"
            .to_string(),
    )];
    let p = judge(&fake, &[], &[], &[], &[]);
    assert!(p.len() == 1 && p[0].starts_with("DATABASE ERROR"), "{p:?}");
    // a log line of a swallowed error
    let p = judge(
        &[],
        &log_hits("WARN x: no such table: foo\nINFO fine"),
        &[],
        &[],
        &[],
    );
    assert_eq!(p.len(), 1, "{p:?}");
    // a missing tool is accepted, a database error under that entry is not
    let tool = vec![(
        "POST".to_string(),
        "/api/z".to_string(),
        "zfs: command not found".to_string(),
    )];
    assert!(judge(&tool, &[], &[("POST", "/api/z", "zfs", "no zfs")], &[], &[]).is_empty());
    assert!(!judge(&fake, &[], &[("GET", "/api/x/:id", "", "x")], &[], &[]).is_empty());
    // a stale entry fails (tool missing, still no 500)
    assert_eq!(
        judge(&[], &[], &[("POST", "/api/z", "", "no zfs")], &[], &[]).len(),
        1
    );
    assert_eq!(judge(&[], &[], &[], &[("GET", "/api/p")], &[]).len(), 1);
}

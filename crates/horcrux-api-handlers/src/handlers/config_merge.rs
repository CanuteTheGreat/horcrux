//! Configuration merge on update: the shipped default of `/etc/horcrux/config.toml`
//! (`/usr/share/horcrux/defaults/config.toml`) is merged three-way into the live
//! file instead of replacing it (see `horcrux-config-merge`, docs/UPDATING.md).
//!
//! * `horcrux-api config-merge [--dry-run|--revert|--status] [--json] [--quiet]`
//!   (`horcrux config merge` runs it); the package's `pkg_postinst`, the web
//!   update tasks and `horcrux-autoupdate` call it after every update.
//! * `GET  /api/system/config-merge`         last merge report (+ diff) of every managed file
//! * `POST /api/system/config-merge/revert`  restore the backup the last merge took
//!   (RBAC maps every `/api/system/*`: reading = Sys.Audit, reverting = Sys.Modify)
//!
//! `HORCRUX_SYSROOT` (tests, the CI proof) moves every path under a scratch root.
use crate::AppState;
use axum::{routing::get, routing::post, Json, Router};
use chrono::Utc;
use horcrux_config_merge::{self as cm, Mode, Outcome, Spec, Status};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/system/config-merge", get(status))
        .route("/api/system/config-merge/revert", post(revert_route))
}

/// The managed files (name under /etc/horcrux): only files that ship a default.
const MANAGED: &[&str] = &["config.toml"];

fn root() -> PathBuf {
    std::env::var_os("HORCRUX_SYSROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn at(root: &Path, p: &str) -> PathBuf {
    root.join(p.trim_start_matches('/'))
}

pub fn version() -> String {
    std::env::var("PVR")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

pub fn specs_in(root: &Path) -> Vec<Spec> {
    MANAGED
        .iter()
        .map(|f| Spec {
            product: "horcrux".into(),
            live: at(root, &format!("/etc/horcrux/{f}")),
            shipped: at(root, &format!("/usr/share/horcrux/defaults/{f}")),
            base_dir: at(root, "/var/lib/horcrux/config-base"),
            state_dir: at(root, "/var/lib/horcrux/config-merge"),
            legacy_base: None,
            version: version(),
        })
        .collect()
}

/// Schema check of a merged `config.toml`: it must load as a `HorcruxConfig`
/// (a file the daemon could not load before may stay as unloadable as it was:
/// the merge must not be the thing that breaks a working file).
pub fn validator(original: &str) -> impl Fn(&str) -> Result<(), String> {
    let was_ok = toml::from_str::<horcrux_core::config::HorcruxConfig>(original).is_ok();
    move |text: &str| match toml::from_str::<horcrux_core::config::HorcruxConfig>(text) {
        Ok(_) => Ok(()),
        Err(e) if !was_ok => {
            let _ = e;
            Ok(())
        }
        Err(e) => Err(format!("not a valid Horcrux configuration: {e}")),
    }
}

/// Merge every managed file; `Err` text only for I/O failures.
pub fn run_all(root: &Path, mode: Mode) -> Vec<(String, Result<Outcome, String>)> {
    specs_in(root)
        .into_iter()
        .map(|mut s| {
            let name = s.live.display().to_string();
            // first run on a system that predates the mechanism: nothing was ever shipped
            // before, so this default is the base (nothing is added or commented out)
            if !s.base_dir.join(s.live.file_name().unwrap()).exists() {
                if mode == Mode::Apply {
                    let _ = cm::snapshot_base(&s);
                } else {
                    s.legacy_base = std::fs::read_to_string(&s.shipped).ok();
                }
            }
            let original = std::fs::read_to_string(&s.live).unwrap_or_default();
            let v = validator(&original);
            (
                name,
                cm::run(&s, mode, &v, Utc::now()).map_err(|e| e.to_string()),
            )
        })
        .collect()
}

pub fn revert_all(root: &Path) -> Vec<(String, Result<Outcome, String>)> {
    specs_in(root)
        .into_iter()
        .map(|s| {
            let name = s.live.display().to_string();
            // validate the backup the way the daemon would load it
            let v = validator("");
            (
                name,
                cm::revert(&s, &v, Utc::now()).map_err(|e| e.to_string()),
            )
        })
        .collect()
}

fn outcome_json(o: &Outcome) -> Value {
    let mut v = serde_json::to_value(o).unwrap_or(Value::Null);
    v["summary"] = json!(o.report.summary());
    v
}

fn print_outcome(o: &Outcome, quiet: bool) {
    println!("{}", o.message);
    if quiet {
        return;
    }
    let r = &o.report;
    for k in &r.added {
        println!("  added      {k}");
    }
    for u in &r.updated {
        println!(
            "  updated    {}: {} -> {} (was still the old default)",
            u.key, u.from, u.to
        );
    }
    for k in &r.kept {
        println!("  kept       {k}");
    }
    for c in &r.conflicts {
        println!(
            "  CONFLICT   {}: yours {} kept, new default {} (old default {})",
            c.key, c.ours, c.theirs, c.base
        );
    }
    for x in &r.removed {
        println!(
            "  commented  {} = {}{}",
            x.key,
            x.value,
            if x.user_modified {
                " (your value, no longer read)"
            } else {
                ""
            }
        );
    }
    if let Some(b) = &o.backup {
        println!("  backup     {b}");
    }
    if !o.diff.is_empty() && matches!(o.status, Status::DryRun) {
        print!("{}", o.diff);
    }
}

/// `horcrux-api config-merge ...`: exit 0 ok, 1 a merge was rejected / failed, 2 usage.
pub fn cli_main(args: &[String]) -> i32 {
    let (mut dry, mut rev, mut stat, mut json_out, mut quiet) = (false, false, false, false, false);
    for a in args {
        match a.as_str() {
            "--dry-run" | "-n" => dry = true,
            "--revert" => rev = true,
            "--status" => stat = true,
            "--json" => json_out = true,
            "--quiet" | "-q" => quiet = true,
            "-h" | "--help" => {
                println!("usage: horcrux config merge [--dry-run] [--revert] [--status] [--json] [--quiet]\n  merge the shipped default config into /etc/horcrux (three-way, keeps your values, backs up first)");
                return 0;
            }
            other => {
                eprintln!("config merge: unknown argument {other:?} (see --help)");
                return 2;
            }
        }
    }
    let root = root();
    let results = if stat {
        specs_in(&root)
            .iter()
            .map(|s| {
                (
                    s.live.display().to_string(),
                    cm::last_outcome(s)
                        .ok_or_else(|| "no merge has run on this system yet".to_string()),
                )
            })
            .collect()
    } else if rev {
        revert_all(&root)
    } else {
        run_all(&root, if dry { Mode::DryRun } else { Mode::Apply })
    };
    let mut code = 0;
    let mut js = vec![];
    for (name, r) in &results {
        match r {
            Ok(o) => {
                if matches!(o.status, Status::Rejected) {
                    code = 1;
                }
                if json_out {
                    js.push(outcome_json(o));
                } else {
                    print_outcome(o, quiet);
                }
            }
            Err(e) => {
                // a missing report for --status is information, not a failure
                if !stat {
                    code = 1;
                }
                if json_out {
                    js.push(json!({"file": name, "error": e}));
                } else {
                    eprintln!("{name}: {e}");
                }
            }
        }
    }
    if json_out {
        println!("{}", serde_json::to_string_pretty(&js).unwrap_or_default());
    }
    code
}

/// Shell snippet run after an `emerge` task: merge, never fail the task.
pub const AFTER_EMERGE: &str = "horcrux-api config-merge --quiet || echo 'horcrux: config merge did not complete (see: horcrux config merge --status)'";

async fn status() -> Json<Value> {
    let root = root();
    let files: Vec<Value> = specs_in(&root)
        .iter()
        .map(|s| {
            let last = cm::last_outcome(s).map(|o| outcome_json(&o));
            json!({
                "file": s.live.display().to_string(),
                "last": last,
                "pending_cfg": s.cfg_files().iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            })
        })
        .collect();
    Json(json!({ "files": files }))
}

async fn revert_route() -> Result<Json<Value>, crate::error::ApiError> {
    let root = root();
    let res = tokio::task::spawn_blocking(move || revert_all(&root))
        .await
        .map_err(|e| crate::error::ApiError::Internal(e.to_string()))?;
    let mut out = vec![];
    for (name, r) in res {
        match r {
            Ok(o) => out.push(outcome_json(&o)),
            Err(e) => {
                return Err(crate::error::ApiError::ValidationError(format!(
                    "{name}: {e}"
                )))
            }
        }
    }
    Ok(Json(json!({ "files": out })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn put(p: &Path, s: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }

    const OLD: &str = include_str!("../../../../horcrux-api/config.example.toml");

    #[test]
    fn the_shipped_default_is_a_valid_horcrux_config() {
        toml::from_str::<horcrux_core::config::HorcruxConfig>(OLD).unwrap();
    }

    #[test]
    fn merge_adds_new_default_keeps_settings_and_resolves_cfg() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        let user = OLD.replace("port = 443", "port = 8443").replace(
            "file_logging_enabled = true",
            "file_logging_enabled = false",
        );
        let new = OLD.replace(
            "[logging]",
            "[logging]\n# new in this version\naccess_style = \"short\"",
        );
        put(&at(r, "/etc/horcrux/config.toml"), &user);
        put(&at(r, "/usr/share/horcrux/defaults/config.toml"), &new);
        put(&at(r, "/var/lib/horcrux/config-base/config.toml"), OLD);
        put(&at(r, "/etc/horcrux/._cfg0000_config.toml"), &new);

        let dry = run_all(r, Mode::DryRun).remove(0).1.unwrap();
        assert!(
            dry.report
                .added
                .contains(&"logging.access_style".to_string()),
            "{:?}",
            dry.report
        );
        assert_eq!(
            fs::read_to_string(at(r, "/etc/horcrux/config.toml")).unwrap(),
            user
        );

        let o = run_all(r, Mode::Apply).remove(0).1.unwrap();
        assert!(matches!(o.status, Status::Merged), "{}", o.message);
        let live = fs::read_to_string(at(r, "/etc/horcrux/config.toml")).unwrap();
        assert!(
            live.contains("port = 8443")
                && live.contains("file_logging_enabled = false")
                && live.contains("access_style")
        );
        assert!(!at(r, "/etc/horcrux/._cfg0000_config.toml").exists());
        let cfg: horcrux_core::config::HorcruxConfig = toml::from_str(&live).unwrap();
        assert_eq!(cfg.server.port, 8443);
        // revert restores the exact previous file
        let rv = revert_all(r).remove(0).1.unwrap();
        assert!(matches!(rv.status, Status::Reverted));
        assert_eq!(
            fs::read_to_string(at(r, "/etc/horcrux/config.toml")).unwrap(),
            user
        );
    }

    #[test]
    fn first_run_adopts_the_shipped_default_and_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        let user = OLD.replace("port = 443", "port = 8443");
        put(&at(r, "/etc/horcrux/config.toml"), &user);
        put(&at(r, "/usr/share/horcrux/defaults/config.toml"), OLD);
        let o = run_all(r, Mode::Apply).remove(0).1.unwrap();
        assert!(matches!(o.status, Status::UpToDate), "{}", o.message);
        assert_eq!(
            fs::read_to_string(at(r, "/etc/horcrux/config.toml")).unwrap(),
            user
        );
        assert!(at(r, "/var/lib/horcrux/config-base/config.toml").exists());
    }

    #[test]
    fn an_invalid_result_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        // a new default whose key has the wrong type for HorcruxConfig
        let bad = OLD.replace("max_connections = 10", "max_connections = \"many\"");
        put(&at(r, "/etc/horcrux/config.toml"), OLD);
        put(&at(r, "/usr/share/horcrux/defaults/config.toml"), &bad);
        put(&at(r, "/var/lib/horcrux/config-base/config.toml"), OLD);
        let o = run_all(r, Mode::Apply).remove(0).1.unwrap();
        // untouched default moved to the bad value -> rejected
        assert!(matches!(o.status, Status::Rejected), "{}", o.message);
        assert_eq!(
            fs::read_to_string(at(r, "/etc/horcrux/config.toml")).unwrap(),
            OLD
        );
    }

    #[test]
    fn missing_live_file_is_skipped() {
        let d = tempfile::tempdir().unwrap();
        put(
            &at(d.path(), "/usr/share/horcrux/defaults/config.toml"),
            OLD,
        );
        let o = run_all(d.path(), Mode::Apply).remove(0).1.unwrap();
        assert!(matches!(o.status, Status::Skipped));
    }

    #[tokio::test]
    async fn status_route_reports_the_last_merge() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        put(&at(r, "/etc/horcrux/config.toml"), OLD);
        put(
            &at(r, "/usr/share/horcrux/defaults/config.toml"),
            &OLD.replace("[logging]", "[logging]\nnewkey = 1"),
        );
        put(&at(r, "/var/lib/horcrux/config-base/config.toml"), OLD);
        run_all(r, Mode::Apply);
        // the routes read through root(); exercise the data path directly
        let s = &specs_in(r)[0];
        let last = cm::last_outcome(s).unwrap();
        assert_eq!(
            outcome_json(&last)["summary"],
            "1 keys added, 0 kept, 0 conflicts"
        );
    }
}

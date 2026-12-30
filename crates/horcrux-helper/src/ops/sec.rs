//! Host security and system tool operations: the detection engine's nftables block set, Linux audit rules, boot environments, role
//! migration, S.M.A.R.T. and the update policy engine. Every verb is an enum with a fixed argument layout; the daemon picks the tool
//! and the paths, and no request carries a shell string, an option or a secret.
use super::{net, own, Ctx, OpError, OpResult};
use crate::proto::{
    AbsPath, AuditKind, AuditQueryVerb, AuditRuleSet, AuditRulesFile, BlockChange, BootEnvVerb,
    HostVerb, IntegrityParams, IntegrityVerb, NftTable, RoleMigrateVerb, SmartVerb,
    UpdateEngineVerb, UpdateSetting,
};
use std::io::Read;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn need(ctx: &Ctx, on: bool, what: &str) -> Result<(), OpError> {
    if ctx.enforce && !on {
        return Err(OpError::refused(format!(
            "{what} is off in the helper policy"
        )));
    }
    Ok(())
}

/// What a tool said when it failed: its stderr, or its stdout (`auditctl` and `horcrux-be` print errors there).
fn said(raw: &own::Raw) -> String {
    let t = if raw.stderr.trim().is_empty() {
        raw.stdout.trim()
    } else {
        raw.stderr.trim()
    };
    t.chars().take(2000).collect()
}

/// A root API that calls the operations itself keeps handing its own `HX_*` and `HORCRUX_*` settings (a scratch root of a test, a
/// data directory) to the tools it started before. The daemon never does: its tools get nothing but what the operation sets.
fn inherited(ctx: &Ctx) -> Vec<(String, String)> {
    if ctx.enforce {
        return vec![];
    }
    std::env::vars()
        .filter(|(k, _)| k.starts_with("HX_") || k.starts_with("HORCRUX_"))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// nftables block set of the detection engine
// ---------------------------------------------------------------------------------------------

pub fn sec_block(ctx: &Ctx, table: &NftTable, change: &BlockChange) -> OpResult {
    change
        .check()
        .map_err(|e| OpError::refused(e.to_string()))?;
    if !net::table_allowed(ctx, table.as_str()) {
        return Err(OpError::refused(format!(
            "nftables table {} is not one the policy lets Horcrux change",
            table.as_str()
        )));
    }
    net::nft_feed(ctx, &change.script(table.as_str()), false)
}

// ---------------------------------------------------------------------------------------------
// Linux audit
// ---------------------------------------------------------------------------------------------

pub fn audit_query(ctx: &Ctx, verb: AuditQueryVerb) -> OpResult {
    let arg = match verb {
        AuditQueryVerb::Status => "-s",
        AuditQueryVerb::List => "-l",
    };
    let raw = own::run_raw(&own::san_tool(ctx, "auditctl"), &[arg], 20)?;
    if !raw.ok {
        return Err(OpError::failed(format!("auditctl {arg}: {}", said(&raw))));
    }
    Ok(serde_json::json!({"stdout": raw.stdout}))
}

pub fn audit_delete(ctx: &Ctx, kind: AuditKind) -> OpResult {
    need(ctx, ctx.policy.audit, "audit")?;
    let key = format!("hx-{}", kind.as_str());
    let raw = own::run_raw(&own::san_tool(ctx, "auditctl"), &["-D", "-k", &key], 20)?;
    if !raw.ok {
        return Err(OpError::failed(format!(
            "auditctl -D -k {key}: {}",
            said(&raw)
        )));
    }
    Ok(serde_json::json!({}))
}

/// The tree the drop-in file is below: `/`; a root API that calls the operation itself may name a scratch root (tests).
fn tree(ctx: &Ctx) -> PathBuf {
    if !ctx.enforce {
        if let Some(r) = std::env::var_os("HORCRUX_SYSROOT").filter(|r| !r.is_empty()) {
            return PathBuf::from(r);
        }
    }
    ctx.store.root.clone()
}

fn drop_in(ctx: &Ctx, file: &AuditRulesFile) -> PathBuf {
    tree(ctx).join(file.as_str().trim_start_matches('/'))
}

pub fn audit_remove_file(ctx: &Ctx, file: &AuditRulesFile) -> OpResult {
    need(ctx, ctx.policy.audit, "audit")?;
    match std::fs::remove_file(drop_in(ctx, file)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(OpError::failed(format!("{}: {e}", file.as_str()))),
    }
    Ok(serde_json::json!({}))
}

/// Write `text` as `path` (root-owned, mode 0644 like the other drop-ins of `rules.d`, replaced atomically).
fn write_file(path: &Path, text: &str, mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp-horcrux");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

pub fn audit_load(ctx: &Ctx, rules: &AuditRuleSet, file: &AuditRulesFile) -> OpResult {
    need(ctx, ctx.policy.audit, "audit")?;
    rules.check().map_err(|e| OpError::refused(e.to_string()))?;
    // the drop-in `augenrules` merges at boot, written by root; what is loaded now is a file of the helper's own in a root-only directory
    let persist = drop_in(ctx, file);
    write_file(&persist, &rules.render_file(), 0o644)
        .map_err(|e| OpError::failed(format!("{}: {e}", file.as_str())))?;
    let dir = ctx.store.root.join("run/horcrux-audit");
    let loaded = (|| {
        std::fs::create_dir_all(&dir)
            .map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?;
        let tmp = dir.join("horcrux.rules");
        write_file(&tmp, &rules.render(), 0o600)
            .map_err(|e| OpError::failed(format!("{}: {e}", tmp.display())))?;
        let path = tmp.to_string_lossy().into_owned();
        let raw = own::run_raw(&own::san_tool(ctx, "auditctl"), &["-R", &path], 60);
        let _ = std::fs::remove_file(&tmp);
        let raw = raw?;
        if !raw.ok {
            return Err(OpError::failed(format!("auditctl -R: {}", said(&raw))));
        }
        Ok(serde_json::json!({"stdout": raw.stdout}))
    })();
    if loaded.is_err() {
        // leave nothing half-loaded behind
        let _ = std::fs::remove_file(&persist);
    }
    loaded
}

// ---------------------------------------------------------------------------------------------
// Audit event collection and file integrity (AIDE): memory-hungry reads of the whole host, in the probe cgroup
// ---------------------------------------------------------------------------------------------

/// Run a tool to its end inside the probe class cgroup (admitted only when the host has the memory), at idle IO priority, with a
/// deadline: (exit code, stdout, stderr).
fn run_probe(tool: &[String], args: &[&str], secs: u64) -> Result<(i32, String, String), OpError> {
    use horcrux_common::helper_guard::{admit, Class};
    let grant = admit(Class::Probe, 0).map_err(|e| OpError::failed(format!("not run: {e}")))?;
    let mut cmd = Command::new(&tool[0]);
    cmd.args(&tool[1..])
        .args(args)
        .env_clear()
        .env("PATH", own::tool_path())
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    grant.apply(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| OpError::failed(format!("{}: {e}", tool[0])))?;
    let mut so = child.stdout.take().expect("piped");
    let mut se = child.stderr.take().expect("piped");
    // an AIDE report is large: no cut here, the API reads all of it (bounded by the reply size below)
    let t1 = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.by_ref().take(64 << 20).read_to_end(&mut b);
        b
    });
    let t2 = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.by_ref().take(1 << 20).read_to_end(&mut b);
        b
    });
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if std::time::Instant::now() < end => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(OpError::failed(format!(
                    "{} took longer than {secs} s and was stopped",
                    tool[0]
                )));
            }
            Err(e) => return Err(OpError::failed(format!("{}: {e}", tool[0]))),
        }
    };
    let (out, err) = (t1.join().unwrap_or_default(), t2.join().unwrap_or_default());
    if grant.hit_limit() {
        return Err(OpError::failed(format!(
            "memory limit reached: {} needed more than {} MB and was stopped",
            tool[0], grant.limit_mb
        )));
    }
    Ok((
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    ))
}

/// A reply frame holds 64 KiB; an audit log or an AIDE report is far larger. The helper leaves it as a world-readable file below
/// `run/horcrux-helper-out` (a root-owned directory; the API only reads) and names the file in its answer.
fn publish(ctx: &Ctx, name: &str, text: &str) -> Result<String, OpError> {
    let dir = ctx.store.root.join("run/horcrux-helper-out");
    std::fs::create_dir_all(&dir)
        .map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?;
    let file = dir.join(name);
    write_file(&file, text, 0o644)
        .map_err(|e| OpError::failed(format!("{}: {e}", file.display())))?;
    Ok(file.to_string_lossy().into_owned())
}

fn cut_text(s: &str) -> String {
    let mut c = s.len().min(own::MAX_OUT / 2);
    while !s.is_char_boundary(c) {
        c -= 1;
    }
    s[..c].to_string()
}

pub fn audit_search(ctx: &Ctx, reset: bool) -> OpResult {
    let dir = ctx.store.root.join("var/lib/horcrux-helper/audit");
    std::fs::create_dir_all(&dir)
        .map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?;
    let cp = dir.join("ausearch.checkpoint");
    if reset {
        let _ = std::fs::remove_file(&cp);
    }
    let cp_s = cp.to_string_lossy().into_owned();
    let tool = own::san_tool(ctx, "ausearch");
    let args = [
        "--checkpoint",
        &cp_s,
        "--start",
        "checkpoint",
        "--format",
        "raw",
    ];
    let (mut code, mut out, mut err) = run_probe(&tool, &args, 300)?;
    // 10-12: the checkpoint no longer matches the logs (rotated): start over; the caller's watermark keeps seen events out
    if (10..=12).contains(&code) {
        let _ = std::fs::remove_file(&cp);
        (code, out, err) = run_probe(&tool, &args, 300)?;
    }
    let file = publish(ctx, "ausearch.raw", &out)?;
    Ok(serde_json::json!({"code": code, "file": file, "stderr": cut_text(&err)}))
}

pub fn integrity_run(
    ctx: &Ctx,
    verb: IntegrityVerb,
    params: &IntegrityParams,
    program: Option<&AbsPath>,
) -> OpResult {
    if verb != IntegrityVerb::Version {
        params
            .check()
            .map_err(|e| OpError::refused(e.to_string()))?;
    }
    let tool: Vec<String> = match program.filter(|_| !ctx.enforce) {
        Some(p) => vec![p.as_str().to_owned()],
        None => own::san_tool(ctx, "aide"),
    };
    if verb == IntegrityVerb::Version {
        let (code, out, err) = run_probe(&tool, &["--version"], 20)?;
        return Ok(
            serde_json::json!({"code": code, "stdout": cut_text(&out), "stderr": cut_text(&err)}),
        );
    }
    // the baseline directory: the policy's, made by the helper, belonging to root
    let db = match (&params.db_dir, ctx.enforce) {
        (Some(d), true) if Path::new(d.as_str()) != ctx.policy.integrity_dir => {
            return Err(OpError::refused(
                "the integrity baseline directory is not the one the policy names",
            ))
        }
        (Some(d), _) => PathBuf::from(d.as_str()),
        (None, true) => ctx.policy.integrity_dir.clone(),
        (None, false) => {
            return Err(OpError::refused("a baseline directory is needed"));
        }
    };
    std::fs::create_dir_all(&db).map_err(|e| OpError::failed(format!("{}: {e}", db.display())))?;
    if ctx.enforce {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(&db)
            .map_err(|e| OpError::failed(format!("{}: {e}", db.display())))?;
        if !m.is_dir() || m.uid() != 0 || m.mode() & 0o022 != 0 {
            return Err(OpError::refused(
                "the integrity baseline directory must be a root-owned directory closed to others",
            ));
        }
    }
    let db_s = db.to_string_lossy().into_owned();
    let conf = db.join("aide.conf");
    write_file(&conf, &params.render_conf(&db_s), 0o644)
        .map_err(|e| OpError::failed(format!("{}: {e}", conf.display())))?;
    let flag = match verb {
        IntegrityVerb::Init => "--init",
        IntegrityVerb::Accept => "--update",
        _ => "--check",
    };
    let conf_arg = format!("--config={}", conf.display());
    let (code, out, err) = run_probe(&tool, &[&conf_arg, flag], u64::from(params.timeout_secs))?;
    // 0 = no differences, 1-7 = added/removed/changed bits, 14+ = errors; a baseline moves into place only after a good run
    if matches!(verb, IntegrityVerb::Init | IntegrityVerb::Accept) && (0..14).contains(&code) {
        let new_db = db.join("aide.db.new");
        std::fs::rename(&new_db, db.join("aide.db"))
            .map_err(|e| OpError::failed(format!("{}: {e}", new_db.display())))?;
    }
    let file = publish(ctx, "aide-report.json", &out)?;
    Ok(serde_json::json!({"code": code, "file": file, "stderr": cut_text(&err)}))
}

// ---------------------------------------------------------------------------------------------
// Boot environments
// ---------------------------------------------------------------------------------------------

pub fn boot_env(ctx: &Ctx, verb: &BootEnvVerb) -> OpResult {
    if verb.writes() {
        need(ctx, ctx.policy.boot_environments, "boot_environments")?;
    }
    let argv = verb.argv();
    let args: Vec<&str> = argv.iter().map(String::as_str).collect();
    let raw = own::run_raw(&own::san_tool(ctx, "horcrux-be"), &args, 300)?;
    if !raw.ok {
        return Err(OpError::failed(format!(
            "horcrux-be {}: {}",
            argv.join(" "),
            said(&raw)
        )));
    }
    Ok(serde_json::json!({"stdout": raw.stdout}))
}

// ---------------------------------------------------------------------------------------------
// Fixed host reads and the journal
// ---------------------------------------------------------------------------------------------

pub fn host_admin(ctx: &Ctx, verb: HostVerb) -> OpResult {
    if verb.writes() {
        need(ctx, ctx.policy.log_maintenance, "log_maintenance")?;
    }
    let (tool, args): (Vec<String>, &[&str]) = match verb {
        HostVerb::SshdConfig => (own::san_tool(ctx, "sshd"), &["-T"]),
        HostVerb::NftTables => (ctx.net.nft.clone(), &["list", "tables"]),
        HostVerb::NftRuleset => (ctx.net.nft.clone(), &["list", "ruleset"]),
        HostVerb::JournalRotate => (own::san_tool(ctx, "journalctl"), &["--rotate"]),
        HostVerb::JournalVacuumAll => (own::san_tool(ctx, "journalctl"), &["--vacuum-time=1s"]),
    };
    let raw = own::run_raw(&tool, args, 60)?;
    if !raw.ok {
        return Err(OpError::failed(format!(
            "{} {}: {}",
            tool[0],
            args.join(" "),
            said(&raw)
        )));
    }
    Ok(serde_json::json!({"stdout": raw.stdout}))
}

// ---------------------------------------------------------------------------------------------
// Role migration
// ---------------------------------------------------------------------------------------------

pub fn role_migrate(ctx: &Ctx, verb: &RoleMigrateVerb) -> OpResult {
    need(ctx, ctx.policy.allow_role_migrate, "allow_role_migrate")?;
    verb.check().map_err(|e| OpError::refused(e.to_string()))?;
    let log_path = ctx.store.root.join("var/log/horcrux/migrate.log");
    if let Some(d) = log_path.parent() {
        std::fs::create_dir_all(d).map_err(|e| OpError::failed(format!("{}: {e}", d.display())))?;
    }
    let argv = verb.argv();
    let tool = own::san_tool(ctx, "horcrux");
    // Under systemd the run is a transient unit of its own: a conversion of the host needs all of root's reach, which the sandbox
    // of the helper's unit (read-only /etc and /boot, a bounded capability set) deliberately does not give, and it outlives a
    // restart of the helper. The unit name is fixed, so a second run cannot start while one is active.
    if ctx.store.root.join("run/systemd/system").is_dir() {
        let out = format!("--property=StandardOutput=append:{}", log_path.display());
        let err = format!("--property=StandardError=append:{}", log_path.display());
        let mut args: Vec<&str> = vec![
            "--quiet",
            "--collect",
            "--no-block",
            "--unit=horcrux-role-migrate",
            &out,
            &err,
            "--",
            &tool[0],
        ];
        args.extend(tool[1..].iter().map(String::as_str));
        args.extend(argv.iter().map(String::as_str));
        let raw = own::run_raw(&own::san_tool(ctx, "systemd-run"), &args, 30)?;
        if !raw.ok {
            return Err(OpError::failed(format!(
                "cannot start `horcrux {}`: {}",
                argv.join(" "),
                said(&raw)
            )));
        }
        return Ok(serde_json::json!({"started": true}));
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o640)
        .open(&log_path)
        .map_err(|e| OpError::failed(format!("{}: {e}", log_path.display())))?;
    let mut cmd = Command::new(&tool[0]);
    cmd.args(&tool[1..])
        .args(&argv)
        .env_clear()
        .envs(inherited(ctx))
        .env("PATH", own::tool_path())
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(
            log.try_clone()
                .map_err(|e| OpError::failed(e.to_string()))?,
        )
        .stderr(log);
    use std::os::unix::process::CommandExt;
    // SAFETY: setsid is async-signal-safe and runs in the forked child only: the run outlives the request.
    unsafe {
        cmd.pre_exec(|| {
            nix::unistd::setsid()
                .map(|_| ())
                .map_err(std::io::Error::from)
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| OpError::failed(format!("cannot start `horcrux {}`: {e}", argv.join(" "))))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(serde_json::json!({"started": true}))
}

// ---------------------------------------------------------------------------------------------
// S.M.A.R.T.
// ---------------------------------------------------------------------------------------------

/// A whole disk (`/dev/sda`, `/dev/nvme0n1`): one name below the device directory, known to the kernel as a disk, not a partition,
/// not a loop, RAM or compressed-RAM device.
fn whole_disk(ctx: &Ctx, device: &AbsPath) -> Result<(), OpError> {
    let bad = || OpError::refused("S.M.A.R.T. works on one whole physical disk");
    let name = Path::new(device.as_str())
        .strip_prefix("/dev")
        .ok()
        .and_then(|p| p.to_str())
        .filter(|n| {
            !n.is_empty()
                && !n.contains('/')
                && n.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        })
        .ok_or_else(bad)?;
    if ["loop", "ram", "zram", "dm-", "md", "nbd", "sr"]
        .iter()
        .any(|p| name.starts_with(p))
    {
        return Err(bad());
    }
    let sys = ctx.store.sys_block.join(name);
    if !sys.exists() || sys.join("partition").exists() {
        return Err(bad());
    }
    let node = ctx.store.dev_root.join(name);
    let meta = std::fs::symlink_metadata(&node).map_err(|_| bad())?;
    if !(meta.file_type().is_block_device() || ctx.store.allow_nonblock && meta.is_file()) {
        return Err(bad());
    }
    Ok(())
}

/// Run a tool to its end and report its exit code with both streams (smartctl's code is a bit mask and its JSON is valid with a
/// non-zero code, so the caller reads it).
fn run_code(tool: &[String], args: &[&str], secs: u64) -> Result<serde_json::Value, OpError> {
    let mut child = Command::new(&tool[0])
        .args(&tool[1..])
        .args(args)
        .env_clear()
        .env("PATH", own::tool_path())
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| OpError::failed(format!("{}: {e}", tool[0])))?;
    let mut so = child.stdout.take().expect("piped");
    let mut se = child.stderr.take().expect("piped");
    let read = |r: &mut dyn Read| {
        let mut b = Vec::new();
        let _ = r.take(1 << 20).read_to_end(&mut b);
        b
    };
    let t1 = std::thread::spawn(move || read(&mut so));
    let t2 = std::thread::spawn(move || read(&mut se));
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if std::time::Instant::now() < end => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(OpError::failed(format!(
                    "{} did not finish within {secs}s",
                    tool[0]
                )));
            }
            Err(e) => return Err(OpError::failed(format!("{}: {e}", tool[0]))),
        }
    };
    let cut = |b: Vec<u8>| {
        let mut s = String::from_utf8_lossy(&b).to_string();
        if s.len() > own::MAX_OUT {
            let mut c = own::MAX_OUT;
            while !s.is_char_boundary(c) {
                c -= 1;
            }
            s.truncate(c);
        }
        s
    };
    Ok(serde_json::json!({
        "code": status.code().unwrap_or(-1),
        "stdout": cut(t1.join().unwrap_or_default()),
        "stderr": cut(t2.join().unwrap_or_default()),
    }))
}

pub fn disk_smart(ctx: &Ctx, device: &AbsPath, verb: &SmartVerb) -> OpResult {
    if !matches!(verb, SmartVerb::Info {} | SmartVerb::TestStatus {}) {
        need(ctx, ctx.policy.smart_control, "smart_control")?;
    }
    whole_disk(ctx, device)?;
    let dev = device.as_str();
    let tool = own::san_tool(ctx, "smartctl");
    match verb {
        SmartVerb::Info {} => run_code(&tool, &["-j", "-a", dev], 60),
        SmartVerb::TestStatus {} => run_code(&tool, &["-j", "-c", "-l", "selftest", dev], 60),
        SmartVerb::StartTest { test } => run_code(&tool, &["-t", test.as_str(), dev], 60),
        SmartVerb::Enable { on } => {
            run_code(&tool, &["-s", if *on { "on" } else { "off" }, dev], 60)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Update policy engine
// ---------------------------------------------------------------------------------------------

pub fn update_engine(
    ctx: &Ctx,
    verb: UpdateEngineVerb,
    setting: Option<&UpdateSetting>,
) -> OpResult {
    if let Some(s) = setting {
        s.check().map_err(|e| OpError::refused(e.to_string()))?;
    }
    let mut env: Vec<(String, String)> = inherited(ctx);
    if let Some(s) = setting {
        let json = serde_json::to_string(&serde_json::json!({
            "track": s.track.as_str(),
            "updates": s.updates.as_str(),
            "source": s.source,
            "updated_at": s.updated_at,
            "updated_by": s.updated_by,
        }))
        .map_err(|e| OpError::failed(e.to_string()))?;
        env.retain(|(k, _)| k != "HX_UP_POLICY_JSON");
        env.push(("HX_UP_POLICY_JSON".into(), json));
    }
    // a root API that runs the engine itself may name another one (tests and node proofs do); the daemon never does
    let tool: Vec<String> = match std::env::var_os("HX_UP_TOOL").filter(|_| !ctx.enforce) {
        Some(t) => vec![PathBuf::from(t).to_string_lossy().into_owned()],
        None => own::san_tool(ctx, "horcrux-update-policy"),
    };
    let args: Vec<&str> = match verb {
        UpdateEngineVerb::Tracks => vec!["tracks", "--json"],
        UpdateEngineVerb::Status => vec!["status", "--json"],
        UpdateEngineVerb::Apply => vec!["apply"],
    };
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let raw = own::run_capture_env(&tool, &args, 300, false, &env)?;
    Ok(serde_json::json!({"ok": raw.ok, "stdout": raw.stdout, "stderr": raw.stderr}))
}

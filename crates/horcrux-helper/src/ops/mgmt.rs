//! The node's management link tool and its rollback timer.
//!
//! The programs are the policy's (`mgmt_tool`, `netguard_tool`: fixed paths of the root-owned file), never a path from the API's
//! configuration. The verbs are enums, the record is typed ([`MgmtRecordWire`]) and serialised here, so the tool's stdin is a bounded
//! JSON document the helper wrote itself, not bytes the API chose. A root API that runs the operations itself (direct mode) keeps
//! its own configuration: the tool paths it names (environment, or [`set_direct_tools`] from its configuration file).
use super::{own, Ctx, OpError, OpResult};
use crate::proto::{GuardConfirm, GuardVerb, MgmtRecordWire};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

thread_local! {
    static DIRECT: std::cell::RefCell<(Option<PathBuf>, Option<PathBuf>)> = const { std::cell::RefCell::new((None, None)) };
}

/// Direct mode only: run `f` (which calls the operations in this very thread) with the tool paths of the root API's own
/// configuration. The daemon never looks at them, and a request cannot carry them.
pub fn with_direct_tools<R>(
    mgmt: Option<PathBuf>,
    netguard: Option<PathBuf>,
    f: impl FnOnce() -> R,
) -> R {
    let old = DIRECT.with(|d| d.replace((mgmt, netguard)));
    let r = f();
    DIRECT.with(|d| d.replace(old));
    r
}

fn mgmt_tool(ctx: &Ctx) -> PathBuf {
    if ctx.enforce {
        return ctx.policy.mgmt_tool.clone();
    }
    let set = DIRECT.with(|d| d.borrow().0.clone());
    set.or_else(|| std::env::var_os("HORCRUX_MGMT_NETWORK_TOOL").map(Into::into))
        .unwrap_or_else(|| ctx.policy.mgmt_tool.clone())
}

fn netguard_tool(ctx: &Ctx) -> PathBuf {
    if ctx.enforce {
        return ctx.policy.netguard_tool.clone();
    }
    let set = DIRECT.with(|d| d.borrow().1.clone());
    set.or_else(|| std::env::var_os("HORCRUX_NETGUARD_TOOL").map(Into::into))
        .unwrap_or_else(|| ctx.policy.netguard_tool.clone())
}

/// A reply has to fit one frame: the end of each stream, at most this much.
const KEEP: usize = 24 * 1024;

fn tail(b: &[u8]) -> String {
    let s = String::from_utf8_lossy(b);
    if s.len() <= KEEP {
        return s.into_owned();
    }
    let mut at = s.len() - KEEP;
    while !s.is_char_boundary(at) {
        at += 1;
    }
    s[at..].to_string()
}

/// Run the tool once: fixed arguments, a fixed environment, `input` on stdin, a deadline. The answer carries the exit code and the
/// end of both streams.
fn run_tool(tool: &Path, args: &[&str], input: &[u8], secs: u32) -> OpResult {
    if !tool.exists() {
        return Err(OpError::failed(format!(
            "{} is not on this node",
            tool.display()
        )));
    }
    let mut child = Command::new(tool)
        .args(args)
        .env_clear()
        .env("PATH", own::tool_path())
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| OpError::failed(format!("{}: {e}", tool.display())))?;
    let mut stdin = child.stdin.take().expect("piped");
    let data = input.to_vec();
    let w = std::thread::spawn(move || {
        let _ = stdin.write_all(&data);
    });
    let (mut so, mut se) = (
        child.stdout.take().expect("piped"),
        child.stderr.take().expect("piped"),
    );
    let t1 = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.by_ref().take(4 << 20).read_to_end(&mut b);
        b
    });
    let t2 = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.by_ref().take(4 << 20).read_to_end(&mut b);
        b
    });
    let end = std::time::Instant::now() + std::time::Duration::from_secs(u64::from(secs.max(1)));
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if std::time::Instant::now() < end => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Err(e) => return Err(OpError::failed(format!("{}: {e}", tool.display()))),
        }
    };
    let _ = w.join();
    let (out, err) = (t1.join().unwrap_or_default(), t2.join().unwrap_or_default());
    match status {
        Some(s) => Ok(serde_json::json!({
            "code": s.code(),
            "stdout": tail(&out),
            "stderr": tail(&err),
        })),
        None => Err(OpError::failed(format!(
            "{} took longer than {secs} s",
            tool.display()
        ))),
    }
}

fn record_json(r: &MgmtRecordWire) -> Result<Vec<u8>, OpError> {
    r.check().map_err(|e| OpError::refused(e.to_string()))?;
    serde_json::to_vec(r).map_err(|e| OpError::failed(e.to_string()))
}

pub fn apply(ctx: &Ctx, record: &MgmtRecordWire, live: bool, secs: u32) -> OpResult {
    if !(1..=600).contains(&secs) {
        return Err(OpError::refused("tool time limit is 1-600 s"));
    }
    let body = record_json(record)?;
    let mut args = vec!["--mgmt-apply", "-"];
    if live {
        args.push("--live");
    }
    run_tool(&mgmt_tool(ctx), &args, &body, secs)
}

pub fn try_apply(
    ctx: &Ctx,
    record: &MgmtRecordWire,
    confirm: GuardConfirm,
    rollback_secs: u32,
    secs: u32,
) -> OpResult {
    if !(1..=1800).contains(&secs) || !(10..=900).contains(&rollback_secs) {
        return Err(OpError::refused(
            "tool time limit is 1-1800 s, rollback 10-900 s",
        ));
    }
    let body = record_json(record)?;
    let t = rollback_secs.to_string();
    run_tool(
        &netguard_tool(ctx),
        &[
            "try-apply",
            "/dev/stdin",
            "--timeout",
            &t,
            "--confirm",
            confirm.as_str(),
        ],
        &body,
        secs,
    )
}

pub fn answer(ctx: &Ctx, verb: GuardVerb) -> OpResult {
    run_tool(&netguard_tool(ctx), &[verb.as_str()], &[], 60)
}

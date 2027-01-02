//! Linux disk quotas of a NAS path (family 3, storage): `setquota`, `quota`, `repquota`, `quotaon`, `quotacheck`. The path lies below
//! a NAS root (`nas.roots`), the account name is a plain name (never an option), and every step names that one path: the old
//! callers' `quotaon -a` and `quotacheck -a` (every file system of the host) are gone.
use super::nas::below_roots;
use super::own::{run_raw, san_tool};
use super::{Ctx, OpError, OpResult};
use crate::proto::{AbsPath, FsQuotaStep};
use serde_json::json;
use std::path::Path;

fn tool(ctx: &Ctx, t: &str, args: &[&str]) -> Result<super::own::Raw, OpError> {
    run_raw(&san_tool(ctx, t), args, 300)
}

pub fn run(ctx: &Ctx, path: &AbsPath, step: &FsQuotaStep) -> OpResult {
    if ctx.enforce {
        below_roots(ctx, Path::new(path.as_str()))?;
    }
    let p = path.as_str();
    match step {
        FsQuotaStep::Set {
            kind,
            name,
            soft_kb,
            hard_kb,
        } => {
            let r = tool(
                ctx,
                "setquota",
                &[
                    kind.flag(),
                    name.as_str(),
                    &soft_kb.to_string(),
                    &hard_kb.to_string(),
                    "0",
                    "0",
                    p,
                ],
            )?;
            if !r.ok {
                return Err(OpError::failed(format!(
                    "setquota failed: {}",
                    r.stderr.trim()
                )));
            }
            Ok(json!(null))
        }
        FsQuotaStep::Get { kind, name } => {
            let r = tool(
                ctx,
                "quota",
                &[kind.flag(), name.as_str(), "-w", "-p", "-f", p],
            )?;
            Ok(json!({"ok": r.ok, "text": if r.ok { r.stdout } else { String::new() }}))
        }
        FsQuotaStep::Report { kind } => {
            let r = tool(ctx, "repquota", &[kind.flag(), "-n", "-p", p])?;
            Ok(json!({"ok": r.ok, "text": if r.ok { r.stdout } else { String::new() }}))
        }
        FsQuotaStep::On => {
            if tool(ctx, "quotaon", &["-p", p])?.ok {
                return Ok(json!({"ok": true, "already": true}));
            }
            let r = tool(ctx, "quotaon", &["-vug", p])?;
            Ok(json!({"ok": r.ok, "stderr": r.stderr}))
        }
        FsQuotaStep::Check => {
            let r = tool(ctx, "quotacheck", &["-vugm", p])?;
            Ok(json!({"ok": r.ok, "stderr": r.stderr}))
        }
    }
}

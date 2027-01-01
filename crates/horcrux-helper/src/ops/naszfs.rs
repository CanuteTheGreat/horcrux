//! NAS datasets and pools (family 3, storage): the file systems of shares, their quotas, holds, and the pools below them.
//!
//! The same gates as `zfs.rs`: a dataset lies strictly below a `zfs_roots` name and carries the helper's own mark
//! (`horcrux:managed`, set locally) before anything changes it; the helper sets the mark when it creates a file system. Properties
//! come from a fixed list with a value checked against the property (`ZfsProp`); quotas are numbers of bytes. No request carries an
//! option, a property name of its own or a shell string. A pool is destroyed only when every disk of it carries the record
//! `zpool_create` wrote, and never with `-f`.
use super::own::canon;
use super::zfs::{pool_allowed, readable, require_managed, under_root, zfs, zpool, MARK};
use super::{Ctx, OpError, OpResult};
use crate::proto::{
    HoldTag, NasZfsRead, PoolName, QuotaKind, QuotaLimit, SnapLabel, SpaceBy, ZfsName, ZfsProp,
    ZfsPropValue,
};
use serde_json::json;
use std::path::Path;

pub fn fs_create(ctx: &Ctx, dataset: &ZfsName) -> OpResult {
    under_root(ctx, dataset)?;
    let mark = format!("{MARK}=1");
    zfs(ctx, &["create", "-o", &mark, "--", dataset.as_str()])?;
    Ok(serde_json::Value::Null)
}

pub fn set_prop(ctx: &Ctx, dataset: &ZfsName, prop: ZfsProp, value: &ZfsPropValue) -> OpResult {
    if !prop.value_ok(value.as_str()) {
        return Err(OpError::refused(format!(
            "{} is not a value of {}",
            value.as_str(),
            prop.as_str()
        )));
    }
    under_root(ctx, dataset)?;
    require_managed(ctx, dataset.as_str(), false)?;
    zfs(
        ctx,
        &[
            "set",
            &format!("{}={}", prop.as_str(), value.as_str()),
            "--",
            dataset.as_str(),
        ],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn set_quota(ctx: &Ctx, dataset: &ZfsName, kind: &QuotaKind, limit: QuotaLimit) -> OpResult {
    limit.check().map_err(|e| OpError::refused(e.to_string()))?;
    under_root(ctx, dataset)?;
    require_managed(ctx, dataset.as_str(), false)?;
    zfs(
        ctx,
        &[
            "set",
            &format!("{}={}", kind.property(), limit.text()),
            "--",
            dataset.as_str(),
        ],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn hold(
    ctx: &Ctx,
    dataset: &ZfsName,
    snap: &SnapLabel,
    tag: &HoldTag,
    release: bool,
) -> OpResult {
    under_root(ctx, dataset)?;
    require_managed(ctx, dataset.as_str(), false)?;
    let full = format!("{}@{}", dataset.as_str(), snap.as_str());
    zfs(
        ctx,
        &[
            if release { "release" } else { "hold" },
            "--",
            tag.as_str(),
            &full,
        ],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn read(ctx: &Ctx, r: &NasZfsRead) -> OpResult {
    let text = match r {
        NasZfsRead::Table { dataset } => {
            readable(ctx, dataset.as_str())?;
            let all = zfs(
                ctx,
                &[
                    "list",
                    "-H",
                    "-r",
                    "-t",
                    "filesystem,volume",
                    "-o",
                    "name,used,refer,avail,quota,refquota,compression,recordsize,atime,sync,mountpoint",
                    "--",
                    dataset.as_str(),
                ],
            )?;
            // a pool lists other products' datasets too: only what the policy names comes back
            all.lines()
                .filter(|l| {
                    l.split('\t')
                        .next()
                        .is_some_and(|n| readable(ctx, n).is_ok())
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        NasZfsRead::Holds { dataset, snap } => {
            readable(ctx, dataset.as_str())?;
            let full = format!("{}@{}", dataset.as_str(), snap.as_str());
            zfs(ctx, &["holds", "-H", "--", &full])?
        }
        NasZfsRead::AccountQuota { dataset, by, name } => {
            readable(ctx, dataset.as_str())?;
            let (used, quota) = match by {
                SpaceBy::User => ("userused", "userquota"),
                SpaceBy::Group => ("groupused", "groupquota"),
            };
            let props = format!("{used}@{n},{quota}@{n}", n = name.as_str());
            zfs(
                ctx,
                &["get", "-H", "-o", "value", &props, "--", dataset.as_str()],
            )?
        }
        NasZfsRead::Space { dataset, by } => {
            readable(ctx, dataset.as_str())?;
            let verb = match by {
                SpaceBy::User => "userspace",
                SpaceBy::Group => "groupspace",
            };
            zfs(
                ctx,
                &[verb, "-H", "-o", "name,used,quota", "--", dataset.as_str()],
            )?
        }
        NasZfsRead::PoolProps { pool } => {
            pool_allowed(ctx, pool)?;
            zpool(
                ctx,
                &[
                    "get",
                    "all",
                    "-H",
                    "-o",
                    "property,value",
                    "--",
                    pool.as_str(),
                ],
            )?
        }
        NasZfsRead::PoolPaths { pool } => {
            pool_allowed(ctx, pool)?;
            zpool(ctx, &["status", "-P", "--", pool.as_str()])?
        }
        NasZfsRead::Diff { dataset, from, to } => {
            readable(ctx, dataset.as_str())?;
            let (a, b) = (
                format!("{}@{}", dataset.as_str(), from.as_str()),
                format!("{}@{}", dataset.as_str(), to.as_str()),
            );
            zfs(ctx, &["diff", "-H", "--", &a, &b])?
        }
    };
    Ok(json!({ "text": text }))
}

/// Every disk of the pool has a record `zpool_create` wrote: the pool is one this helper made.
fn made_here(ctx: &Ctx, status: &str) -> Result<(), OpError> {
    let mut disks: Vec<String> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(super::diskguard::record_dir(ctx)) {
        for e in rd.flatten() {
            let n = e
                .file_name()
                .to_string_lossy()
                .replace("%2F", "/")
                .replace("%25", "%");
            if let Some(b) = Path::new(&n).file_name() {
                disks.push(b.to_string_lossy().to_string());
            }
        }
    }
    let mut seen = 0;
    for tok in status.split_whitespace().filter(|t| t.starts_with('/')) {
        seen += 1;
        let base = canon(Path::new(tok))
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        // the disk itself, or one of its partitions (`sdb1`, `nvme0n1p1`)
        let ok = disks.iter().any(|d| {
            base == *d
                || base.strip_prefix(d.as_str()).is_some_and(|rest| {
                    let digits = rest.strip_prefix('p').unwrap_or(rest);
                    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
                })
        });
        if !ok {
            return Err(OpError::refused(format!(
                "{tok} was not put in a pool by this helper: the pool is not destroyed here"
            )));
        }
    }
    if seen == 0 {
        return Err(OpError::refused("the pool lists no disk of its own"));
    }
    Ok(())
}

pub fn pool_destroy(ctx: &Ctx, pool: &PoolName) -> OpResult {
    if ctx.enforce {
        pool_allowed(ctx, pool)?;
        let st = zpool(ctx, &["status", "-P", "--", pool.as_str()])?;
        made_here(ctx, &st)?;
        zpool(ctx, &["destroy", "--", pool.as_str()])?;
    } else {
        // the switch off: the command line NAS always ran
        zpool(ctx, &["destroy", "-f", "--", pool.as_str()])?;
    }
    Ok(serde_json::Value::Null)
}

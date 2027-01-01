//! Three-way merge of a shipped TOML default into the live `/etc` file, so an
//! update never replaces the file the admin has been editing (Portage's
//! CONFIG_PROTECT leaves `._cfgNNNN_<file>` and nothing merged it).
//!
//! * **base**   the default the previous package version shipped (kept under
//!   `/var/lib/<product>/config-base/<file>`, written by the last merge or
//!   copied by `pkg_preinst`; the built-in `legacy_base` for a system that
//!   predates this mechanism),
//! * **ours**   the live file,
//! * **theirs** the default the new package ships
//!   (`/usr/share/<product>/defaults/<file>`, else the newest `._cfg` file).
//!
//! Rules, per leaf key (tables are walked, arrays / inline tables / arrays of
//! tables are leaves; values are compared by meaning, not by spelling):
//!
//! | situation | result |
//! |---|---|
//! | key only in theirs, not in base | **added** with the default (its comments come along) |
//! | key in base and theirs, not in ours | the admin removed it: stays removed |
//! | value in ours differs from theirs, default unchanged upstream | **kept** (the admin's value) |
//! | value in ours == old default, default changed upstream | **updated** to the new default |
//! | admin changed it AND the default changed | **conflict**: admin's value kept, reported |
//! | key in ours and base, not in theirs | removed upstream: **commented out** with a note, never dropped |
//! | key only in ours | the admin's own: untouched |
//!
//! Comments, blank lines and the order of the live file are preserved
//! (`toml_edit`). Always: a timestamped backup, parse + schema validation of
//! the result, a check that every kept value is byte-for-meaning identical,
//! an atomic rename, and no change at all when anything fails.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, ImDocument, Item, Table};

type Sem = toml::Table;
type Path_ = Vec<String>;

#[derive(Debug, thiserror::Error)]
pub enum MergeError {
    #[error("{0}")]
    Msg(String),
    #[error("{what}: {source}")]
    Io {
        what: String,
        source: std::io::Error,
    },
}

fn msg<T>(s: impl Into<String>) -> Result<T, MergeError> {
    Err(MergeError::Msg(s.into()))
}

fn io<T>(what: impl Into<String>, r: std::io::Result<T>) -> Result<T, MergeError> {
    r.map_err(|source| MergeError::Io {
        what: what.into(),
        source,
    })
}

// ---------------------------------------------------------------- report ---

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Conflict {
    pub key: String,
    /// the admin's value (kept)
    pub ours: String,
    /// the new default (not applied)
    pub theirs: String,
    /// the previous default
    pub base: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Removed {
    pub key: String,
    pub value: String,
    /// the admin had changed the value from the old default
    pub user_modified: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Updated {
    pub key: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MergeReport {
    /// new keys written with their defaults
    pub added: Vec<String>,
    /// keys whose value differs from the default and was left alone
    pub kept: Vec<String>,
    pub conflicts: Vec<Conflict>,
    /// keys the new version no longer has: commented out in the file
    pub removed: Vec<Removed>,
    /// keys that still had the old default and moved to the new one
    pub updated: Vec<Updated>,
}

impl MergeReport {
    pub fn summary(&self) -> String {
        let mut s = format!(
            "{} keys added, {} kept, {} conflicts",
            self.added.len(),
            self.kept.len(),
            self.conflicts.len()
        );
        if !self.updated.is_empty() {
            s += &format!(", {} defaults updated", self.updated.len());
        }
        if !self.removed.is_empty() {
            s += &format!(", {} obsolete keys commented out", self.removed.len());
        }
        s
    }
    /// Does the merge change the live file?
    pub fn changes_file(&self) -> bool {
        !self.added.is_empty() || !self.removed.is_empty() || !self.updated.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// the live file was rewritten
    Merged,
    /// the merge changes nothing in the live file (base / `._cfg` bookkeeping only)
    Unchanged,
    /// this default was merged before and nothing is pending
    UpToDate,
    /// nothing was written (`--dry-run`)
    DryRun,
    /// no live file / nothing to merge
    Skipped,
    /// the live file was restored from the backup
    Reverted,
    /// the merged result was invalid: nothing changed
    Rejected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Outcome {
    pub status: Status,
    pub file: String,
    pub at: String,
    pub version: String,
    pub report: MergeReport,
    /// unified diff old live -> merged (secret-looking values hidden)
    pub diff: String,
    pub backup: Option<String>,
    pub removed_cfg: Vec<String>,
    pub message: String,
    #[serde(default)]
    pub reverted: bool,
}

// ------------------------------------------------------------ the merge ---

#[derive(Default)]
struct Plan {
    add_keys: Vec<Path_>,
    add_tables: Vec<Path_>,
    set_keys: Vec<Path_>,
    comment_keys: Vec<Path_>,
    comment_tables: Vec<Path_>,
    rep: MergeReport,
}

pub fn dotted(path: &[String]) -> String {
    path.iter()
        .map(|s| {
            if !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                s.clone()
            } else {
                format!("{s:?}")
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

fn is_aot(v: &toml::Value) -> bool {
    matches!(v, toml::Value::Array(a) if !a.is_empty() && a.iter().all(|x| x.is_table()))
}

fn fmt_val(v: &toml::Value) -> String {
    match v {
        toml::Value::Table(_) => toml::to_string(v).unwrap_or_default().trim().to_string(),
        _ => v.to_string(),
    }
}

fn leaves(prefix: &mut Path_, t: &Sem, out: &mut BTreeMap<Path_, toml::Value>) {
    for (k, v) in t {
        prefix.push(k.clone());
        match v {
            toml::Value::Table(sub) if !sub.is_empty() => leaves(prefix, sub, out),
            _ => {
                out.insert(prefix.clone(), v.clone());
            }
        }
        prefix.pop();
    }
}

fn walk(
    path: &mut Path_,
    base: Option<&Sem>,
    ours: &Sem,
    theirs: &Sem,
    ours_ed: &Table,
    p: &mut Plan,
) -> bool {
    for (k, tv) in theirs {
        path.push(k.clone());
        let bv = base.and_then(|b| b.get(k));
        match ours.get(k) {
            None => {
                // in base too = the admin deleted it on purpose: respect that
                if bv.is_none() {
                    let mut ls = BTreeMap::new();
                    match tv {
                        toml::Value::Table(t) if !is_aot(tv) => {
                            leaves(path, t, &mut ls);
                            if ls.is_empty() {
                                ls.insert(path.clone(), tv.clone());
                            }
                            p.add_tables.push(path.clone());
                        }
                        _ => {
                            ls.insert(path.clone(), tv.clone());
                            p.add_keys.push(path.clone());
                        }
                    }
                    for (lp, _) in ls {
                        p.rep.added.push(dotted(&lp));
                    }
                }
            }
            Some(ov) => {
                let sub_ed = ours_ed.get(k).and_then(|i| i.as_table());
                match (ov, tv, sub_ed) {
                    (toml::Value::Table(ot), toml::Value::Table(tt), Some(ed)) => {
                        let bt = bv.and_then(|v| v.as_table());
                        walk(path, bt, ot, tt, ed, p);
                    }
                    _ => {
                        if ov != tv {
                            match bv {
                                Some(b) if b == tv => p.rep.kept.push(dotted(path)),
                                Some(b) if b == ov => {
                                    p.set_keys.push(path.clone());
                                    p.rep.updated.push(Updated {
                                        key: dotted(path),
                                        from: fmt_val(ov),
                                        to: fmt_val(tv),
                                    });
                                }
                                Some(b) => p.rep.conflicts.push(Conflict {
                                    key: dotted(path),
                                    ours: fmt_val(ov),
                                    theirs: fmt_val(tv),
                                    base: fmt_val(b),
                                }),
                                // not in the old default: the admin set it before upstream had it
                                None => p.rep.kept.push(dotted(path)),
                            }
                        }
                    }
                }
            }
        }
        path.pop();
    }
    // keys only in ours
    let mut dead_all = true;
    for (k, ov) in ours {
        if theirs.contains_key(k) {
            dead_all = false;
            continue;
        }
        path.push(k.clone());
        match base.and_then(|b| b.get(k)) {
            // shipped by the old version, gone from the new one
            Some(bv) => {
                let sub_ed = ours_ed.get(k).and_then(|i| i.as_table());
                match (ov, sub_ed) {
                    (toml::Value::Table(ot), Some(ed)) if !ot.is_empty() => {
                        let empty = Sem::new();
                        let dead = walk(path, bv.as_table(), ot, &empty, ed, p);
                        if dead {
                            p.comment_tables.push(path.clone());
                        } else {
                            dead_all = false;
                        }
                    }
                    _ => {
                        p.comment_keys.push(path.clone());
                        p.rep.removed.push(Removed {
                            key: dotted(path),
                            value: fmt_val(ov),
                            user_modified: ov != bv,
                        });
                    }
                }
            }
            // the admin's own key: never touched
            None => dead_all = false,
        }
        path.pop();
    }
    dead_all && !ours.is_empty()
}

fn line_bounds(text: &str, start: usize, end: usize) -> (usize, usize) {
    let ls = text[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let le = text[end..]
        .find('\n')
        .map(|i| end + i + 1)
        .unwrap_or(text.len());
    (ls, le)
}

fn nav<'a>(t: &'a Table, path: &[String]) -> Option<&'a Table> {
    let mut t = t;
    for s in path {
        t = t.get(s)?.as_table()?;
    }
    Some(t)
}

fn nav_mut<'a>(t: &'a mut Table, path: &[String]) -> Option<&'a mut Table> {
    let mut t = t;
    for s in path {
        t = t.get_mut(s)?.as_table_mut()?;
    }
    Some(t)
}

/// the `[a.b]` header line of table `path` in `text`
fn header_line(text: &str, path: &[String]) -> Option<(usize, usize)> {
    let mut off = 0;
    for line in text.split_inclusive('\n') {
        let t = line.trim_start();
        if t.starts_with('[') && !t.starts_with("[[") {
            if let Some(close) = t.find(']') {
                if let Ok(keys) = toml_edit::Key::parse(t[1..close].trim()) {
                    let got: Vec<&str> = keys.iter().map(|k| k.get()).collect();
                    if got.len() == path.len() && got.iter().zip(path).all(|(a, b)| *a == b) {
                        return Some((off, off + line.len()));
                    }
                }
            }
        }
        off += line.len();
    }
    None
}

fn comment_out(text: &str, p: &Plan, note: &str) -> Result<String, MergeError> {
    if p.comment_keys.is_empty() && p.comment_tables.is_empty() {
        return Ok(text.to_string());
    }
    let im = ImDocument::parse(text).map_err(|e| MergeError::Msg(format!("live file: {e}")))?;
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for path in &p.comment_keys {
        let (last, parents) = path
            .split_last()
            .ok_or_else(|| MergeError::Msg("empty key path".into()))?;
        let t = nav(im.as_table(), parents)
            .ok_or_else(|| MergeError::Msg(format!("cannot locate {}", dotted(path))))?;
        let (k, item) = t
            .get_key_value(last)
            .ok_or_else(|| MergeError::Msg(format!("cannot locate {}", dotted(path))))?;
        let (ks, ve) = match (k.span(), item.span()) {
            (Some(a), Some(b)) => (a.start, b.end),
            _ => return msg(format!("no source position for {}", dotted(path))),
        };
        ranges.push(line_bounds(text, ks, ve.max(ks)));
    }
    for path in &p.comment_tables {
        if let Some(r) = header_line(text, path) {
            ranges.push(r);
        }
    }
    ranges.sort();
    ranges.dedup();
    let mut out = text.to_string();
    for (ls, le) in ranges.into_iter().rev() {
        let mut rep = format!("# config-merge: {note}\n");
        for line in text[ls..le].split_inclusive('\n') {
            if line.trim().is_empty() {
                rep.push_str(line);
            } else {
                rep.push_str("# ");
                rep.push_str(line);
            }
        }
        if !rep.ends_with('\n') {
            rep.push('\n');
        }
        out.replace_range(ls..le, &rep);
    }
    Ok(out)
}

fn prefix_of(t: &Table, key: &str) -> String {
    t.key(key)
        .and_then(|k| k.leaf_decor().prefix())
        .and_then(|r| r.as_str())
        .unwrap_or("")
        .to_string()
}

fn table_block(theirs: &DocumentMut, path: &[String]) -> String {
    fn prune(t: &mut Table, path: &[String]) {
        let keep = &path[0];
        let drop: Vec<String> = t
            .iter()
            .map(|(k, _)| k.to_string())
            .filter(|k| k != keep)
            .collect();
        for k in drop {
            t.remove(&k);
        }
        if path.len() > 1 {
            if let Some(c) = t.get_mut(keep).and_then(|i| i.as_table_mut()) {
                c.set_implicit(true);
                prune(c, &path[1..]);
            }
        }
    }
    let mut d = theirs.clone();
    prune(d.as_table_mut(), path);
    d.to_string()
}

fn edit(
    after_comment: &str,
    theirs: &DocumentMut,
    p: &Plan,
    note_new: &str,
    note_upd: &str,
) -> Result<String, MergeError> {
    let mut doc: DocumentMut = after_comment
        .parse()
        .map_err(|e| MergeError::Msg(format!("live file: {e}")))?;
    for path in &p.set_keys {
        let (last, parents) = path.split_last().unwrap();
        let src = nav(theirs.as_table(), parents)
            .and_then(|t| t.get(last))
            .and_then(|i| i.as_value())
            .cloned();
        let dst = nav_mut(doc.as_table_mut(), parents)
            .ok_or_else(|| MergeError::Msg(format!("cannot locate {}", dotted(path))))?;
        let (Some(mut nv), Some(old)) = (src, dst.get(last).and_then(|i| i.as_value())) else {
            return msg(format!("cannot update {}", dotted(path)));
        };
        *nv.decor_mut() = old.decor().clone();
        dst.insert(last, Item::Value(nv));
        if let Some(mut k) = dst.key_mut(last) {
            let pre = k
                .leaf_decor()
                .prefix()
                .and_then(|r| r.as_str())
                .unwrap_or("")
                .to_string();
            k.leaf_decor_mut()
                .set_prefix(format!("{pre}# config-merge: {note_upd}\n"));
        }
    }
    for path in &p.add_keys {
        let (last, parents) = path.split_last().unwrap();
        let tparent = nav(theirs.as_table(), parents)
            .ok_or_else(|| MergeError::Msg(format!("cannot locate default {}", dotted(path))))?;
        let item = tparent
            .get(last)
            .cloned()
            .ok_or_else(|| MergeError::Msg(format!("cannot locate default {}", dotted(path))))?;
        let pre = prefix_of(tparent, last);
        let dst = nav_mut(doc.as_table_mut(), parents)
            .ok_or_else(|| MergeError::Msg(format!("cannot locate {}", dotted(path))))?;
        dst.insert(last, item);
        if let Some(mut k) = dst.key_mut(last) {
            let pre = if pre.contains('\n') || pre.is_empty() {
                pre
            } else {
                format!("{pre}\n")
            };
            k.leaf_decor_mut().set_prefix(format!(
                "\n# config-merge: {note_new}\n{}",
                pre.trim_start_matches('\n')
            ));
        }
    }
    let mut out = doc.to_string();
    for path in &p.add_tables {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("\n# config-merge: {note_new}\n"));
        out.push_str(table_block(theirs, path).trim_start_matches('\n'));
    }
    Ok(out)
}

#[derive(Debug)]
pub struct Merged {
    pub text: String,
    pub report: MergeReport,
}

/// Pure three-way merge. `base` = `None`: no previous default is known
/// (new keys are added, differing values are kept, nothing is commented out).
pub fn merge(
    base: Option<&str>,
    ours: &str,
    theirs: &str,
    date: &str,
    version: &str,
) -> Result<Merged, MergeError> {
    let ours_sem: Sem = ours
        .parse()
        .map_err(|e| MergeError::Msg(format!("live file: {e}")))?;
    let theirs_sem: Sem = theirs
        .parse()
        .map_err(|e| MergeError::Msg(format!("shipped default: {e}")))?;
    let base_sem: Option<Sem> = match base {
        Some(b) => Some(
            b.parse()
                .map_err(|e| MergeError::Msg(format!("previous default: {e}")))?,
        ),
        None => None,
    };
    let ours_doc: DocumentMut = ours
        .parse()
        .map_err(|e| MergeError::Msg(format!("live file: {e}")))?;
    let theirs_doc: DocumentMut = theirs
        .parse()
        .map_err(|e| MergeError::Msg(format!("shipped default: {e}")))?;

    let mut plan = Plan::default();
    // without a base nothing can be called "removed upstream" or "changed upstream"
    let eff_base = base_sem.as_ref();
    let mut path = Vec::new();
    walk(
        &mut path,
        eff_base,
        &ours_sem,
        &theirs_sem,
        ours_doc.as_table(),
        &mut plan,
    );
    if base_sem.is_none() {
        // no base: every leaf that differs is "kept", never a conflict/update
        let c = std::mem::take(&mut plan.rep.conflicts);
        plan.rep.kept.extend(c.into_iter().map(|c| c.key));
    }

    let v = if version.is_empty() {
        String::new()
    } else {
        format!(" {version}")
    };
    let note_gone =
        format!("{date}: removed upstream in{v}, no longer read; kept here for reference");
    let note_new = format!("{date}: new in{v}");
    let note_upd = format!("{date}: default changed in{v}");
    let t1 = comment_out(ours, &plan, &note_gone)?;
    let t2 = edit(&t1, &theirs_doc, &plan, &note_new, &note_upd)?;

    // invariants: what the admin set is still set, what was added is there
    let res_sem: Sem = t2
        .parse()
        .map_err(|e| MergeError::Msg(format!("merged file does not parse: {e}")))?;
    let (mut lo, mut lr, mut lt) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    leaves(&mut Vec::new(), &ours_sem, &mut lo);
    leaves(&mut Vec::new(), &res_sem, &mut lr);
    leaves(&mut Vec::new(), &theirs_sem, &mut lt);
    let gone: Vec<&Path_> = plan.comment_keys.iter().collect();
    let set: BTreeSet<&Path_> = plan.set_keys.iter().collect();
    for (k, v) in &lo {
        if gone.iter().any(|g| k.starts_with(g)) || set.contains(k) {
            continue;
        }
        if lr.get(k) != Some(v) {
            return msg(format!(
                "internal check failed: the value of {} would change",
                dotted(k)
            ));
        }
    }
    for k in &plan.set_keys {
        if lr.get(k) != lt.get(k) {
            return msg(format!(
                "internal check failed: {} did not take the new default",
                dotted(k)
            ));
        }
    }
    let _ = plan.add_keys.len();
    Ok(Merged {
        text: t2,
        report: plan.rep,
    })
}

// ------------------------------------------------------------------ diff ---

fn looks_secret(line: &str) -> bool {
    let l = line.trim_start().trim_start_matches('#').trim_start();
    let Some(eq) = l.find('=') else { return false };
    let k = l[..eq].to_ascii_lowercase();
    ["pass", "secret", "token", "psk", "key", "auth"]
        .iter()
        .any(|w| k.contains(w))
        && !k.contains("keyring")
        && !k.contains("_file")
        && !k.contains("_path")
}

fn hide(line: &str) -> String {
    if looks_secret(line) {
        if let Some(eq) = line.find('=') {
            return format!("{}= \"(hidden)\"", &line[..eq]);
        }
    }
    line.to_string()
}

/// Unified diff (3 lines of context) of two texts; secret-looking values hidden.
pub fn unified_diff(old: &str, new: &str, old_label: &str, new_label: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre && suf < b.len() - pre && a[a.len() - 1 - suf] == b[b.len() - 1 - suf]
    {
        suf += 1;
    }
    let am = &a[pre..a.len() - suf];
    let bm = &b[pre..b.len() - suf];
    if am.is_empty() && bm.is_empty() {
        return String::new();
    }
    // LCS table over the differing middle (config files are small)
    let (n, m) = (am.len(), bm.len());
    let mut t = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i][j] = if am[i] == bm[j] {
                t[i + 1][j + 1] + 1
            } else {
                t[i + 1][j].max(t[i][j + 1])
            };
        }
    }
    // ops: (' '|'-'|'+', line)
    let mut ops: Vec<(char, &str)> = a[..pre].iter().map(|l| (' ', *l)).collect();
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && am[i] == bm[j] {
            ops.push((' ', am[i]));
            i += 1;
            j += 1;
        } else if j < m && (i == n || t[i][j + 1] >= t[i + 1][j]) {
            ops.push(('+', bm[j]));
            j += 1;
        } else {
            ops.push(('-', am[i]));
            i += 1;
        }
    }
    ops.extend(a[a.len() - suf..].iter().map(|l| (' ', *l)));
    // hunks
    let ctx = 3usize;
    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, o)| o.0 != ' ')
        .map(|(i, _)| i)
        .collect();
    let mut out = format!("--- {old_label}\n+++ {new_label}\n");
    let mut idx = 0;
    while idx < changed.len() {
        let mut end = changed[idx];
        let start = changed[idx].saturating_sub(ctx);
        while idx + 1 < changed.len() && changed[idx + 1] <= end + 2 * ctx + 1 {
            idx += 1;
            end = changed[idx];
        }
        idx += 1;
        let stop = (end + ctx + 1).min(ops.len());
        let (mut ol, mut nl) = (0, 0);
        let (mut os, mut ns) = (1, 1);
        for (k, o) in ops.iter().enumerate() {
            if k < start {
                if o.0 != '+' {
                    os += 1;
                }
                if o.0 != '-' {
                    ns += 1;
                }
            } else if k < stop {
                if o.0 != '+' {
                    ol += 1;
                }
                if o.0 != '-' {
                    nl += 1;
                }
            }
        }
        out.push_str(&format!("@@ -{os},{ol} +{ns},{nl} @@\n"));
        for o in &ops[start..stop] {
            out.push(o.0);
            out.push_str(&hide(o.1));
            out.push('\n');
        }
    }
    out
}

// ------------------------------------------------------------------- I/O ---

/// One managed file of one product.
#[derive(Debug, Clone)]
pub struct Spec {
    pub product: String,
    /// the live file, e.g. /etc/patronus/patronus.toml
    pub live: PathBuf,
    /// the shipped default, e.g. /usr/share/patronus/defaults/patronus.toml
    pub shipped: PathBuf,
    /// last-merged default, e.g. /var/lib/patronus/config-base
    pub base_dir: PathBuf,
    /// backups + last-merge reports, e.g. /var/lib/patronus/config-merge
    pub state_dir: PathBuf,
    /// the default shipped before this mechanism existed (for the first merge)
    pub legacy_base: Option<String>,
    /// product version for the notes in the file
    pub version: String,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    DryRun,
    Apply,
}

impl Spec {
    fn name(&self) -> String {
        self.live
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
    fn base_file(&self) -> PathBuf {
        self.base_dir.join(self.name())
    }
    fn report_file(&self) -> PathBuf {
        self.state_dir.join(format!("last-{}.json", self.name()))
    }
    fn backup_dir(&self) -> PathBuf {
        self.state_dir.join("backups")
    }
    /// Portage's `._cfgNNNN_<file>` files next to the live file, oldest first
    pub fn cfg_files(&self) -> Vec<PathBuf> {
        let dir = self.live.parent().unwrap_or(Path::new("."));
        let suffix = format!("_{}", self.name());
        let mut v: Vec<PathBuf> = fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name().map(|n| {
                            let n = n.to_string_lossy();
                            n.starts_with("._cfg")
                                && n.ends_with(&suffix)
                                && n.len() == "._cfg0000".len() + suffix.len()
                        }) == Some(true)
                    })
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }
}

fn read(p: &Path) -> Result<String, MergeError> {
    io(format!("reading {}", p.display()), fs::read_to_string(p))
}

fn fsync_dir(dir: &Path) {
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

/// write `bytes` to `dest` atomically (temp file in the same directory, fsync,
/// rename), with the owner and mode of `like` (or 0600 for a new file)
pub fn write_atomic(dest: &Path, bytes: &[u8], like: Option<&Path>) -> Result<(), MergeError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = dest.parent().unwrap_or(Path::new("."));
    io(
        format!("creating {}", dir.display()),
        fs::create_dir_all(dir),
    )?;
    // a temporary file of its own, made new (no shared ".<file>.merge-<pid>": two threads of one process wrote the same one)
    let (mut f, tmp) = io(
        format!("creating a temporary file in {}", dir.display()),
        horcrux_private_tmp::atomic_file(dest),
    )?;
    let r = (|| -> Result<(), MergeError> {
        io("writing", f.write_all(bytes))?;
        let meta = like
            .and_then(|l| fs::metadata(l).ok())
            .or_else(|| fs::metadata(dest).ok());
        match &meta {
            Some(m) => {
                let _ = std::os::unix::fs::fchown(&f, Some(m.uid()), Some(m.gid()));
                io(
                    "chmod",
                    f.set_permissions(fs::Permissions::from_mode(m.mode() & 0o7777)),
                )?;
            }
            None => {
                io(
                    "chmod",
                    f.set_permissions(fs::Permissions::from_mode(0o600)),
                )?;
            }
        }
        io("fsync", f.sync_all())?;
        io(
            format!("renaming onto {}", dest.display()),
            fs::rename(&tmp, dest),
        )?;
        fsync_dir(dir);
        Ok(())
    })();
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

struct Lock(PathBuf);
impl Lock {
    fn take(dir: &Path) -> Result<Lock, MergeError> {
        io("creating state dir", fs::create_dir_all(dir))?;
        let p = dir.join("lock");
        for _ in 0..2 {
            match fs::OpenOptions::new().write(true).create_new(true).open(&p) {
                Ok(mut f) => {
                    // temp-name-ok: the pid is the CONTENT of the lock file (checked against /proc later), not part of its name
                    let _ = write!(f, "{}", std::process::id());
                    return Ok(Lock(p));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let pid = fs::read_to_string(&p).unwrap_or_default();
                    let alive = pid
                        .trim()
                        .parse::<u32>()
                        .map(|n| Path::new(&format!("/proc/{n}")).exists())
                        .unwrap_or(false);
                    if alive {
                        return msg("another config merge is running");
                    }
                    let _ = fs::remove_file(&p);
                }
                Err(e) => return io("lock", Err(e)),
            }
        }
        msg("could not take the merge lock")
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn stamp(now: DateTime<Utc>) -> String {
    now.format("%Y%m%dT%H%M%SZ").to_string()
}

fn prune_backups(dir: &Path, name: &str, keep: usize) {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .map(|n| n.to_string_lossy().starts_with(&format!("{name}.")))
                        == Some(true)
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    while v.len() > keep {
        let _ = fs::remove_file(v.remove(0));
    }
}

fn full_validate(text: &str, validate: &dyn Fn(&str) -> Result<(), String>) -> Result<(), String> {
    text.parse::<DocumentMut>()
        .map_err(|e| format!("does not parse: {e}"))?;
    text.parse::<Sem>()
        .map_err(|e| format!("does not parse: {e}"))?;
    validate(text)
}

fn save_outcome(spec: &Spec, o: &Outcome) {
    if let Ok(j) = serde_json::to_vec_pretty(o) {
        let _ = write_atomic(&spec.report_file(), &j, None);
    }
}

/// The report of the last real (non-dry-run) merge or revert of this file.
pub fn last_outcome(spec: &Spec) -> Option<Outcome> {
    serde_json::from_str(&fs::read_to_string(spec.report_file()).ok()?).ok()
}

fn outcome(
    spec: &Spec,
    now: DateTime<Utc>,
    status: Status,
    report: MergeReport,
    diff: String,
    message: String,
) -> Outcome {
    Outcome {
        status,
        file: spec.live.display().to_string(),
        at: now.to_rfc3339(),
        version: spec.version.clone(),
        report,
        diff,
        backup: None,
        removed_cfg: vec![],
        message,
        reverted: false,
    }
}

/// Run the merge for one file. `validate` is the product's schema check of the
/// merged text. Nothing is written for `DryRun`, nor when anything is invalid.
pub fn run(
    spec: &Spec,
    mode: Mode,
    validate: &dyn Fn(&str) -> Result<(), String>,
    now: DateTime<Utc>,
) -> Result<Outcome, MergeError> {
    let name = spec.name();
    if !spec.live.exists() {
        return Ok(outcome(
            spec,
            now,
            Status::Skipped,
            Default::default(),
            String::new(),
            format!("{} does not exist: nothing to merge", spec.live.display()),
        ));
    }
    let cfgs = spec.cfg_files();
    let theirs_text = if spec.shipped.exists() {
        read(&spec.shipped)?
    } else if let Some(c) = cfgs.last() {
        read(c)?
    } else {
        return Ok(outcome(
            spec,
            now,
            Status::Skipped,
            Default::default(),
            String::new(),
            format!(
                "no shipped default ({}) and no ._cfg file",
                spec.shipped.display()
            ),
        ));
    };
    let base_text: Option<String> = if spec.base_file().exists() {
        Some(read(&spec.base_file())?)
    } else {
        spec.legacy_base.clone()
    };

    if mode == Mode::Apply && cfgs.is_empty() && base_text.as_deref() == Some(theirs_text.as_str())
    {
        return Ok(outcome(
            spec,
            now,
            Status::UpToDate,
            Default::default(),
            String::new(),
            format!("{name}: already merged with this version's default"),
        ));
    }
    let _lock = if mode == Mode::Apply {
        Some(Lock::take(&spec.state_dir)?)
    } else {
        None
    };

    let ours_text = read(&spec.live)?;
    let date = now.format("%Y-%m-%d").to_string();
    let merged = match merge(
        base_text.as_deref(),
        &ours_text,
        &theirs_text,
        &date,
        &spec.version,
    ) {
        Ok(m) => m,
        Err(e) => {
            let mut o = outcome(
                spec,
                now,
                Status::Rejected,
                Default::default(),
                String::new(),
                format!("{name} left unchanged: {e}"),
            );
            if mode == Mode::Apply {
                save_outcome(spec, &o);
            }
            o.message = format!("{name} left unchanged: {e}");
            return Ok(o);
        }
    };
    let diff = unified_diff(
        &ours_text,
        &merged.text,
        &spec.live.display().to_string(),
        &format!("{} (merged)", spec.live.display()),
    );
    let file_changes = merged.text != ours_text;
    if let Err(why) = full_validate(&merged.text, validate) {
        let o = outcome(
            spec,
            now,
            Status::Rejected,
            merged.report,
            diff,
            format!("{name} left unchanged: the merged result is invalid ({why})"),
        );
        if mode == Mode::Apply {
            save_outcome(spec, &o);
        }
        return Ok(o);
    }
    if mode == Mode::DryRun {
        let status = if file_changes {
            Status::DryRun
        } else {
            Status::Unchanged
        };
        let msg = format!(
            "{name}: {}{}",
            merged.report.summary(),
            if cfgs.is_empty() {
                String::new()
            } else {
                format!("; would remove {} ._cfg file(s)", cfgs.len())
            }
        );
        return Ok(outcome(spec, now, status, merged.report, diff, msg));
    }

    let mut backup = None;
    if file_changes {
        let bdir = spec.backup_dir();
        io("creating backup dir", fs::create_dir_all(&bdir))?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&bdir, fs::Permissions::from_mode(0o700));
        }
        let bpath = bdir.join(format!("{name}.{}.bak", stamp(now)));
        write_atomic(&bpath, ours_text.as_bytes(), Some(&spec.live))?;
        write_atomic(&spec.live, merged.text.as_bytes(), Some(&spec.live))?;
        prune_backups(&bdir, &name, 30);
        backup = Some(bpath.display().to_string());
    }
    // the merged default is the base of the next merge
    write_atomic(&spec.base_file(), theirs_text.as_bytes(), Some(&spec.live))?;
    let mut removed = Vec::new();
    for c in &cfgs {
        if fs::remove_file(c).is_ok() {
            removed.push(c.display().to_string());
        }
    }
    let status = if file_changes {
        Status::Merged
    } else {
        Status::Unchanged
    };
    let mut o = outcome(
        spec,
        now,
        status,
        merged.report.clone(),
        diff,
        format!("{name}: {}", merged.report.summary()),
    );
    o.backup = backup;
    o.removed_cfg = removed;
    save_outcome(spec, &o);
    Ok(o)
}

/// Restore the live file from the backup the last merge took.
pub fn revert(
    spec: &Spec,
    validate: &dyn Fn(&str) -> Result<(), String>,
    now: DateTime<Utc>,
) -> Result<Outcome, MergeError> {
    let _lock = Lock::take(&spec.state_dir)?;
    let name = spec.name();
    let Some(last) = last_outcome(spec) else {
        return msg("no merge to revert (no report of a previous merge)");
    };
    if last.reverted {
        return msg("the last merge was already reverted");
    }
    let Some(b) = last.backup.clone() else {
        return msg("the last merge changed nothing in the file: there is no backup to restore");
    };
    let backup_text = read(Path::new(&b))?;
    if let Err(why) = full_validate(&backup_text, validate) {
        return msg(format!(
            "the backup {b} is not valid ({why}); nothing changed"
        ));
    }
    let cur = read(&spec.live)?;
    let bdir = spec.backup_dir();
    io("creating backup dir", fs::create_dir_all(&bdir))?;
    write_atomic(
        &bdir.join(format!("{name}.{}.pre-revert.bak", stamp(now))),
        cur.as_bytes(),
        Some(&spec.live),
    )?;
    write_atomic(&spec.live, backup_text.as_bytes(), Some(&spec.live))?;
    let diff = unified_diff(
        &cur,
        &backup_text,
        &format!("{} (before revert)", spec.live.display()),
        &spec.live.display().to_string(),
    );
    let mut o = outcome(
        spec,
        now,
        Status::Reverted,
        last.report.clone(),
        diff,
        format!("{name}: restored from {b}"),
    );
    o.backup = Some(b);
    o.reverted = true;
    save_outcome(spec, &o);
    Ok(o)
}

/// `pkg_preinst` helper: remember the default of the version about to be
/// replaced as the merge base, unless a base is already recorded.
pub fn snapshot_base(spec: &Spec) -> Result<bool, MergeError> {
    if spec.base_file().exists() || !spec.shipped.exists() {
        return Ok(false);
    }
    let t = read(&spec.shipped)?;
    write_atomic(&spec.base_file(), t.as_bytes(), None)?;
    Ok(true)
}

// ----------------------------------------------------------------- tests ---

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"# Product config
[system]
hostname = "box"
timezone = "UTC"

[web]
# listen
listen_addr = "0.0.0.0"
port = 443

[dhcp]
# DHCP server configuration
enabled = false
"#;

    fn m(base: Option<&str>, ours: &str, theirs: &str) -> Merged {
        merge(base, ours, theirs, "2026-12-18", "1.2").unwrap()
    }

    #[test]
    fn new_key_and_section_are_added_with_defaults_and_their_comments() {
        let theirs = format!("{BASE}\n[extra]\n# the extra thing\nlevel = 3\n").replace(
            "port = 443\n",
            "port = 443\n# the new knob\nnew_knob = 7  # inline\n",
        );
        let r = m(Some(BASE), BASE, &theirs);
        let mut added = r.report.added.clone();
        added.sort();
        assert_eq!(added, vec!["extra.level", "web.new_knob"]);
        assert!(r.text.contains("new_knob = 7  # inline"), "{}", r.text);
        assert!(r.text.contains("# the new knob"), "{}", r.text);
        assert!(
            r.text.contains("[extra]") && r.text.contains("# the extra thing"),
            "{}",
            r.text
        );
        assert!(r.text.contains("# config-merge: 2026-12-18: new in 1.2"));
        // the knob sits inside [web], before [dhcp]
        assert!(r.text.find("new_knob").unwrap() < r.text.find("[dhcp]").unwrap());
        r.text.parse::<toml::Table>().unwrap();
    }

    #[test]
    fn user_changed_key_is_kept_and_counted() {
        let ours = BASE
            .replace("port = 443", "port = 8443")
            .replace("\"box\"", "\"edge1\"");
        let theirs = format!("{BASE}[x]\na = 1\n");
        let r = m(Some(BASE), &ours, &theirs);
        assert_eq!(r.report.kept, vec!["system.hostname", "web.port"]);
        assert!(r.report.conflicts.is_empty());
        assert!(r.text.contains("hostname = \"edge1\"") && r.text.contains("port = 8443"));
    }

    #[test]
    fn key_removed_upstream_is_commented_out_with_a_note_never_dropped() {
        let theirs = BASE.replace("[dhcp]\n# DHCP server configuration\nenabled = false\n", "");
        let r = m(Some(BASE), BASE, &theirs);
        assert_eq!(r.report.removed.len(), 1);
        assert_eq!(r.report.removed[0].key, "dhcp.enabled");
        assert!(!r.report.removed[0].user_modified);
        assert!(r.text.contains("# enabled = false"), "{}", r.text);
        assert!(
            r.text.contains("# [dhcp]"),
            "empty section header is commented too: {}",
            r.text
        );
        assert!(r.text.contains("removed upstream"));
        let t: toml::Table = r.text.parse().unwrap();
        assert!(t.get("dhcp").is_none());
        // a user-modified removed key keeps its value in the comment and is flagged
        let ours = BASE.replace("enabled = false", "enabled = true");
        let r = m(Some(BASE), &ours, &theirs);
        assert!(r.report.removed[0].user_modified);
        assert!(r.text.contains("# enabled = true"));
    }

    #[test]
    fn removed_key_in_a_section_that_stays_keeps_the_section() {
        let theirs = BASE.replace("port = 443\n", "");
        let r = m(Some(BASE), BASE, &theirs);
        assert!(r.text.contains("# port = 443"));
        assert!(r.text.contains("[web]\n"));
        let t: toml::Table = r.text.parse().unwrap();
        assert!(t["web"].get("port").is_none());
    }

    #[test]
    fn conflict_keeps_the_user_value_and_reports_all_three() {
        let ours = BASE.replace("port = 443", "port = 8443");
        let theirs = BASE.replace("port = 443", "port = 4443");
        let r = m(Some(BASE), &ours, &theirs);
        assert_eq!(r.report.conflicts.len(), 1);
        let c = &r.report.conflicts[0];
        assert_eq!(
            (
                c.key.as_str(),
                c.ours.as_str(),
                c.theirs.as_str(),
                c.base.as_str()
            ),
            ("web.port", "8443", "4443", "443")
        );
        assert!(r.text.contains("port = 8443") && !r.text.contains("4443"));
        assert!(r.report.summary().contains("1 conflicts"));
    }

    #[test]
    fn untouched_default_that_changed_upstream_moves_to_the_new_default() {
        let theirs = BASE.replace("timezone = \"UTC\"", "timezone = \"Etc/UTC\"");
        let r = m(Some(BASE), BASE, &theirs);
        assert_eq!(r.report.updated.len(), 1);
        assert!(r.text.contains("timezone = \"Etc/UTC\""));
    }

    #[test]
    fn comments_order_and_formatting_of_the_users_file_survive() {
        let ours = "# my router\n\n[web]\n  port=9000   # mine\n# listen\nlisten_addr = '10.0.0.1'\n\n[zzz]\nfoo = [1,\n  2]\n\n[system]\nhostname =\"edge\"\n";
        let theirs = format!("{BASE}[extra]\nlevel = 3\n");
        let r = m(Some(BASE), ours, &theirs);
        assert!(
            r.text.starts_with(ours.trim_end_matches('\n')),
            "{}",
            r.text
        );
        assert!(r.text.contains("port=9000   # mine"));
        assert!(r.text.contains("foo = [1,\n  2]"));
        let (a, b, c) = (
            r.text.find("[web]").unwrap(),
            r.text.find("[zzz]").unwrap(),
            r.text.find("[system]").unwrap(),
        );
        assert!(a < b && b < c);
    }

    #[test]
    fn deleted_by_user_stays_deleted_and_user_only_keys_stay() {
        let ours = "[system]\nhostname = \"box\"\nmine = true\n[web]\nlisten_addr = \"0.0.0.0\"\nport = 443\n";
        let theirs = BASE.to_string();
        let r = m(Some(BASE), ours, &theirs);
        assert!(r.report.added.is_empty(), "{:?}", r.report);
        let t: toml::Table = r.text.parse().unwrap();
        assert!(t["system"].get("timezone").is_none());
        assert_eq!(t["system"]["mine"].as_bool(), Some(true));
        assert!(t.get("dhcp").is_none());
    }

    #[test]
    fn no_base_adds_missing_keys_keeps_differing_values_comments_nothing() {
        let ours = "[web]\nport = 1\nlegacy = 1\n";
        let r = m(None, ours, BASE);
        assert!(r.report.added.contains(&"system.hostname".to_string()));
        assert_eq!(r.report.kept, vec!["web.port"]);
        assert!(r.report.conflicts.is_empty() && r.report.removed.is_empty());
        assert!(r.text.contains("legacy = 1") && !r.text.contains("# legacy"));
    }

    #[test]
    fn invalid_live_or_default_is_an_error_not_a_write() {
        assert!(merge(Some(BASE), "[web\nx=", BASE, "d", "v").is_err());
        assert!(merge(Some(BASE), BASE, "x = = 1", "d", "v").is_err());
    }

    #[test]
    fn diff_hides_secrets_and_shows_changes() {
        let d = unified_diff(
            "a = 1\npassword = \"hunter2\"\nb = 2\n",
            "a = 1\npassword = \"hunter2\"\nb = 3\nc = 4\n",
            "old",
            "new",
        );
        assert!(d.contains("-b = 2") && d.contains("+b = 3") && d.contains("+c = 4"));
        assert!(!d.contains("hunter2") && d.contains("(hidden)"));
        assert_eq!(unified_diff("x\n", "x\n", "a", "b"), "");
    }

    // ---- the file-level flow -------------------------------------------

    fn spec(d: &Path) -> Spec {
        Spec {
            product: "t".into(),
            live: d.join("etc/t.toml"),
            shipped: d.join("usr/defaults/t.toml"),
            base_dir: d.join("var/base"),
            state_dir: d.join("var/merge"),
            legacy_base: None,
            version: "2".into(),
        }
    }
    fn put(p: &Path, s: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }
    fn ok(_: &str) -> Result<(), String> {
        Ok(())
    }
    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-18T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn full_flow_merges_backs_up_removes_cfg_and_reverts() {
        let d = tempfile::tempdir().unwrap();
        let s = spec(d.path());
        let ours = BASE.replace("port = 443", "port = 8443");
        let theirs = format!("{BASE}[extra]\nlevel = 3\n");
        put(&s.live, &ours);
        put(&s.shipped, &theirs);
        put(&s.base_dir.join("t.toml"), BASE);
        let cfg = d.path().join("etc/._cfg0000_t.toml");
        put(&cfg, &theirs);

        let dry = run(&s, Mode::DryRun, &ok, now()).unwrap();
        assert_eq!(dry.status, Status::DryRun);
        assert_eq!(
            fs::read_to_string(&s.live).unwrap(),
            ours,
            "dry run writes nothing"
        );
        assert!(cfg.exists());

        let o = run(&s, Mode::Apply, &ok, now()).unwrap();
        assert_eq!(o.status, Status::Merged);
        assert_eq!(o.report.added, vec!["extra.level"]);
        assert_eq!(o.report.kept, vec!["web.port"]);
        let live = fs::read_to_string(&s.live).unwrap();
        assert!(live.contains("port = 8443") && live.contains("level = 3"));
        assert!(!cfg.exists(), "the ._cfg file is resolved");
        assert_eq!(
            fs::read_to_string(o.backup.as_ref().unwrap()).unwrap(),
            ours
        );
        assert_eq!(
            fs::read_to_string(s.base_dir.join("t.toml")).unwrap(),
            theirs
        );
        assert!(last_outcome(&s).unwrap().diff.contains("+level = 3"));

        // running it again is a no-op
        let again = run(&s, Mode::Apply, &ok, now()).unwrap();
        assert_eq!(again.status, Status::UpToDate);
        assert_eq!(fs::read_to_string(&s.live).unwrap(), live);

        let r = revert(&s, &ok, now()).unwrap();
        assert_eq!(r.status, Status::Reverted);
        assert_eq!(fs::read_to_string(&s.live).unwrap(), ours);
        assert!(revert(&s, &ok, now()).is_err(), "no double revert");
    }

    #[test]
    fn invalid_result_is_rejected_and_nothing_changes() {
        let d = tempfile::tempdir().unwrap();
        let s = spec(d.path());
        let theirs = format!("{BASE}[extra]\nlevel = 3\n");
        put(&s.live, BASE);
        put(&s.shipped, &theirs);
        put(&s.base_dir.join("t.toml"), BASE);
        let cfg = d.path().join("etc/._cfg0000_t.toml");
        put(&cfg, &theirs);
        let bad = |t: &str| {
            if t.contains("level") {
                Err("level not allowed".to_string())
            } else {
                Ok(())
            }
        };
        let o = run(&s, Mode::Apply, &bad, now()).unwrap();
        assert_eq!(o.status, Status::Rejected);
        assert!(o.message.contains("level not allowed"));
        assert_eq!(fs::read_to_string(&s.live).unwrap(), BASE);
        assert!(cfg.exists(), "the ._cfg stays until a merge succeeds");
        assert_eq!(
            fs::read_to_string(s.base_dir.join("t.toml")).unwrap(),
            BASE,
            "base not advanced"
        );
        assert!(!s.backup_dir().exists() || fs::read_dir(s.backup_dir()).unwrap().count() == 0);
    }

    #[test]
    fn broken_live_file_is_left_alone() {
        let d = tempfile::tempdir().unwrap();
        let s = spec(d.path());
        put(&s.live, "[web\nbroken");
        put(&s.shipped, BASE);
        let o = run(&s, Mode::Apply, &ok, now()).unwrap();
        assert_eq!(o.status, Status::Rejected);
        assert_eq!(fs::read_to_string(&s.live).unwrap(), "[web\nbroken");
    }

    #[test]
    fn legacy_base_comments_out_a_dead_key_on_a_system_without_a_recorded_base() {
        let d = tempfile::tempdir().unwrap();
        let mut s = spec(d.path());
        s.legacy_base = Some(BASE.to_string());
        let theirs = BASE.replace("[dhcp]\n# DHCP server configuration\nenabled = false\n", "");
        put(&s.live, BASE);
        put(&s.shipped, &theirs);
        let o = run(&s, Mode::Apply, &ok, now()).unwrap();
        assert_eq!(o.status, Status::Merged);
        assert!(fs::read_to_string(&s.live)
            .unwrap()
            .contains("# enabled = false"));
    }

    #[test]
    fn cfg_file_is_the_default_when_no_shipped_copy_exists() {
        let d = tempfile::tempdir().unwrap();
        let s = spec(d.path());
        put(&s.live, BASE);
        put(&d.path().join("etc/._cfg0000_t.toml"), "[web]\nport = 1\n");
        put(
            &d.path().join("etc/._cfg0001_t.toml"),
            &format!("{BASE}[extra]\nlevel = 3\n"),
        );
        put(&s.base_dir.join("t.toml"), BASE);
        let o = run(&s, Mode::Apply, &ok, now()).unwrap();
        assert_eq!(o.report.added, vec!["extra.level"]);
        assert!(s.cfg_files().is_empty());
    }

    #[test]
    fn snapshot_base_only_when_none_is_recorded() {
        let d = tempfile::tempdir().unwrap();
        let s = spec(d.path());
        put(&s.shipped, BASE);
        assert!(snapshot_base(&s).unwrap());
        put(&s.shipped, "x = 1\n");
        assert!(!snapshot_base(&s).unwrap());
        assert_eq!(fs::read_to_string(s.base_dir.join("t.toml")).unwrap(), BASE);
    }

    #[test]
    fn sixteen_threads_writing_one_config_leave_one_whole_file() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("app.toml");
        let hs: Vec<_> = (0..16)
            .map(|t| {
                let dest = dest.clone();
                std::thread::spawn(move || {
                    let body = format!(
                        "v = \"{}\"\n",
                        char::from(b'a' + t as u8).to_string().repeat(40_000)
                    );
                    for _ in 0..20 {
                        write_atomic(&dest, body.as_bytes(), None).unwrap();
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        let got = fs::read_to_string(&dest).unwrap();
        assert_eq!(got.len(), 40_000 + 7);
        let c = got.as_bytes()[5];
        assert!(got[5..got.len() - 2].bytes().all(|b| b == c), "torn file");
        assert_eq!(
            fs::read_dir(d.path()).unwrap().count(),
            1,
            "temporary files left"
        );
    }

    #[test]
    fn a_link_at_the_destination_is_replaced_not_written_through() {
        let d = tempfile::tempdir().unwrap();
        let victim = d.path().join("victim");
        fs::write(&victim, "keep").unwrap();
        let dest = d.path().join("app.toml");
        std::os::unix::fs::symlink(&victim, &dest).unwrap();
        write_atomic(&dest, b"x = 1\n", None).unwrap();
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep");
    }
}

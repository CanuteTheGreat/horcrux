//! Policy store: validate -> preview -> `nft -c` -> atomic `nft -f` -> persist; undo; a wrong file never replaces the active one.
use crate::audit::AuditLog;
use crate::compile::{compile, Compiled};
use crate::diff::{diff, needs_confirmation, Change};
use crate::model::*;
use crate::parse::parse;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The kernel side. A trait so tests (and the preview on a machine without nft) can run without root.
pub trait Nft {
    /// `nft -c -f -`: kernel-side dry run.
    fn check(&self, ruleset: &str) -> Result<(), String>;
    /// `nft -f -`: one netlink transaction, all or nothing.
    fn apply(&self, ruleset: &str) -> Result<(), String>;
    /// `delete table ...` for both families (role off / rollback). Missing tables are fine.
    fn remove(&self) -> Result<(), String>;
    /// The generation stamp (`gen_<16 hex>`, see `compile::stamp_name`) of the table that is in the kernel now;
    /// `None` = there is no such table. An implementation that cannot look says so with `Err` (never `None`).
    fn stamp(&self) -> Result<Option<String>, String> {
        Err("this kernel interface cannot be read back".into())
    }
}

pub struct RealNft;

/// The first `gen_<16 hex>` chain name in `text`.
pub fn stamp_in(text: &str) -> Option<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .find(|w| {
            w.len() == 20 && w.starts_with("gen_") && w[4..].bytes().all(|b| b.is_ascii_hexdigit())
        })
        .map(str::to_string)
}

fn run_nft(args: &[&str], input: &str) -> Result<(), String> {
    let mut c = Command::new("nft")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run nft: {e}"))?;
    c.stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .map_err(|e| e.to_string())?;
    let out = c.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr)
            .trim()
            .chars()
            .take(2000)
            .collect())
    }
}

impl Nft for RealNft {
    fn check(&self, r: &str) -> Result<(), String> {
        run_nft(&["-c", "-f", "-"], r)
    }
    fn apply(&self, r: &str) -> Result<(), String> {
        run_nft(&["-f", "-"], r)
    }
    fn stamp(&self) -> Result<Option<String>, String> {
        let t = crate::compile::TABLE;
        let out = Command::new("nft")
            .args(["list", "table", "bridge", t])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run nft: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            // "No such file or directory" = no such table
            return if err.contains("No such file") {
                Ok(None)
            } else {
                Err(err.trim().chars().take(500).collect())
            };
        }
        let text = String::from_utf8_lossy(&out.stdout);
        // `nft flush table` empties every chain but leaves the stamp chain (and the base chains' accept policy): a table
        // without a single drop rule is not ours, whatever its stamp says
        if !text.contains(" drop") {
            return Ok(None);
        }
        Ok(stamp_in(&text))
    }
    fn remove(&self) -> Result<(), String> {
        let t = crate::compile::TABLE;
        // "table X" first so a missing table does not fail the delete
        run_nft(
            &["-f", "-"],
            &format!("table bridge {t}\ndelete table bridge {t}\n"),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ensured {
    /// The kernel already had exactly these rules.
    Unchanged,
    /// The rules were (re)loaded.
    Loaded,
    /// The active policy names a domain that is gone or renamed, so the kernel carries default deny for the domains of
    /// today instead (the string says what does not fit). Safe, but the owner has to fix the file.
    DefaultDeny(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Meta {
    pub version: u64,
    pub sha256: String,
    pub applied_at: u64,
}

#[derive(Debug)]
pub enum ApplyError {
    /// The file is wrong. Nothing changed.
    Refused(Vec<Diagnostic>),
    /// Loosening toward/from a red domain without the confirmation. Nothing changed.
    NeedsConfirmation(Vec<Change>),
    /// The policy changed since the caller looked (expect_sha256 mismatch). Nothing changed.
    Stale {
        active: String,
    },
    /// nft refused it, or persisting failed (and the old ruleset was put back). Nothing changed.
    Failed(String),
    NothingToUndo,
}

#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    pub changes: Vec<Change>,
    pub needs_confirmation: bool,
    pub warnings: Vec<String>,
    pub new_sha256: String,
}

pub struct Store<N: Nft> {
    pub dir: PathBuf,
    pub nft: N,
    pub audit: AuditLog,
}

fn sha(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

fn write_atomic(path: &Path, data: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(tmp, path)
}

impl<N: Nft> Store<N> {
    pub fn new(dir: impl Into<PathBuf>, nft: N, audit: AuditLog) -> Self {
        Store {
            dir: dir.into(),
            nft,
            audit,
        }
    }
    /// One writer at a time ACROSS processes (the manager, `horcrux policy` on the console, the boot unit): an exclusive
    /// `flock` on `<state>/apply.lock`, held until the returned file is dropped. Without it two of them could interleave
    /// "compile for these domains" and "load" and leave rules for a domain list that is already gone.
    fn lock(&self) -> std::io::Result<std::fs::File> {
        std::fs::create_dir_all(&self.dir)?;
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("apply.lock"))?;
        f.lock()?;
        Ok(f)
    }

    fn active_path(&self) -> PathBuf {
        self.dir.join("active.toml")
    }
    fn meta_path(&self) -> PathBuf {
        self.dir.join("meta.json")
    }
    fn hist(&self) -> PathBuf {
        self.dir.join("history")
    }

    /// The active policy text (empty policy when none was ever applied: default deny).
    pub fn active_text(&self) -> String {
        std::fs::read_to_string(self.active_path()).unwrap_or_else(|_| "version = 1\n".into())
    }
    pub fn meta(&self) -> Option<Meta> {
        serde_json::from_slice(&std::fs::read(self.meta_path()).ok()?).ok()
    }
    pub fn active_sha(&self) -> String {
        sha(&self.active_text())
    }
    pub fn history(&self) -> Vec<(u64, String)> {
        let mut v: Vec<(u64, String)> = std::fs::read_dir(self.hist())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let n = e
                    .file_name()
                    .to_string_lossy()
                    .trim_end_matches(".toml")
                    .parse::<u64>()
                    .ok()?;
                Some((n, sha(&std::fs::read_to_string(e.path()).ok()?)))
            })
            .collect();
        v.sort();
        v
    }

    pub fn compile_active(&self, domains: &[DomainView]) -> Result<Compiled, Vec<Diagnostic>> {
        let p = parse(&self.active_text())?;
        compile(&p, domains)
    }

    /// What would change. No effect on the host.
    pub fn preview(&self, text: &str, domains: &[DomainView]) -> Result<Preview, Vec<Diagnostic>> {
        let new = compile(&parse(text)?, domains)?;
        // The active policy may no longer compile against today's domains (a domain was deleted): then everything is "new".
        let old = self.compile_active(domains).unwrap_or_else(|_| {
            compile(&Policy::default(), domains).expect("empty policy compiles")
        });
        let changes = diff(&old, &new);
        Ok(Preview {
            needs_confirmation: needs_confirmation(&changes),
            changes,
            warnings: new.warnings,
            new_sha256: sha(text),
        })
    }

    pub fn apply(
        &self,
        text: &str,
        domains: &[DomainView],
        confirmed: bool,
        expect_sha: Option<&str>,
        who: &str,
    ) -> Result<Preview, ApplyError> {
        self.install("apply", text, domains, confirmed, expect_sha, who)
    }

    fn install(
        &self,
        kind: &str,
        text: &str,
        domains: &[DomainView],
        confirmed: bool,
        expect_sha: Option<&str>,
        who: &str,
    ) -> Result<Preview, ApplyError> {
        let _lock = self
            .lock()
            .map_err(|e| ApplyError::Failed(format!("cannot take the policy lock: {e}")))?;
        let refuse = |why: &str, detail: String| {
            let _ = self.audit.append(
                "refused",
                who,
                "",
                "policy",
                "deny",
                "validation",
                &format!("{why}: {detail}"),
            );
        };
        if let Some(e) = expect_sha {
            if e != self.active_sha() {
                refuse("stale", format!("expected {e}"));
                return Err(ApplyError::Stale {
                    active: self.active_sha(),
                });
            }
        }
        let new = match parse(text).and_then(|p| compile(&p, domains)) {
            Ok(c) => c,
            Err(d) => {
                refuse(
                    "invalid file",
                    d.iter()
                        .map(|x| x.to_string())
                        .collect::<Vec<_>>()
                        .join("; "),
                );
                return Err(ApplyError::Refused(d));
            }
        };
        let old = self.compile_active(domains).unwrap_or_else(|_| {
            compile(&Policy::default(), domains).expect("empty policy compiles")
        });
        let changes = diff(&old, &new);
        let nc = needs_confirmation(&changes);
        if nc && !confirmed {
            refuse(
                "needs confirmation",
                format!(
                    "{} change(s) loosen a red domain",
                    changes
                        .iter()
                        .filter(|c| c.loosens && c.involves_red)
                        .count()
                ),
            );
            return Err(ApplyError::NeedsConfirmation(changes));
        }
        if let Err(e) = self.nft.check(&new.nft) {
            refuse("nft check", e.clone());
            return Err(ApplyError::Failed(format!("nft refused the ruleset: {e}")));
        }
        if let Err(e) = self.nft.apply(&new.nft) {
            refuse("nft apply", e.clone());
            return Err(ApplyError::Failed(format!(
                "nft apply failed (old rules stay): {e}"
            )));
        }
        // persist; on failure put the old ruleset back so disk and kernel agree
        let version = self.meta().map(|m| m.version + 1).unwrap_or(1);
        let persist = || -> std::io::Result<()> {
            std::fs::create_dir_all(self.hist())?;
            write_atomic(&self.hist().join(format!("{version:06}.toml")), text)?;
            write_atomic(&self.active_path(), text)?;
            let m = Meta {
                version,
                sha256: sha(text),
                applied_at: now(),
            };
            write_atomic(&self.meta_path(), &serde_json::to_string(&m).unwrap())
        };
        if let Err(e) = persist() {
            let _ = self.nft.apply(&old.nft);
            refuse("persist", e.to_string());
            return Err(ApplyError::Failed(format!(
                "could not save the policy ({e}); the old rules were put back"
            )));
        }
        let _ = self.audit.append(
            kind,
            who,
            "",
            "policy",
            "applied",
            "user",
            &format!(
                "v{version} sha256={} changes={} confirmed={}",
                &sha(text)[..16],
                changes.len(),
                nc && confirmed
            ),
        );
        Ok(Preview {
            needs_confirmation: nc,
            changes,
            warnings: new.warnings,
            new_sha256: sha(text),
        })
    }

    /// Re-apply the active policy to today's domains (after a domain was created, started or deleted, and at boot).
    /// Never loosens: the text is the same, only ports change.
    pub fn reapply(&self, domains: &[DomainView]) -> Result<(), ApplyError> {
        let _lock = self
            .lock()
            .map_err(|e| ApplyError::Failed(format!("cannot take the policy lock: {e}")))?;
        let text = self.active_text();
        let c = parse(&text)
            .and_then(|p| compile(&p, domains))
            .map_err(ApplyError::Refused)?;
        self.nft.check(&c.nft).map_err(ApplyError::Failed)?;
        self.nft.apply(&c.nft).map_err(ApplyError::Failed)?;
        let _ = self.audit.append(
            "reapply",
            "host",
            "",
            "policy",
            "applied",
            "policy",
            &format!("sha256={}", &sha(&text)[..16]),
        );
        Ok(())
    }

    /// The rules that must be in the kernel for `domains`: the active policy compiled against them, or, when the active file
    /// does not fit the domains of today (it names one that was renamed or deleted), the DEFAULT-DENY ruleset for them
    /// (every anti-spoofing rule, nothing allowed between domains) and the reason. Never "no rules", never the old rules.
    pub fn effective(&self, domains: &[DomainView]) -> (Compiled, Option<String>) {
        match parse(&self.active_text()).and_then(|p| compile(&p, domains)) {
            Ok(c) => (c, None),
            Err(d) => {
                let why = d
                    .iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join("; ");
                (
                    compile(&Policy::default(), domains)
                        .expect("the empty policy compiles against any valid domain list"),
                    Some(why),
                )
            }
        }
    }

    /// Make the kernel carry exactly `effective(domains)` (an empty list is fine: then every port on a zone bridge is
    /// dropped). Does nothing when it already does (one `nft list`), so it is cheap to call often; puts the rules back when
    /// they were flushed or are from an older domain list. All or nothing (one nft transaction); on failure the previous
    /// rules stay and the error says why.
    pub fn ensure(&self, domains: &[DomainView]) -> Result<Ensured, ApplyError> {
        let _lock = self
            .lock()
            .map_err(|e| ApplyError::Failed(format!("cannot take the policy lock: {e}")))?;
        let (c, stale) = self.effective(domains);
        let want =
            stamp_in(&c.nft).ok_or_else(|| ApplyError::Failed("no stamp in ruleset".into()))?;
        match self.nft.stamp() {
            Ok(Some(have)) if have == want => {
                return Ok(match stale {
                    Some(w) => Ensured::DefaultDeny(w),
                    None => Ensured::Unchanged,
                })
            }
            Ok(_) => {}
            Err(e) => {
                return Err(ApplyError::Failed(format!(
                    "cannot read the kernel rules: {e}"
                )))
            }
        }
        self.nft.check(&c.nft).map_err(ApplyError::Failed)?;
        self.nft.apply(&c.nft).map_err(ApplyError::Failed)?;
        let _ = self.audit.append(
            "reapply",
            "host",
            "",
            "policy",
            if stale.is_some() { "default-deny" } else { "applied" },
            "policy",
            &match &stale {
                Some(w) => format!("the active policy does not fit today's domains ({w}); default deny is loaded instead"),
                None => format!("sha256={}", &sha(&self.active_text())[..16]),
            },
        );
        match self.nft.stamp() {
            Ok(Some(have)) if have == want => Ok(match stale {
                Some(w) => Ensured::DefaultDeny(w),
                None => Ensured::Loaded,
            }),
            other => Err(ApplyError::Failed(format!(
                "the rules were loaded but the kernel does not show them ({other:?})"
            ))),
        }
    }

    /// Is the kernel carrying `effective(domains)`? Read-only.
    pub fn enforced(&self, domains: &[DomainView]) -> Result<bool, String> {
        let (c, _) = self.effective(domains);
        let want = stamp_in(&c.nft).ok_or("no stamp in ruleset")?;
        Ok(self.nft.stamp()?.as_deref() == Some(want.as_str()))
    }

    /// Go back to the previous version (the one before the active). The undo itself is a new version, so it can be undone.
    pub fn undo(
        &self,
        domains: &[DomainView],
        confirmed: bool,
        who: &str,
    ) -> Result<Preview, ApplyError> {
        let Some(m) = self.meta() else {
            return Err(ApplyError::NothingToUndo);
        };
        if m.version < 2 {
            // undo of the first policy = the empty default-deny policy
            if m.version == 1 {
                return self.install("undo", "version = 1\n", domains, confirmed, None, who);
            }
            return Err(ApplyError::NothingToUndo);
        }
        let prev = std::fs::read_to_string(self.hist().join(format!("{:06}.toml", m.version - 1)))
            .map_err(|_| ApplyError::NothingToUndo)?;
        self.install("undo", &prev, domains, confirmed, None, who)
    }

    pub fn remove_all(&self) -> Result<(), String> {
        let r = self.nft.remove();
        let _ = self.audit.append(
            "remove",
            "host",
            "",
            "policy",
            "removed",
            "user",
            "enforcement tables deleted",
        );
        r
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

//! `horcrux policy`: the inter-domain policy of an Occlumency host (design section 6).
//! Local only (root on the host, no manager, no login): it reads the policy file, the domain list the domains side writes
//! into /run/horcrux/occlumency and drives nftables. Nothing here does anything on a host without domains: `status` says so.
use anyhow::{bail, Context, Result};
use clap::Subcommand;
use horcrux_policy::audit::AuditLog;
use horcrux_policy::paths::{load_domains, Paths};
use horcrux_policy::store::{ApplyError, Preview, RealNft, Store};
use horcrux_policy::*;
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub enum PolicyCommands {
    /// Active policy, version, enforcement tables, number of domains
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Validate a policy file against the current domains. Changes nothing.
    Check { file: PathBuf },
    /// Show what would change if FILE were applied. Changes nothing.
    Preview {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Apply FILE atomically. A wrong file is refused and the old policy stays active.
    Apply {
        file: PathBuf,
        /// Confirm loosening toward or from a red (untrusted) domain (you are on the host console as root)
        #[arg(long)]
        confirm_loosening: bool,
        /// Refuse unless the active policy still has this sha256 (from `status`)
        #[arg(long)]
        expect_sha256: Option<String>,
    },
    /// Go back to the previous version (the undo itself can be undone)
    Undo {
        #[arg(long)]
        confirm_loosening: bool,
    },
    /// Re-apply the ACTIVE policy to the current domains (after a domain was created or removed; also run at boot)
    Reapply,
    /// Which services are allowed FROM -> TO, and by which rule line
    Explain { from: String, to: String },
    /// The decision log
    Audit {
        #[arg(short = 'n', long, default_value_t = 50)]
        count: usize,
        /// Check the hash chain instead of listing
        #[arg(long)]
        verify: bool,
    },
    /// Delete the enforcement tables (role removal). The policy files stay.
    Remove,
}

fn root() -> PathBuf {
    // hidden test hook: a synthetic root for CI evidence
    PathBuf::from(std::env::var_os("HORCRUX_OCC_ROOT").unwrap_or_else(|| "/".into()))
}

fn store(p: &Paths) -> Store<RealNft> {
    Store::new(&p.state, RealNft, AuditLog::new(&p.audit))
}

fn print_diag(d: &[Diagnostic]) {
    for x in d {
        eprintln!("  {x}");
    }
}

fn print_preview(pv: &Preview) {
    if pv.changes.is_empty() {
        println!("no change in what is allowed");
    }
    for c in &pv.changes {
        println!(
            "  {} {:>8} {} -> {}: {}{}",
            if c.loosens { "+" } else { "-" },
            c.what,
            c.from,
            c.to,
            c.detail,
            if c.loosens && c.involves_red {
                "   [red: needs --confirm-loosening]"
            } else {
                ""
            }
        );
    }
    for w in &pv.warnings {
        println!("  note: {w}");
    }
}

fn read_text(f: &Path) -> Result<String> {
    let m = std::fs::metadata(f).with_context(|| f.display().to_string())?;
    if m.len() as usize > horcrux_policy::parse::MAX_BYTES {
        bail!(
            "{} is larger than {} bytes",
            f.display(),
            horcrux_policy::parse::MAX_BYTES
        );
    }
    std::fs::read_to_string(f).with_context(|| f.display().to_string())
}

fn fail(e: ApplyError) -> anyhow::Error {
    match e {
        ApplyError::Refused(d) => {
            print_diag(&d);
            anyhow::anyhow!(
                "policy refused ({} problem(s)); the active policy is unchanged",
                d.len()
            )
        }
        ApplyError::NeedsConfirmation(c) => {
            for x in c.iter().filter(|x| x.loosens && x.involves_red) {
                eprintln!("  + {} {} -> {}: {}", x.what, x.from, x.to, x.detail);
            }
            anyhow::anyhow!("this loosens a red domain: repeat with --confirm-loosening; the active policy is unchanged")
        }
        ApplyError::Stale { active } => {
            anyhow::anyhow!("the active policy changed (now {active}); look again; unchanged")
        }
        ApplyError::Failed(m) => anyhow::anyhow!("{m}"),
        ApplyError::NothingToUndo => anyhow::anyhow!("nothing to undo"),
    }
}

pub fn run(cmd: &PolicyCommands) -> Result<()> {
    let paths = Paths::under(&root());
    let s = store(&paths);
    let who = format!("cli:uid{}", unsafe { libc_getuid() });
    match cmd {
        PolicyCommands::Status { json } => {
            let doms = load_domains(&paths).map_err(anyhow::Error::msg)?;
            let meta = s.meta();
            let v = serde_json::json!({
                "domains": doms.iter().map(|d| &d.id).collect::<Vec<_>>(),
                "active_sha256": s.active_sha(),
                "version": meta.as_ref().map(|m| m.version),
                "applied_at": meta.as_ref().map(|m| m.applied_at),
                "history": s.history().len(),
                "enforcing": !doms.is_empty(),
            });
            if *json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else if doms.is_empty() {
                println!("no domains: nothing is enforced (a host without domains is unchanged)");
            } else {
                println!(
                    "domains:   {}",
                    doms.iter()
                        .map(|d| d.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                println!(
                    "policy:    version {} sha256 {}",
                    meta.map(|m| m.version).unwrap_or(0),
                    &s.active_sha()[..16]
                );
            }
        }
        PolicyCommands::Check { file } => {
            let doms = load_domains(&paths).map_err(anyhow::Error::msg)?;
            match parse(&read_text(file)?).and_then(|p| compile(&p, &doms)) {
                Ok(c) => {
                    println!(
                        "ok: {} network rule(s), {} service rule(s), {} domain(s)",
                        c.net.len(),
                        c.services.len(),
                        doms.len()
                    );
                    for w in &c.warnings {
                        println!("  note: {w}");
                    }
                }
                Err(d) => {
                    print_diag(&d);
                    bail!("policy refused ({} problem(s))", d.len());
                }
            }
        }
        PolicyCommands::Preview { file, json } => {
            let doms = load_domains(&paths).map_err(anyhow::Error::msg)?;
            match s.preview(&read_text(file)?, &doms) {
                Ok(pv) if *json => println!("{}", serde_json::to_string_pretty(&pv)?),
                Ok(pv) => print_preview(&pv),
                Err(d) => {
                    print_diag(&d);
                    bail!("policy refused ({} problem(s))", d.len());
                }
            }
        }
        PolicyCommands::Apply {
            file,
            confirm_loosening,
            expect_sha256,
        } => {
            let doms = load_domains(&paths).map_err(anyhow::Error::msg)?;
            let pv = s
                .apply(
                    &read_text(file)?,
                    &doms,
                    *confirm_loosening,
                    expect_sha256.as_deref(),
                    &who,
                )
                .map_err(fail)?;
            print_preview(&pv);
            println!("applied (sha256 {})", &pv.new_sha256[..16]);
        }
        PolicyCommands::Undo { confirm_loosening } => {
            let doms = load_domains(&paths).map_err(anyhow::Error::msg)?;
            let pv = s.undo(&doms, *confirm_loosening, &who).map_err(fail)?;
            print_preview(&pv);
            println!("undone (now sha256 {})", &pv.new_sha256[..16]);
        }
        PolicyCommands::Reapply => {
            // boot service: harmless on a host that is not an Occlumency host
            let probe = horcrux_convert::probe::Probe::new(root());
            if !matches!(horcrux_convert::role::load_config(&probe), Some(Ok(c)) if c.role == horcrux_convert::role::Role::Occlumency)
            {
                println!("role is not occlumency: nothing to do");
                return Ok(());
            }
            let doms = load_domains(&paths).map_err(anyhow::Error::msg)?;
            if doms.is_empty() {
                println!("no domains: nothing to enforce");
                return Ok(());
            }
            s.reapply(&doms).map_err(fail)?;
            println!("re-applied the active policy to {} domain(s)", doms.len());
        }
        PolicyCommands::Explain { from, to } => {
            let doms = load_domains(&paths).map_err(anyhow::Error::msg)?;
            let c = s.compile_active(&doms).map_err(|d| {
                print_diag(&d);
                anyhow::anyhow!("the active policy does not compile against the current domains")
            })?;
            println!("{from} -> {to}");
            let mut any = false;
            for n in c.net.iter().filter(|n| &n.from == from && &n.to == to) {
                any = true;
                println!(
                    "  network {:<10} allowed by rule at line {}",
                    n.service.to_string(),
                    n.rule_line
                );
            }
            for k in ServiceKind::ALL {
                let (d, l) = c.decide(from, to, k);
                println!(
                    "  {:<10} {:<5} {}",
                    k,
                    d,
                    l.map(|l| format!("rule at line {l}"))
                        .unwrap_or_else(|| "default deny".into())
                );
                any |= d != Decision::Deny;
            }
            if !any {
                println!("  everything else: denied (default)");
            }
        }
        PolicyCommands::Audit { count, verify } => {
            let a = AuditLog::new(&paths.audit);
            if *verify {
                match a.verify() {
                    Ok(n) => println!("audit chain intact ({n} entries)"),
                    Err(l) => bail!("audit chain broken at line {l}"),
                }
            } else {
                for e in a.read(*count, 0)? {
                    println!(
                        "{} #{} {} {}->{} {} {} via {} {}",
                        e.ts, e.seq, e.kind, e.from, e.to, e.service, e.decision, e.via, e.detail
                    );
                }
            }
        }
        PolicyCommands::Remove => {
            s.remove_all().map_err(anyhow::Error::msg)?;
            println!("enforcement tables removed");
        }
    }
    Ok(())
}

unsafe fn libc_getuid() -> u32 {
    extern "C" {
        fn getuid() -> u32;
    }
    getuid()
}

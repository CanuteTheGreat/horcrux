//! registry-order: 310
//! `horcrux config merge` and `horcrux update`: local host commands (root, no login).
//!
//! * `horcrux config merge [--dry-run] [--revert] [--status] [--json]` merges the shipped default of
//!   `/etc/horcrux/config.toml` into the live file (three-way; the admin's values stay, a backup is
//!   taken first, an invalid result changes nothing). The work is done by `horcrux-api config-merge`.
//! * `horcrux update` runs the same update the nightly job does (`horcrux-autoupdate run`, else
//!   `emerge -uUND --with-bdeps=y @world`) and then the config merge, so no protected `._cfg` file is
//!   left waiting for `etc-update`.
use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use std::process::Command;

#[derive(clap::Subcommand)]
pub enum UpdatesCommands {
    /// Track, policy, newest version of each track, installed build, last check and next run (the default)
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Choose the track and/or what may be installed
    Set {
        /// stable (releases), testing (release candidates) or daily (main)
        #[arg(long)]
        track: Option<String>,
        /// none (nothing is installed or checked automatically), in-series (only inside the installed series) or all
        #[arg(long)]
        updates: Option<String>,
    },
    /// Check now: sync the Horcrux overlay and show what an update would install (works under None)
    Check,
}

#[derive(clap::Subcommand)]
pub enum ConfigCommands {
    /// Merge the shipped default /etc/horcrux/config.toml into the live file (keeps your values, backs up first)
    Merge {
        /// Show what would change (diff + report), write nothing
        #[arg(long)]
        dry_run: bool,
        /// Restore the backup the last merge took
        #[arg(long)]
        revert: bool,
        /// Show the report of the last merge
        #[arg(long)]
        status: bool,
        /// Machine-readable report
        #[arg(long)]
        json: bool,
    },
}

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Configuration files of this host (merge the shipped defaults after an update)
    Config {
        #[command(subcommand)]
        command: ConfigCommands,
    },
    /// Update this host (the nightly update job, then the config merge)
    Update {
        /// Do not run the configuration merge afterwards
        #[arg(long)]
        no_config_merge: bool,
    },
    /// Update track and policy of this host: which builds it follows and what may be installed (works without the web service)
    Updates {
        #[command(subcommand)]
        command: Option<UpdatesCommands>,
    },
}

impl crate::commands::Area for Cmd {
    fn local(&self, output: &str) -> Option<anyhow::Result<()>> {
        let _ = output;
        match self {
            Cmd::Config {
                command:
                    ConfigCommands::Merge {
                        dry_run,
                        revert,
                        status,
                        json,
                    },
            } => Some(config_merge(*dry_run, *revert, *status, *json)),
            Cmd::Update { no_config_merge } => Some(update(*no_config_merge)),
            Cmd::Updates { command } => Some(match command {
                None => updates_status(false),
                Some(UpdatesCommands::Status { json }) => updates_status(*json),
                Some(UpdatesCommands::Set { track, updates }) => {
                    updates_set(track.as_deref(), updates.as_deref())
                }
                Some(UpdatesCommands::Check) => updates_check(),
            }),
        }
    }
    async fn run(self, _ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        unreachable!("handled by `local`, before the API client is built")
    }
}


/// `horcrux-api`: next to this binary, else on PATH.
fn api_binary() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("horcrux-api")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("horcrux-api"))
}

/// The argument list handed to `horcrux-api config-merge`.
pub fn merge_args(dry_run: bool, revert: bool, status: bool, json: bool) -> Vec<String> {
    let mut a = vec!["config-merge".to_string()];
    for (on, flag) in [
        (dry_run, "--dry-run"),
        (revert, "--revert"),
        (status, "--status"),
        (json, "--json"),
    ] {
        if on {
            a.push(flag.into());
        }
    }
    a
}

pub fn config_merge(dry_run: bool, revert: bool, status: bool, json: bool) -> Result<()> {
    if [dry_run, revert, status].iter().filter(|b| **b).count() > 1 {
        bail!("use only one of --dry-run, --revert, --status");
    }
    let s = Command::new(api_binary())
        .args(merge_args(dry_run, revert, status, json))
        .status()
        .context("cannot run horcrux-api (is the Horcrux manager installed?)")?;
    if !s.success() {
        std::process::exit(s.code().unwrap_or(1));
    }
    Ok(())
}

fn on_path(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

/// The update command line: (program, args).
pub fn update_command(has_autoupdate: bool) -> (&'static str, Vec<&'static str>) {
    if has_autoupdate {
        ("horcrux-autoupdate", vec!["run"])
    } else {
        (
            "emerge",
            vec![
                "--ask=n",
                "--update",
                "--changed-use",
                "--newuse",
                "--deep",
                "--with-bdeps=y",
                "@world",
            ],
        )
    }
}

/// The arguments of `horcrux-api update-policy set`.
pub fn set_args(track: Option<&str>, updates: Option<&str>) -> Vec<String> {
    let mut a = vec!["update-policy".to_string(), "set".to_string()];
    if let Some(t) = track {
        a.extend(["--track".into(), t.into()]);
    }
    if let Some(u) = updates {
        a.extend(["--updates".into(), u.into()]);
    }
    a
}

fn policy_tool() -> Result<&'static str> {
    if on_path("horcrux-update-policy")
        || std::path::Path::new("/usr/sbin/horcrux-update-policy").is_file()
    {
        Ok("horcrux-update-policy")
    } else {
        bail!("the update policy tool is not installed (sys-apps/horcrux-autoupdate)")
    }
}

fn run_ok(mut c: Command, what: &str) -> Result<()> {
    let s = c.status().with_context(|| format!("cannot run {what}"))?;
    if !s.success() {
        std::process::exit(s.code().unwrap_or(1));
    }
    Ok(())
}

/// `horcrux updates [status]`: track, policy, versions, last check, next run (no web service needed).
pub fn updates_status(json: bool) -> Result<()> {
    let mut c = Command::new(
        std::env::var("HX_UP_TOOL")
            .unwrap_or_else(|_| policy_tool().unwrap_or("horcrux-update-policy").into()),
    );
    c.arg("status");
    if json {
        c.arg("--json");
    }
    run_ok(c, "horcrux-update-policy")
}

/// `horcrux updates set --track X --updates Y`
pub fn updates_set(track: Option<&str>, updates: Option<&str>) -> Result<()> {
    if track.is_none() && updates.is_none() {
        bail!("nothing to set: give --track and/or --updates");
    }
    let mut c = Command::new(api_binary());
    c.args(set_args(track, updates));
    run_ok(c, "horcrux-api")
}

/// `horcrux updates check`: the manual Check, which works under None.
pub fn updates_check() -> Result<()> {
    let mut c = Command::new(policy_tool()?);
    c.arg("check");
    run_ok(c, "horcrux-update-policy")
}

pub fn update(skip_merge: bool) -> Result<()> {
    let (prog, args) = update_command(on_path("horcrux-autoupdate"));
    println!("running: {prog} {}", args.join(" "));
    let rc = Command::new(prog)
        .args(&args)
        .status()
        .with_context(|| format!("cannot run {prog}"))?;
    if !skip_merge {
        // merge even when the update failed half way: a package that did install may have left a new default
        let m = Command::new(api_binary())
            .args(merge_args(false, false, false, false))
            .status();
        if !matches!(m, Ok(s) if s.success()) {
            eprintln!("horcrux: the configuration merge did not complete; see `horcrux config merge --status`");
        }
    }
    if !rc.success() {
        std::process::exit(rc.code().unwrap_or(1));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_args_pass_only_the_chosen_flags() {
        assert_eq!(merge_args(false, false, false, false), ["config-merge"]);
        assert_eq!(
            merge_args(true, false, false, true),
            ["config-merge", "--dry-run", "--json"]
        );
        assert_eq!(
            merge_args(false, true, false, false),
            ["config-merge", "--revert"]
        );
    }

    #[test]
    fn set_passes_only_the_chosen_settings() {
        assert_eq!(
            set_args(Some("stable"), None),
            ["update-policy", "set", "--track", "stable"]
        );
        assert_eq!(
            set_args(None, Some("in-series")),
            ["update-policy", "set", "--updates", "in-series"]
        );
    }

    #[test]
    fn update_prefers_the_autoupdate_job_else_the_world_update() {
        assert_eq!(update_command(true).0, "horcrux-autoupdate");
        let (p, a) = update_command(false);
        assert_eq!(p, "emerge");
        assert!(a.contains(&"@world") && a.contains(&"--with-bdeps=y"));
    }
}

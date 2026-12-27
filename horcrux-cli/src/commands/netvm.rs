//! `horcrux netvm`: the Occlumency net service VM on THIS machine (docs/NETVM.md). Local only, like `horcrux role`: it reads the supervisor's published
//! state under /run and signals the supervisor daemon; it needs no manager and no login. Nothing here starts anything on a host without
//! /etc/horcrux/occlumency/netvm.toml.

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use horcrux_netvm::config::{Config, CONFIG_PATH};
use horcrux_netvm::status::{self, State};
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub enum NetvmCommands {
    /// State of the net VM: up, restarting, failed (stays down after too many crashes), the zones and the last crash
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Check a netvm.toml (default /etc/horcrux/occlumency/netvm.toml) without touching anything
    CheckConfig { file: Option<PathBuf> },
    /// Write /etc/horcrux/occlumency/netvm.toml for a card that the role has already claimed (devices.list). Starts nothing.
    Setup {
        /// PCI address of the uplink NIC (must be listed in /etc/horcrux/occlumency/devices.list)
        #[arg(long = "nic", required = true)]
        nics: Vec<String>,
        #[arg(long = "zone")]
        zones: Vec<String>,
        /// also enable the update proxy
        #[arg(long)]
        update_proxy: bool,
        #[arg(long, hide = true, default_value = CONFIG_PATH)]
        config: PathBuf,
        #[arg(
            long,
            hide = true,
            default_value = "/etc/horcrux/occlumency/devices.list"
        )]
        devices: PathBuf,
    },
    /// The supervisor itself (what the OpenRC script and the systemd unit run). Exits 0 at once on a host with no netvm.toml.
    Run {
        #[arg(long, default_value = CONFIG_PATH)]
        config: PathBuf,
    },
    /// Kill the net VM and start a fresh one; gives the restart budget back (domains are not touched)
    Restart,
    /// Stop the net VM and keep it down (the domains then have no network at all)
    Stop,
    /// Update proxy: verified bundles, ask the net VM to fetch one
    Update {
        #[command(subcommand)]
        command: UpdateCommands,
    },
}

#[derive(Subcommand)]
pub enum UpdateCommands {
    /// Verified bundles in the spool (the host verified signature and hashes before they got here)
    List,
    /// Directory of the newest verified bundle (PKGDIR for `emerge --usepkgonly`); exit 1 when there is none
    Path,
    /// Ask the net VM to fetch <upstream>/bundle.hxub and push it; the host verifies it. Prints the host's verdict.
    Fetch {
        /// a different file name below the configured upstream
        #[arg(long, default_value = "bundle.hxub")]
        name: String,
    },
}

fn load(path: &Path) -> Result<Config> {
    match Config::load(&path.to_string_lossy()).map_err(|e| anyhow::anyhow!(e))? {
        Some(c) => Ok(c),
        None => bail!(
            "{} does not exist: this host has no net VM configured (see `horcrux netvm setup`)",
            path.display()
        ),
    }
}

fn signal_supervisor(sig: i32) -> Result<()> {
    let p = Path::new(status::RUN_DIR).join("netvmd.pid");
    let pid: i32 = std::fs::read_to_string(&p)
        .with_context(|| format!("{}: is horcrux-netvm running?", p.display()))?
        .trim()
        .parse()?;
    // SAFETY: plain kill(2) on the supervisor's pid from its own pidfile
    if unsafe { libc::kill(pid, sig) } != 0 {
        bail!(
            "cannot signal the supervisor (pid {pid}): {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

pub fn run(cmd: &NetvmCommands) -> Result<()> {
    match cmd {
        NetvmCommands::Status { json } => {
            let cfg = Config::load(CONFIG_PATH).map_err(|e| anyhow::anyhow!(e))?;
            let st = status::read_status(Path::new(status::RUN_DIR));
            if *json {
                println!(
                    "{}",
                    serde_json::json!({"configured": cfg.is_some(), "enabled": cfg.as_ref().map(|c| c.netvm.enabled), "status": st})
                );
                return Ok(());
            }
            let Some(cfg) = cfg else {
                println!("net VM: not configured on this host (no {CONFIG_PATH}); the host keeps its own network, nothing is changed");
                return Ok(());
            };
            println!(
                "net VM: {} zones: {}",
                if cfg.netvm.enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                cfg.netvm.zones.join(", ")
            );
            match st {
                None => println!("state: no supervisor status (horcrux-netvm is not running)"),
                Some(s) => {
                    let line = match &s.state {
                        State::Up => "UP".to_string(),
                        State::Starting => "starting".into(),
                        State::Hung { since } => format!("HUNG (silent since {since})"),
                        State::Backoff { until, reason } => {
                            format!("restarting at {until}: {reason}")
                        }
                        State::Failed { reason } => {
                            format!("FAILED, stays down (domains have no network): {reason}")
                        }
                        State::Stopped => "stopped on request".into(),
                        State::Disabled => "disabled".into(),
                    };
                    println!("state: {line}");
                    println!("restarts: {} in the last hour, {} total; isolated (unprivileged + seccomp): {}", s.restarts_last_hour, s.total_restarts, s.isolated.map(|b| b.to_string()).unwrap_or("-".into()));
                    if let Some(c) = s.last_crash {
                        println!("last crash: at {}: {}", c.at, c.reason);
                    }
                }
            }
            Ok(())
        }
        NetvmCommands::CheckConfig { file } => {
            let p = file.clone().unwrap_or_else(|| PathBuf::from(CONFIG_PATH));
            let c = load(&p)?;
            println!(
                "{}: ok ({} zone(s), {} uplink card(s), update proxy {})",
                p.display(),
                c.netvm.zones.len(),
                c.netvm.nics.len(),
                if c.update_proxy.enabled { "on" } else { "off" }
            );
            Ok(())
        }
        NetvmCommands::Setup {
            nics,
            zones,
            update_proxy,
            config,
            devices,
        } => {
            let claimed = std::fs::read_to_string(devices).with_context(|| {
                format!(
                    "{}: the role has not claimed any device (run `horcrux role` first)",
                    devices.display()
                )
            })?;
            for n in nics {
                if !claimed
                    .lines()
                    .map(|l| l.split_whitespace().next().unwrap_or(""))
                    .any(|a| a == n)
                {
                    bail!("{n} is not in {}: claim it with the Occlumency role first, the net VM only receives cards the host never drove", devices.display());
                }
            }
            if config.exists() {
                bail!(
                    "{} already exists; edit it, or remove it first",
                    config.display()
                );
            }
            let zones = if zones.is_empty() {
                vec!["work".to_string(), "personal".into(), "untrusted".into()]
            } else {
                zones.clone()
            };
            let text = format!(
                "# written by `horcrux netvm setup`; docs/NETVM.md\n[netvm]\nenabled = true\nnics = [{}]\nzones = [{}]\n\n[update_proxy]\nenabled = {}\n",
                nics.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(", "),
                zones.iter().map(|z| format!("\"{z}\"")).collect::<Vec<_>>().join(", "),
                update_proxy
            );
            Config::parse(&text).map_err(|e| anyhow::anyhow!(e))?;
            if let Some(d) = config.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(config, text)?;
            println!("wrote {}. Nothing was started. Enable the service yourself:\n  OpenRC:  rc-update add horcrux-netvm default && rc-service horcrux-netvm start\n  systemd: systemctl enable --now horcrux-netvm", config.display());
            Ok(())
        }
        NetvmCommands::Run { config } => {
            match horcrux_netvm::real::run(&config.to_string_lossy()) {
                Ok(()) => Ok(()),
                // not configured / disabled: a host that did not choose the role is not an error (the service may be installed but idle)
                Err(e) if e.contains("does not exist") || e.contains("enabled is false") => {
                    eprintln!("horcrux netvm run: {e}");
                    Ok(())
                }
                Err(e) => bail!(e),
            }
        }
        NetvmCommands::Restart => signal_supervisor(libc::SIGUSR1)
            .map(|_| println!("restart requested; the domains are not touched")),
        NetvmCommands::Stop => signal_supervisor(libc::SIGUSR2).map(|_| {
            println!(
                "stop requested; the domains now have no network until `horcrux netvm restart`"
            )
        }),
        NetvmCommands::Update { command } => {
            let c = load(Path::new(CONFIG_PATH))?;
            if !c.update_proxy.enabled {
                bail!("update_proxy.enabled is false in {CONFIG_PATH}");
            }
            match command {
                UpdateCommands::List => {
                    let v = c.update_proxy.spool.join("verified");
                    let mut names: Vec<String> = std::fs::read_dir(&v)
                        .map(|d| {
                            d.flatten()
                                .map(|e| e.file_name().to_string_lossy().into_owned())
                                .collect()
                        })
                        .unwrap_or_default();
                    names.sort();
                    if names.is_empty() {
                        println!("no verified bundle in {}", v.display());
                    }
                    for n in names {
                        println!("{n}  {}", v.join(&n).display());
                    }
                    Ok(())
                }
                UpdateCommands::Path => {
                    match horcrux_netvm::bundle::latest_verified(&c.update_proxy.spool) {
                        Some(p) => {
                            println!("{}", p.display());
                            Ok(())
                        }
                        None => bail!("no verified bundle"),
                    }
                }
                UpdateCommands::Fetch { name } => {
                    if name.contains('/') || name.starts_with('.') {
                        bail!("--name is a file name below the upstream, not a path");
                    }
                    let url = format!("{}/{}", c.update_proxy.upstream.trim_end_matches('/'), name);
                    let before = horcrux_netvm::bundle::latest_verified(&c.update_proxy.spool);
                    let ans = horcrux_netvm::vsock::request_fetch(
                        &url,
                        std::time::Duration::from_secs(3600),
                    )
                    .context("the net VM did not answer (is it up? `horcrux netvm status`)")?;
                    println!("net VM: {ans}");
                    let after = horcrux_netvm::bundle::latest_verified(&c.update_proxy.spool);
                    if after != before {
                        println!("verified by the host: {}", after.unwrap().display());
                        Ok(())
                    } else {
                        bail!("the host did not accept a new bundle (see the update proxy log)");
                    }
                }
            }
        }
    }
}

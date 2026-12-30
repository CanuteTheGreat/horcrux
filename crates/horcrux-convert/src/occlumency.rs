//! `server -> occlumency` adapter, FRESH INSTALLS ONLY (milestone M1). It runs on the shared engine, so it has the
//! rollback contract: a boot environment snapshot first, every file it writes removed again by `rollback`, and a stop at
//! `awaiting-reboot` (the claim takes effect at the next boot; the tool never reboots).
//!
//! In-place conversion of a host that has guests (adoption, cut-over, cluster rolling) is milestone M3; the guard
//! `role.fresh_install` refuses such a host here.
//!
//! All host effects go through [`Runner`] (commands) and the probe root (files), so tests run it against a temp directory
//! and a recording runner.

use crate::engine::{Adapter, StageCtx};
use crate::plan::Change;
use crate::preflight::Check;
use crate::probe::Probe;
use crate::role::{self, RoleConfig};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub trait Runner: Send {
    fn run(&mut self, argv: &[&str]) -> Result<String, String>;
}

/// Runs the commands for real.
pub struct Sh;

impl Runner for Sh {
    fn run(&mut self, argv: &[&str]) -> Result<String, String> {
        let o = std::process::Command::new(argv[0])
            .args(&argv[1..])
            .output()
            .map_err(|e| format!("{}: {e}", argv[0]))?;
        let out = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if o.status.success() {
            Ok(out)
        } else {
            Err(format!(
                "{} failed: {}",
                argv.join(" "),
                String::from_utf8_lossy(&o.stderr).trim()
            ))
        }
    }
}

/// Records commands instead of running them (tests, `--dry-run`).
#[derive(Clone, Default)]
pub struct Recorder(pub Arc<Mutex<Vec<String>>>);

impl Runner for Recorder {
    fn run(&mut self, argv: &[&str]) -> Result<String, String> {
        self.0.lock().unwrap().push(argv.join(" "));
        Ok(String::new())
    }
}

/// The packages `--emerge` installs, as plain atoms: `emerge --usepkgonly` of the set `@horcrux-occlumency` failed on every host ("There are no sets to satisfy
/// 'horcrux-occlumency'"), because the set file lives in the repository and nothing installs it where Portage reads sets (found by the whole-path lane).
/// `horcrux-occlumency` pulls in the kernel fragment and the boot-environment tool; they are named anyway so the command does not depend on that.
pub const ROLE_PACKAGES: [&str; 3] = [
    "sys-apps/horcrux-occlumency",
    "sys-kernel/horcrux-occlumency-kconfig",
    "sys-apps/horcrux-be",
];

pub struct FreshInstall<R: Runner> {
    pub cfg: RoleConfig,
    pub runner: R,
    /// `pre-role-<ts>`
    pub snap: String,
    /// Install the role packages (`ROLE_PACKAGES`, `emerge --usepkgonly`) in the `stage` step (otherwise they must be installed).
    pub emerge: bool,
    root: PathBuf,
}

impl<R: Runner> FreshInstall<R> {
    pub fn new(root: impl Into<PathBuf>, cfg: RoleConfig, runner: R, emerge: bool) -> Self {
        FreshInstall {
            cfg,
            runner,
            snap: format!("pre-role-{}", crate::state::now()),
            emerge,
            root: root.into(),
        }
    }
    fn probe(&self) -> Probe {
        Probe::new(&self.root)
    }
    fn systemd(&self) -> bool {
        self.probe().exists("/run/systemd/system")
    }
    fn write(&self, rel: &str, text: &str) -> Result<(), String> {
        crate::state::write_atomic(&self.probe().path(rel), text.as_bytes())
            .map_err(|e| format!("{rel}: {e}"))
    }
    fn remove(&self, rel: &str) {
        let _ = std::fs::remove_file(self.probe().path(rel));
    }
    fn running_be(&self) -> Option<String> {
        let c = self.probe().read("/proc/cmdline")?;
        let r = c
            .split_whitespace()
            .find_map(|w| w.strip_prefix("root=ZFS="))?;
        r.rsplit('/').next().map(str::to_string)
    }
}

const FILES: [&str; 5] = [
    role::DEVICES_TOML,
    role::DEVICES_LIST,
    role::CMDLINE_FILE,
    role::DRACUT_CONF,
    role::BLOCKED_FILE,
];

impl<R: Runner> Adapter for FreshInstall<R> {
    fn product(&self) -> &str {
        "horcrux"
    }
    fn from(&self) -> &str {
        "server"
    }
    fn to(&self) -> &str {
        "occlumency"
    }

    fn preflight(&self, probe: &Probe) -> Vec<Check> {
        role::preflight_checks(probe, &self.cfg)
    }

    fn plan(&self, _checks: &[Check]) -> Vec<Change> {
        let p = self.probe();
        let mut v = vec![Change::new(
            "snapshot",
            format!("boot environment {}", self.snap),
            "taken and pinned before anything changes",
        )];
        if self.emerge {
            v.push(Change::new(
                "package",
                ROLE_PACKAGES.join(" "),
                "emerge --usepkgonly (role meta package, kernel fragment, boot-environment tool)",
            ));
        }
        for d in &role::plan_claims(&p, &self.cfg).device {
            v.push(Change::new(
                "claim",
                &d.addr,
                format!(
                    "{} {:?} -> {} service VM, bound to vfio-pci from the initramfs",
                    d.id, d.class, d.service
                ),
            ));
        }
        v.push(Change::new("file", role::ROLE_FILE, "role = occlumency"));
        v.push(Change::new(
            "file",
            role::DEVICES_TOML,
            "claim list (+ devices.list for the initramfs hook)",
        ));
        v.push(Change::new(
            "file",
            role::CMDLINE_FILE,
            format!("kernel command line: {}", role::STRICT_CMDLINE),
        ));
        v.push(Change::new(
            "file",
            role::DRACUT_CONF,
            "dracut module horcrux-vfio, then dracut --regenerate-all and horcrux-be sync",
        ));
        v.push(Change::new(
            "service",
            "sshd",
            "disabled at boot (not stopped)",
        ));
        v.push(Change::new(
            "reboot",
            "host",
            "required for the claim to take effect; never done by the tool",
        ));
        if self.cfg.accept_network_loss
            && self.cfg.claim.contains(&crate::preflight::DeviceClass::Net)
        {
            v.push(Change::new("network", "host", "LOSES its network: the claimed NICs go to the net service VM, which serves the domains only, so no NIC is left for the host"));
        }
        v
    }

    fn downtime(&self) -> Vec<String> {
        vec!["host: one reboot; there are no guests on a fresh install".into()]
    }

    fn snapshot(&mut self, ctx: &mut StageCtx) -> Result<(), String> {
        let out = self.runner.run(&["horcrux-be", "snapshot", &self.snap])?;
        let name = out
            .lines()
            .last()
            .and_then(|l| l.strip_prefix("snapshot "))
            .map(|s| s.rsplit('/').next().unwrap_or(s).to_string());
        let be = name
            .or_else(|| self.running_be().map(|b| format!("{b}@{}", self.snap)))
            .unwrap_or_else(|| self.snap.clone());
        self.runner.run(&["horcrux-be", "pin", &be])?;
        ctx.state.be_names.push(be);
        Ok(())
    }

    fn stage(&mut self, _ctx: &mut StageCtx) -> Result<(), String> {
        if self.emerge {
            let mut argv = vec!["emerge", "--usepkgonly", "--noreplace", "--quiet"];
            argv.extend(ROLE_PACKAGES);
            self.runner.run(&argv)?;
        }
        if !self.probe().exists(role::DRACUT_MODULE) {
            return Err(format!(
                "{} is missing: install the role first (emerge --usepkgonly sys-apps/horcrux-occlumency)",
                role::DRACUT_MODULE
            ));
        }
        Ok(())
    }

    fn apply_stages(&self) -> Vec<String> {
        vec!["write-config".into(), "initramfs".into(), "services".into()]
    }

    fn apply(&mut self, stage: &str, ctx: &mut StageCtx) -> Result<(), String> {
        match stage {
            "write-config" => {
                let p = self.probe();
                let claims = role::plan_claims(&p, &self.cfg);
                self.write(role::ROLE_FILE, &self.cfg.to_toml())?;
                self.write(role::DEVICES_TOML, &role::render_devices_toml(&claims))?;
                self.write(role::DEVICES_LIST, &role::render_devices_list(&claims))?;
                self.write(role::CMDLINE_FILE, &role::render_cmdline())?;
                self.write(role::DRACUT_CONF, &role::render_dracut_conf())?;
                self.remove(role::BLOCKED_FILE);
                ctx.state.claims = claims
                    .device
                    .iter()
                    .map(|d| crate::state::Claim {
                        device: d.addr.clone(),
                        service: d.service.clone(),
                    })
                    .collect();
                Ok(())
            }
            "initramfs" => {
                self.runner
                    .run(&["dracut", "--regenerate-all", "--force"])?;
                self.runner.run(&["horcrux-be", "sync"])?;
                Ok(())
            }
            "services" => {
                let was = if self.systemd() {
                    self.runner
                        .run(&["systemctl", "is-enabled", "sshd.service"])
                        .is_ok()
                } else {
                    self.runner
                        .run(&["rc-update", "show", "default"])
                        .map(|o| o.lines().any(|l| l.trim_start().starts_with("sshd")))
                        .unwrap_or(false)
                };
                if was {
                    self.write("/etc/horcrux/occlumency/sshd-was-enabled", "1\n")?;
                    if self.systemd() {
                        self.runner.run(&["systemctl", "disable", "sshd.service"])?;
                    } else {
                        self.runner.run(&["rc-update", "del", "sshd", "default"])?;
                    }
                }
                Ok(())
            }
            other => Err(format!("unknown stage {other}")),
        }
    }

    fn reboot_after(&self) -> Option<String> {
        Some("services".into())
    }

    fn verify(&mut self, _ctx: &mut StageCtx) -> Result<(), String> {
        let st = role::status(&self.probe());
        if st.state == "active" {
            Ok(())
        } else {
            Err(format!(
                "role state is {} after the reboot: {}",
                st.state,
                st.claims
                    .iter()
                    .filter(|c| !c.claimed)
                    .map(|c| c.addr.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        }
    }

    fn rollback(&mut self, stage: &str, _ctx: &mut StageCtx) -> Result<(), String> {
        match stage {
            "services" => {
                if self
                    .probe()
                    .exists("/etc/horcrux/occlumency/sshd-was-enabled")
                {
                    if self.systemd() {
                        self.runner.run(&["systemctl", "enable", "sshd.service"])?;
                    } else {
                        self.runner.run(&["rc-update", "add", "sshd", "default"])?;
                    }
                    self.remove("/etc/horcrux/occlumency/sshd-was-enabled");
                }
                Ok(())
            }
            // the config removal regenerates the initramfs itself: it must run after the files are gone
            "initramfs" => Ok(()),
            "write-config" => {
                let had = FILES.iter().any(|f| self.probe().exists(f));
                for f in FILES {
                    self.remove(f);
                }
                if had {
                    self.runner
                        .run(&["dracut", "--regenerate-all", "--force"])?;
                    self.runner.run(&["horcrux-be", "sync"])?;
                }
                // role.toml stays only when the installer wrote it as the request; the CLI's own write goes away
                if self.cfg.source != "installer" {
                    self.remove(role::ROLE_FILE);
                }
                Ok(())
            }
            // the snapshot is kept (pinned): nothing deletes the old boot environment for seven days
            "snapshot" | "stage" | "verify" => Ok(()),
            other => Err(format!("unknown stage {other}")),
        }
    }
}

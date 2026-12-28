//! The production [`Backend`]: starts the net VM through the existing unprivileged launcher. Feature `supervisor` (pulls in horcrux-vm).

use crate::config::{Config, NETVM_CID, VSOCK_PORT_STATUS};
use crate::qemu::{args, Paths};
use crate::status::{self, NetvmJson, Port};
use crate::supervisor::{Backend, Cmd};
use crate::vsock::{serve_update, vsock_request};
use crate::zones::{self, System};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

pub const SUPERVISOR_PID: &str = "netvmd.pid";
static CMD: AtomicU32 = AtomicU32::new(0);
extern "C" fn on_sig(sig: libc::c_int) {
    let v = match sig {
        libc::SIGUSR1 => 1,
        libc::SIGUSR2 => 2,
        _ => 3,
    };
    CMD.store(v, Ordering::SeqCst);
}
pub fn install_signal_handlers() {
    // SAFETY: the handler only stores into an atomic
    unsafe {
        for s in [libc::SIGUSR1, libc::SIGUSR2, libc::SIGTERM, libc::SIGINT] {
            libc::signal(
                s,
                on_sig as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
        }
    }
}

pub struct Real {
    pub cfg: Config,
    pub paths: Paths,
    sys: System,
    isolated: Option<bool>,
    logged_state: String,
    logged_isolate_error: bool,
}

impl Real {
    /// Adopt the packaged image when it is newer and valid, then return the kernel and initrd of the ACTIVE verified image (verified again now).
    /// A packaged image that fails verification is logged with the real reason and the active one keeps being used.
    fn package_image(&self) -> Result<(PathBuf, PathBuf), String> {
        let key = std::fs::read(&self.cfg.update_proxy.trust_key).map_err(|e| {
            format!(
                "trust key {}: {e}",
                self.cfg.update_proxy.trust_key.display()
            )
        })?;
        let keys = crate::pgp::parse_keys(&key).map_err(|e| e.to_string())?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let store = crate::image::Store::new(&self.cfg.netvm.image_store);
        match store.adopt(&self.cfg.netvm.image_dir, &keys, now) {
            Ok(v) => eprintln!(
                "horcrux-netvm: image {} verified ({})",
                v.created, v.fingerprint
            ),
            Err(e) => eprintln!("horcrux-netvm: packaged image refused: {e}"),
        }
        let (dir, v) = store
            .active(&keys, now)
            .map_err(|e| format!("no verified net VM image: {e}"))?;
        let kernel = if v.files.iter().any(|f| f.name == "vmlinuz") {
            dir.join("vmlinuz")
        } else {
            self.cfg.netvm.kernel.clone()
        };
        Ok((kernel, dir.join(crate::image::INITRD)))
    }
}

impl Real {
    pub fn new(cfg: Config, paths: Paths) -> std::io::Result<Real> {
        Ok(Real {
            cfg,
            paths,
            sys: System,
            logged_state: String::new(),
            logged_isolate_error: false,
            isolated: None,
        })
    }
    fn qemu_binary() -> String {
        std::env::var("HORCRUX_QEMU_BIN").unwrap_or_else(|_| "qemu-system-x86_64".into())
    }
    fn pid_from_file(&self) -> Option<u32> {
        std::fs::read_to_string(self.paths.pidfile())
            .ok()?
            .trim()
            .parse()
            .ok()
    }
    fn is_ours(pid: u32) -> bool {
        std::fs::read(format!("/proc/{pid}/cmdline"))
            .map(|c| String::from_utf8_lossy(&c).contains("hx-netvm"))
            .unwrap_or(false)
    }
}

impl Backend for Real {
    fn now(&mut self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    fn prepare_network(&mut self) -> Result<(), String> {
        for (i, z) in self.cfg.netvm.zones.iter().enumerate() {
            zones::ensure_bridge(&self.sys, z).map_err(|e| e.to_string())?;
            if self.cfg.netvm.admin_zone.as_deref() == Some(z.as_str()) {
                // the host's own address on the way in (the net VM is .1 and forwards the uplink's ssh and API ports to .2). Idempotent; a default
                // route through the net VM only when the host has none (the card it used to have is the net VM's now)
                let br = zones::zone_bridge(z).map_err(|e| e.to_string())?;
                let n = i + 1;
                let _ = zones::Runner::run(
                    &self.sys,
                    "ip",
                    &["addr", "replace", &format!("10.99.{n}.2/24"), "dev", &br],
                );
                let has_default =
                    zones::Runner::run(&self.sys, "ip", &["-4", "route", "show", "default"])
                        .map(|o| !o.trim().is_empty())
                        .unwrap_or(false);
                if !has_default {
                    let _ = zones::Runner::run(
                        &self.sys,
                        "ip",
                        &[
                            "route",
                            "add",
                            "default",
                            "via",
                            &format!("10.99.{n}.1"),
                            "dev",
                            &br,
                        ],
                    );
                }
            }
        }
        let rules = crate::nft::generate_with_admin(
            &self.cfg.netvm.zones,
            self.cfg.netvm.admin_zone.as_deref(),
        )
        .map_err(|e| e.to_string())?;
        let mut ch = std::process::Command::new("nft")
            .args(["-f", "-"])
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("nft: {e}"))?;
        ch.stdin
            .take()
            .unwrap()
            .write_all(rules.as_bytes())
            .map_err(|e| e.to_string())?;
        let o = ch.wait_with_output().map_err(|e| e.to_string())?;
        if !o.status.success() {
            return Err(format!(
                "nft: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ));
        }
        Ok(())
    }
    fn adopt(&mut self) -> Option<u32> {
        let pid = self.pid_from_file()?;
        (Path::new(&format!("/proc/{pid}")).exists() && Self::is_ours(pid)).then_some(pid)
    }
    fn start(&mut self) -> Result<u32, String> {
        use horcrux_vm::vm::{isolation, scope};
        let mut n = self.cfg.netvm.clone();
        if n.image_source == crate::config::ImageSource::Package {
            // the package's image is only a candidate: the host verifies it (signature with the pinned key, hashes, age) and boots ITS OWN copy
            let (kernel, initrd) = self.package_image()?;
            n.kernel = kernel;
            n.initrd = initrd;
        }
        for f in [&n.kernel, &n.initrd] {
            if !f.is_file() {
                return Err(format!(
                    "{} does not exist (the net VM image is not installed)",
                    f.display()
                ));
            }
        }
        for nic in &n.nics {
            let drv = std::fs::read_link(format!("/sys/bus/pci/devices/{nic}/driver"))
                .ok()
                .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()));
            if drv.as_deref() != Some("vfio-pci") {
                return Err(format!(
                    "{nic} is bound to {:?}, not vfio-pci (the M1 claim has not run)",
                    drv
                ));
            }
        }
        std::fs::create_dir_all(&self.paths.run).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&self.paths.log).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(self.paths.pidfile());
        let argv = args(&n, &self.paths);
        // the account first: its uid owns the taps
        let acct = isolation::account_for(&n.vm_id)
            .map_err(|e| format!("no account for the net VM: {e}"))?;
        for z in &n.zones {
            zones::add_netvm_port(&self.sys, z, acct.uid, acct.gid).map_err(|e| e.to_string())?;
        }
        let prepared = isolation::prepare(&n.vm_id, &argv);
        let binary = Self::qemu_binary();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.paths.qemu_log())
            .map_err(|e| e.to_string())?;
        // the prepared descriptors (pre-bound sockets, the VFIO group) must stay open until the launcher has run: dropping `prep` closes them
        // QEMU truncates the serial file when it opens it, a moment after the launcher returns: an old panic must not be read as this run's
        if self.paths.console().exists() {
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(self.paths.console());
        }
        let mut keep_open = None;
        let mut cmd = match prepared {
            Ok(prep) => {
                self.isolated = Some(true);
                let mut c =
                    isolation::command(&binary, &prep, |p| scope::command(&n.vm_id, "qemu", p));
                isolation::pass(&mut c, &prep);
                keep_open = Some(prep);
                c
            }
            Err(reason) => {
                self.isolated = Some(false);
                if !n.allow_unisolated {
                    return Err(format!("cannot start the net VM unprivileged ({reason}) and allow_unisolated is off: not starting it"));
                }
                let mut c = scope::command(&n.vm_id, "qemu", &binary);
                let mut a = argv.clone();
                a.push("-daemonize".into());
                c.args(a);
                c
            }
        };
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::from(log));
        // the std side of the command: `horcrux netvm run` is called from the CLI's own tokio runtime, where a second block_on panics
        // (found by the nested test)
        let st = cmd
            .as_std_mut()
            .status()
            .map_err(|e| format!("cannot run the launcher: {e}"))?;
        drop(keep_open);
        if !st.success() {
            return Err(format!("launcher exited with {st}"));
        }
        // QEMU is daemonized below setsid: wait for its pidfile
        for _ in 0..100 {
            if let Some(pid) = self.pid_from_file() {
                if Path::new(&format!("/proc/{pid}")).exists() {
                    return Ok(pid);
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let tail = std::fs::read_to_string(self.paths.qemu_log()).unwrap_or_default();
        Err(format!(
            "QEMU did not start: {}",
            tail.lines().last().unwrap_or("no output")
        ))
    }
    fn alive(&mut self, pid: u32) -> bool {
        // SAFETY: signal 0 only probes
        let exists = unsafe { libc::kill(pid as i32, 0) } == 0;
        exists && Self::is_ours(pid)
    }
    fn panicked(&mut self, _pid: u32) -> Option<String> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(self.paths.console()).ok()?;
        let len = f.metadata().ok()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(16 << 10))).ok()?;
        let mut b = Vec::new();
        f.take(16 << 10).read_to_end(&mut b).ok()?;
        panic_line(&String::from_utf8_lossy(&b))
    }
    fn exit_reason(&mut self, _pid: u32) -> String {
        let tail = std::fs::read_to_string(self.paths.qemu_log()).unwrap_or_default();
        let last = tail
            .lines()
            .rev()
            // warnings printed at every start (deprecated option spellings, a card without a reset method) are not the reason it ended
            .find(|l| {
                let t = l.trim();
                !t.is_empty()
                    && !t.contains("warning:")
                    && !t.starts_with("Please use")
                    && !t.contains("Cannot reset device")
            })
            .unwrap_or("no message: the guest crashed, rebooted or powered off");
        format!(
            "QEMU exited: {}",
            last.chars().take(160).collect::<String>()
        )
    }
    fn ping(&mut self) -> bool {
        vsock_request(
            NETVM_CID,
            VSOCK_PORT_STATUS,
            r#"{"op":"ping"}"#,
            Duration::from_secs(2),
        )
        .map(|a| a.contains("\"ok\":true") || a.contains("\"ok\": true"))
        .unwrap_or(false)
    }
    fn kill(&mut self, pid: u32) {
        // SAFETY: the pid is our own QEMU (checked by is_ours before every use)
        if Self::is_ours(pid) {
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
        let _ = std::fs::remove_file(self.paths.pidfile());
    }
    fn remove_ports(&mut self) {
        for z in &self.cfg.netvm.zones {
            let _ = zones::del_netvm_port(&self.sys, z);
        }
        horcrux_vm::vm::isolation::release(&self.cfg.netvm.vm_id);
    }
    fn isolate_domain_ports(&mut self) {
        for z in &self.cfg.netvm.zones {
            if let Err(e) = zones::isolate_domain_ports(&self.sys, z) {
                if !self.logged_isolate_error {
                    eprintln!("horcrux-netvmd: cannot isolate the domain ports of zone {z}: {e}");
                    self.logged_isolate_error = true;
                }
            }
        }
    }
    fn publish_up(&mut self, up: bool) {
        if up {
            let ports = self
                .cfg
                .netvm
                .zones
                .iter()
                .enumerate()
                .map(|(i, z)| Port {
                    ifname: zones::netvm_port(z).unwrap(),
                    mac: zones::netvm_mac(i + 1),
                    bridge: zones::zone_bridge(z).unwrap(),
                })
                .collect();
            let _ = status::publish_up(
                &self.paths.run,
                &NetvmJson {
                    cid: NETVM_CID,
                    ports,
                },
            );
        } else {
            status::retract_up(&self.paths.run);
        }
    }
    fn publish(&mut self, s: &status::Status) {
        // one line per state change in the supervisor's log (journal / the init script's log file), with the reason a restart or a failure carries
        let line = serde_json::to_string(&s.state).unwrap_or_default();
        if line != self.logged_state {
            eprintln!("horcrux-netvmd: state {line}");
            self.logged_state = line;
        }
        let _ = status::publish_status(&self.paths.run, s);
    }
    fn command(&mut self) -> Cmd {
        match CMD.swap(0, Ordering::SeqCst) {
            1 => Cmd::Restart,
            2 => Cmd::Stop,
            3 => Cmd::Exit,
            _ => Cmd::None,
        }
    }
    fn isolated(&mut self) -> Option<bool> {
        self.isolated
    }
}

/// `horcrux netvm run`: the whole supervisor. Returns when told to exit; the net VM keeps running (adopted at the next start).
pub fn run(cfg_path: &str) -> Result<(), String> {
    let Some(cfg) = Config::load(cfg_path)? else {
        return Err(format!(
            "{cfg_path} does not exist: no net VM is configured on this host, nothing to do"
        ));
    };
    if !cfg.netvm.enabled {
        return Err("netvm.enabled is false: nothing to do".into());
    }
    install_signal_handlers();
    let _ = std::fs::create_dir_all(crate::status::RUN_DIR);
    let _ = std::fs::write(
        Path::new(crate::status::RUN_DIR).join(SUPERVISOR_PID),
        std::process::id().to_string(),
    );
    if cfg.update_proxy.enabled {
        let key = std::fs::read(&cfg.update_proxy.trust_key)
            .map_err(|e| format!("trust key {}: {e}", cfg.update_proxy.trust_key.display()))?;
        let keys = crate::pgp::parse_keys(&key).map_err(|e| e.to_string())?;
        let c2 = cfg.clone();
        std::thread::spawn(move || {
            if let Err(e) = serve_update(&c2, keys) {
                eprintln!("horcrux-netvm: update proxy listener ended: {e}");
            }
        });
    }
    let mut real = Real::new(cfg.clone(), Paths::system()).map_err(|e| e.to_string())?;
    let _ = &mut real;
    let mut lp = crate::supervisor::Loop::new(real, cfg.netvm);
    while lp.tick() {
        lp.b.sleep_ms(500);
    }
    let _ = std::fs::remove_file(Path::new(crate::status::RUN_DIR).join(SUPERVISOR_PID));
    Ok(())
}

/// The kernel's own panic line in a console tail (`Kernel panic - not syncing: ...`).
pub fn panic_line(console: &str) -> Option<String> {
    console
        .lines()
        .rev()
        .find(|l| l.contains("Kernel panic - not syncing"))
        .map(|l| l.trim().chars().take(120).collect())
}

#[cfg(test)]
mod panic_tests {
    use super::panic_line;
    #[test]
    fn finds_the_panic_and_nothing_in_a_healthy_console() {
        let c = "netvm: ready\n[ 3.1] Kernel panic - not syncing: Attempted to kill init! exitcode=0x00007f00\n[ 3.2] ---[ end Kernel panic ]---\n";
        assert!(panic_line(c).unwrap().contains("Attempted to kill init"));
        assert!(panic_line("netvm: uplink address 10.0.2.15/24\nnetvm: ready\n").is_none());
    }
}

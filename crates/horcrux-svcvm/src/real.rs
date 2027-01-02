//! The daemon (`horcrux svcvm run`): supervises the USB VM and the audio VM with the net VM crate's restart state machine, polls the USB VM's device
//! list and applies the owner's policy, and relays the domains' sound to the audio VM. Feature `supervisor` (pulls in horcrux-vm).
//!
//! Fail closed: a VM that is down has no devices and no sound; nothing falls back to the host. A hostile VM can only make its own answers useless:
//! every answer is capped and validated (`proto`), and the host never takes a name, path or decision from it.

use crate::audio::{self, Admit};
use crate::config::*;
use crate::proto;
use crate::qemu::{args, Kind, Paths};
use crate::store::{PendingKind, Store};
use crate::usb::{self, Action, Runtime};
use horcrux_netvm::config::{ImageSource, Netvm};
use horcrux_netvm::status::{self, Status};
use horcrux_netvm::supervisor::{Backend, Cmd, Loop};
use horcrux_netvm::vsock::{
    set_timeouts, vsock_connect, vsock_request, vsock_request_cap, VsockListener,
};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static CMD: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
static EXIT: AtomicBool = AtomicBool::new(false);
extern "C" fn on_sig(sig: libc::c_int) {
    let v = match sig {
        libc::SIGUSR1 => 1,
        libc::SIGUSR2 => 2,
        _ => 3,
    };
    if v == 3 {
        EXIT.store(true, Ordering::SeqCst);
    }
    for c in &CMD {
        c.store(v, Ordering::SeqCst);
    }
}
pub fn install_signal_handlers() {
    // SAFETY: the handler only stores into atomics
    unsafe {
        for s in [libc::SIGUSR1, libc::SIGUSR2, libc::SIGTERM, libc::SIGINT] {
            libc::signal(
                s,
                on_sig as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
        }
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub struct Real {
    pub kind: Kind,
    pub vm: Vm,
    pub paths: Paths,
    /// the pinned release key(s) a packaged image is verified with (svcvm.toml `trust_key`)
    pub trust_key: std::path::PathBuf,
    isolated: Option<bool>,
    logged_state: String,
}

impl Real {
    pub fn new(kind: Kind, vm: Vm, paths: Paths, trust_key: std::path::PathBuf) -> Real {
        Real {
            kind,
            vm,
            paths,
            trust_key,
            isolated: None,
            logged_state: String::new(),
        }
    }
    fn idx(&self) -> usize {
        match self.kind {
            Kind::Usb => 0,
            Kind::Audio => 1,
        }
    }
    fn pid_from_file(&self) -> Option<u32> {
        std::fs::read_to_string(self.paths.pidfile(self.kind))
            .ok()?
            .trim()
            .parse()
            .ok()
    }
    fn is_ours(&self, pid: u32) -> bool {
        std::fs::read(format!("/proc/{pid}/cmdline"))
            .map(|c| String::from_utf8_lossy(&c).contains(self.kind.process()))
            .unwrap_or(false)
    }
    /// What the owner is told about the image: `<run>/<vm>-image.json`, read by `status`, the API and the page.
    fn publish_image(&self, ok: Option<&horcrux_netvm::image::Active>, failed: Option<&str>) {
        let j = match (ok, failed) {
            (Some(a), _) => serde_json::json!({
                "checked_at": now(), "verified": true, "created": a.verified.created, "fingerprint": a.verified.fingerprint,
                "packages": a.verified.packages, "refused": a.refused,
            }),
            (None, why) => {
                serde_json::json!({"checked_at": now(), "verified": false, "refused": why})
            }
        };
        if let Ok(b) = serde_json::to_vec(&j) {
            let _ = std::fs::create_dir_all(&self.paths.run);
            let _ = status::write_atomic(&self.paths.run.join(self.kind.image_note()), &b);
        }
    }
    fn up_marker(&self) -> std::path::PathBuf {
        self.paths.run.join(format!("{}.up", self.kind.name()))
    }
}

impl Backend for Real {
    fn now(&mut self) -> u64 {
        now()
    }
    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    fn prepare_network(&mut self) -> Result<(), String> {
        Ok(()) // a service VM has no network device
    }
    fn adopt(&mut self) -> Option<u32> {
        let pid = self.pid_from_file()?;
        (Path::new(&format!("/proc/{pid}")).exists() && self.is_ours(pid)).then_some(pid)
    }
    fn start(&mut self) -> Result<u32, String> {
        use horcrux_vm::vm::{isolation, scope};
        let mut vm = self.vm.clone();
        if vm.image_source == ImageSource::Package {
            // the package's image is only a candidate: the HOST verifies it (signature with the pinned key, hashes, age) at every start and boots ITS OWN
            // copy. A refusal leaves the VM down, which keeps the USB controller / the sound chip with a VM that is not running: USB locked, sound off.
            let ik = self.kind.image();
            match horcrux_netvm::image::activate(
                ik,
                &vm.image_store,
                &vm.image_dir,
                &self.trust_key,
                now(),
            ) {
                Ok(a) => {
                    if let Some(r) = &a.refused {
                        eprintln!("horcrux-svcvmd: {} packaged image refused: {r} (the previous verified image {} keeps running)", self.kind.name(), a.verified.created);
                    }
                    eprintln!(
                        "horcrux-svcvmd: {} image {} verified ({})",
                        self.kind.name(),
                        a.verified.created,
                        a.verified.fingerprint
                    );
                    self.publish_image(Some(&a), None);
                    vm.kernel = a.dir.join(horcrux_netvm::image::KERNEL);
                    vm.initrd = a.dir.join(horcrux_netvm::image::INITRD);
                }
                Err(e) => {
                    eprintln!("horcrux-svcvmd: {} not started: {e}", self.kind.name());
                    self.publish_image(None, Some(&e));
                    return Err(format!("image check failed: {e}"));
                }
            }
        }
        if vm.image_source == ImageSource::Files {
            let _ = std::fs::remove_file(self.paths.run.join(self.kind.image_note()));
        }
        for f in [&vm.kernel, &vm.initrd] {
            if !f.is_file() {
                return Err(format!(
                    "{} does not exist (the {} image is not installed)",
                    f.display(),
                    self.kind.name()
                ));
            }
        }
        for dev in &vm.devices {
            let drv = std::fs::read_link(format!("/sys/bus/pci/devices/{dev}/driver"))
                .ok()
                .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()));
            if drv.as_deref() != Some("vfio-pci") {
                return Err(format!(
                    "{dev} is bound to {drv:?}, not vfio-pci (the M1 claim has not run)"
                ));
            }
        }
        std::fs::create_dir_all(&self.paths.run).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&self.paths.log).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(self.paths.pidfile(self.kind));
        // the console log is appended to by every boot; keep it bounded
        let con = self.paths.console(self.kind);
        if std::fs::metadata(&con)
            .map(|m| m.len() > 1 << 20)
            .unwrap_or(false)
        {
            let _ = std::fs::remove_file(&con);
        }
        let argv = args(self.kind, &vm, &self.paths);
        let vm_id = self.kind.process().to_string();
        let prepared = isolation::prepare(&vm_id, &argv);
        let binary =
            std::env::var("HORCRUX_QEMU_BIN").unwrap_or_else(|_| "qemu-system-x86_64".into());
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.paths.qemu_log(self.kind))
            .map_err(|e| e.to_string())?;
        let mut keep_open = None;
        let mut cmd = match prepared {
            Ok(prep) => {
                self.isolated = Some(true);
                let mut c =
                    isolation::command(&binary, &prep, |p| scope::command(&vm_id, "qemu", p));
                isolation::pass(&mut c, &prep);
                keep_open = Some(prep);
                c
            }
            Err(reason) => {
                self.isolated = Some(false);
                if !vm.allow_unisolated {
                    return Err(format!("cannot start the {} unprivileged ({reason}) and allow_unisolated is off: not starting it", self.kind.name()));
                }
                let mut c = scope::command(&vm_id, "qemu", &binary);
                let mut a = argv.clone();
                a.push("-daemonize".into());
                c.args(a);
                c
            }
        };
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::from(log));
        let st = cmd
            .as_std_mut()
            .status()
            .map_err(|e| format!("cannot run the launcher: {e}"))?;
        drop(keep_open);
        if !st.success() {
            return Err(format!("launcher exited with {st}"));
        }
        for _ in 0..100 {
            if let Some(pid) = self.pid_from_file() {
                if Path::new(&format!("/proc/{pid}")).exists() {
                    return Ok(pid);
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let tail = std::fs::read_to_string(self.paths.qemu_log(self.kind)).unwrap_or_default();
        Err(format!(
            "QEMU did not start: {}",
            tail.lines().last().unwrap_or("no output")
        ))
    }
    fn alive(&mut self, pid: u32) -> bool {
        // SAFETY: signal 0 only probes
        (unsafe { libc::kill(pid as i32, 0) } == 0) && self.is_ours(pid)
    }
    fn exit_reason(&mut self, _pid: u32) -> String {
        let tail = std::fs::read_to_string(self.paths.qemu_log(self.kind)).unwrap_or_default();
        let last = tail
            .lines()
            .rev()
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
        let (port, line) = match self.kind {
            Kind::Usb => (PORT_USB_AGENT, proto::ping_request()),
            Kind::Audio => (PORT_AUDIO_PING, proto::ping_request()),
        };
        vsock_request(self.kind.cid(), port, &line, Duration::from_secs(2))
            .map(|a| a.contains("\"ok\":true") || a.contains("\"ok\": true"))
            .unwrap_or(false)
    }
    fn kill(&mut self, pid: u32) {
        if self.is_ours(pid) {
            // SAFETY: the pid is our own QEMU (checked just above)
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
        let _ = std::fs::remove_file(self.paths.pidfile(self.kind));
    }
    fn remove_ports(&mut self) {
        horcrux_vm::vm::isolation::release(self.kind.process());
    }
    fn isolate_domain_ports(&mut self) {}
    fn publish_up(&mut self, up: bool) {
        if up {
            let _ = status::write_atomic(
                &self.up_marker(),
                format!("{}\n", self.kind.cid()).as_bytes(),
            );
        } else {
            let _ = std::fs::remove_file(self.up_marker());
        }
    }
    fn publish(&mut self, s: &Status) {
        let line = serde_json::to_string(&s.state).unwrap_or_default();
        if line != self.logged_state {
            eprintln!("horcrux-svcvmd: {} state {line}", self.kind.name());
            self.logged_state = line;
        }
        if let Ok(j) = serde_json::to_vec(s) {
            let _ = status::write_atomic(&self.paths.status(self.kind), &j);
        }
    }
    fn command(&mut self) -> Cmd {
        match CMD[self.idx()].swap(0, Ordering::SeqCst) {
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

/// The supervisor loop reads these four fields of the net VM's config type; the rest is the net VM's own business.
fn loop_cfg(v: &Vm) -> Netvm {
    Netvm {
        restart: v.restart.clone(),
        hang_secs: v.hang_secs,
        boot_secs: v.boot_secs,
        zones: vec![],
        ..Netvm::default()
    }
}

// ---------------------------------------------------------------- USB

#[derive(Default)]
struct UsbRun {
    rt: Runtime,
    /// port path -> (device key, interfaces authorized): what the USB VM has been told to bind
    authorized: BTreeMap<String, (String, Option<Vec<u8>>)>,
    last: BTreeMap<String, String>,
    bad_reports: u32,
    /// the last good report as published, so a bad one can still publish its counter without inventing devices
    last_doc: serde_json::Value,
    /// the forwardings to domains (docs/design/occlumency-usb-forward.md)
    fwd: crate::fwdrun::Runner,
}

/// The device rules of the policy file. A file that is missing means no rule (deny); one that does not parse means deny everything and the reason is said once.
fn device_rules(domains: &[audio::DomainRef]) -> horcrux_policy::devices::DeviceRules {
    let labels: Vec<(String, String)> = domains
        .iter()
        .map(|d| (d.id.clone(), d.label.clone()))
        .collect();
    let path = horcrux_policy::paths::Paths::under(Path::new("/")).policy_file;
    match std::fs::read_to_string(&path) {
        Ok(t) => {
            let (r, err) = horcrux_policy::devices::DeviceRules::from_text(&t, &labels);
            if let Some(e) = err {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::SeqCst) {
                    eprintln!("horcrux-svcvmd: {} does not parse ({e}): no device is forwarded until it does", path.display());
                }
            }
            r
        }
        Err(_) => horcrux_policy::devices::DeviceRules::from_policy(
            &horcrux_policy::Policy::default(),
            &labels,
        ),
    }
}

fn device_json(d: &usb::Device, dec: &usb::Decision) -> serde_json::Value {
    let (action, target, pending) = match &dec.action {
        Action::Allow { target, .. } => (
            "allow",
            serde_json::to_value(target).unwrap_or_default(),
            None,
        ),
        Action::Hold { pending } => ("hold", serde_json::Value::Null, Some(pending.clone())),
        Action::Deny => ("deny", serde_json::Value::Null, None),
    };
    serde_json::json!({
        "path": d.path, "key": d.key(), "vid": d.vid, "pid": d.pid, "serial": d.serial, "product": d.product,
        "classes": d.classes().iter().map(|c| c.as_str()).collect::<Vec<_>>(),
        "decision": action, "target": target, "pending": pending, "reason": dec.reason, "flags": dec.flags,
    })
}

/// One poll of the USB VM. Returns the number of devices seen, or the reason the report was dropped.
fn usb_poll(
    cfg: &Usb2,
    store: &Store,
    run: &mut UsbRun,
    domains: &[String],
) -> Result<usize, String> {
    let line = vsock_request_cap(
        USBVM_CID,
        PORT_USB_AGENT,
        &proto::list_request(),
        proto::MAX_LINE,
        Duration::from_secs(3),
    )
    .map_err(|e| format!("no answer: {e}"))?;
    let devices = proto::parse_list(&line, cfg.max_devices)?;
    let present: BTreeSet<String> = devices.iter().map(|d| d.key()).collect();
    let _lock = store.lock().map_err(|e| e.to_string())?;
    let mut st = store.load()?;
    let before = serde_json::to_vec(&st).unwrap_or_default();
    let t = now();
    for p in usb::expire(&mut st, &mut run.rt, t) {
        store.audit(
            "svcvmd",
            "prompt-timeout-denied",
            serde_json::json!({"key": p.key, "kind": p.kind}),
        );
    }
    usb::drop_absent(&mut st, &mut run.rt, &present);
    let _ = domains;
    let drefs =
        audio::load_domains(&Path::new(status::RUN_DIR).join("domains.json")).unwrap_or_default();
    let rules = device_rules(&drefs);
    run.fwd.step(&mut st, store, &devices, &drefs, &rules, t);
    run.fwd.publish(Path::new(status::RUN_DIR), t);
    let mut rows = vec![];
    let mut want: BTreeMap<String, (String, Option<Vec<u8>>)> = BTreeMap::new();
    for d in &devices {
        let dec = usb::evaluate(&mut st, &mut run.rt, d, t, cfg.prompt_timeout_secs);
        if let Action::Allow { ifaces, .. } = &dec.action {
            want.insert(d.path.clone(), (d.key(), ifaces.clone()));
        }
        let tag = format!("{:?}", dec.action);
        if run.last.get(&d.key()) != Some(&tag) {
            store.audit("svcvmd", "decision", serde_json::json!({"key": d.key(), "classes": d.classes(), "decision": tag, "reason": dec.reason, "flags": dec.flags}));
            run.last.insert(d.key(), tag);
        }
        rows.push(device_json(d, &dec));
    }
    run.last.retain(|k, _| present.contains(k));
    // revoke what is no longer allowed or no longer there, then authorize what is newly allowed
    let stale: Vec<String> = run
        .authorized
        .keys()
        .filter(|p| want.get(*p) != run.authorized.get(*p))
        .cloned()
        .collect();
    for p in stale {
        if let Ok(req) = proto::deauthorize_request(&p) {
            let _ = vsock_request(USBVM_CID, PORT_USB_AGENT, &req, Duration::from_secs(3));
        }
        let k = run.authorized.remove(&p);
        store.audit(
            "svcvmd",
            "deauthorize",
            serde_json::json!({"path": p, "key": k.map(|x| x.0)}),
        );
    }
    for (p, w) in &want {
        if run.authorized.contains_key(p) {
            continue;
        }
        let req = proto::authorize_request(p, w.1.as_deref())?;
        let ok = vsock_request(USBVM_CID, PORT_USB_AGENT, &req, Duration::from_secs(3))
            .map(|a| proto::ack_ok(&a))
            .unwrap_or(false);
        if ok {
            run.authorized.insert(p.clone(), w.clone());
            store.audit(
                "svcvmd",
                "authorize",
                serde_json::json!({"path": p, "key": w.0, "ifaces": w.1}),
            );
        }
    }
    if serde_json::to_vec(&st).unwrap_or_default() != before {
        store.save(&st)?;
    }
    let pend: Vec<_> = st.pending.values().map(|p| serde_json::json!({"id": p.id, "key": p.key, "kind": p.kind, "flags": p.flags, "since": p.since, "expires": p.expires, "product": p.device.product, "classes": p.device.classes()})).collect();
    let doc = serde_json::json!({"vm_up": true, "at": t, "devices": rows, "pending": pend, "bad_reports": run.bad_reports,
        "delivery": "authorized inside the USB VM only: the data path from the USB VM to a domain or the console is not built in this version"});
    let _ = status::write_atomic(
        &Path::new(status::RUN_DIR).join("usb-devices.json"),
        doc.to_string().as_bytes(),
    );
    run.last_doc = doc;
    let _ = PendingKind::Storage;
    Ok(devices.len())
}

/// the fields of the USB config the poller needs
pub struct Usb2 {
    pub max_devices: usize,
    pub prompt_timeout_secs: u64,
}

fn usb_thread(cfg: Usb2, store: Store) {
    let mut run = UsbRun::default();
    let marker = Path::new(status::RUN_DIR).join("usbvm.up");
    let doms = Path::new(status::RUN_DIR).join("domains.json");
    while !EXIT.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(1000));
        if !marker.exists() {
            // fail closed: the USB VM is down, so nothing is authorized anywhere
            if !run.authorized.is_empty()
                || run.rt.attached.len() + run.last.len() > 0
                || !run.fwd.fwd.sessions.is_empty()
            {
                run.fwd.usbvm_gone(&store, now());
                run.fwd.publish(Path::new(status::RUN_DIR), now());
                run = UsbRun::default();
                let doc = serde_json::json!({"vm_up": false, "at": now(), "devices": [], "pending": [], "bad_reports": 0});
                let _ = status::write_atomic(
                    &Path::new(status::RUN_DIR).join("usb-devices.json"),
                    doc.to_string().as_bytes(),
                );
            }
            continue;
        }
        let domains: Vec<String> = audio::load_domains(&doms)
            .unwrap_or_default()
            .into_iter()
            .map(|d| d.id)
            .collect();
        match usb_poll(&cfg, &store, &mut run, &domains) {
            Ok(_) => {}
            Err(e) => {
                run.bad_reports += 1;
                if run.bad_reports <= 3 || run.bad_reports % 60 == 0 {
                    eprintln!(
                        "horcrux-svcvmd: USB report ignored ({}x): {e}",
                        run.bad_reports
                    );
                }
                // a report that does not parse changes nothing: what was authorized stays as decided, nothing new is authorized
                let mut d = if run.last_doc.is_object() {
                    run.last_doc.clone()
                } else {
                    serde_json::json!({"vm_up": true, "devices": [], "pending": []})
                };
                d["bad_reports"] = run.bad_reports.into();
                d["last_error"] = e.chars().take(160).collect::<String>().into();
                d["at"] = now().into();
                let _ = status::write_atomic(
                    &Path::new(status::RUN_DIR).join("usb-devices.json"),
                    d.to_string().as_bytes(),
                );
            }
        }
    }
}

// ---------------------------------------------------------------- audio

type Streams = Arc<Mutex<BTreeMap<String, serde_json::Value>>>;

fn publish_streams(s: &Streams) {
    if let Ok(m) = s.lock() {
        let _ = status::write_atomic(
            &Path::new(status::RUN_DIR).join("audio-streams.json"),
            serde_json::json!({"at": now(), "streams": *m})
                .to_string()
                .as_bytes(),
        );
    }
}

fn read_line(f: &mut std::fs::File, max: usize) -> Option<String> {
    let mut out = Vec::new();
    let mut b = [0u8; 1];
    while out.len() < max {
        match f.read(&mut b) {
            Ok(1) if b[0] == b'\n' => return String::from_utf8(out).ok(),
            Ok(1) => out.push(b[0]),
            _ => return None,
        }
    }
    None
}

fn audio_conn(mut conn: std::fs::File, cid: u32, store: Store, streams: Streams) {
    let domains =
        audio::load_domains(&Path::new(status::RUN_DIR).join("domains.json")).unwrap_or_default();
    let st = match store.load() {
        Ok(s) => s,
        Err(_) => return,
    };
    let active: BTreeSet<String> = streams
        .lock()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let (domain, play) = match audio::admit(cid, &domains, &st, &active) {
        Admit::Accept { domain, play } => (domain, play),
        Admit::Refuse(why) => {
            eprintln!("horcrux-svcvmd: audio stream from CID {cid} refused: {why}");
            return;
        }
    };
    let Some(hdr) = read_line(&mut conn, audio::HEADER_MAX) else {
        return;
    };
    if audio::parse_header(&hdr).is_err() {
        store.audit(
            "svcvmd",
            "audio-refused",
            serde_json::json!({"domain": domain, "why": "bad header"}),
        );
        return;
    }
    // register (one per domain); a race with a second connection loses here
    {
        let Ok(mut m) = streams.lock() else { return };
        if m.contains_key(&domain) {
            return;
        }
        m.insert(domain.clone(), serde_json::json!({"cid": cid, "since": now(), "play": play, "forwarded": 0, "muted_discarded": 0}));
    }
    publish_streams(&streams);
    set_timeouts(conn.as_raw_fd(), Duration::from_secs(30));
    let sink = if play {
        match vsock_connect(AUDIOVM_CID, PORT_AUDIO_AGENT, Duration::from_secs(3)) {
            Ok(mut s) => {
                if s.write_all(format!("{}\n", audio::vm_header(&domain)).as_bytes())
                    .is_ok()
                {
                    Some(s)
                } else {
                    None
                }
            }
            // audio VM down: the domain's stream ends, nothing else plays instead
            Err(_) => None,
        }
    } else {
        None
    };
    if play && sink.is_none() {
        store.audit(
            "svcvmd",
            "audio-refused",
            serde_json::json!({"domain": domain, "why": "audio VM not reachable"}),
        );
        if let Ok(mut m) = streams.lock() {
            m.remove(&domain);
        }
        publish_streams(&streams);
        return;
    }
    let (dom2, store2) = (domain.clone(), store.clone());
    let mut checked = (std::time::Instant::now(), true);
    let doms_path = Path::new(status::RUN_DIR).join("domains.json");
    let play_now = move || {
        if checked.0.elapsed() > Duration::from_millis(500) {
            let d = audio::load_domains(&doms_path).unwrap_or_default();
            checked = (
                std::time::Instant::now(),
                match (store2.load(), d.iter().find(|x| x.id == dom2)) {
                    (Ok(s), Some(r)) => audio::rule_for(&s, r).play,
                    _ => false,
                },
            );
        }
        checked.1
    };
    let t0 = std::time::Instant::now();
    let stats = audio::relay(conn, sink, play_now, move || {
        t0.elapsed().as_millis() as u64
    });
    store.audit(
        "svcvmd",
        "audio-stream-ended",
        serde_json::json!({"domain": domain, "forwarded": stats.forwarded, "muted_discarded": stats.muted_discarded, "rate_dropped": stats.rate_dropped, "played": play}),
    );
    if let Ok(mut m) = streams.lock() {
        m.remove(&domain);
    }
    publish_streams(&streams);
}

fn audio_thread(store: Store) {
    let streams: Streams = Arc::new(Mutex::new(BTreeMap::new()));
    let l = match VsockListener::bind(PORT_AUDIO_PLAY) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("horcrux-svcvmd: cannot listen on vsock {PORT_AUDIO_PLAY}: {e}");
            return;
        }
    };
    // recording: its own permission, question and sign (mic.rs); the domain's connection is judged by the [[mic]] rules
    let mic: Arc<Mutex<crate::mic::Mic>> = Arc::new(Mutex::new(crate::mic::Mic::new()));
    {
        let (st2, m2) = (store.clone(), mic.clone());
        std::thread::spawn(move || mic_thread(st2, m2));
    }
    let live = Arc::new(AtomicU32::new(0));
    publish_streams(&streams);
    while !EXIT.load(Ordering::SeqCst) {
        let Ok((conn, cid)) = l.accept(Duration::from_secs(5)) else {
            continue;
        };
        if live.load(Ordering::SeqCst) >= 32 {
            continue; // too many at once: dropped
        }
        live.fetch_add(1, Ordering::SeqCst);
        let (s, st, lv) = (store.clone(), streams.clone(), live.clone());
        std::thread::spawn(move || {
            audio_conn(conn, cid, s, st);
            lv.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

/// `horcrux svcvm run`. Returns when told to exit; the VMs keep running (adopted at the next start).
pub fn run(cfg_path: &str) -> Result<(), String> {
    let Some(cfg) = Config::load(cfg_path)? else {
        return Err(format!("{cfg_path} does not exist: no USB or audio VM is configured on this host, nothing to do"));
    };
    if !cfg.any_enabled() {
        return Err("neither usb nor audio is enabled: nothing to do".into());
    }
    install_signal_handlers();
    let _ = std::fs::create_dir_all(status::RUN_DIR);
    let _ = std::fs::write(
        Path::new(status::RUN_DIR).join(SUPERVISOR_PID),
        // temp-name-ok: the pid is the CONTENT of the supervisor pid file (fixed name in the service's own run dir), not a name
        std::process::id().to_string(),
    );
    let store = Store::system();
    let mut loops: Vec<Loop<Real>> = Vec::new();
    if cfg.usb.enabled {
        loops.push(Loop::new(
            Real::new(
                Kind::Usb,
                cfg.usb.clone(),
                Paths::system(),
                cfg.trust_key.clone(),
            ),
            loop_cfg(&cfg.usb),
        ));
        let (u2, s2) = (
            Usb2 {
                max_devices: cfg.usb.max_devices,
                prompt_timeout_secs: cfg.usb.prompt_timeout_secs,
            },
            store.clone(),
        );
        std::thread::spawn(move || usb_thread(u2, s2));
    }
    if cfg.audio.enabled {
        loops.push(Loop::new(
            Real::new(
                Kind::Audio,
                cfg.audio.clone(),
                Paths::system(),
                cfg.trust_key.clone(),
            ),
            loop_cfg(&cfg.audio),
        ));
        let s2 = store.clone();
        std::thread::spawn(move || audio_thread(s2));
    }
    let mut running = true;
    while running {
        for l in loops.iter_mut() {
            if !l.tick() {
                running = false;
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let _ = std::fs::remove_file(Path::new(status::RUN_DIR).join(SUPERVISOR_PID));
    Ok(())
}

fn mic_kind(v: &horcrux_policy::devices::Verdict) -> crate::mic::Kind {
    match v.decision {
        horcrux_policy::Decision::Allow => crate::mic::Kind::Allow,
        horcrux_policy::Decision::Ask => crate::mic::Kind::Ask,
        horcrux_policy::Decision::Deny => crate::mic::Kind::Deny,
    }
}

fn publish_mic(m: &Mutex<crate::mic::Mic>) {
    if let Ok(m) = m.lock() {
        let _ = status::write_atomic(
            &Path::new(status::RUN_DIR).join("mic.json"),
            m.document(now()).to_string().as_bytes(),
        );
    }
}

/// Listens on the recording port, takes the owner's wishes (answers, stops) and publishes the state once a second.
fn mic_thread(store: Store, mic: Arc<Mutex<crate::mic::Mic>>) {
    let l = match VsockListener::bind(PORT_AUDIO_CAPTURE) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("horcrux-svcvmd: cannot listen on vsock {PORT_AUDIO_CAPTURE}: {e}");
            return;
        }
    };
    let live = Arc::new(AtomicU32::new(0));
    let mut last_pub = std::time::Instant::now() - Duration::from_secs(5);
    while !EXIT.load(Ordering::SeqCst) {
        // the owner's wishes for the microphone
        if let Ok(_lock) = store.lock() {
            if let Ok(mut st) = store.load() {
                if st.cmds.iter().any(|c| c.is_mic()) {
                    let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut st.cmds)
                        .into_iter()
                        .partition(|c| c.is_mic());
                    st.cmds = rest;
                    let _ = store.save(&st);
                    if let Ok(mut m) = mic.lock() {
                        let t = now();
                        for c in mine {
                            let id = c.id();
                            match c {
                                crate::store::FwdCmd::Answer { ask, yes, by, .. } => {
                                    let r = m.answer(&ask, yes, t);
                                    store.audit(&by, "mic-answer", serde_json::json!({"ask": ask, "yes": yes, "ok": r.is_ok()}));
                                    match r {
                                        Ok(msg) => m.set_result(id, true, msg, t),
                                        Err(e) => m.set_result(id, false, e, t),
                                    }
                                }
                                crate::store::FwdCmd::MicStop { domain, by, .. } => {
                                    let r = m.stop(&domain);
                                    store.audit(
                                        &by,
                                        "mic-stop",
                                        serde_json::json!({"domain": domain, "ok": r.is_ok()}),
                                    );
                                    match r {
                                        Ok(msg) => m.set_result(id, true, msg, t),
                                        Err(e) => m.set_result(id, false, e, t),
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    last_pub = std::time::Instant::now() - Duration::from_secs(5);
                }
            }
        }
        if last_pub.elapsed() >= Duration::from_millis(900) {
            publish_mic(&mic);
            last_pub = std::time::Instant::now();
        }
        let Ok((conn, cid)) = l.accept(Duration::from_millis(500)) else {
            continue;
        };
        if live.load(Ordering::SeqCst) >= 16 {
            continue;
        }
        live.fetch_add(1, Ordering::SeqCst);
        let (s, m, lv) = (store.clone(), mic.clone(), live.clone());
        std::thread::spawn(move || {
            mic_conn(conn, cid, s, m);
            lv.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

fn poll_fd(fd: i32, events: i16, ms: i32) -> i16 {
    let mut p = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    // SAFETY: one valid pollfd, count 1
    let n = unsafe { libc::poll(&mut p, 1, ms) };
    if n > 0 {
        p.revents
    } else {
        0
    }
}

/// One domain's request to record. Everything that can go wrong closes the connection and leaves a line in the audit log.
fn mic_conn(mut conn: std::fs::File, cid: u32, store: Store, mic: Arc<Mutex<crate::mic::Mic>>) {
    use crate::mic::{Begin, Poll};
    set_timeouts(conn.as_raw_fd(), Duration::from_secs(3));
    let domains =
        audio::load_domains(&Path::new(status::RUN_DIR).join("domains.json")).unwrap_or_default();
    let Some(d) = domains.iter().find(|d| d.vsock_cid == Some(cid)).cloned() else {
        return;
    };
    if !audio::valid_domain_id(&d.id) {
        return;
    }
    let Some(hdr) = read_line(&mut conn, audio::HEADER_MAX) else {
        return;
    };
    if audio::parse_header(&hdr).is_err() {
        store.audit(
            "svcvmd",
            "mic-refused",
            serde_json::json!({"domain": d.id, "why": "bad header"}),
        );
        return;
    }
    let verdict = device_rules(&domains).decide_mic(&d.id);
    let begin = match mic.lock() {
        Ok(mut m) => m.begin(
            &d.id,
            &d.label,
            mic_kind(&verdict),
            verdict.line,
            &verdict.reason,
            now(),
        ),
        Err(_) => return,
    };
    store.audit(
        "svcvmd",
        "mic-request",
        serde_json::json!({"domain": d.id, "policy": format!("{:?}", verdict.decision), "line": verdict.line}),
    );
    let ask = match begin {
        Begin::Refuse(why) => {
            store.audit(
                "svcvmd",
                "mic-refused",
                serde_json::json!({"domain": d.id, "why": why}),
            );
            return;
        }
        Begin::Record => None,
        Begin::Wait(id) => Some(id),
    };
    if let Some(id) = ask {
        loop {
            if EXIT.load(Ordering::SeqCst) {
                return;
            }
            // the domain went away while the question was open: the question goes with it
            let ev = poll_fd(conn.as_raw_fd(), libc::POLLIN, 200);
            if ev & (libc::POLLHUP | libc::POLLERR) != 0 {
                if let Ok(mut m) = mic.lock() {
                    m.drop_ask(&id, now());
                }
                return;
            }
            if ev & libc::POLLIN != 0 {
                let mut b = [0u8; 256];
                if matches!(conn.read(&mut b), Ok(0) | Err(_)) {
                    if let Ok(mut m) = mic.lock() {
                        m.drop_ask(&id, now());
                    }
                    return;
                }
            }
            let p = match mic.lock() {
                Ok(mut m) => m.poll(&id, now()),
                Err(_) => return,
            };
            match p {
                Poll::Pending => continue,
                Poll::No(why) => {
                    store.audit(
                        "svcvmd",
                        "mic-refused",
                        serde_json::json!({"domain": d.id, "why": why}),
                    );
                    return;
                }
                Poll::Yes => break,
            }
        }
    }
    // recording: connect to the audio VM's capture port; PCM flows audio VM -> host -> domain (nothing the domain sends is forwarded)
    let end = |why: &str| {
        if let Ok(mut m) = mic.lock() {
            m.end(&d.id, why, now());
        }
        store.audit(
            "svcvmd",
            "mic-ended",
            serde_json::json!({"domain": d.id, "why": why}),
        );
    };
    let mut sink = match vsock_connect(AUDIOVM_CID, PORT_AUDIO_CAPTURE_VM, Duration::from_secs(3)) {
        Ok(s) => s,
        Err(_) => {
            end("the audio VM is not reachable");
            return;
        }
    };
    if sink
        .write_all(format!("{}\n", audio::vm_capture_header(&d.id)).as_bytes())
        .is_err()
    {
        end("the audio VM did not take the request");
        return;
    }
    set_timeouts(conn.as_raw_fd(), Duration::from_secs(5));
    let mut buf = vec![0u8; 16384];
    let mut last_check = std::time::Instant::now();
    let why: String = loop {
        if EXIT.load(Ordering::SeqCst) {
            break "the service is stopping".into();
        }
        if last_check.elapsed() >= Duration::from_millis(300) {
            last_check = std::time::Instant::now();
            let doms = audio::load_domains(&Path::new(status::RUN_DIR).join("domains.json"))
                .unwrap_or_default();
            if !doms
                .iter()
                .any(|x| x.id == d.id && x.vsock_cid == Some(cid))
            {
                break "the domain stopped".into();
            }
            let v = device_rules(&doms).decide_mic(&d.id);
            let stop = match mic.lock() {
                Ok(mut m) => m.must_stop(&d.id, mic_kind(&v)),
                Err(_) => Some("internal error".into()),
            };
            if let Some(w) = stop {
                break w;
            }
        }
        // the domain hung up (anything it sends is discarded)
        let ev = poll_fd(conn.as_raw_fd(), libc::POLLIN, 0);
        if ev & (libc::POLLHUP | libc::POLLERR) != 0 {
            break "the domain closed its end".into();
        }
        if ev & libc::POLLIN != 0 && matches!(conn.read(&mut buf[..256]), Ok(0) | Err(_)) {
            break "the domain closed its end".into();
        }
        let ev = poll_fd(sink.as_raw_fd(), libc::POLLIN, 200);
        if ev & libc::POLLIN != 0 {
            match sink.read(&mut buf) {
                Ok(0) | Err(_) => break "the audio VM closed its end (or went away)".into(),
                Ok(n) => {
                    if conn.write_all(&buf[..n]).is_err() {
                        break "the domain closed its end".into();
                    }
                }
            }
        } else if ev & (libc::POLLHUP | libc::POLLERR) != 0 {
            break "the audio VM closed its end (or went away)".into();
        }
    };
    end(&why);
}

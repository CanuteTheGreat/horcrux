//! The node's part of USB redirection (C5): a USB device plugged into the
//! viewer's machine shows up in the guest.
//!
//! The client is the usbredir *host* (it owns the physical device: WebUSB
//! in browsers, libusb in the desktop and Android apps); QEMU's `usb-redir`
//! device is the usbredir *guest*. Per device the node hot-plugs a unix
//! socket chardev and a `usb-redir` device on the VM's USB bus (QMP), and
//! relays the usbredir byte stream between that socket and the session's
//! `usb` data channel unchanged. Detaching (the client, the session ending,
//! the VM moving to another node) unplugs both again.
//!
//! `usb` channel (ordered, reliable): JSON text control messages and binary
//! data messages (`dev u8` + usbredir bytes, any split).
//!
//! | client -> node | node -> client |
//! |---|---|
//! | `{"t":"attach","dev","vid","pid","name"}` | `{"t":"attached","dev"}` or `{"t":"detached","dev","reason"}` |
//! | `{"t":"detach","dev"}` | `{"t":"detached","dev","reason"}` |
//! | `dev` + bytes | `dev` + bytes |
//!
//! The vendor/product id and name in `attach` are what the client says the
//! device is; they go to the audit log as such.
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

/// Largest data message to the client (browsers take 64 KiB; 16 KiB keeps
/// the picture's packets interleaved).
const CHUNK: usize = 16 * 1024;

/// What happened to a device, for the audit log and the session's numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbEvent {
    /// `attach`, `detach` or `refused`.
    pub action: &'static str,
    pub vid: u16,
    pub pid: u16,
    pub name: String,
    pub error: Option<String>,
}

/// What the device tasks tell the session.
#[derive(Debug)]
pub enum UsbIn {
    /// usbredir bytes from QEMU for the client.
    Data(u8, Vec<u8>),
    /// Hot-plug finished (Ok) or failed.
    Attached(u8, Result<(), String>),
    /// The device is gone (socket closed, detached, the VM moving).
    Closed(u8, String),
}

/// What the hub asks the session to do.
#[derive(Debug, PartialEq)]
pub enum Action {
    ClientText(String),
    Event(UsbEvent),
}

#[derive(Debug, Clone)]
struct Info {
    vid: u16,
    pid: u16,
    name: String,
}

struct Dev {
    info: Info,
    /// Bytes for QEMU; None until the socket is connected.
    to_qemu: Option<mpsc::Sender<Vec<u8>>>,
    /// Ends the device task (closing the socket, unplugging).
    stop: Option<oneshot::Sender<String>>,
    attached: bool,
}

/// Live hubs per VM, so a migration can take every redirected device out
/// before QEMU's state moves (the target has no such devices).
type Release = mpsc::Sender<oneshot::Sender<()>>;
type Hubs = HashMap<String, Vec<(u64, Release)>>;
static LIVE: LazyLock<Mutex<Hubs>> = LazyLock::new(Default::default);
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Take every redirected USB device out of a VM (before migrating it):
/// each session unplugs its devices and tells its client why. Returns when
/// they are out (or after 15 s).
pub async fn release_vm(vm_id: &str) {
    let hubs: Vec<_> = LIVE
        .lock()
        .map(|m| m.get(vm_id).cloned().unwrap_or_default())
        .unwrap_or_default();
    let mut waits = Vec::new();
    for (_, tx) in hubs {
        let (done, rx) = oneshot::channel();
        if tx.send(done).await.is_ok() {
            waits.push(rx);
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(15), async {
        for w in waits {
            let _ = w.await;
        }
    })
    .await;
}

pub struct Hub {
    vm_id: String,
    key: u64,
    tag: String,
    qmp: PathBuf,
    allowed: bool,
    max: usize,
    devs: HashMap<u8, Dev>,
    events: mpsc::Sender<UsbIn>,
    pub release: mpsc::Receiver<oneshot::Sender<()>>,
    /// Releases waiting for devices to finish unplugging.
    releasing: Vec<oneshot::Sender<()>>,
    pub bytes_in: u64,
    pub bytes_out: u64,
}

const DENIED: &str = "USB redirection needs VM.Console.USB (and USB enabled on the node)";

impl Hub {
    /// `events` is where the device tasks report (the session's loop reads
    /// it while it has room to send).
    pub fn new(
        vm_id: &str,
        session_id: &str,
        qmp: PathBuf,
        allowed: bool,
        max_devices: u32,
        events: mpsc::Sender<UsbIn>,
    ) -> Self {
        let key = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, release) = mpsc::channel(4);
        if let Ok(mut m) = LIVE.lock() {
            m.entry(vm_id.to_string()).or_default().push((key, tx));
        }
        let tag: String = session_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(8)
            .collect();
        Self {
            vm_id: vm_id.to_string(),
            key,
            tag,
            qmp,
            allowed,
            max: max_devices as usize,
            devs: HashMap::new(),
            events,
            release,
            releasing: Vec::new(),
            bytes_in: 0,
            bytes_out: 0,
        }
    }

    pub fn attached(&self) -> usize {
        self.devs.values().filter(|d| d.attached).count()
    }

    /// A message on the `usb` channel.
    pub fn from_client(&mut self, data: &[u8], binary: bool) -> Vec<Action> {
        if binary {
            let Some((&dev, rest)) = data.split_first() else {
                return vec![];
            };
            let Some(d) = self.devs.get_mut(&dev) else {
                return vec![];
            };
            if let Some(tx) = &d.to_qemu {
                self.bytes_in += rest.len() as u64;
                if tx.try_send(rest.to_vec()).is_err() {
                    // QEMU stopped taking bytes: a stream with a hole in it
                    // is worse than no device
                    return self.detach(dev, "the guest stopped taking the device's data");
                }
            }
            return vec![];
        }
        let Ok(v) = serde_json::from_slice::<Value>(data) else {
            return vec![];
        };
        let dev = v["dev"].as_u64().unwrap_or(u64::MAX);
        match v["t"].as_str() {
            Some("attach") => {
                let info = Info {
                    vid: v["vid"].as_u64().unwrap_or(0) as u16,
                    pid: v["pid"].as_u64().unwrap_or(0) as u16,
                    name: v["name"]
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(128)
                        .collect(),
                };
                let refuse = |reason: &str, info: Info| {
                    vec![
                        Action::ClientText(
                            json!({"t": "detached", "dev": dev, "reason": reason}).to_string(),
                        ),
                        Action::Event(UsbEvent {
                            action: "refused",
                            vid: info.vid,
                            pid: info.pid,
                            name: info.name,
                            error: Some(reason.to_string()),
                        }),
                    ]
                };
                if !self.allowed {
                    return refuse(DENIED, info);
                }
                if dev > 255 || self.devs.contains_key(&(dev as u8)) {
                    return refuse("that device slot is in use", info);
                }
                if self.devs.len() >= self.max {
                    return refuse(
                        &format!("at most {} USB devices per session", self.max),
                        info,
                    );
                }
                let dev = dev as u8;
                let (stop_tx, stop_rx) = oneshot::channel();
                let (q_tx, q_rx) = mpsc::channel(256);
                self.devs.insert(
                    dev,
                    Dev {
                        info,
                        to_qemu: Some(q_tx),
                        stop: Some(stop_tx),
                        attached: false,
                    },
                );
                tokio::spawn(device_task(
                    self.qmp.clone(),
                    ids(&self.tag, dev),
                    dev,
                    q_rx,
                    stop_rx,
                    self.events.clone(),
                ));
                vec![]
            }
            Some("detach") if dev <= 255 => self.detach(dev as u8, "detached by the viewer"),
            _ => vec![],
        }
    }

    fn detach(&mut self, dev: u8, reason: &str) -> Vec<Action> {
        let Some(d) = self.devs.get_mut(&dev) else {
            return vec![];
        };
        d.to_qemu = None;
        if let Some(s) = d.stop.take() {
            let _ = s.send(reason.to_string());
        }
        vec![]
    }

    /// A report of a device task.
    pub fn from_task(&mut self, m: UsbIn) -> (Vec<Action>, Option<Vec<u8>>) {
        match m {
            UsbIn::Data(dev, b) => {
                if !self.devs.contains_key(&dev) {
                    return (vec![], None);
                }
                self.bytes_out += b.len() as u64;
                let mut out = Vec::with_capacity(b.len() + 1);
                out.push(dev);
                out.extend_from_slice(&b);
                (vec![], Some(out))
            }
            UsbIn::Attached(dev, Ok(())) => {
                let Some(d) = self.devs.get_mut(&dev) else {
                    return (vec![], None);
                };
                d.attached = true;
                let i = d.info.clone();
                (
                    vec![
                        Action::ClientText(json!({"t": "attached", "dev": dev}).to_string()),
                        Action::Event(UsbEvent {
                            action: "attach",
                            vid: i.vid,
                            pid: i.pid,
                            name: i.name,
                            error: None,
                        }),
                    ],
                    None,
                )
            }
            UsbIn::Attached(dev, Err(e)) | UsbIn::Closed(dev, e) => {
                let Some(d) = self.devs.remove(&dev) else {
                    return (vec![], None);
                };
                let i = d.info;
                let mut acts = vec![Action::ClientText(
                    json!({"t": "detached", "dev": dev, "reason": e}).to_string(),
                )];
                acts.push(Action::Event(UsbEvent {
                    action: if d.attached { "detach" } else { "refused" },
                    vid: i.vid,
                    pid: i.pid,
                    name: i.name,
                    error: (!d.attached).then(|| e.clone()),
                }));
                if self.devs.is_empty() {
                    for r in self.releasing.drain(..) {
                        let _ = r.send(());
                    }
                }
                (acts, None)
            }
        }
    }

    /// The VM is moving: take every device out, answer `done` when they are.
    pub fn release(&mut self, done: oneshot::Sender<()>) {
        if self.devs.is_empty() {
            let _ = done.send(());
            return;
        }
        self.releasing.push(done);
        let devs: Vec<u8> = self.devs.keys().copied().collect();
        for d in devs {
            self.detach(
                d,
                "the VM is moving to another node; attach the device again there",
            );
        }
    }

    /// The session ends: unplug everything (the device tasks finish on
    /// their own; nobody is left to tell).
    pub fn close(&mut self) {
        let devs: Vec<u8> = self.devs.keys().copied().collect();
        for d in devs {
            self.detach(d, "the session ended");
        }
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.close();
        if let Ok(mut m) = LIVE.lock() {
            if let Some(v) = m.get_mut(&self.vm_id) {
                v.retain(|(k, _)| *k != self.key);
                if v.is_empty() {
                    m.remove(&self.vm_id);
                }
            }
        }
    }
}

/// QEMU ids of one device slot of a session: (chardev, device).
fn ids(tag: &str, dev: u8) -> (String, String) {
    (format!("hxurc-{tag}-{dev}"), format!("hxur-{tag}-{dev}"))
}

/// Where the chardev socket of a device goes: next to the VM's QMP socket.
fn socket_path(qmp: &Path, chardev: &str) -> PathBuf {
    qmp.with_file_name(format!("{chardev}.sock"))
}

/// The QMP commands that plug a device in: a server socket chardev and a
/// `usb-redir` device on it (QEMU picks a free port on the VM's USB bus).
pub fn plug_commands(chardev: &str, device: &str, sock: &Path) -> [Value; 2] {
    [
        json!({"execute": "chardev-add", "arguments": {
            "id": chardev,
            "backend": {"type": "socket", "data": {
                "addr": {"type": "unix", "data": {"path": sock.to_string_lossy()}},
                "server": true, "wait": false}}}}),
        json!({"execute": "device_add", "arguments": {
            "driver": "usb-redir", "id": device, "chardev": chardev}}),
    ]
}

/// A QMP error as a user reads it.
fn plug_error(e: &str) -> String {
    if e.contains("usb-bus") || e.contains("No USB") {
        "this VM has no USB controller (turn on the USB controller in its hardware and restart it)"
            .into()
    } else if e.contains("usb-redir") && (e.contains("not a valid") || e.contains("not found")) {
        "this node's QEMU has no USB redirection (usbredir)".into()
    } else {
        format!("could not plug the device into the VM: {e}")
    }
}

async fn device_task(
    qmp: PathBuf,
    (chardev, device): (String, String),
    dev: u8,
    mut to_qemu: mpsc::Receiver<Vec<u8>>,
    mut stop: oneshot::Receiver<String>,
    events: mpsc::Sender<UsbIn>,
) {
    use crate::vm::display::qmp_command;
    let sock = socket_path(&qmp, &chardev);
    let _ = tokio::fs::remove_file(&sock).await;
    let [add_chr, add_dev] = plug_commands(&chardev, &device, &sock);
    if let Err(e) = qmp_command(&qmp, add_chr).await {
        let _ = events
            .send(UsbIn::Attached(dev, Err(plug_error(&e.to_string()))))
            .await;
        return;
    }
    let unplug = |with_device: bool| {
        let (qmp, chardev, device, sock) =
            (qmp.clone(), chardev.clone(), device.clone(), sock.clone());
        async move {
            if with_device {
                let _ = qmp_command(
                    &qmp,
                    json!({"execute": "device_del", "arguments": {"id": device}}),
                )
                .await;
            }
            // device_del finishes asynchronously; the chardev stays busy
            // until the device is gone
            for _ in 0..50 {
                match qmp_command(
                    &qmp,
                    json!({"execute": "chardev-remove", "arguments": {"id": chardev}}),
                )
                .await
                {
                    Ok(_) => break,
                    Err(e) if e.to_string().contains("not found") => break,
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
            let _ = tokio::fs::remove_file(&sock).await;
        }
    };
    if let Err(e) = qmp_command(&qmp, add_dev).await {
        unplug(false).await;
        let _ = events
            .send(UsbIn::Attached(dev, Err(plug_error(&e.to_string()))))
            .await;
        return;
    }
    let stream = match tokio::net::UnixStream::connect(&sock).await {
        Ok(s) => s,
        Err(e) => {
            unplug(true).await;
            let _ = events
                .send(UsbIn::Attached(
                    dev,
                    Err(format!("could not reach the device's socket: {e}")),
                ))
                .await;
            return;
        }
    };
    if events.send(UsbIn::Attached(dev, Ok(()))).await.is_err() {
        unplug(true).await;
        return;
    }
    let (mut rd, mut wr) = stream.into_split();
    let mut buf = vec![0u8; CHUNK];
    let reason = loop {
        tokio::select! {
            r = &mut stop => break r.unwrap_or_else(|_| "the session ended".into()),
            b = to_qemu.recv() => match b {
                Some(b) => {
                    if let Err(e) = wr.write_all(&b).await {
                        break format!("the guest's end of the device closed: {e}");
                    }
                }
                None => break "detached".into(),
            },
            n = rd.read(&mut buf) => match n {
                Ok(0) | Err(_) => break "the guest's end of the device closed (VM stopped?)".into(),
                Ok(n) => {
                    if events.send(UsbIn::Data(dev, buf[..n].to_vec())).await.is_err() {
                        break "the session ended".into();
                    }
                }
            },
        }
    };
    drop((rd, wr));
    unplug(true).await;
    let _ = events.send(UsbIn::Closed(dev, reason)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub(allowed: bool, max: u32) -> (Hub, mpsc::Receiver<UsbIn>) {
        let (tx, rx) = mpsc::channel(8);
        let h = Hub::new(
            "vm-t",
            "sess-1234-abcd",
            PathBuf::from("/nonexistent/qmp.sock"),
            allowed,
            max,
            tx,
        );
        (h, rx)
    }

    fn texts(a: &[Action]) -> Vec<Value> {
        a.iter()
            .filter_map(|a| match a {
                Action::ClientText(t) => serde_json::from_str(t).ok(),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn plug_commands_add_a_socket_chardev_and_a_usb_redir_device() {
        let (c, d) = ids("sess1234", 3);
        assert_eq!(c, "hxurc-sess1234-3");
        assert_eq!(d, "hxur-sess1234-3");
        let sock = socket_path(Path::new("/run/vm/a.qmp"), &c);
        assert_eq!(sock, PathBuf::from("/run/vm/hxurc-sess1234-3.sock"));
        let [a, b] = plug_commands(&c, &d, &sock);
        assert_eq!(a["execute"], "chardev-add");
        assert_eq!(
            a["arguments"]["backend"]["data"]["addr"]["data"]["path"],
            "/run/vm/hxurc-sess1234-3.sock"
        );
        assert_eq!(a["arguments"]["backend"]["data"]["server"], true);
        assert_eq!(b["arguments"]["driver"], "usb-redir");
        assert_eq!(b["arguments"]["chardev"], c);
    }

    #[test]
    fn errors_read_like_what_to_do() {
        assert!(plug_error("Bus 'usb-bus' not found").contains("no USB controller"));
        assert!(plug_error("'usb-redir' is not a valid device model name").contains("usbredir"));
        assert!(plug_error("boom").contains("boom"));
    }

    #[tokio::test]
    async fn refused_without_the_right() {
        let (mut h, _rx) = hub(false, 4);
        let a = h.from_client(
            br#"{"t":"attach","dev":0,"vid":4660,"pid":22136,"name":"Key"}"#,
            false,
        );
        let t = texts(&a);
        assert_eq!(t[0]["t"], "detached");
        assert!(t[0]["reason"].as_str().unwrap().contains("VM.Console.USB"));
        assert!(a.iter().any(|a| matches!(a, Action::Event(e) if e.action == "refused" && e.vid == 0x1234 && e.pid == 0x5678)));
        assert_eq!(h.attached(), 0);
    }

    #[tokio::test]
    async fn device_limit_and_slot_reuse() {
        let (mut h, mut rx) = hub(true, 1);
        assert!(h
            .from_client(
                br#"{"t":"attach","dev":0,"vid":1,"pid":2,"name":"a"}"#,
                false
            )
            .is_empty());
        let a = h.from_client(
            br#"{"t":"attach","dev":1,"vid":1,"pid":2,"name":"b"}"#,
            false,
        );
        assert!(texts(&a)[0]["reason"]
            .as_str()
            .unwrap()
            .contains("at most 1"));
        // the QMP socket does not exist: the hot-plug fails and says so
        let m = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let (a, _) = h.from_task(m);
        let t = texts(&a);
        assert_eq!(t[0]["t"], "detached");
        assert!(
            t[0]["reason"].as_str().unwrap().contains("could not plug"),
            "{t:?}"
        );
        assert!(a
            .iter()
            .any(|a| matches!(a, Action::Event(e) if e.action == "refused")));
        assert_eq!(h.devs.len(), 0);
    }

    #[tokio::test]
    async fn data_is_framed_with_the_device_and_counted() {
        let (mut h, _rx) = hub(true, 4);
        let (q_tx, mut q_rx) = mpsc::channel(4);
        h.devs.insert(
            2,
            Dev {
                info: Info {
                    vid: 1,
                    pid: 2,
                    name: "x".into(),
                },
                to_qemu: Some(q_tx),
                stop: None,
                attached: false,
            },
        );
        let (a, _) = h.from_task(UsbIn::Attached(2, Ok(())));
        assert_eq!(texts(&a)[0], json!({"t": "attached", "dev": 2}));
        assert!(a
            .iter()
            .any(|a| matches!(a, Action::Event(e) if e.action == "attach")));
        assert_eq!(h.attached(), 1);
        h.from_client(&[2, 9, 8, 7], true);
        assert_eq!(q_rx.recv().await.unwrap(), vec![9, 8, 7]);
        // bytes for an unknown slot go nowhere
        h.from_client(&[5, 1], true);
        let (_, out) = h.from_task(UsbIn::Data(2, vec![1, 2]));
        assert_eq!(out.unwrap(), vec![2, 1, 2]);
        assert_eq!((h.bytes_in, h.bytes_out), (3, 2));
        let (a, _) = h.from_task(UsbIn::Closed(2, "gone".into()));
        assert_eq!(texts(&a)[0]["reason"], "gone");
        assert!(a
            .iter()
            .any(|a| matches!(a, Action::Event(e) if e.action == "detach")));
        assert_eq!(h.attached(), 0);
    }

    #[tokio::test]
    async fn release_waits_for_every_device() {
        let (tx, _rx) = mpsc::channel(8);
        let mut h = Hub::new(
            "vm-rel",
            "s",
            PathBuf::from("/nonexistent/qmp.sock"),
            true,
            4,
            tx,
        );
        let (stop_tx, mut stop_rx) = oneshot::channel();
        h.devs.insert(
            0,
            Dev {
                info: Info {
                    vid: 1,
                    pid: 2,
                    name: "x".into(),
                },
                to_qemu: None,
                stop: Some(stop_tx),
                attached: true,
            },
        );
        let (done, mut done_rx) = oneshot::channel();
        h.release(done);
        assert!(stop_rx.try_recv().unwrap().contains("moving"));
        assert!(done_rx.try_recv().is_err());
        h.from_task(UsbIn::Closed(0, "moving".into()));
        assert!(done_rx.try_recv().is_ok());
        // registered for its VM until dropped
        assert!(LIVE.lock().unwrap().get("vm-rel").is_some());
        drop(h);
        assert!(LIVE
            .lock()
            .unwrap()
            .get("vm-rel")
            .map(|v| v.is_empty())
            .unwrap_or(true));
    }
}

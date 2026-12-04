//! USB redirection for native clients (C5): this machine is the usbredir
//! *host* of a physical device, QEMU's `usb-redir` device in the guest its
//! peer. The `usb` data channel carries JSON control messages
//! (`attach`/`detach` and the node's `attached`/`detached`, see the node's
//! `hxc/usb.rs`) and binary messages: `dev u8` + the raw usbredir byte
//! stream of that device, split anywhere.
//!
//! This is the Rust twin of the browser client's WebUSB host (`client.html`,
//! "USB redirection (C5)") and behaves the same: a 12-byte header (type,
//! length, id; u32 little endian, the id u64 once both sides have the
//! `64bits_ids` capability, which QEMU's usb-redir needs on xHCI), our hello only after the node says
//! `attached`, QEMU's hello possibly earlier, interface info, endpoint info
//! and device connect once both hellos are in, capabilities
//! `connect_device_version`, `ep_info_max_packet_size` and `32bits_bulk_length`,
//! isochronous transfers and bulk streams refused, cancelled transfers
//! answered at once with the data they bring later kept for the next read
//! of that endpoint.
//!
//! The protocol is a state machine ([`Host`]) over a [`UsbBackend`] (the
//! device: descriptors, control/bulk/interrupt transfers, configuration);
//! the `usb` cargo feature adds the libusb backend (`usbdev.rs`). Transfers
//! block, so they run on worker threads: one per endpoint (transfers of an
//! endpoint stay in order) and one for control, a pending bulk IN never
//! holds up the other endpoints. Finished transfers come back as [`Done`]
//! and are answered by [`Host::on_done`].
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

/// Largest data message to the node (the node relays 16 KiB pieces too;
/// one message must always fit the data channel's buffer).
pub const CHUNK: usize = 16 * 1024;
/// Control transfers give up after this long.
pub const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
/// Blocking transfers are issued in slices of this length so a cancel or
/// a detach is noticed; a slice that ends without data is simply repeated.
pub const SLICE: Duration = Duration::from_millis(250);
/// The largest bulk read taken from a guest request.
const MAX_READ: usize = 4 << 20;
/// Messages beyond this are a broken stream.
const MAX_MESSAGE: usize = 64 << 20;

// usbredir message types
pub mod rt {
    pub const HELLO: u32 = 0;
    pub const CONNECT: u32 = 1;
    pub const DISCONNECT: u32 = 2;
    pub const RESET: u32 = 3;
    pub const IFINFO: u32 = 4;
    pub const EPINFO: u32 = 5;
    pub const SETCFG: u32 = 6;
    pub const GETCFG: u32 = 7;
    pub const CFGST: u32 = 8;
    pub const SETALT: u32 = 9;
    pub const GETALT: u32 = 10;
    pub const ALTST: u32 = 11;
    pub const ISOSTART: u32 = 12;
    pub const ISOSTOP: u32 = 13;
    pub const ISOST: u32 = 14;
    pub const INTSTART: u32 = 15;
    pub const INTSTOP: u32 = 16;
    pub const INTST: u32 = 17;
    pub const STREAMSALLOC: u32 = 18;
    pub const STREAMSFREE: u32 = 19;
    pub const STREAMSST: u32 = 20;
    pub const CANCEL: u32 = 21;
    pub const BRECVSTART: u32 = 25;
    pub const BRECVSTOP: u32 = 26;
    pub const CONTROL: u32 = 100;
    pub const BULK: u32 = 101;
    pub const INTR: u32 = 103;
}

const CAP_DEVVER: u32 = 1;
const CAP_EPMAXP: u32 = 4;
const CAP_IDS64: u32 = 5;
const CAP_BULK32: u32 = 6;
/// QEMU's usb-redir on an xHCI controller (the node's USB bus) needs the
/// host to have `ep_info_max_packet_size`, `32bits_bulk_length` and
/// `64bits_ids` (it uses its packet pointers as ids).
pub const OUR_CAPS: u32 =
    (1 << CAP_DEVVER) | (1 << CAP_EPMAXP) | (1 << CAP_IDS64) | (1 << CAP_BULK32);

/// usbredir status codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    Ok = 0,
    Cancelled = 1,
    Inval = 2,
    IoError = 3,
    Stall = 4,
    Timeout = 5,
    Babble = 6,
}

/// Why a transfer or request on the device failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbError {
    Stall,
    Timeout,
    Babble,
    /// The device is gone (unplugged).
    NoDevice,
    Io,
    Inval,
}

impl UsbError {
    pub fn status(self) -> Status {
        match self {
            UsbError::Stall => Status::Stall,
            UsbError::Timeout => Status::Timeout,
            UsbError::Babble => Status::Babble,
            UsbError::Inval => Status::Inval,
            UsbError::NoDevice | UsbError::Io => Status::IoError,
        }
    }
}

/// The physical device. Every call blocks (up to its timeout) and may run
/// on any thread; calls for different endpoints run at the same time.
/// `bulk_in`/`interrupt_in` return `Err(Timeout)` when nothing arrived in
/// the time and may return data that arrived before a timeout.
pub trait UsbBackend: Send + Sync + 'static {
    /// The 18-byte device descriptor.
    fn device_descriptor(&self) -> Result<Vec<u8>, String>;
    /// Every configuration descriptor with its interfaces and endpoints.
    fn config_descriptors(&self) -> Result<Vec<Vec<u8>>, String>;
    /// The configuration value in use (0 = unconfigured).
    fn active_config(&self) -> Result<u8, String>;
    /// 0 low, 1 full, 2 high, 3 super (usbredir numbering); None = guess
    /// from the descriptors.
    fn speed(&self) -> Option<u8>;
    /// Take the interfaces of the active configuration (detaching kernel
    /// drivers where the system allows); returns the interface numbers
    /// that could not be taken.
    fn claim_interfaces(&self, interfaces: &[u8]) -> Vec<u8>;
    fn release_interfaces(&self);
    fn control_in(
        &self,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        len: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>, UsbError>;
    fn control_out(
        &self,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        data: &[u8],
        timeout: Duration,
    ) -> Result<usize, UsbError>;
    fn bulk_in(&self, ep: u8, len: usize, timeout: Duration) -> Result<Vec<u8>, UsbError>;
    fn bulk_out(&self, ep: u8, data: &[u8], timeout: Duration) -> Result<usize, UsbError>;
    fn interrupt_in(&self, ep: u8, len: usize, timeout: Duration) -> Result<Vec<u8>, UsbError>;
    fn interrupt_out(&self, ep: u8, data: &[u8], timeout: Duration) -> Result<usize, UsbError>;
    fn set_configuration(&self, value: u8) -> Result<(), UsbError>;
    fn set_alt_setting(&self, interface: u8, alt: u8) -> Result<(), UsbError>;
    fn reset(&self) -> Result<(), UsbError>;
    fn clear_halt(&self, ep: u8) -> Result<(), UsbError>;
}

/// A shared handle on a device backend (what the app gives the session).
#[derive(Clone)]
pub struct SharedBackend(pub Arc<dyn UsbBackend>);

impl fmt::Debug for SharedBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("UsbBackend")
    }
}

// ---- descriptors

#[derive(Debug, Clone)]
pub struct Ep {
    pub addr: u8,
    /// 0 control, 1 isochronous, 2 bulk, 3 interrupt.
    pub kind: u8,
    pub maxp: u16,
    pub interval: u8,
}

#[derive(Debug, Clone)]
pub struct Alt {
    pub num: u8,
    pub alt: u8,
    pub cls: u8,
    pub sub: u8,
    pub proto: u8,
    pub eps: Vec<Ep>,
}

#[derive(Debug, Clone)]
pub struct Cfg {
    pub value: u8,
    pub ifaces: BTreeMap<u8, BTreeMap<u8, Alt>>,
}

#[derive(Debug, Clone)]
pub struct Desc {
    pub bcd_usb: u16,
    pub cls: u8,
    pub sub: u8,
    pub proto: u8,
    pub ep0: u16,
    pub bcd_device: u16,
    pub vid: u16,
    pub pid: u16,
    pub cfgs: Vec<Cfg>,
}

pub fn parse_config(b: &[u8]) -> Cfg {
    let mut cfg = Cfg {
        value: b.get(5).copied().unwrap_or(1),
        ifaces: BTreeMap::new(),
    };
    let mut cur: Option<(u8, u8)> = None;
    let mut o = 0;
    while o + 2 <= b.len() && b[o] >= 2 {
        let t = b[o + 1];
        if t == 4 && o + 9 <= b.len() {
            let a = Alt {
                num: b[o + 2],
                alt: b[o + 3],
                cls: b[o + 5],
                sub: b[o + 6],
                proto: b[o + 7],
                eps: Vec::new(),
            };
            cur = Some((a.num, a.alt));
            cfg.ifaces.entry(a.num).or_default().insert(a.alt, a);
        } else if t == 5 && o + 7 <= b.len() {
            if let Some((n, al)) = cur {
                if let Some(a) = cfg.ifaces.get_mut(&n).and_then(|m| m.get_mut(&al)) {
                    a.eps.push(Ep {
                        addr: b[o + 2],
                        kind: b[o + 3] & 3,
                        maxp: u16::from_le_bytes([b[o + 4], b[o + 5]]),
                        interval: b[o + 6],
                    });
                }
            }
        }
        o += b[o] as usize;
    }
    cfg
}

pub fn parse_descriptors(dev: &[u8], cfgs: &[Vec<u8>]) -> Result<Desc, String> {
    if dev.len() < 18 {
        return Err("short device descriptor".into());
    }
    Ok(Desc {
        bcd_usb: u16::from_le_bytes([dev[2], dev[3]]),
        cls: dev[4],
        sub: dev[5],
        proto: dev[6],
        ep0: if dev[7] == 0 { 64 } else { dev[7] as u16 },
        vid: u16::from_le_bytes([dev[8], dev[9]]),
        pid: u16::from_le_bytes([dev[10], dev[11]]),
        bcd_device: u16::from_le_bytes([dev[12], dev[13]]),
        cfgs: cfgs.iter().map(|c| parse_config(c)).collect(),
    })
}

/// Same guess as the browser client's `speedOf`.
pub fn speed_of(d: &Desc) -> u8 {
    if d.bcd_usb >= 0x300 {
        return 3;
    }
    let eps: Vec<&Ep> = d
        .cfgs
        .iter()
        .flat_map(|c| c.ifaces.values())
        .flat_map(|m| m.values())
        .flat_map(|a| a.eps.iter())
        .collect();
    if eps.iter().any(|e| {
        (e.kind == 2 && (e.maxp & 0x7ff) == 512)
            || (e.kind != 2 && (e.maxp & 0x7ff) > 64)
            || (e.maxp & 0x1800) != 0
    }) {
        return 2;
    }
    if d.ep0 == 8 && eps.iter().all(|e| (e.maxp & 0x7ff) <= 8) && d.bcd_usb < 0x200 {
        return 0;
    }
    1
}

/// A device ready to be redirected: descriptors read, interfaces taken.
#[derive(Clone)]
/// Made on the app's thread ([`Probe::open`] blocks), then handed to the
/// session.
pub struct Probe {
    pub vid: u16,
    pub pid: u16,
    pub name: String,
    pub(crate) be: Arc<dyn UsbBackend>,
    pub(crate) desc: Desc,
    pub(crate) cfg: u8,
    /// Interfaces that stay with this machine's own drivers.
    pub partial: Vec<u8>,
}

impl fmt::Debug for Probe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Probe({:04x}:{:04x} {})", self.vid, self.pid, self.name)
    }
}

impl Probe {
    pub fn open(name: &str, be: Arc<dyn UsbBackend>) -> Result<Probe, String> {
        let dd = be.device_descriptor()?;
        let cfgs = be.config_descriptors()?;
        let desc = parse_descriptors(&dd, &cfgs)?;
        let mut cfg = be.active_config()?;
        if cfg == 0 {
            if let Some(c) = desc.cfgs.first() {
                be.set_configuration(c.value)
                    .map_err(|e| format!("selecting a configuration: {e:?}"))?;
                cfg = c.value;
            }
        }
        let ifaces: Vec<u8> = desc
            .cfgs
            .iter()
            .find(|c| c.value == cfg)
            .map(|c| c.ifaces.keys().copied().collect())
            .unwrap_or_default();
        let partial = be.claim_interfaces(&ifaces);
        if !ifaces.is_empty() && partial.len() == ifaces.len() {
            return Err("this computer keeps the device (its own driver has every interface and could not be detached)".into());
        }
        Ok(Probe {
            vid: desc.vid,
            pid: desc.pid,
            name: name.to_string(),
            be,
            desc,
            cfg,
            partial,
        })
    }
}

// ---- what the session and the apps exchange

/// What the app asks for.
#[derive(Debug, Clone)]
pub enum UsbCmd {
    /// Redirect an opened device into the guest.
    Attach(Probe),
    Detach {
        dev: u8,
    },
}

/// What happened (JSON for the mobile apps).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum UsbEvent {
    /// The request went to the node.
    Attaching {
        dev: u8,
        vid: u16,
        pid: u16,
        name: String,
    },
    /// The node plugged the device into the guest's USB bus.
    Attached {
        dev: u8,
    },
    /// QEMU said hello and the device was announced: the guest sees it.
    Connected {
        dev: u8,
        peer: String,
    },
    Detached {
        dev: u8,
        reason: String,
    },
    Refused {
        vid: u16,
        pid: u16,
        name: String,
        reason: String,
    },
}

/// What goes to the node on the `usb` channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    Text(String),
    /// `dev` + usbredir bytes (at most [`CHUNK`]).
    Data(Vec<u8>),
}

/// A finished transfer or interrupt packet, from a worker thread.
pub enum Done {
    Transfer {
        dev: u8,
        id: u64,
        res: Result<Vec<u8>, UsbError>,
        written: usize,
    },
    Intr {
        dev: u8,
        ep: u8,
        on: Arc<AtomicBool>,
        res: Result<Vec<u8>, UsbError>,
    },
}

impl fmt::Debug for Done {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Done::Transfer { dev, id, .. } => write!(f, "Done::Transfer({dev}, {id})"),
            Done::Intr { dev, ep, .. } => write!(f, "Done::Intr({dev}, {ep})"),
        }
    }
}

impl Done {
    pub fn dev(&self) -> u8 {
        match self {
            Done::Transfer { dev, .. } | Done::Intr { dev, .. } => *dev,
        }
    }
}

// ---- the host

#[derive(Clone, Copy)]
enum Kind {
    Control {
        ep: u8,
        request: u8,
        rt: u8,
        value: u16,
        index: u16,
    },
    Bulk {
        ep: u8,
        stream: u32,
        big: bool,
    },
    Intr {
        ep: u8,
    },
}

struct Inflight {
    kind: Kind,
    cancel: Arc<AtomicBool>,
}

type Job = Box<dyn FnOnce() + Send>;

struct Worker {
    tx: Sender<Job>,
}

fn spawn_worker(name: String) -> Worker {
    let (tx, rx) = channel::<Job>();
    let _ = std::thread::Builder::new().name(name).spawn(move || {
        while let Ok(job) = rx.recv() {
            job();
        }
    });
    Worker { tx }
}

fn put(v: &mut Vec<u8>, wide: bool, ty: u32, id: u64, th: &[u8], data: &[u8]) {
    if std::env::var_os("HXC_USB_TRACE").is_some() {
        eprintln!(
            "HXC usb -> type {ty} id {id} th {} data {}",
            th.len(),
            data.len()
        );
    }
    v.extend_from_slice(&ty.to_le_bytes());
    v.extend_from_slice(&((th.len() + data.len()) as u32).to_le_bytes());
    if wide {
        v.extend_from_slice(&id.to_le_bytes());
    } else {
        v.extend_from_slice(&(id as u32).to_le_bytes());
    }
    v.extend_from_slice(th);
    v.extend_from_slice(data);
}

fn ep_index(ep: u8) -> usize {
    (((ep & 0x80) >> 3) | (ep & 0x0f)) as usize
}

/// The usbredir host of one device: feed it the node's bytes
/// ([`Host::on_bytes`]), the `attached` message ([`Host::on_attached`]) and
/// finished transfers ([`Host::on_done`]); each returns the usbredir bytes
/// for the node.
pub struct Host {
    pub dev: u8,
    be: Arc<dyn UsbBackend>,
    desc: Desc,
    cfg: u8,
    alts: HashMap<u8, u8>,
    peer_caps: Option<u32>,
    peer: String,
    hello_sent: bool,
    connected: bool,
    buf: Vec<u8>,
    inflight: HashMap<u64, Inflight>,
    cancelled: HashMap<u64, Kind>,
    orphans: HashMap<u8, Vec<u8>>,
    intr: HashMap<usize, Arc<AtomicBool>>,
    control: Option<Worker>,
    eps: HashMap<u8, Worker>,
    closed: Arc<AtomicBool>,
    gone: bool,
    broken: Option<String>,
    done: UnboundedSender<Done>,
    pub partial: Vec<u8>,
    /// usbredir bytes to the node / from the node (statistics)
    pub bytes_out: u64,
    pub bytes_in: u64,
}

impl Host {
    pub fn new(dev: u8, p: Probe, done: UnboundedSender<Done>) -> Host {
        Host {
            dev,
            be: p.be,
            desc: p.desc,
            cfg: p.cfg,
            alts: HashMap::new(),
            peer_caps: None,
            peer: String::new(),
            hello_sent: false,
            connected: false,
            buf: Vec::new(),
            inflight: HashMap::new(),
            cancelled: HashMap::new(),
            orphans: HashMap::new(),
            intr: HashMap::new(),
            control: None,
            eps: HashMap::new(),
            closed: Arc::new(AtomicBool::new(false)),
            gone: false,
            broken: None,
            done,
            partial: p.partial,
            bytes_out: 0,
            bytes_in: 0,
        }
    }

    /// QEMU's version string, once its hello is in.
    pub fn peer(&self) -> &str {
        &self.peer
    }

    /// The device was announced to the guest.
    pub fn connected(&self) -> bool {
        self.connected
    }

    /// The device is unplugged or the stream broke: detach it.
    pub fn failed(&mut self) -> Option<String> {
        if self.gone {
            Some("the device was unplugged".into())
        } else {
            self.broken.take()
        }
    }

    /// Messages carry 64-bit ids (16-byte headers); the hellos never do.
    fn wide(&self) -> bool {
        self.both(CAP_IDS64)
    }

    fn both(&self, cap: u32) -> bool {
        self.peer_caps.map(|c| c & (1 << cap) != 0).unwrap_or(false) && OUR_CAPS & (1 << cap) != 0
    }

    fn cur_alts(&self) -> Vec<Alt> {
        let Some(c) = self.desc.cfgs.iter().find(|c| c.value == self.cfg) else {
            return Vec::new();
        };
        c.ifaces
            .iter()
            .filter_map(|(n, alts)| {
                alts.get(self.alts.get(n).unwrap_or(&0))
                    .or_else(|| alts.values().next())
                    .cloned()
            })
            .collect()
    }

    fn type_header_len(&self, t: u32) -> usize {
        match t {
            rt::HELLO => 64,
            rt::SETCFG | rt::GETALT | rt::ISOSTOP | rt::INTSTART | rt::INTSTOP => 1,
            rt::SETALT => 2,
            rt::ISOSTART => 3,
            rt::STREAMSALLOC => 8,
            rt::STREAMSFREE => 4,
            rt::BRECVSTART => 10,
            rt::BRECVSTOP => 5,
            rt::CONTROL => 10,
            rt::BULK => {
                if self.both(CAP_BULK32) {
                    10
                } else {
                    8
                }
            }
            rt::INTR => 4,
            _ => 0,
        }
    }

    fn info(&self, out: &mut Vec<u8>) {
        let alts = self.cur_alts();
        let mut h = vec![0u8; 4 + 128];
        h[0..4].copy_from_slice(&(alts.len().min(32) as u32).to_le_bytes());
        for (i, a) in alts.iter().take(32).enumerate() {
            h[4 + i] = a.num;
            h[36 + i] = a.cls;
            h[68 + i] = a.sub;
            h[100 + i] = a.proto;
        }
        put(out, self.wide(), rt::IFINFO, 0, &h, &[]);
        let epmaxp = self.both(CAP_EPMAXP);
        let mut h = vec![0u8; 96 + if epmaxp { 64 } else { 0 }];
        for b in h.iter_mut().take(32) {
            *b = 255;
        }
        for i in [0usize, 16] {
            h[i] = 0;
            if epmaxp {
                h[96 + i * 2..98 + i * 2].copy_from_slice(&self.desc.ep0.to_le_bytes());
            }
        }
        for a in &alts {
            for e in &a.eps {
                let i = ep_index(e.addr);
                h[i] = e.kind;
                h[32 + i] = e.interval;
                h[64 + i] = a.num;
                if epmaxp {
                    h[96 + i * 2..98 + i * 2].copy_from_slice(&e.maxp.to_le_bytes());
                }
            }
        }
        put(out, self.wide(), rt::EPINFO, 0, &h, &[]);
    }

    fn connect(&mut self, out: &mut Vec<u8>) {
        self.info(out);
        let dv = self.both(CAP_DEVVER);
        let mut h = vec![0u8; if dv { 10 } else { 8 }];
        h[0] = self.be.speed().unwrap_or_else(|| speed_of(&self.desc));
        h[1] = self.desc.cls;
        h[2] = self.desc.sub;
        h[3] = self.desc.proto;
        h[4..6].copy_from_slice(&self.desc.vid.to_le_bytes());
        h[6..8].copy_from_slice(&self.desc.pid.to_le_bytes());
        if dv {
            h[8..10].copy_from_slice(&self.desc.bcd_device.to_le_bytes());
        }
        put(out, self.wide(), rt::CONNECT, 0, &h, &[]);
        self.connected = true;
    }

    /// The node said `attached`: our hello (the device goes in once QEMU's
    /// hello is here too).
    pub fn on_attached(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut ver = vec![0u8; 64];
        let name = b"Horcrux Console (native)";
        ver[..name.len()].copy_from_slice(name);
        put(&mut out, false, rt::HELLO, 0, &ver, &OUR_CAPS.to_le_bytes());
        self.hello_sent = true;
        if self.peer_caps.is_some() {
            self.connect(&mut out);
        }
        self.bytes_out += out.len() as u64;
        out
    }

    /// The device left the guest (detach): usbredir `device_disconnect`.
    pub fn disconnect_bytes(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.connected {
            put(&mut out, self.wide(), rt::DISCONNECT, 0, &[], &[]);
            self.connected = false;
        }
        out
    }

    /// Stop everything: workers end, interfaces go back to the system.
    pub fn close(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        self.stop_intr();
        for i in self.inflight.values() {
            i.cancel.store(true, Ordering::SeqCst);
        }
        self.control = None;
        self.eps.clear();
        self.be.release_interfaces();
    }

    fn stop_intr(&mut self) {
        for f in self.intr.values() {
            f.store(false, Ordering::SeqCst);
        }
        self.intr.clear();
    }

    fn note_err(&mut self, e: UsbError) {
        if std::env::var_os("HXC_USB_TRACE").is_some() {
            eprintln!("HXC usb dev {} backend error {e:?}", self.dev);
        }
        if e == UsbError::NoDevice {
            self.gone = true;
        }
    }

    /// usbredir bytes from the node (any split).
    pub fn on_bytes(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.bytes_in += bytes.len() as u64;
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut o = 0;
        loop {
            // 16-byte headers (64-bit ids) once both sides said they have them
            let hs = if self.wide() { 16 } else { 12 };
            if self.buf.len() - o < hs {
                break;
            }
            let b = &self.buf[o..];
            let ty = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            let len = u32::from_le_bytes([b[4], b[5], b[6], b[7]]) as usize;
            let id = if hs == 16 {
                u64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]])
            } else {
                u32::from_le_bytes([b[8], b[9], b[10], b[11]]) as u64
            };
            if len > MAX_MESSAGE {
                self.broken = Some("the guest sent a broken USB stream".into());
                self.buf.clear();
                return out;
            }
            if self.buf.len() - o < hs + len {
                break;
            }
            let body = self.buf[o + hs..o + hs + len].to_vec();
            o += hs + len;
            let hl = self.type_header_len(ty).min(body.len());
            self.handle(ty, id, &body[..hl], &body[hl..], &mut out);
        }
        self.buf.drain(..o);
        self.bytes_out += out.len() as u64;
        out
    }

    fn submit(&mut self, ep: Option<u8>, job: Job) {
        let w = match ep {
            None => self
                .control
                .get_or_insert_with(|| spawn_worker(format!("usb{}-ctl", self.dev))),
            Some(ep) => {
                let dev = self.dev;
                self.eps
                    .entry(ep)
                    .or_insert_with(|| spawn_worker(format!("usb{dev}-ep{ep:02x}")))
            }
        };
        let _ = w.tx.send(job);
    }

    fn handle(&mut self, ty: u32, id: u64, th: &[u8], data: &[u8], out: &mut Vec<u8>) {
        if std::env::var_os("HXC_USB_TRACE").is_some() {
            eprintln!(
                "HXC usb dev {} <- type {ty} id {id} th {} data {}",
                self.dev,
                th.len(),
                data.len()
            );
        }
        let t = |i: usize| th.get(i).copied().unwrap_or(0);
        let t16 = |i: usize| u16::from_le_bytes([t(i), t(i + 1)]);
        let t32 = |i: usize| u32::from_le_bytes([t(i), t(i + 1), t(i + 2), t(i + 3)]);
        match ty {
            rt::HELLO => {
                self.peer_caps = Some(if data.len() >= 4 {
                    u32::from_le_bytes([data[0], data[1], data[2], data[3]])
                } else {
                    0
                });
                self.peer = String::from_utf8_lossy(th)
                    .split('\0')
                    .next()
                    .unwrap_or("")
                    .to_string();
                // the node may pass QEMU's hello on before it says "attached"
                if self.hello_sent {
                    self.connect(out);
                }
            }
            rt::RESET => {
                self.stop_intr();
                if let Err(e) = self.be.reset() {
                    self.note_err(e);
                }
                self.reclaim();
            }
            rt::SETCFG => {
                let v = t(0);
                let mut st = Status::Ok;
                self.stop_intr();
                if v == 0 {
                    st = Status::Inval;
                } else if v == self.cfg {
                    // the guest always selects a configuration at enumeration; the device is
                    // already in it (interfaces claimed), and re-selecting would only make the
                    // kernel reset the interfaces or fail with EBUSY
                    self.reclaim();
                } else {
                    match self.be.set_configuration(v) {
                        Ok(()) => {
                            self.cfg = v;
                            self.alts.clear();
                            self.reclaim();
                        }
                        Err(e) => {
                            st = Status::IoError;
                            self.note_err(e);
                        }
                    }
                }
                put(out, self.wide(), rt::CFGST, id, &[st as u8, self.cfg], &[]);
                self.info(out);
            }
            rt::GETCFG => put(
                out,
                self.wide(),
                rt::CFGST,
                id,
                &[Status::Ok as u8, self.cfg],
                &[],
            ),
            rt::SETALT => {
                let (intf, alt) = (t(0), t(1));
                let mut st = Status::Ok;
                self.stop_intr();
                match self.be.set_alt_setting(intf, alt) {
                    Ok(()) => {
                        self.alts.insert(intf, alt);
                    }
                    Err(e) => {
                        st = Status::IoError;
                        self.note_err(e);
                    }
                }
                let cur = self.alts.get(&intf).copied().unwrap_or(0);
                put(out, self.wide(), rt::ALTST, id, &[st as u8, intf, cur], &[]);
                self.info(out);
            }
            rt::GETALT => {
                let intf = t(0);
                let known = self.cur_alts().iter().any(|a| a.num == intf);
                let alt = if known {
                    self.alts.get(&intf).copied().unwrap_or(0)
                } else {
                    255
                };
                let st = if known { Status::Ok } else { Status::Inval };
                put(out, self.wide(), rt::ALTST, id, &[st as u8, intf, alt], &[]);
            }
            rt::INTSTART | rt::INTSTOP => {
                let ep = t(0);
                let i = ep_index(ep);
                put(
                    out,
                    self.wide(),
                    rt::INTST,
                    id,
                    &[Status::Ok as u8, ep],
                    &[],
                );
                if ty == rt::INTSTART {
                    if !self
                        .intr
                        .get(&i)
                        .map(|f| f.load(Ordering::SeqCst))
                        .unwrap_or(false)
                    {
                        self.start_intr(ep);
                    }
                } else if let Some(f) = self.intr.remove(&i) {
                    f.store(false, Ordering::SeqCst);
                }
            }
            rt::ISOSTART | rt::ISOSTOP => {
                // isochronous transfers are not carried
                let st = if ty == rt::ISOSTART {
                    Status::IoError
                } else {
                    Status::Ok
                };
                put(out, self.wide(), rt::ISOST, id, &[st as u8, t(0)], &[]);
            }
            rt::STREAMSALLOC | rt::STREAMSFREE => {
                let eps = t32(0);
                let mut h = [0u8; 9];
                h[0..4].copy_from_slice(&eps.to_le_bytes());
                h[8] = if ty == rt::STREAMSALLOC {
                    Status::IoError as u8
                } else {
                    Status::Ok as u8
                };
                put(out, self.wide(), rt::STREAMSST, id, &h, &[]);
            }
            rt::CANCEL => {
                let Some(p) = self.inflight.remove(&id) else {
                    return;
                };
                p.cancel.store(true, Ordering::SeqCst);
                self.cancelled.insert(id, p.kind);
                let (ty, head) = self.reply_head(p.kind, Status::Cancelled, 0);
                put(out, self.wide(), ty, id, &head, &[]);
            }
            rt::CONTROL => {
                let k = Kind::Control {
                    ep: t(0),
                    request: t(1),
                    rt: t(2),
                    value: t16(4),
                    index: t16(6),
                };
                let length = t16(8) as usize;
                self.control_transfer(id, k, length, data.to_vec(), out);
            }
            rt::BULK | rt::INTR => {
                let ep = t(0);
                let bulk = ty == rt::BULK;
                let big = bulk && self.both(CAP_BULK32);
                let length = t16(2) as usize + if big { (t16(8) as usize) << 16 } else { 0 };
                let stream = if bulk { t32(4) } else { 0 };
                let k = if bulk {
                    Kind::Bulk { ep, stream, big }
                } else {
                    Kind::Intr { ep }
                };
                self.data_transfer(id, k, length.min(MAX_READ), data.to_vec(), out);
            }
            _ => {} // filters, buffered bulk, iso packets: nothing to do
        }
    }

    /// Take the interfaces of the (new) configuration again.
    fn reclaim(&mut self) {
        let ifaces: Vec<u8> = self
            .desc
            .cfgs
            .iter()
            .find(|c| c.value == self.cfg)
            .map(|c| c.ifaces.keys().copied().collect())
            .unwrap_or_default();
        let _ = self.be.claim_interfaces(&ifaces);
    }

    fn reply_head(&self, k: Kind, st: Status, len: usize) -> (u32, Vec<u8>) {
        match k {
            Kind::Control {
                ep,
                request,
                rt: r,
                value,
                index,
            } => {
                let mut h = vec![ep, request, r, st as u8];
                h.extend_from_slice(&value.to_le_bytes());
                h.extend_from_slice(&index.to_le_bytes());
                h.extend_from_slice(&(len as u16).to_le_bytes());
                (rt::CONTROL, h)
            }
            Kind::Bulk { ep, stream, big } => {
                let mut h = vec![ep, st as u8];
                h.extend_from_slice(&((len & 0xffff) as u16).to_le_bytes());
                h.extend_from_slice(&stream.to_le_bytes());
                if big {
                    h.extend_from_slice(&((len >> 16) as u16).to_le_bytes());
                }
                (rt::BULK, h)
            }
            Kind::Intr { ep } => {
                let mut h = vec![ep, st as u8];
                h.extend_from_slice(&(len as u16).to_le_bytes());
                (rt::INTR, h)
            }
        }
    }

    fn control_transfer(
        &mut self,
        id: u64,
        k: Kind,
        length: usize,
        data: Vec<u8>,
        out: &mut Vec<u8>,
    ) {
        let Kind::Control {
            request,
            rt: r,
            value,
            index,
            ..
        } = k
        else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.inflight.insert(
            id,
            Inflight {
                kind: k,
                cancel: cancel.clone(),
            },
        );
        let (be, tx, dev) = (self.be.clone(), self.done.clone(), self.dev);
        let _ = out;
        self.submit(
            None,
            Box::new(move || {
                let (res, written) = if cancel.load(Ordering::SeqCst) {
                    (Err(UsbError::Io), 0)
                } else if (r & 0x7f) == 0x02 && request == 1 && value == 0 {
                    // clear halt through the library (it also resets the toggle)
                    (be.clear_halt(index as u8).map(|_| Vec::new()), 0)
                } else if r & 0x80 != 0 {
                    (
                        be.control_in(r, request, value, index, length, CONTROL_TIMEOUT),
                        0,
                    )
                } else {
                    match be.control_out(r, request, value, index, &data, CONTROL_TIMEOUT) {
                        Ok(n) => (Ok(Vec::new()), n),
                        Err(e) => (Err(e), 0),
                    }
                };
                let _ = tx.send(Done::Transfer {
                    dev,
                    id,
                    res,
                    written,
                });
            }),
        );
    }

    fn data_transfer(&mut self, id: u64, k: Kind, length: usize, data: Vec<u8>, out: &mut Vec<u8>) {
        let (ep, intr) = match k {
            Kind::Bulk { ep, .. } => (ep, false),
            Kind::Intr { ep } => (ep, true),
            _ => return,
        };
        // data a cancelled read brought goes to the next read
        if ep & 0x80 != 0 {
            if let Some(left) = self.orphans.get_mut(&ep) {
                if !left.is_empty() {
                    let n = length.min(left.len());
                    let chunk: Vec<u8> = left.drain(..n).collect();
                    let (ty, head) = self.reply_head(k, Status::Ok, chunk.len());
                    put(out, self.wide(), ty, id, &head, &chunk);
                    return;
                }
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.inflight.insert(
            id,
            Inflight {
                kind: k,
                cancel: cancel.clone(),
            },
        );
        let (be, tx, dev, closed) = (
            self.be.clone(),
            self.done.clone(),
            self.dev,
            self.closed.clone(),
        );
        self.submit(
            Some(ep),
            Box::new(move || {
                let stop = || cancel.load(Ordering::SeqCst) || closed.load(Ordering::SeqCst);
                let (res, written) = if ep & 0x80 != 0 {
                    let r = loop {
                        if stop() {
                            break Err(UsbError::Io);
                        }
                        let r = if intr {
                            be.interrupt_in(ep, length, SLICE)
                        } else {
                            be.bulk_in(ep, length, SLICE)
                        };
                        if r != Err(UsbError::Timeout) {
                            break r;
                        }
                    };
                    (r, 0)
                } else {
                    let mut off = 0usize;
                    let r = loop {
                        if stop() {
                            break Err(UsbError::Io);
                        }
                        let r = if intr {
                            be.interrupt_out(ep, &data[off..], SLICE)
                        } else {
                            be.bulk_out(ep, &data[off..], SLICE)
                        };
                        match r {
                            Ok(n) => {
                                off += n;
                                if off >= data.len() || n == 0 {
                                    break Ok(Vec::new());
                                }
                            }
                            Err(UsbError::Timeout) => {}
                            Err(e) => break Err(e),
                        }
                    };
                    (r, off)
                };
                let _ = tx.send(Done::Transfer {
                    dev,
                    id,
                    res,
                    written,
                });
            }),
        );
    }

    fn start_intr(&mut self, ep: u8) {
        let on = Arc::new(AtomicBool::new(true));
        self.intr.insert(ep_index(ep), on.clone());
        let len = self
            .cur_alts()
            .iter()
            .flat_map(|a| a.eps.iter())
            .find(|e| e.addr == ep)
            .map(|e| (e.maxp as usize & 0x7ff) * (1 + ((e.maxp as usize >> 11) & 3)))
            .unwrap_or(64);
        let (be, tx, dev, closed) = (
            self.be.clone(),
            self.done.clone(),
            self.dev,
            self.closed.clone(),
        );
        let _ = std::thread::Builder::new()
            .name(format!("usb{dev}-int{ep:02x}"))
            .spawn(move || {
                while on.load(Ordering::SeqCst) && !closed.load(Ordering::SeqCst) {
                    match be.interrupt_in(ep, len, SLICE) {
                        Err(UsbError::Timeout) => continue,
                        res => {
                            let gone = res == Err(UsbError::NoDevice);
                            let bad = res.is_err();
                            if tx
                                .send(Done::Intr {
                                    dev,
                                    ep,
                                    on: on.clone(),
                                    res,
                                })
                                .is_err()
                                || gone
                            {
                                break;
                            }
                            if bad {
                                std::thread::sleep(Duration::from_millis(10));
                            }
                        }
                    }
                }
            });
    }

    /// A transfer finished on a worker thread.
    pub fn on_done(&mut self, d: Done) -> Vec<u8> {
        let mut out = Vec::new();
        match d {
            Done::Intr { ep, on, res, .. } => {
                if !on.load(Ordering::SeqCst) {
                    return out;
                }
                let (st, data) = match res {
                    Ok(d) => (Status::Ok, d),
                    Err(e) => {
                        self.note_err(e);
                        (e.status(), Vec::new())
                    }
                };
                let mut h = vec![ep, st as u8];
                h.extend_from_slice(&(data.len() as u16).to_le_bytes());
                put(&mut out, self.wide(), rt::INTR, 0, &h, &data);
            }
            Done::Transfer {
                id, res, written, ..
            } => {
                if let Some(k) = self.cancelled.remove(&id) {
                    // already answered as cancelled: a read's data goes to the next read
                    if let (Kind::Bulk { ep, .. } | Kind::Intr { ep }, Ok(d)) = (k, res) {
                        if ep & 0x80 != 0 && !d.is_empty() {
                            self.orphans.insert(ep, d);
                        }
                    }
                    return out;
                }
                let Some(p) = self.inflight.remove(&id) else {
                    return out;
                };
                let (st, data) = match res {
                    Ok(d) => (Status::Ok, d),
                    Err(e) => {
                        self.note_err(e);
                        (e.status(), Vec::new())
                    }
                };
                let len = match p.kind {
                    Kind::Control { rt: r, .. } if r & 0x80 == 0 => written,
                    Kind::Bulk { ep, .. } | Kind::Intr { ep } if ep & 0x80 == 0 => written,
                    _ => data.len(),
                };
                let (ty, head) = self.reply_head(p.kind, st, len);
                put(&mut out, self.wide(), ty, id, &head, &data);
            }
        }
        self.bytes_out += out.len() as u64;
        out
    }
}

// ---- the session's side: devices of one console session

struct Slot {
    host: Host,
    told: bool,
}

/// The devices redirected in one console session and the `usb` channel's
/// JSON. Owned by the session loop; apps talk to it with [`UsbCmd`].
pub struct UsbClient {
    slots: HashMap<u8, Slot>,
    /// Attach requests that came before the node's hello.
    waiting: Vec<Probe>,
    /// `None` until the node's hello is in.
    allowed: Option<bool>,
    max: usize,
    done: UnboundedSender<Done>,
}

fn wire(dev: u8, bytes: Vec<u8>, out: &mut Vec<Out>) {
    for piece in bytes.chunks(CHUNK) {
        let mut m = Vec::with_capacity(piece.len() + 1);
        m.push(dev);
        m.extend_from_slice(piece);
        out.push(Out::Data(m));
    }
}

impl UsbClient {
    pub fn new(done: UnboundedSender<Done>) -> UsbClient {
        UsbClient {
            slots: HashMap::new(),
            waiting: Vec::new(),
            allowed: None,
            max: 4,
            done,
        }
    }

    /// The node's `hello` (`usb`, `usb_max`).
    pub fn hello(&mut self, v: &serde_json::Value) -> (Vec<Out>, Vec<UsbEvent>) {
        self.allowed = Some(v["usb"].as_bool().unwrap_or(false));
        self.max = v["usb_max"].as_u64().unwrap_or(4) as usize;
        let mut res = (Vec::new(), Vec::new());
        for p in std::mem::take(&mut self.waiting) {
            let (o, e) = self.attach(p);
            res.0.extend(o);
            res.1.extend(e);
        }
        res
    }

    pub fn active(&self) -> usize {
        self.slots.len()
    }

    pub fn command(&mut self, c: UsbCmd) -> (Vec<Out>, Vec<UsbEvent>) {
        match c {
            UsbCmd::Attach(p) => {
                if self.allowed.is_none() {
                    self.waiting.push(p);
                    return (Vec::new(), Vec::new());
                }
                self.attach(p)
            }
            UsbCmd::Detach { dev } => {
                let mut res = (Vec::new(), Vec::new());
                self.detach(dev, "detached", true, &mut res);
                res
            }
        }
    }

    fn refuse(p: &Probe, reason: &str) -> UsbEvent {
        p.be.release_interfaces();
        UsbEvent::Refused {
            vid: p.vid,
            pid: p.pid,
            name: p.name.clone(),
            reason: reason.into(),
        }
    }

    fn attach(&mut self, p: Probe) -> (Vec<Out>, Vec<UsbEvent>) {
        if self.allowed != Some(true) {
            return (
                Vec::new(),
                vec![Self::refuse(
                    &p,
                    "USB redirection is not available for this VM or user",
                )],
            );
        }
        let Some(dev) = (0..=255u8).find(|d| !self.slots.contains_key(d)) else {
            return (Vec::new(), vec![Self::refuse(&p, "no free device slot")]);
        };
        if self.slots.len() >= self.max {
            let r = format!("at most {} USB devices per session", self.max);
            return (Vec::new(), vec![Self::refuse(&p, &r)]);
        }
        let ev = UsbEvent::Attaching {
            dev,
            vid: p.vid,
            pid: p.pid,
            name: p.name.clone(),
        };
        let text = serde_json::json!({"t": "attach", "dev": dev, "vid": p.vid, "pid": p.pid, "name": p.name});
        self.slots.insert(
            dev,
            Slot {
                host: Host::new(dev, p, self.done.clone()),
                told: false,
            },
        );
        (vec![Out::Text(text.to_string())], vec![ev])
    }

    /// Take a device out (`by_us`: tell the node). Events and messages go
    /// to `res`.
    fn detach(&mut self, dev: u8, reason: &str, by_us: bool, res: &mut (Vec<Out>, Vec<UsbEvent>)) {
        let Some(mut s) = self.slots.remove(&dev) else {
            return;
        };
        if by_us {
            let b = s.host.disconnect_bytes();
            if !b.is_empty() {
                wire(dev, b, &mut res.0);
            }
            res.0.push(Out::Text(
                serde_json::json!({"t": "detach", "dev": dev}).to_string(),
            ));
        }
        s.host.close();
        res.1.push(UsbEvent::Detached {
            dev,
            reason: reason.into(),
        });
    }

    fn settle(&mut self, dev: u8, bytes: Vec<u8>, res: &mut (Vec<Out>, Vec<UsbEvent>)) {
        wire(dev, bytes, &mut res.0);
        let Some(s) = self.slots.get_mut(&dev) else {
            return;
        };
        if s.host.connected() && !s.told {
            s.told = true;
            res.1.push(UsbEvent::Connected {
                dev,
                peer: s.host.peer().to_string(),
            });
        }
        if let Some(why) = s.host.failed() {
            self.detach(dev, &why, true, res);
        }
    }

    /// A message of the `usb` channel.
    pub fn message(&mut self, data: &[u8], binary: bool) -> (Vec<Out>, Vec<UsbEvent>) {
        let mut res = (Vec::new(), Vec::new());
        if binary {
            let Some((&dev, rest)) = data.split_first() else {
                return res;
            };
            if let Some(s) = self.slots.get_mut(&dev) {
                let b = s.host.on_bytes(rest);
                self.settle(dev, b, &mut res);
            }
            return res;
        }
        let Ok(m) = serde_json::from_slice::<serde_json::Value>(data) else {
            return res;
        };
        let Some(dev) = m["dev"].as_u64().map(|d| d as u8) else {
            return res;
        };
        match m["t"].as_str() {
            Some("attached") => {
                if let Some(s) = self.slots.get_mut(&dev) {
                    let b = s.host.on_attached();
                    res.1.push(UsbEvent::Attached { dev });
                    self.settle(dev, b, &mut res);
                }
            }
            Some("detached") => {
                let r = m["reason"].as_str().unwrap_or("detached").to_string();
                self.detach(dev, &r, false, &mut res);
            }
            _ => {}
        }
        res
    }

    /// A finished transfer.
    pub fn done(&mut self, d: Done) -> (Vec<Out>, Vec<UsbEvent>) {
        let mut res = (Vec::new(), Vec::new());
        let dev = d.dev();
        if let Some(s) = self.slots.get_mut(&dev) {
            let b = s.host.on_done(d);
            self.settle(dev, b, &mut res);
        }
        res
    }

    /// The session ended: every device goes back to its owner.
    pub fn fail_all(&mut self, reason: &str) -> Vec<UsbEvent> {
        let mut res = (Vec::new(), Vec::new());
        let devs: Vec<u8> = self.slots.keys().copied().collect();
        for d in devs {
            self.detach(d, reason, false, &mut res);
        }
        for p in std::mem::take(&mut self.waiting) {
            res.1.push(Self::refuse(&p, reason));
        }
        res.1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel as std_channel, Receiver};
    use std::sync::Mutex;
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

    /// An FTDI-like full-speed device: one interface, bulk in 0x81, bulk out
    /// 0x02, interrupt in 0x83; every transfer goes through channels the
    /// test controls.
    struct Fake {
        bulk_in: Mutex<Receiver<Vec<u8>>>,
        intr_in: Mutex<Receiver<Vec<u8>>>,
        written: Mutex<Vec<(u8, Vec<u8>)>>,
        calls: Mutex<Vec<String>>,
    }

    fn dev_desc() -> Vec<u8> {
        vec![
            18, 1, 0x00, 0x02, 0, 0, 0, 8, 0x03, 0x04, 0x01, 0x60, 0x00, 0x06, 1, 2, 3, 1,
        ]
    }

    fn cfg_desc() -> Vec<u8> {
        let mut c = vec![9, 2, 0, 0, 1, 1, 0, 0x80, 50];
        c.extend_from_slice(&[9, 4, 0, 0, 3, 0xff, 0xff, 0xff, 0]);
        c.extend_from_slice(&[7, 5, 0x81, 2, 64, 0, 0]);
        c.extend_from_slice(&[7, 5, 0x02, 2, 64, 0, 0]);
        c.extend_from_slice(&[7, 5, 0x83, 3, 8, 0, 10]);
        let n = c.len() as u16;
        c[2..4].copy_from_slice(&n.to_le_bytes());
        c
    }

    impl UsbBackend for Fake {
        fn device_descriptor(&self) -> Result<Vec<u8>, String> {
            Ok(dev_desc())
        }
        fn config_descriptors(&self) -> Result<Vec<Vec<u8>>, String> {
            Ok(vec![cfg_desc()])
        }
        fn active_config(&self) -> Result<u8, String> {
            Ok(1)
        }
        fn speed(&self) -> Option<u8> {
            None
        }
        fn claim_interfaces(&self, _: &[u8]) -> Vec<u8> {
            self.calls.lock().unwrap().push("claim".into());
            Vec::new()
        }
        fn release_interfaces(&self) {
            self.calls.lock().unwrap().push("release".into());
        }
        fn control_in(
            &self,
            rt: u8,
            req: u8,
            value: u16,
            _i: u16,
            len: usize,
            _t: Duration,
        ) -> Result<Vec<u8>, UsbError> {
            if rt == 0x80 && req == 6 && value == 0x0100 {
                return Ok(dev_desc()[..len.min(18)].to_vec());
            }
            if req == 0x99 {
                return Err(UsbError::Stall);
            }
            Ok(vec![0xaa; len.min(4)])
        }
        fn control_out(
            &self,
            _rt: u8,
            req: u8,
            _v: u16,
            _i: u16,
            data: &[u8],
            _t: Duration,
        ) -> Result<usize, UsbError> {
            self.written.lock().unwrap().push((req, data.to_vec()));
            Ok(data.len())
        }
        fn bulk_in(&self, _ep: u8, len: usize, t: Duration) -> Result<Vec<u8>, UsbError> {
            match self.bulk_in.lock().unwrap().recv_timeout(t) {
                Ok(mut d) => {
                    d.truncate(len);
                    Ok(d)
                }
                Err(_) => Err(UsbError::Timeout),
            }
        }
        fn bulk_out(&self, ep: u8, data: &[u8], _t: Duration) -> Result<usize, UsbError> {
            self.written.lock().unwrap().push((ep, data.to_vec()));
            Ok(data.len())
        }
        fn interrupt_in(&self, _ep: u8, _len: usize, t: Duration) -> Result<Vec<u8>, UsbError> {
            match self.intr_in.lock().unwrap().recv_timeout(t) {
                Ok(d) => Ok(d),
                Err(_) => Err(UsbError::Timeout),
            }
        }
        fn interrupt_out(&self, ep: u8, data: &[u8], _t: Duration) -> Result<usize, UsbError> {
            self.written.lock().unwrap().push((ep, data.to_vec()));
            Ok(data.len())
        }
        fn set_configuration(&self, v: u8) -> Result<(), UsbError> {
            self.calls.lock().unwrap().push(format!("setcfg {v}"));
            Ok(())
        }
        fn set_alt_setting(&self, i: u8, a: u8) -> Result<(), UsbError> {
            self.calls.lock().unwrap().push(format!("setalt {i} {a}"));
            Ok(())
        }
        fn reset(&self) -> Result<(), UsbError> {
            self.calls.lock().unwrap().push("reset".into());
            Ok(())
        }
        fn clear_halt(&self, ep: u8) -> Result<(), UsbError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("clearhalt {ep:02x}"));
            Ok(())
        }
    }

    struct Rig {
        host: Host,
        rx: UnboundedReceiver<Done>,
        be: Arc<Fake>,
        bulk: Sender<Vec<u8>>,
        intr: Sender<Vec<u8>>,
    }

    fn rig() -> Rig {
        let (b_tx, b_rx) = std_channel();
        let (i_tx, i_rx) = std_channel();
        let be = Arc::new(Fake {
            bulk_in: Mutex::new(b_rx),
            intr_in: Mutex::new(i_rx),
            written: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
        });
        let p = Probe::open("FT232R", be.clone()).unwrap();
        let (tx, rx) = unbounded_channel();
        Rig {
            host: Host::new(0, p, tx),
            rx,
            be,
            bulk: b_tx,
            intr: i_tx,
        }
    }

    impl Rig {
        fn done(&mut self) -> Done {
            for _ in 0..500 {
                if let Ok(d) = self.rx.try_recv() {
                    return d;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("no transfer finished");
        }
        fn pump(&mut self) -> Vec<u8> {
            let d = self.done();
            self.host.on_done(d)
        }
    }

    /// (type, id, type header + data) of what the host sent: hellos have
    /// 12-byte headers, the rest 16 once both sides have 64-bit ids
    fn msgs(b: &[u8]) -> Vec<(u32, u32, Vec<u8>)> {
        msgs_with(b, false)
    }

    /// Same for a peer without the optional capabilities (12-byte headers).
    fn msgs_n(b: &[u8]) -> Vec<(u32, u32, Vec<u8>)> {
        msgs_with(b, true)
    }

    fn msgs_with(b: &[u8], narrow: bool) -> Vec<(u32, u32, Vec<u8>)> {
        let mut v = Vec::new();
        let mut o = 0;
        while o < b.len() {
            let ty = u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
            let len = u32::from_le_bytes(b[o + 4..o + 8].try_into().unwrap()) as usize;
            let hs = if ty == rt::HELLO || narrow { 12 } else { 16 };
            let id = if hs == 16 {
                u64::from_le_bytes(b[o + 8..o + 16].try_into().unwrap())
            } else {
                u32::from_le_bytes(b[o + 8..o + 12].try_into().unwrap()) as u64
            };
            v.push((ty, id as u32, b[o + hs..o + hs + len].to_vec()));
            o += hs + len;
        }
        assert_eq!(o, b.len());
        v
    }

    fn msg(ty: u32, id: u32, th: &[u8], data: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        put(&mut v, ty != rt::HELLO, ty, id as u64, th, data);
        v
    }

    fn msg_n(ty: u32, id: u32, th: &[u8], data: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        put(&mut v, false, ty, id as u64, th, data);
        v
    }

    fn qemu_hello(caps: u32) -> Vec<u8> {
        let mut ver = vec![0u8; 64];
        ver[..9].copy_from_slice(b"qemu 10.0");
        msg(rt::HELLO, 0, &ver, &caps.to_le_bytes())
    }

    fn all_caps() -> u32 {
        OUR_CAPS | 1 | (1 << 3)
    }

    #[test]
    fn descriptors_speed_and_probe() {
        let d = parse_descriptors(&dev_desc(), &[cfg_desc()]).unwrap();
        assert_eq!(
            (d.vid, d.pid, d.bcd_device, d.ep0),
            (0x0403, 0x6001, 0x0600, 8)
        );
        assert_eq!(d.cfgs[0].value, 1);
        let alt = &d.cfgs[0].ifaces[&0][&0];
        assert_eq!(alt.eps.len(), 3);
        assert_eq!(speed_of(&d), 1);
        let r = rig();
        assert_eq!(r.be.calls.lock().unwrap().as_slice(), ["claim"]);
    }

    #[test]
    fn hello_goes_after_attached_and_qemu_hello_first_or_last() {
        // QEMU's hello after "attached": our hello at once, the device when theirs is in
        let mut r = rig();
        let out = r.host.on_attached();
        let m = msgs(&out);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].0, rt::HELLO);
        assert_eq!(m[0].2.len(), 64 + 4);
        assert!(m[0].2.starts_with(b"Horcrux Console (native)"));
        assert_eq!(
            u32::from_le_bytes(m[0].2[64..68].try_into().unwrap()),
            OUR_CAPS
        );
        assert!(!r.host.connected());
        let out = r.host.on_bytes(&qemu_hello(all_caps()));
        let m = msgs(&out);
        assert_eq!(
            m.iter().map(|x| x.0).collect::<Vec<_>>(),
            [rt::IFINFO, rt::EPINFO, rt::CONNECT]
        );
        assert!(r.host.connected());
        assert_eq!(r.host.peer(), "qemu 10.0");

        // QEMU's hello before "attached": nothing until attached, then hello + the device
        let mut r = rig();
        assert!(r.host.on_bytes(&qemu_hello(all_caps())).is_empty());
        let m = msgs(&r.host.on_attached());
        assert_eq!(
            m.iter().map(|x| x.0).collect::<Vec<_>>(),
            [rt::HELLO, rt::IFINFO, rt::EPINFO, rt::CONNECT]
        );
    }

    #[test]
    fn info_and_connect_bytes() {
        let mut r = rig();
        r.host.on_attached();
        let m = msgs(&r.host.on_bytes(&qemu_hello(all_caps())));
        // interface info: count, numbers, classes, subclasses, protocols
        let i = &m[0].2;
        assert_eq!(i.len(), 4 + 128);
        assert_eq!(u32::from_le_bytes(i[0..4].try_into().unwrap()), 1);
        assert_eq!(
            (i[4], i[4 + 32], i[4 + 64], i[4 + 96]),
            (0, 0xff, 0xff, 0xff)
        );
        // endpoint info: type[32], interval[32], interface[32], max packet [32 x u16]
        let e = &m[1].2;
        assert_eq!(e.len(), 96 + 64);
        assert_eq!(e[0], 0); // ep0 out is control
        assert_eq!(e[16], 0);
        let i81 = ep_index(0x81);
        let i02 = ep_index(0x02);
        let i83 = ep_index(0x83);
        assert_eq!((e[i81], e[i02], e[i83]), (2, 2, 3));
        assert_eq!(e[32 + i83], 10);
        assert_eq!(e[64 + i81], 0);
        assert_eq!(e[1], 255); // unused
        assert_eq!(
            u16::from_le_bytes(e[96 + i81 * 2..98 + i81 * 2].try_into().unwrap()),
            64
        );
        assert_eq!(
            u16::from_le_bytes(e[96 + i83 * 2..98 + i83 * 2].try_into().unwrap()),
            8
        );
        assert_eq!(u16::from_le_bytes(e[96..98].try_into().unwrap()), 8); // ep0 max packet
                                                                          // device connect: speed full(1), class, sub, proto, vid, pid, bcdDevice
        let c = &m[2].2;
        assert_eq!(
            c.as_slice(),
            [1, 0, 0, 0, 0x03, 0x04, 0x01, 0x60, 0x00, 0x06]
        );
        // a peer without the optional capabilities gets the short forms
        let mut r = rig();
        r.host.on_attached();
        let m = msgs_n(&r.host.on_bytes(&qemu_hello(0)));
        assert_eq!(m[1].2.len(), 96);
        assert_eq!(m[2].2.len(), 8);
    }

    fn connected_rig() -> Rig {
        let mut r = rig();
        r.host.on_attached();
        r.host.on_bytes(&qemu_hello(all_caps()));
        r
    }

    #[test]
    fn control_round_trip_and_stall() {
        let mut r = connected_rig();
        // GET_DESCRIPTOR(device) 18 bytes: ep, request, requesttype, status, value, index, length
        let th = [0u8, 6, 0x80, 0, 0x00, 0x01, 0, 0, 18, 0];
        assert!(r.host.on_bytes(&msg(rt::CONTROL, 7, &th, &[])).is_empty());
        let m = msgs(&r.pump());
        assert_eq!(m.len(), 1);
        assert_eq!((m[0].0, m[0].1), (rt::CONTROL, 7));
        assert_eq!(m[0].2[3], Status::Ok as u8);
        assert_eq!(u16::from_le_bytes([m[0].2[8], m[0].2[9]]), 18);
        assert_eq!(&m[0].2[10..], dev_desc().as_slice());
        // a vendor OUT request carries its data and answers with the length written
        let th = [0u8, 0x03, 0x40, 0, 0x01, 0x00, 0, 0, 3, 0];
        r.host.on_bytes(&msg(rt::CONTROL, 8, &th, &[1, 2, 3]));
        let m = msgs(&r.pump());
        assert_eq!(m[0].2[3], Status::Ok as u8);
        assert_eq!(u16::from_le_bytes([m[0].2[8], m[0].2[9]]), 3);
        assert_eq!(r.be.written.lock().unwrap()[0], (3, vec![1, 2, 3]));
        // a stalled request is answered with the stall status
        let th = [0u8, 0x99, 0xc0, 0, 0, 0, 0, 0, 4, 0];
        r.host.on_bytes(&msg(rt::CONTROL, 9, &th, &[]));
        let m = msgs(&r.pump());
        assert_eq!(m[0].2[3], Status::Stall as u8);
        assert_eq!(m[0].2.len(), 10);
        // CLEAR_FEATURE(ENDPOINT_HALT) becomes a clear halt
        let th = [0u8, 1, 0x02, 0, 0, 0, 0x81, 0, 0, 0];
        r.host.on_bytes(&msg(rt::CONTROL, 10, &th, &[]));
        let m = msgs(&r.pump());
        assert_eq!(m[0].2[3], Status::Ok as u8);
        assert!(r
            .be
            .calls
            .lock()
            .unwrap()
            .contains(&"clearhalt 81".to_string()));
    }

    #[test]
    fn ids_are_64_bit_and_echoed_whole() {
        let mut r = connected_rig();
        let id: u64 = 0x5566_7788_99aa_bbcc; // QEMU uses its packet pointers
        let th = [0u8, 6, 0x80, 0, 0x00, 0x01, 0, 0, 18, 0];
        let mut m = Vec::new();
        put(&mut m, true, rt::CONTROL, id, &th, &[]);
        r.host.on_bytes(&m);
        let out = r.pump();
        assert_eq!(u64::from_le_bytes(out[8..16].try_into().unwrap()), id);
        assert_eq!(
            u32::from_le_bytes(out[0..4].try_into().unwrap()),
            rt::CONTROL
        );
        // the hello that carries the capabilities has a 12-byte header
        let mut r2 = rig();
        let out = r2.host.on_attached();
        assert_eq!(out.len(), 12 + 64 + 4);
    }

    #[test]
    fn bulk_round_trip() {
        let mut r = connected_rig();
        // bulk header with 32-bit length: ep, status, length u16, stream u32, length high u16
        let out_th = [0x02u8, 0, 5, 0, 0, 0, 0, 0, 0, 0];
        r.host.on_bytes(&msg(rt::BULK, 1, &out_th, b"hello"));
        let m = msgs(&r.pump());
        assert_eq!((m[0].0, m[0].1), (rt::BULK, 1));
        assert_eq!(m[0].2[0..2], [0x02, 0]);
        assert_eq!(u16::from_le_bytes([m[0].2[2], m[0].2[3]]), 5);
        assert_eq!(
            r.be.written.lock().unwrap().last().unwrap(),
            &(0x02, b"hello".to_vec())
        );
        // a read waits until the device has data (other endpoints are not held up)
        let in_th = [0x81u8, 0, 0x00, 0x01, 0, 0, 0, 0, 0, 0]; // 256 bytes
        assert!(r.host.on_bytes(&msg(rt::BULK, 2, &in_th, &[])).is_empty());
        r.host.on_bytes(&msg(rt::BULK, 3, &out_th, b"hello"));
        let m = msgs(&r.pump());
        assert_eq!(m[0].1, 3, "the write overtakes the pending read");
        r.bulk.send(vec![9; 300]).unwrap();
        let m = msgs(&r.pump());
        assert_eq!((m[0].0, m[0].1), (rt::BULK, 2));
        assert_eq!(u16::from_le_bytes([m[0].2[2], m[0].2[3]]), 256);
        assert_eq!(m[0].2.len(), 10 + 256);
        // without the 32-bit capability the header is 8 bytes
        let mut r = rig();
        r.host.on_attached();
        r.host.on_bytes(&qemu_hello(0));
        let th = [0x02u8, 0, 2, 0, 0, 0, 0, 0];
        r.host.on_bytes(&msg_n(rt::BULK, 1, &th, b"hi"));
        let m = msgs_n(&r.pump());
        assert_eq!(m[0].2.len(), 8);
    }

    #[test]
    fn cancel_answers_at_once_and_orphan_data_goes_to_the_next_read() {
        let mut r = connected_rig();
        let in_th = [0x81u8, 0, 64, 0, 0, 0, 0, 0, 0, 0];
        r.host.on_bytes(&msg(rt::BULK, 5, &in_th, &[]));
        let m = msgs(&r.host.on_bytes(&msg(rt::CANCEL, 5, &[], &[])));
        assert_eq!(m.len(), 1);
        assert_eq!((m[0].0, m[0].1), (rt::BULK, 5));
        assert_eq!(m[0].2[1], Status::Cancelled as u8);
        // the worker notices the cancel; data that raced it is kept
        r.bulk.send(vec![1, 2, 3]).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let d = r.done();
        assert!(
            r.host.on_done(d).is_empty(),
            "a cancelled transfer is not answered twice"
        );
        // the data raced the cancel (answered at once from the orphan slot) or
        // was still waiting in the device (read by the next transfer)
        let out = r.host.on_bytes(&msg(rt::BULK, 6, &in_th, &[]));
        let m = if out.is_empty() {
            msgs(&r.pump())
        } else {
            msgs(&out)
        };
        assert_eq!(m[0].1, 6);
        assert_eq!(m[0].2[1], Status::Ok as u8);
        assert_eq!(&m[0].2[10..], &[1, 2, 3]);
        // cancelling something that is not running does nothing
        assert!(r.host.on_bytes(&msg(rt::CANCEL, 77, &[], &[])).is_empty());
    }

    #[test]
    fn orphan_data_is_returned_in_order_and_split_by_length() {
        let mut r = connected_rig();
        r.host.orphans.insert(0x81, vec![1, 2, 3, 4, 5]);
        let th = [0x81u8, 0, 2, 0, 0, 0, 0, 0, 0, 0];
        let m = msgs(&r.host.on_bytes(&msg(rt::BULK, 1, &th, &[])));
        assert_eq!(&m[0].2[10..], &[1, 2]);
        let m = msgs(&r.host.on_bytes(&msg(rt::BULK, 2, &th, &[])));
        assert_eq!(&m[0].2[10..], &[3, 4]);
    }

    #[test]
    fn interrupt_receiving() {
        let mut r = connected_rig();
        let m = msgs(&r.host.on_bytes(&msg(rt::INTSTART, 3, &[0x83], &[])));
        assert_eq!((m[0].0, m[0].1), (rt::INTST, 3));
        assert_eq!(m[0].2, [0, 0x83]);
        r.intr.send(vec![7, 8]).unwrap();
        let m = msgs(&r.pump());
        assert_eq!((m[0].0, m[0].1), (rt::INTR, 0));
        assert_eq!(m[0].2, [0x83, 0, 2, 0, 7, 8]);
        // stopped: later data is not sent
        r.host.on_bytes(&msg(rt::INTSTOP, 4, &[0x83], &[]));
        r.intr.send(vec![1]).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        while let Ok(d) = r.rx.try_recv() {
            assert!(r.host.on_done(d).is_empty());
        }
    }

    #[test]
    fn configuration_alt_reset_and_refusals() {
        let mut r = connected_rig();
        let m = msgs(&r.host.on_bytes(&msg(rt::GETCFG, 1, &[], &[])));
        assert_eq!((m[0].0, m[0].2.clone()), (rt::CFGST, vec![0, 1]));
        let m = msgs(&r.host.on_bytes(&msg(rt::SETCFG, 2, &[1], &[])));
        assert_eq!(
            m.iter().map(|x| x.0).collect::<Vec<_>>(),
            [rt::CFGST, rt::IFINFO, rt::EPINFO]
        );
        assert_eq!(m[0].2, [0, 1]);
        let m = msgs(&r.host.on_bytes(&msg(rt::SETCFG, 3, &[0], &[])));
        assert_eq!(m[0].2[0], Status::Inval as u8);
        let m = msgs(&r.host.on_bytes(&msg(rt::SETALT, 4, &[0, 0], &[])));
        assert_eq!((m[0].0, m[0].2.clone()), (rt::ALTST, vec![0, 0, 0]));
        let m = msgs(&r.host.on_bytes(&msg(rt::GETALT, 5, &[9], &[])));
        assert_eq!(m[0].2, [Status::Inval as u8, 9, 255]);
        let m = msgs(&r.host.on_bytes(&msg(rt::GETALT, 6, &[0], &[])));
        assert_eq!(m[0].2, [0, 0, 0]);
        // isochronous and bulk streams are refused
        let m = msgs(&r.host.on_bytes(&msg(rt::ISOSTART, 7, &[0x84, 0, 0], &[])));
        assert_eq!(
            (m[0].0, m[0].2.clone()),
            (rt::ISOST, vec![Status::IoError as u8, 0x84])
        );
        let m = msgs(
            &r.host
                .on_bytes(&msg(rt::STREAMSALLOC, 8, &[2, 0, 0, 0, 1, 0, 0, 0], &[])),
        );
        assert_eq!(m[0].0, rt::STREAMSST);
        assert_eq!(m[0].2[8], Status::IoError as u8);
        assert_eq!(u32::from_le_bytes(m[0].2[0..4].try_into().unwrap()), 2);
        r.host.on_bytes(&msg(rt::RESET, 9, &[], &[]));
        let calls = r.be.calls.lock().unwrap().clone();
        assert!(calls.contains(&"reset".to_string()));
        // re-selecting the active configuration is answered without touching the device
        assert!(!calls.contains(&"setcfg 1".to_string()));
        assert!(calls.contains(&"setalt 0 0".to_string()));
    }

    #[test]
    fn any_split_of_the_stream_works() {
        let mut r = connected_rig();
        let mut all = msg(rt::GETCFG, 1, &[], &[]);
        all.extend(msg(rt::GETALT, 2, &[0], &[]));
        let mut out = Vec::new();
        for b in &all {
            out.extend(r.host.on_bytes(&[*b]));
        }
        assert_eq!(msgs(&out).len(), 2);
        // a broken length detaches
        r.host
            .on_bytes(&[0, 0, 0, 0, 0xff, 0xff, 0xff, 0x7f, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert!(r.host.failed().is_some());
    }

    #[test]
    fn client_json_and_data_framing() {
        let (tx, mut rx) = unbounded_channel();
        let mut c = UsbClient::new(tx);
        let (b_tx, b_rx) = std_channel();
        let (_i_tx, i_rx) = std_channel();
        let be = Arc::new(Fake {
            bulk_in: Mutex::new(b_rx),
            intr_in: Mutex::new(i_rx),
            written: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
        });
        let _keep = b_tx;
        // before the node's hello the request waits; the hello starts it
        let p = Probe::open("FT232R", be.clone()).unwrap();
        let (o, e) = c.command(UsbCmd::Attach(p));
        assert!(o.is_empty() && e.is_empty());
        let (o, e) = c.hello(&serde_json::json!({"t": "hello", "usb": true, "usb_max": 2}));
        let Out::Text(t) = &o[0] else { panic!() };
        let v: serde_json::Value = serde_json::from_str(t).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"t": "attach", "dev": 0, "vid": 0x403, "pid": 0x6001, "name": "FT232R"})
        );
        assert_eq!(
            e[0],
            UsbEvent::Attaching {
                dev: 0,
                vid: 0x403,
                pid: 0x6001,
                name: "FT232R".into()
            }
        );
        // attached: our hello goes out as dev 0 + usbredir bytes
        let (o, e) = c.message(br#"{"t":"attached","dev":0}"#, false);
        assert_eq!(e, vec![UsbEvent::Attached { dev: 0 }]);
        let Out::Data(d) = &o[0] else { panic!() };
        assert_eq!(d[0], 0);
        assert_eq!(msgs(&d[1..])[0].0, rt::HELLO);
        // QEMU's hello: the device is connected
        let mut q = vec![0u8];
        q.extend(qemu_hello(all_caps()));
        let (o, e) = c.message(&q, true);
        assert_eq!(o.len(), 1);
        assert_eq!(
            e,
            vec![UsbEvent::Connected {
                dev: 0,
                peer: "qemu 10.0".into()
            }]
        );
        // a device beyond the node's limit and an unknown device
        for _ in 0..2 {
            let p = Probe::open("x", be.clone()).unwrap();
            let (_, e) = c.command(UsbCmd::Attach(p));
            assert!(matches!(
                e[0],
                UsbEvent::Attaching { .. } | UsbEvent::Refused { .. }
            ));
        }
        assert_eq!(c.active(), 2);
        let p = Probe::open("x", be.clone()).unwrap();
        let (o, e) = c.command(UsbCmd::Attach(p));
        assert!(o.is_empty());
        assert!(matches!(&e[0], UsbEvent::Refused { reason, .. } if reason.contains("at most 2")));
        // the node ends one, the user another
        let (_, e) = c.message(
            br#"{"t":"detached","dev":1,"reason":"QEMU refused"}"#,
            false,
        );
        assert_eq!(
            e,
            vec![UsbEvent::Detached {
                dev: 1,
                reason: "QEMU refused".into()
            }]
        );
        let (o, e) = c.command(UsbCmd::Detach { dev: 0 });
        assert_eq!(
            e,
            vec![UsbEvent::Detached {
                dev: 0,
                reason: "detached".into()
            }]
        );
        // the guest is told first, then the node
        let Out::Data(d) = &o[0] else { panic!() };
        assert_eq!(msgs(&d[1..])[0].0, rt::DISCONNECT);
        assert!(matches!(&o[1], Out::Text(t) if t.contains("\"detach\"")));
        assert_eq!(c.active(), 0);
        assert!(rx.try_recv().is_err());
        // refused when the node does not offer USB
        let (tx, _rx) = unbounded_channel();
        let mut c = UsbClient::new(tx);
        c.hello(&serde_json::json!({"usb": false}));
        let (_, e) = c.command(UsbCmd::Attach(Probe::open("x", be).unwrap()));
        assert!(matches!(&e[0], UsbEvent::Refused { .. }));
    }

    #[test]
    fn data_is_cut_into_channel_sized_messages() {
        let mut out = Vec::new();
        wire(3, vec![5; CHUNK * 2 + 10], &mut out);
        assert_eq!(out.len(), 3);
        for o in &out {
            let Out::Data(d) = o else { panic!() };
            assert_eq!(d[0], 3);
            assert!(d.len() <= CHUNK + 1);
        }
    }
}

//! The desktop owns the selected local device for as long as its session's
//! USB channel stays open. USB libraries are loaded only on demand.
use horcrux_console_client::{session::ToSession, usb};
use std::sync::mpsc;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub bus: u8,
    pub address: u8,
    pub vendor: u16,
    pub product: u16,
    pub name: String,
    pub kind: Kind,
}

/// What the picker calls a device. Webcams and smart-card readers are USB
/// devices like any other: they ride the same redirection channel and the same
/// `VM.Console.USB` gate, the kind only labels them for the user.
// Only the Linux device scan classifies devices; other platforms never build one.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Webcam,
    SmartCard,
    Other,
}

/// USB-IF base classes: 0x0e is Video (UVC; cameras often use the
/// "miscellaneous" device class 0xef and say Video per interface) and 0x0b is
/// Smart Card (CCID readers, whose card is reached by PC/SC in the guest).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn kind_of(device_class: u8, interface_classes: &[u8]) -> Kind {
    if device_class == 0x0e || interface_classes.contains(&0x0e) {
        Kind::Webcam
    } else if device_class == 0x0b || interface_classes.contains(&0x0b) {
        Kind::SmartCard
    } else {
        Kind::Other
    }
}

impl Device {
    pub fn id(&self) -> String {
        format!("{}-{}", self.bus, self.address)
    }

    pub fn label(&self) -> String {
        let kind = match self.kind {
            Kind::Webcam => " webcam,",
            Kind::SmartCard => " smart card,",
            Kind::Other => "",
        };
        format!(
            "{} [{:04x}:{:04x},{} {}]",
            self.name,
            self.vendor,
            self.product,
            kind,
            self.id()
        )
    }
}

pub struct Attached {
    _stop: mpsc::Sender<()>,
    pub finished: mpsc::Receiver<Result<(), String>>,
}

pub fn attach(device: Device, session: &UnboundedSender<ToSession>) -> Result<Attached, String> {
    let (request, port) = usb::stream();
    let (stop, cancelled) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("hxc-usb".into())
        .spawn(move || {
            let _ = done.send(platform::run(&device, port, cancelled));
        })
        .map_err(|e| e.to_string())?;
    session
        .send(ToSession::Usb(request))
        .map_err(|_| "Console closed".to_string())?;
    Ok(Attached {
        _stop: stop,
        finished,
    })
}

pub use platform::devices;

#[cfg(not(target_os = "linux"))]
mod platform {
    use super::*;

    pub fn devices() -> Result<Vec<Device>, String> {
        Err("USB redirection is available in the Linux desktop client".into())
    }

    pub fn run(_: &Device, _: usb::Port, _: mpsc::Receiver<()>) -> Result<(), String> {
        devices().map(|_| ())
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use libloading::Library;
    use std::ffi::{c_char, c_int, c_long, c_void, CStr};
    use std::fs;
    use std::path::Path;
    use std::ptr;

    fn device_at(path: &Path) -> Option<Device> {
        let read = |name| {
            fs::read_to_string(path.join(name))
                .ok()
                .map(|s| s.trim().to_string())
        };
        let class = read("bDeviceClass")?;
        let hex = |s: &str| u8::from_str_radix(s, 16).ok();
        let interfaces: Vec<u8> = fs::read_dir(path)
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let e = e.ok()?;
                e.file_name()
                    .to_string_lossy()
                    .contains(':')
                    .then_some(())?;
                hex(fs::read_to_string(e.path().join("bInterfaceClass"))
                    .ok()?
                    .trim())
            })
            .collect();
        // Root hubs and downstream hubs cannot be redirected as endpoints.
        if class == "09" {
            return None;
        }
        Some(Device {
            bus: read("busnum")?.parse().ok()?,
            address: read("devnum")?.parse().ok()?,
            vendor: u16::from_str_radix(&read("idVendor")?, 16).ok()?,
            product: u16::from_str_radix(&read("idProduct")?, 16).ok()?,
            kind: kind_of(hex(&class)?, &interfaces),
            name: read("product")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "USB device".into()),
        })
    }

    pub fn devices() -> Result<Vec<Device>, String> {
        let mut devices: Vec<_> = fs::read_dir("/sys/bus/usb/devices")
            .map_err(|e| format!("List local USB devices: {e}"))?
            .filter_map(|e| device_at(&e.ok()?.path()))
            .collect();
        devices.sort_by_key(|d| (d.bus, d.address));
        Ok(devices)
    }

    type Ptr = *mut c_void;
    type Log = unsafe extern "C" fn(Ptr, c_int, *const c_char);
    type Io = unsafe extern "C" fn(Ptr, *mut u8, c_int) -> c_int;
    #[repr(C)]
    struct Timeval {
        sec: c_long,
        usec: c_long,
    }

    struct IoState {
        port: usb::Port,
        current: Vec<u8>,
        offset: usize,
    }

    unsafe extern "C" fn log(_: Ptr, level: c_int, msg: *const c_char) {
        if !msg.is_null() {
            // usbredir supplies a NUL-terminated string for the callback.
            let msg = unsafe { CStr::from_ptr(msg) }.to_string_lossy();
            tracing::debug!(level, "{msg}");
        }
    }

    unsafe extern "C" fn read(state: Ptr, data: *mut u8, count: c_int) -> c_int {
        if count <= 0 {
            return 0;
        }
        // The worker is the only libusb event handler. The callbacks never
        // run concurrently, and usbredir passes back our IoState pointer.
        let state = unsafe { &mut *state.cast::<IoState>() };
        if state.offset == state.current.len() {
            match state.port.recv.try_recv() {
                Ok(bytes) => {
                    state.current = bytes;
                    state.offset = 0;
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => return 0,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => return -1,
            }
        }
        let n = (state.current.len() - state.offset).min(count as usize);
        unsafe { ptr::copy_nonoverlapping(state.current.as_ptr().add(state.offset), data, n) };
        state.offset += n;
        n as c_int
    }

    unsafe extern "C" fn write(state: Ptr, data: *mut u8, count: c_int) -> c_int {
        if count <= 0 {
            return 0;
        }
        let state = unsafe { &mut *state.cast::<IoState>() };
        let n = (count as usize).min(usb::CHUNK);
        let bytes = unsafe { std::slice::from_raw_parts(data, n) };
        match state.port.send.try_reserve() {
            Ok(permit) => {
                permit.send(bytes.to_vec());
                n as c_int
            }
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => 0,
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => -1,
        }
    }

    pub fn run(device: &Device, port: usb::Port, cancel: mpsc::Receiver<()>) -> Result<(), String> {
        // Keep the libraries loaded through libusb_exit, after usbredir closes
        // the device and drains its cancelled transfer callbacks.
        unsafe {
            let usb = Library::new("libusb-1.0.so.0").map_err(|e| format!("Load libusb: {e}"))?;
            let redir = Library::new("libusbredirhost.so.1")
                .map_err(|e| format!("Load usbredirhost (install sys-apps/usbredir): {e}"))?;
            let init = usb
                .get::<unsafe extern "C" fn(*mut Ptr) -> c_int>(b"libusb_init\0")
                .map_err(|e| e.to_string())?;
            let exit = usb
                .get::<unsafe extern "C" fn(Ptr)>(b"libusb_exit\0")
                .map_err(|e| e.to_string())?;
            let mut context = ptr::null_mut();
            let rc = init(&mut context);
            if rc != 0 {
                return Err(format!("Initialize libusb: {rc}"));
            }
            let result = redirect(&usb, &redir, context, device, port, cancel);
            exit(context);
            result
        }
    }

    unsafe fn redirect(
        usb: &Library,
        redir: &Library,
        context: Ptr,
        device: &Device,
        port: usb::Port,
        cancel: mpsc::Receiver<()>,
    ) -> Result<(), String> {
        // Each function pointer uses the installed libraries' C ABI. The
        // handle is transferred to usbredirhost_set_device, including on error.
        unsafe {
            let list = usb
                .get::<unsafe extern "C" fn(Ptr, *mut *mut Ptr) -> isize>(
                    b"libusb_get_device_list\0",
                )
                .map_err(|e| e.to_string())?;
            let free = usb
                .get::<unsafe extern "C" fn(*mut Ptr, c_int)>(b"libusb_free_device_list\0")
                .map_err(|e| e.to_string())?;
            let bus = usb
                .get::<unsafe extern "C" fn(Ptr) -> u8>(b"libusb_get_bus_number\0")
                .map_err(|e| e.to_string())?;
            let addr = usb
                .get::<unsafe extern "C" fn(Ptr) -> u8>(b"libusb_get_device_address\0")
                .map_err(|e| e.to_string())?;
            let open = usb
                .get::<unsafe extern "C" fn(Ptr, *mut Ptr) -> c_int>(b"libusb_open\0")
                .map_err(|e| e.to_string())?;
            let poll = usb
                .get::<unsafe extern "C" fn(Ptr, *const Timeval, *mut c_int) -> c_int>(
                    b"libusb_handle_events_timeout_completed\0",
                )
                .map_err(|e| e.to_string())?;
            let create =
                redir
                    .get::<unsafe extern "C" fn(
                        Ptr,
                        Ptr,
                        Log,
                        Io,
                        Io,
                        Ptr,
                        *const c_char,
                        c_int,
                        c_int,
                    ) -> Ptr>(b"usbredirhost_open\0")
                    .map_err(|e| e.to_string())?;
            let set = redir
                .get::<unsafe extern "C" fn(Ptr, Ptr) -> c_int>(b"usbredirhost_set_device\0")
                .map_err(|e| e.to_string())?;
            let close = redir
                .get::<unsafe extern "C" fn(Ptr)>(b"usbredirhost_close\0")
                .map_err(|e| e.to_string())?;
            let recv = redir
                .get::<unsafe extern "C" fn(Ptr) -> c_int>(b"usbredirhost_read_guest_data\0")
                .map_err(|e| e.to_string())?;
            let send = redir
                .get::<unsafe extern "C" fn(Ptr) -> c_int>(b"usbredirhost_write_guest_data\0")
                .map_err(|e| e.to_string())?;
            if !devices()?.contains(device) {
                return Err("The selected USB device is no longer connected".into());
            }
            let mut state = IoState {
                port,
                current: Vec::new(),
                offset: 0,
            };
            let host = create(
                context,
                ptr::null_mut(),
                log,
                read,
                write,
                (&mut state as *mut IoState).cast(),
                c"Horcrux Console".as_ptr(),
                2,
                0,
            );
            if host.is_null() {
                return Err("Initialize usbredirhost".into());
            }
            let result = (|| {
                let mut entries = ptr::null_mut();
                let count = list(context, &mut entries);
                if count < 0 {
                    return Err(format!("List USB devices: {count}"));
                }
                let mut handle = ptr::null_mut();
                let rc = std::slice::from_raw_parts(entries, count as usize)
                    .iter()
                    .copied()
                    .find(|d| bus(*d) == device.bus && addr(*d) == device.address)
                    .map(|d| open(d, &mut handle));
                free(entries, 1);
                match rc {
                    None => return Err("The selected USB device is no longer connected".into()),
                    Some(rc) if rc != 0 => {
                        return Err(format!("Open USB device: libusb error {rc}"))
                    }
                    _ => {}
                }
                let rc = set(host, handle);
                if rc != 0 {
                    return Err(format!("Claim USB device: usbredir error {rc}"));
                }
                // A short event wait serves libusb even if the guest is
                // idle. No callback blocks on the network or the desktop.
                let tick = Timeval {
                    sec: 0,
                    usec: 5_000,
                };
                while !state.port.send.is_closed()
                    && cancel.try_recv() == Err(mpsc::TryRecvError::Empty)
                {
                    let status = recv(host);
                    if status != 0 {
                        if state.port.send.is_closed() {
                            break;
                        }
                        return Err(format!(
                            "USB device disconnected or protocol failed ({status})"
                        ));
                    }
                    if send(host) != 0 && !state.port.send.is_closed() {
                        return Err("Write to the USB channel failed".into());
                    }
                    let rc = poll(context, &tick, ptr::null_mut());
                    if rc != 0 && rc != -10 {
                        // LIBUSB_ERROR_INTERRUPTED
                        return Err(format!("Process USB events: libusb error {rc}"));
                    }
                }
                Ok(())
            })();
            close(host);
            result
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_interfaces_make_a_webcam() {
        assert_eq!(kind_of(0xef, &[0x0e, 0x0e]), Kind::Webcam);
        assert_eq!(kind_of(0x00, &[0x0e]), Kind::Webcam);
        assert_eq!(kind_of(0x00, &[0x08]), Kind::Other);
    }

    #[test]
    fn a_ccid_reader_is_a_smart_card() {
        assert_eq!(kind_of(0x00, &[0x0b]), Kind::SmartCard);
        assert_eq!(kind_of(0x0b, &[]), Kind::SmartCard);
    }

    #[test]
    fn the_label_names_a_webcam() {
        let d = Device {
            bus: 1,
            address: 4,
            vendor: 0x1d6b,
            product: 0x0104,
            name: "Cam".into(),
            kind: Kind::Webcam,
        };
        assert_eq!(d.label(), "Cam [1d6b:0104, webcam, 1-4]");
    }
}

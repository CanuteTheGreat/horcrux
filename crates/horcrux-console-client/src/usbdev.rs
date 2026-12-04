//! The libusb backend of USB redirection (cargo feature `usb`): the real
//! device behind [`crate::usb::UsbBackend`], plus listing and opening
//! devices. On Linux the kernel driver of a redirected device is detached
//! (libusb's auto-detach: it is given back when the device is released);
//! on Android the app passes the file descriptor of a device it got
//! permission for (`UsbManager.openDevice`).
use crate::usb::{Probe, UsbBackend, UsbError};
use rusb::UsbContext;
use serde::Serialize;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::time::Duration;

/// A USB device of this machine, for the apps' lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsbInfo {
    pub vid: u16,
    pub pid: u16,
    pub bus: u8,
    pub addr: u8,
    pub class: u8,
    pub name: String,
}

fn err(e: rusb::Error) -> UsbError {
    match e {
        rusb::Error::Timeout => UsbError::Timeout,
        rusb::Error::Pipe => UsbError::Stall,
        rusb::Error::Overflow => UsbError::Babble,
        rusb::Error::NoDevice | rusb::Error::NotFound => UsbError::NoDevice,
        rusb::Error::InvalidParam => UsbError::Inval,
        _ => UsbError::Io,
    }
}

pub struct RusbBackend {
    h: rusb::DeviceHandle<rusb::Context>,
    claimed: std::sync::Mutex<Vec<u8>>,
    // Drop the libusb handle before closing the descriptor it borrows.
    #[cfg(unix)]
    _fd: Option<OwnedFd>,
}

fn ctx() -> Result<rusb::Context, String> {
    rusb::Context::new().map_err(|e| format!("libusb: {e}"))
}

/// Android: libusb must not scan the buses (no access); call before the
/// first context is made.
#[cfg(unix)]
pub fn disable_device_discovery() -> Result<(), String> {
    // must be called before any libusb context exists
    rusb::disable_device_discovery().map_err(|e| format!("libusb: {e}"))
}

#[cfg(not(unix))]
pub fn disable_device_discovery() -> Result<(), String> {
    Err("not supported on this system".into())
}

fn product(d: &rusb::Device<rusb::Context>, desc: &rusb::DeviceDescriptor) -> String {
    if let Ok(h) = d.open() {
        for s in [
            desc.product_string_index(),
            desc.manufacturer_string_index(),
        ]
        .into_iter()
        .flatten()
        {
            if let Ok(t) = h.read_string_descriptor_ascii(s) {
                if !t.trim().is_empty() {
                    return t.trim().to_string();
                }
            }
        }
    }
    format!(
        "USB device {:04x}:{:04x}",
        desc.vendor_id(),
        desc.product_id()
    )
}

/// Every USB device libusb can see (hubs left out).
pub fn list() -> Result<Vec<UsbInfo>, String> {
    let c = ctx()?;
    let mut v = Vec::new();
    for d in c.devices().map_err(|e| format!("libusb: {e}"))?.iter() {
        let Ok(desc) = d.device_descriptor() else {
            continue;
        };
        if desc.class_code() == 9 {
            continue;
        }
        v.push(UsbInfo {
            vid: desc.vendor_id(),
            pid: desc.product_id(),
            bus: d.bus_number(),
            addr: d.address(),
            class: desc.class_code(),
            name: product(&d, &desc),
        });
    }
    Ok(v)
}

fn finish(h: rusb::DeviceHandle<rusb::Context>) -> Result<Probe, String> {
    // Linux: the kernel driver is detached while the device is redirected
    let _ = h.set_auto_detach_kernel_driver(true);
    let d = h.device();
    let name = d
        .device_descriptor()
        .map(|desc| product(&d, &desc))
        .unwrap_or_else(|_| "USB device".into());
    Probe::open(
        &name,
        Arc::new(RusbBackend {
            h,
            claimed: Default::default(),
            #[cfg(unix)]
            _fd: None,
        }),
    )
}

/// Open a device by its ids (and bus and address when they are not 0).
pub fn open(vid: u16, pid: u16, bus: u8, addr: u8) -> Result<Probe, String> {
    let c = ctx()?;
    for d in c.devices().map_err(|e| format!("libusb: {e}"))?.iter() {
        let Ok(desc) = d.device_descriptor() else {
            continue;
        };
        if desc.vendor_id() != vid || desc.product_id() != pid {
            continue;
        }
        if (bus != 0 && d.bus_number() != bus) || (addr != 0 && d.address() != addr) {
            continue;
        }
        let h = d.open().map_err(|e| {
            format!(
                "opening {vid:04x}:{pid:04x}: {e}{}",
                if e == rusb::Error::Access {
                    " (no permission: a udev rule or root is needed)"
                } else {
                    ""
                }
            )
        })?;
        return finish(h);
    }
    Err(format!("no USB device {vid:04x}:{pid:04x} found"))
}

/// Android: wrap a descriptor transferred from the app. libusb borrows it
/// until its handle closes.
///
/// # Safety
/// A nonnegative `fd` must be an open USB device descriptor with exclusive
/// ownership transferred by the caller, including when this function fails.
#[cfg(unix)]
pub unsafe fn open_fd(fd: i32, name: &str) -> Result<Probe, String> {
    if fd < 0 {
        return Err("Invalid USB device descriptor".into());
    }
    // SAFETY: the caller transferred ownership of this descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // Android: libusb cannot scan the buses; only the first context can be
    // told (later calls find it set already or fail harmlessly)
    static NO_SCAN: std::sync::Once = std::sync::Once::new();
    NO_SCAN.call_once(|| {
        let _ = disable_device_discovery();
    });
    let c = ctx()?;
    // SAFETY: RusbBackend keeps this open until after the handle is dropped.
    let h = unsafe { c.open_device_with_fd(fd.as_raw_fd()) }
        .map_err(|e| format!("libusb open fd: {e}"))?;
    let _ = h.set_auto_detach_kernel_driver(true);
    Probe::open(
        name,
        Arc::new(RusbBackend {
            h,
            claimed: Default::default(),
            _fd: Some(fd),
        }),
    )
}

impl UsbBackend for RusbBackend {
    fn device_descriptor(&self) -> Result<Vec<u8>, String> {
        let mut b = [0u8; 18];
        let n = self
            .h
            .read_control(0x80, 6, 0x0100, 0, &mut b, Duration::from_secs(2))
            .map_err(|e| format!("device descriptor: {e}"))?;
        if n < 18 {
            return Err("short device descriptor".into());
        }
        Ok(b.to_vec())
    }

    fn config_descriptors(&self) -> Result<Vec<Vec<u8>>, String> {
        let n = self.device_descriptor()?[17] as u16;
        let mut v = Vec::new();
        for i in 0..n {
            let mut h = [0u8; 9];
            let t = Duration::from_secs(2);
            self.h
                .read_control(0x80, 6, 0x0200 | i, 0, &mut h, t)
                .map_err(|e| format!("configuration descriptor: {e}"))?;
            let total = u16::from_le_bytes([h[2], h[3]]) as usize;
            let mut b = vec![0u8; total.max(9)];
            let got = self
                .h
                .read_control(0x80, 6, 0x0200 | i, 0, &mut b, t)
                .map_err(|e| format!("configuration descriptor: {e}"))?;
            b.truncate(got);
            v.push(b);
        }
        Ok(v)
    }

    fn active_config(&self) -> Result<u8, String> {
        self.h
            .active_configuration()
            .map_err(|e| format!("active configuration: {e}"))
    }

    fn speed(&self) -> Option<u8> {
        match self.h.device().speed() {
            rusb::Speed::Low => Some(0),
            rusb::Speed::Full => Some(1),
            rusb::Speed::High => Some(2),
            rusb::Speed::Super | rusb::Speed::SuperPlus => Some(3),
            _ => None,
        }
    }

    fn claim_interfaces(&self, interfaces: &[u8]) -> Vec<u8> {
        let mut refused = Vec::new();
        let mut claimed = self.claimed.lock().unwrap();
        for &i in interfaces {
            if claimed.contains(&i) {
                continue;
            }
            match self.h.claim_interface(i) {
                Ok(()) => claimed.push(i),
                Err(_) => refused.push(i),
            }
        }
        refused
    }

    fn release_interfaces(&self) {
        let mut claimed = self.claimed.lock().unwrap();
        for i in claimed.drain(..) {
            let _ = self.h.release_interface(i);
        }
    }

    fn control_in(
        &self,
        rt: u8,
        req: u8,
        value: u16,
        index: u16,
        len: usize,
        t: Duration,
    ) -> Result<Vec<u8>, UsbError> {
        let mut b = vec![0u8; len];
        let n = self
            .h
            .read_control(rt, req, value, index, &mut b, t)
            .map_err(err)?;
        b.truncate(n);
        Ok(b)
    }

    fn control_out(
        &self,
        rt: u8,
        req: u8,
        value: u16,
        index: u16,
        data: &[u8],
        t: Duration,
    ) -> Result<usize, UsbError> {
        self.h
            .write_control(rt, req, value, index, data, t)
            .map_err(err)
    }

    fn bulk_in(&self, ep: u8, len: usize, t: Duration) -> Result<Vec<u8>, UsbError> {
        let mut b = vec![0u8; len];
        let n = self.h.read_bulk(ep, &mut b, t).map_err(err)?;
        b.truncate(n);
        Ok(b)
    }

    fn bulk_out(&self, ep: u8, data: &[u8], t: Duration) -> Result<usize, UsbError> {
        self.h.write_bulk(ep, data, t).map_err(err)
    }

    fn interrupt_in(&self, ep: u8, len: usize, t: Duration) -> Result<Vec<u8>, UsbError> {
        let mut b = vec![0u8; len];
        let n = self.h.read_interrupt(ep, &mut b, t).map_err(err)?;
        b.truncate(n);
        Ok(b)
    }

    fn interrupt_out(&self, ep: u8, data: &[u8], t: Duration) -> Result<usize, UsbError> {
        self.h.write_interrupt(ep, data, t).map_err(err)
    }

    fn set_configuration(&self, value: u8) -> Result<(), UsbError> {
        // interfaces of the old configuration are released first
        self.release_interfaces();
        self.h.set_active_configuration(value).map_err(err)
    }

    fn set_alt_setting(&self, interface: u8, alt: u8) -> Result<(), UsbError> {
        self.h.set_alternate_setting(interface, alt).map_err(err)
    }

    fn reset(&self) -> Result<(), UsbError> {
        self.h.reset().map_err(err)
    }

    fn clear_halt(&self, ep: u8) -> Result<(), UsbError> {
        self.h.clear_halt(ep).map_err(err)
    }
}

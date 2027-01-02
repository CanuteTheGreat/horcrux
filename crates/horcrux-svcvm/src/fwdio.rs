//! The host's side of ONE forwarding, with real sockets: connect to the USB VM's agent and ask it to export the device, connect to the chosen domain's agent and give
//! it the header, then copy bytes until one end ends or the owner cuts it. Both ends are untrusted: every line read has a size cap and a deadline for the whole line
//! (not only per read), and the host reads them a byte at a time so that no stream byte is taken by the host.

use crate::config::{PORT_DOMAIN_USB, PORT_USB_AGENT, USBVM_CID};
use crate::relay::{self, Export};
use horcrux_netvm::vsock::{set_timeouts, vsock_connect};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// a whole answer line has this long to arrive
const LINE_DEADLINE: Duration = Duration::from_secs(6);

struct Deadline<'a> {
    f: &'a mut File,
    until: Instant,
}
impl Read for Deadline<'_> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        if Instant::now() > self.until {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "too slow",
            ));
        }
        self.f.read(b)
    }
}

fn line(f: &mut File) -> Result<String, String> {
    relay::read_line_exact(
        &mut Deadline {
            f,
            until: Instant::now() + LINE_DEADLINE,
        },
        relay::LINE_MAX,
    )
}

/// Both connections, ready to pump. On an error nothing is left connected; if the USB VM had already exported the device the caller must `unexport` it.
pub struct Ends {
    pub usb: File,
    pub domain: File,
    pub export: Export,
}

/// `Err((message, exported))`: `exported` is true when the USB VM's agent had already said yes (it then needs an `unexport`).
pub fn establish(usb_path: &str, domain_cid: u32) -> Result<Ends, (String, bool)> {
    let req = relay::export_request(usb_path).map_err(|e| (e, false))?;
    let mut usb = vsock_connect(USBVM_CID, PORT_USB_AGENT, Duration::from_secs(3))
        .map_err(|e| (format!("cannot reach the USB VM: {e}"), false))?;
    usb.write_all(format!("{req}\n").as_bytes())
        .map_err(|e| (format!("cannot ask the USB VM: {e}"), false))?;
    let reply = line(&mut usb).map_err(|e| (format!("the USB VM did not answer: {e}"), false))?;
    let export = relay::parse_export_reply(&reply).map_err(|e| {
        (
            format!("the USB VM refused to export the device ({e})"),
            false,
        )
    })?;
    let mut dom = vsock_connect(domain_cid, PORT_DOMAIN_USB, Duration::from_secs(3)).map_err(|e| {
        (
            format!("cannot reach the domain's USB agent (is it running and does its kernel have vhci_hcd?): {e}"),
            true,
        )
    })?;
    dom.write_all(relay::domain_header(&export).as_bytes())
        .map_err(|e| (format!("cannot talk to the domain: {e}"), true))?;
    let ans = line(&mut dom).map_err(|e| (format!("the domain did not answer: {e}"), true))?;
    relay::parse_domain_answer(&ans)
        .map_err(|why| (format!("the domain cannot take the device: {why}"), true))?;
    // from here on only the pump reads: no timeout (the pump polls)
    set_timeouts(usb.as_raw_fd(), Duration::from_secs(0));
    set_timeouts(dom.as_raw_fd(), Duration::from_secs(0));
    Ok(Ends {
        usb,
        domain: dom,
        export,
    })
}

pub fn pump(ends: &mut Ends, stop: &AtomicBool) -> relay::PumpEnd {
    relay::pump(&mut ends.usb, &mut ends.domain, stop)
}

/// Tell the USB VM's agent to let the device go (deauthorize, stub unbound). Best effort: the USB VM may be gone.
pub fn unexport(usb_path: &str) {
    let Ok(req) = relay::unexport_request(usb_path) else {
        return;
    };
    let _ = horcrux_netvm::vsock::vsock_request_cap(
        USBVM_CID,
        PORT_USB_AGENT,
        &req,
        relay::LINE_MAX,
        Duration::from_secs(3),
    );
}

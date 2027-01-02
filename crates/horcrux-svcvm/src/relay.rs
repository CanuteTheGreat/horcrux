//! The host's part of the data path. The HOST makes both connections, so nothing in the USB VM or in a domain can start one: it connects to the USB VM's agent
//! (vsock 4300, the same port as the other ops), asks it to export one device, and that very connection becomes the device's stream; it connects to the chosen
//! domain's agent (vsock 4322, which only listens) and gives it the header. Then it copies opaque bytes between the two (`pump`). The stream is the kernel USB/IP
//! protocol between the USB VM's stub and the domain's vhci_hcd: the host never looks inside it, parses no descriptor and binds no driver.
//!
//! What the host parses from an untrusted end is two short lines, both with a strict alphabet and a size cap, both fuzz targets:
//! * `parse_export_reply`: the USB agent's answer (`{"ok":true,"devid":N,"speed":S}`), read one byte at a time so that no stream byte is consumed;
//! * `parse_domain_answer`: the domain agent's `OK` or `NO reason`.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};

/// longest line the host reads from an untrusted end
pub const LINE_MAX: usize = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Export {
    /// busnum<<16 | devnum in the USB VM
    pub devid: u32,
    /// kernel enum usb_device_speed: 1 low, 2 full, 3 high, 5 super, 6 super plus
    pub speed: u8,
}

pub fn export_request(path: &str) -> Result<String, String> {
    if !crate::proto::valid_path(path) {
        return Err("bad port path".into());
    }
    Ok(format!(r#"{{"op":"export","path":"{path}"}}"#))
}

pub fn unexport_request(path: &str) -> Result<String, String> {
    if !crate::proto::valid_path(path) {
        return Err("bad port path".into());
    }
    Ok(format!(r#"{{"op":"unexport","path":"{path}"}}"#))
}

/// The line the host sends the domain's agent.
pub fn domain_header(x: &Export) -> String {
    format!("HXD1 {} {}\n", x.devid, x.speed)
}

fn digits(s: &str, max: u64) -> Option<u64> {
    if s.is_empty()
        || s.len() > 10
        || !s.bytes().all(|c| c.is_ascii_digit())
        || (s.len() > 1 && s.starts_with('0'))
    {
        return None;
    }
    s.parse::<u64>().ok().filter(|n| *n <= max)
}

/// `{"ok":true,"devid":N,"speed":S}` exactly (the agent prints it with one format string); anything else, including any other field, is refused.
pub fn parse_export_reply(line: &str) -> Result<Export, &'static str> {
    if line.len() > LINE_MAX {
        return Err("reply too long");
    }
    let rest = line
        .strip_prefix(r#"{"ok":true,"devid":"#)
        .ok_or("the USB VM did not say ok")?;
    let (d, rest) = rest.split_once(r#","speed":"#).ok_or("no speed")?;
    let sp = rest.strip_suffix('}').ok_or("bad end")?;
    let devid = digits(d, 0x7fff_ffff)
        .filter(|n| *n > 0)
        .ok_or("bad devid")? as u32;
    let speed = digits(sp, 6)
        .filter(|n| matches!(n, 1 | 2 | 3 | 5 | 6))
        .ok_or("bad speed")? as u8;
    Ok(Export { devid, speed })
}

/// `OK` or `NO <reason>`; the reason is printable ASCII only and is cut (it ends up in a message for the owner, never in a command).
pub fn parse_domain_answer(line: &str) -> Result<(), String> {
    if line == "OK" {
        return Ok(());
    }
    let why = line
        .strip_prefix("NO ")
        .unwrap_or("no answer in the expected form");
    Err(crate::proto::sanitize(why, 60))
}

/// Read one line (without the newline) a byte at a time: a byte after the newline belongs to the stream and must not be consumed.
pub fn read_line_exact<R: Read>(r: &mut R, cap: usize) -> Result<String, String> {
    let mut out = Vec::new();
    let mut b = [0u8; 1];
    loop {
        match r.read(&mut b) {
            Ok(0) => return Err("the other end closed the connection".into()),
            Ok(_) => {
                if b[0] == b'\n' {
                    return String::from_utf8(out)
                        .map_err(|_| "the answer is not text".to_string());
                }
                if out.len() >= cap {
                    return Err("the answer is too long".into());
                }
                out.push(b[0]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("no answer: {e}")),
        }
    }
}

pub const CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PumpEnd {
    /// the USB VM's end closed or failed
    UsbSide,
    DomainSide,
    /// `stop` was set (a cut)
    Cut,
}

/// Copy bytes both ways between two connected stream sockets until one end closes, errors or `stop` becomes true. Polls with a 200 ms tick so a cut
/// takes effect quickly. Both ends are shut down on the way out (`shutdown(2)`), so the peer sees the end at once.
pub fn pump<A, B>(usb: &mut A, dom: &mut B, stop: &std::sync::atomic::AtomicBool) -> PumpEnd
where
    A: Read + Write + AsRawFd,
    B: Read + Write + AsRawFd,
{
    use std::sync::atomic::Ordering;
    let (fa, fb) = (usb.as_raw_fd(), dom.as_raw_fd());
    let mut buf = vec![0u8; CHUNK];
    let end = loop {
        if stop.load(Ordering::SeqCst) {
            break PumpEnd::Cut;
        }
        let mut p = [
            libc::pollfd {
                fd: fa,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: fb,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `p` is a valid array of two pollfd for the length given
        let r = unsafe { libc::poll(p.as_mut_ptr(), 2, 200) };
        if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break PumpEnd::UsbSide;
        }
        if r == 0 {
            continue;
        }
        let bad = libc::POLLERR | libc::POLLNVAL;
        if p[0].revents & bad != 0 {
            break PumpEnd::UsbSide;
        }
        if p[1].revents & bad != 0 {
            break PumpEnd::DomainSide;
        }
        if p[0].revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            match usb.read(&mut buf) {
                Ok(0) | Err(_) => break PumpEnd::UsbSide,
                Ok(n) => {
                    if dom.write_all(&buf[..n]).is_err() {
                        break PumpEnd::DomainSide;
                    }
                }
            }
        }
        if p[1].revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            match dom.read(&mut buf) {
                Ok(0) | Err(_) => break PumpEnd::DomainSide,
                Ok(n) => {
                    if usb.write_all(&buf[..n]).is_err() {
                        break PumpEnd::UsbSide;
                    }
                }
            }
        }
    };
    shutdown_both(fa);
    shutdown_both(fb);
    end
}

fn shutdown_both(fd: RawFd) {
    // SAFETY: shutdown on a descriptor we own; an error (not a socket) is ignored on purpose
    unsafe {
        libc::shutdown(fd, libc::SHUT_RDWR);
    }
}

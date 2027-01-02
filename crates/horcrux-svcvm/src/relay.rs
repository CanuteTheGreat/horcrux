//! The host's part of the data path: two untrusted ends (the USB VM's agent and one domain's agent) connect to the HOST over vsock, say a one-line hello
//! with the one-time token the host gave them, and the host copies opaque bytes between them. The host never looks inside the stream (it is the
//! kernel USB/IP protocol between the USB VM's stub driver and the domain's virtual host controller): it does not parse descriptors and binds no
//! driver. What it does own is who may connect, how long they may take, and that a dead end ends the other.
//!
//! * `parse_hello`: the only thing the host parses from an untrusted end. 80 bytes at most, strict alphabet, a fuzz target.
//! * [`Pairing`]: a token is valid for exactly one USB VM end and one domain end, is used at most once per side, and dies when paired or expired. The
//!   domain end must come from the CID the host gave that domain (a guest cannot choose its CID), the USB end from the USB VM's CID.
//! * [`pump`]: copy with bounded chunks until either end closes; the end that is left is shut down too.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};

pub const HELLO_MAX: usize = 80;
pub const TOKEN_LEN: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    UsbVm,
    Domain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub token: String,
}

/// `HXU1 <32 lowercase hex digits>\n` and nothing else. Anything else is refused, with no detail given back to the peer.
pub fn parse_hello(line: &[u8]) -> Result<Hello, &'static str> {
    if line.len() > HELLO_MAX {
        return Err("hello too long");
    }
    let s = std::str::from_utf8(line).map_err(|_| "hello is not text")?;
    let s = s.strip_suffix('\n').ok_or("hello has no end of line")?;
    let t = s
        .strip_prefix("HXU1 ")
        .ok_or("hello does not start with HXU1")?;
    if t.len() != TOKEN_LEN
        || !t
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err("bad token");
    }
    Ok(Hello { token: t.into() })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairError {
    UnknownToken,
    WrongCid,
    SideTwice,
    Expired,
}

struct Slot<C> {
    usb_cid: u32,
    domain_cid: u32,
    until: u64,
    usb: Option<C>,
    dom: Option<C>,
}

/// Tokens the host handed out, waiting for their two ends.
pub struct Pairing<C> {
    slots: BTreeMap<String, Slot<C>>,
}

impl<C> Default for Pairing<C> {
    fn default() -> Self {
        Pairing {
            slots: BTreeMap::new(),
        }
    }
}

impl<C> Pairing<C> {
    pub fn new() -> Self {
        Self::default()
    }
    /// The host starts a forwarding: `usb_cid` is the USB VM's CID, `domain_cid` the one the host gave the chosen domain.
    pub fn expect(&mut self, token: &str, usb_cid: u32, domain_cid: u32, until: u64) {
        self.slots.insert(
            token.into(),
            Slot {
                usb_cid,
                domain_cid,
                until,
                usb: None,
                dom: None,
            },
        );
    }
    pub fn forget(&mut self, token: &str) {
        self.slots.remove(token);
    }
    pub fn len(&self) -> usize {
        self.slots.len()
    }
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
    /// One end connected. `Ok(Some((usb, domain)))` when both are here (the token is then spent), `Ok(None)` while the other is awaited.
    pub fn offer(
        &mut self,
        token: &str,
        side: Side,
        peer_cid: u32,
        conn: C,
        now: u64,
    ) -> Result<Option<(C, C)>, PairError> {
        let slot = self.slots.get_mut(token).ok_or(PairError::UnknownToken)?;
        if slot.until <= now {
            self.slots.remove(token);
            return Err(PairError::Expired);
        }
        let (want, mine) = match side {
            Side::UsbVm => (slot.usb_cid, &mut slot.usb),
            Side::Domain => (slot.domain_cid, &mut slot.dom),
        };
        if peer_cid != want {
            return Err(PairError::WrongCid);
        }
        if mine.is_some() {
            return Err(PairError::SideTwice);
        }
        *mine = Some(conn);
        if slot.usb.is_some() && slot.dom.is_some() {
            let s = self.slots.remove(token).expect("slot was just used");
            return Ok(Some((s.usb.expect("usb end"), s.dom.expect("domain end"))));
        }
        Ok(None)
    }
    /// Drop what expired; returns the tokens.
    pub fn expire(&mut self, now: u64) -> Vec<String> {
        let gone: Vec<String> = self
            .slots
            .iter()
            .filter(|(_, s)| s.until <= now)
            .map(|(t, _)| t.clone())
            .collect();
        for t in &gone {
            self.slots.remove(t);
        }
        gone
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

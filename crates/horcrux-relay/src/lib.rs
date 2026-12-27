//! The console relay as its own process, running as an account that owns
//! nothing.
//!
//! `horcrux-api` (root) authenticates the browser and redeems the console
//! ticket. It then opens the guest end itself (the VNC TCP port on loopback,
//! the serial Unix socket: the only steps that need any privilege) and hands
//! that *connected descriptor* to this process over a Unix socket
//! (`SCM_RIGHTS`), followed by the raw bytes of the browser's upgraded
//! connection. Everything an attacker controls, the WebSocket frames of the
//! browser and the bytes of the guest, is parsed here, in a process with no
//! filesystem, no capabilities and no way to open anything new: it can only
//! talk to the descriptor it was given.
//!
//! Wire format on the Unix socket: one datagram-like message of exactly
//! [`HEADER_LEN`] bytes (`"HXR1"`, kind, three zero bytes) carrying exactly one
//! descriptor, then the WebSocket stream (server role, handshake already done
//! by the API).
pub mod client;
pub mod server;
pub mod session;

/// Magic and version of the handoff header.
pub const MAGIC: &[u8; 4] = b"HXR1";
pub const HEADER_LEN: usize = 8;

/// What the descriptor connects to; decides the input limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A TCP connection to a VM's VNC server on loopback.
    Vnc,
    /// A Unix socket connection to a VM's serial console.
    Serial,
}

impl Kind {
    pub fn byte(self) -> u8 {
        match self {
            Kind::Vnc => 1,
            Kind::Serial => 2,
        }
    }
}

/// Header of a handoff message.
pub fn header(kind: Kind) -> [u8; HEADER_LEN] {
    let mut h = [0u8; HEADER_LEN];
    h[..4].copy_from_slice(MAGIC);
    h[4] = kind.byte();
    h
}

/// Parse a handoff header. Anything that is not exactly what [`header`]
/// produces is refused.
pub fn parse_header(b: &[u8]) -> Result<Kind, &'static str> {
    if b.len() != HEADER_LEN {
        return Err("bad header length");
    }
    if &b[..4] != MAGIC {
        return Err("bad magic");
    }
    if b[5..] != [0, 0, 0] {
        return Err("reserved bytes set");
    }
    match b[4] {
        1 => Ok(Kind::Vnc),
        2 => Ok(Kind::Serial),
        _ => Err("unknown kind"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trips_and_refuses_everything_else() {
        for k in [Kind::Vnc, Kind::Serial] {
            assert_eq!(parse_header(&header(k)), Ok(k));
        }
        assert!(parse_header(b"").is_err());
        assert!(parse_header(b"HXR1\x01\0\0").is_err());
        assert!(parse_header(b"HXR1\x01\0\0\0\0").is_err());
        assert!(parse_header(b"HXR2\x01\0\0\0").is_err());
        assert!(parse_header(b"HXR1\x03\0\0\0").is_err());
        assert!(parse_header(b"HXR1\x01\0\0\x01").is_err());
    }
}

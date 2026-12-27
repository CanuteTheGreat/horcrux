//! The relay's side of the handoff: receive and vet the descriptor.
use crate::{parse_header, Kind, HEADER_LEN};
use nix::sys::socket::{
    getpeername, getsockname, getsockopt, recvmsg, sockopt, AddressFamily, ControlMessageOwned,
    MsgFlags, SockType, SockaddrLike, SockaddrStorage,
};
use std::io::IoSliceMut;
use std::net::IpAddr;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UnixListener;
use tokio::sync::Semaphore;
use tracing::warn;

/// Most sessions at once; one more waits for a slot (the API times it out).
pub const MAX_SESSIONS: usize = 256;
/// A peer that connected but sent no handoff is dropped after this long.
pub const HANDOFF_TIMEOUT: Duration = Duration::from_secs(5);

/// Accept handoffs forever. Only peers whose uid is in `allowed` (root, the
/// API) are served.
pub async fn serve(listener: UnixListener, allowed: Vec<u32>) {
    let slots = Arc::new(Semaphore::new(MAX_SESSIONS));
    loop {
        let (conn, _) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                warn!("accept: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let allowed = allowed.clone();
        let slots = slots.clone();
        tokio::spawn(async move {
            let Ok(_permit) = slots.acquire_owned().await else {
                return;
            };
            handle(conn, &allowed).await;
        });
    }
}

async fn handle(conn: tokio::net::UnixStream, allowed: &[u32]) {
    match conn.peer_cred() {
        Ok(c) if allowed.contains(&c.uid()) => {}
        other => {
            warn!("refused a peer: {other:?}");
            return;
        }
    }
    let Ok(std_conn) = conn.into_std() else {
        return;
    };
    // the handoff itself is a blocking recvmsg with a timeout
    let _ = std_conn.set_nonblocking(false);
    let _ = std_conn.set_read_timeout(Some(HANDOFF_TIMEOUT));
    let Ok((std_conn, got)) = tokio::task::spawn_blocking(move || {
        let r = recv_handoff(&std_conn);
        (std_conn, r)
    })
    .await
    else {
        return;
    };
    let (kind, fd) = match got {
        Ok(v) => v,
        Err(e) => {
            warn!("bad handoff: {e}");
            return;
        }
    };
    if let Err(e) = check_target(kind, &fd) {
        warn!("refused descriptor: {e}");
        return;
    }
    let _ = std_conn.set_read_timeout(None);
    let _ = std_conn.set_nonblocking(true);
    tracing::info!("console session: {kind:?}");
    let Ok(client) = tokio::net::UnixStream::from_std(std_conn) else {
        return;
    };
    match kind {
        Kind::Vnc => {
            let s = std::net::TcpStream::from(fd);
            let _ = s.set_nonblocking(true);
            if let Ok(g) = tokio::net::TcpStream::from_std(s) {
                crate::session::run(client, g, kind).await;
            }
        }
        Kind::Serial => {
            let s = UnixStream::from(fd);
            let _ = s.set_nonblocking(true);
            if let Ok(g) = tokio::net::UnixStream::from_std(s) {
                crate::session::run(client, g, kind).await;
            }
        }
    }
}

/// Read the handoff message from a fresh connection: the header and exactly
/// one descriptor. Every descriptor that arrives is owned (so closed on any
/// refusal); nothing else is ever read from the peer here.
pub fn recv_handoff(s: &UnixStream) -> Result<(Kind, OwnedFd), String> {
    let mut buf = [0u8; HEADER_LEN];
    let mut cmsg = nix::cmsg_space!([std::os::fd::RawFd; 4]);
    let mut iov = [IoSliceMut::new(&mut buf)];
    let msg = recvmsg::<()>(
        s.as_raw_fd(),
        &mut iov,
        Some(&mut cmsg),
        MsgFlags::MSG_CMSG_CLOEXEC,
    )
    .map_err(|e| format!("recvmsg: {e}"))?;
    let mut fds: Vec<OwnedFd> = Vec::new();
    if let Ok(cms) = msg.cmsgs() {
        for c in cms {
            if let ControlMessageOwned::ScmRights(v) = c {
                // SAFETY: the kernel just installed these descriptors in
                // this process for us; nothing else owns them.
                fds.extend(v.into_iter().map(|fd| unsafe { OwnedFd::from_raw_fd(fd) }));
            }
        }
    }
    if msg.flags.contains(MsgFlags::MSG_CTRUNC) {
        return Err("too many descriptors".into());
    }
    let n = msg.bytes;
    let kind = parse_header(&buf[..n]).map_err(|e| e.to_string())?;
    if fds.len() != 1 {
        return Err(format!("expected 1 descriptor, got {}", fds.len()));
    }
    Ok((kind, fds.remove(0)))
}

/// A descriptor is only used when it is what its kind says: a stream socket,
/// TCP to a loopback peer for VNC, Unix for serial. The API is trusted, but
/// this process must not be turned into a generic connector by a bug there.
pub fn check_target(kind: Kind, fd: &OwnedFd) -> Result<(), String> {
    let ty = getsockopt(&fd.as_fd(), sockopt::SockType).map_err(|_| "not a socket".to_string())?;
    if ty != SockType::Stream {
        return Err("not a stream socket".into());
    }
    let local: SockaddrStorage =
        getsockname(fd.as_raw_fd()).map_err(|e| format!("getsockname: {e}"))?;
    match (kind, local.family()) {
        (Kind::Serial, Some(AddressFamily::Unix)) => Ok(()),
        (Kind::Vnc, Some(AddressFamily::Inet | AddressFamily::Inet6)) => {
            let peer: SockaddrStorage =
                getpeername(fd.as_raw_fd()).map_err(|e| format!("getpeername: {e}"))?;
            let ip = if let Some(a) = peer.as_sockaddr_in() {
                IpAddr::from(a.ip())
            } else if let Some(a) = peer.as_sockaddr_in6() {
                IpAddr::from(a.ip())
            } else {
                return Err("no peer address".into());
            };
            if ip.is_loopback() {
                Ok(())
            } else {
                Err(format!("VNC peer {ip} is not loopback"))
            }
        }
        _ => Err("descriptor does not match its kind".into()),
    }
}

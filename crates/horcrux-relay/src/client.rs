//! The API's side: pass a connected guest descriptor to the relay.
use crate::{header, Kind};
use nix::sys::socket::{sendmsg, ControlMessage, MsgFlags};
use std::io::{self, IoSlice};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

/// Connect to the relay at `sock` and hand it `target` (a connected TCP or
/// Unix stream socket to the guest). The returned stream then carries the
/// browser's WebSocket bytes, server role. Blocking (a local Unix socket: it
/// answers at once or the relay is not there); call it from a blocking
/// context.
pub fn handoff(sock: &Path, kind: Kind, target: BorrowedFd<'_>) -> io::Result<UnixStream> {
    let s = UnixStream::connect(sock)?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    let h = header(kind);
    let fds = [target.as_raw_fd()];
    let n = sendmsg::<()>(
        s.as_raw_fd(),
        &[IoSlice::new(&h)],
        &[ControlMessage::ScmRights(&fds)],
        MsgFlags::empty(),
        None,
    )
    .map_err(io::Error::from)?;
    if n != h.len() {
        return Err(io::Error::new(io::ErrorKind::WriteZero, "short handoff"));
    }
    s.set_write_timeout(None)?;
    Ok(s)
}

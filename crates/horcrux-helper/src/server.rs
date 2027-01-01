//! The daemon's socket loop: accept, check the caller by socket credentials, read frames, run operations, answer.
use crate::ops::{execute, Ctx};
use crate::proto::{self, Code, ProtoError, Reply};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Simultaneous connections. Each is a thread; a flood of connects cannot exhaust the helper.
pub const MAX_CONNECTIONS: usize = 32;
/// A frame must arrive in full within this time (cut-off and slow-loris messages end here).
pub const FRAME_TIMEOUT: Duration = Duration::from_secs(10);
/// A connection with no new request for this long is closed.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
pub const MAX_REQUESTS_PER_CONNECTION: usize = 10_000;

/// Create the listening socket: 0660, group of the API account, never over anything but a stale socket.
pub fn bind(ctx: &Ctx) -> std::io::Result<UnixListener> {
    let path = &ctx.policy.socket;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        if let Some((_, gid)) = ctx.policy.api {
            let _ = std::os::unix::fs::chown(dir, Some(0), Some(gid));
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o750))?;
        }
    }
    if let Ok(m) = std::fs::symlink_metadata(path) {
        if m.file_type().is_socket() {
            std::fs::remove_file(path)?;
        } else {
            return Err(std::io::Error::other(format!(
                "{} exists and is not a socket",
                path.display()
            )));
        }
    }
    // closed from the first instant: umask 0177 for the bind, opened to the group afterwards
    let old = nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o177));
    let l = UnixListener::bind(path);
    nix::sys::stat::umask(old);
    let l = l?;
    if let Some((_, gid)) = ctx.policy.api {
        std::os::unix::fs::chown(path, None, Some(gid))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
    }
    Ok(l)
}

pub fn serve(listener: UnixListener, ctx: Arc<Ctx>) -> std::io::Result<()> {
    let live = Arc::new(AtomicUsize::new(0));
    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        if live.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            live.fetch_sub(1, Ordering::SeqCst);
            drop(stream);
            continue;
        }
        let ctx = ctx.clone();
        let live2 = live.clone();
        let spawned = std::thread::Builder::new()
            .name("hx-conn".into())
            .spawn(move || {
                handle(stream, &ctx);
                live2.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            live.fetch_sub(1, Ordering::SeqCst);
        }
    }
    Ok(())
}

/// Who is on the other end: `Some(uid)`.
pub fn peer_uid(s: &UnixStream) -> Option<u32> {
    use nix::sys::socket::{getsockopt, sockopt::PeerCredentials};
    getsockopt(s, PeerCredentials).ok().map(|c| c.uid())
}

pub fn handle(mut s: UnixStream, ctx: &Ctx) {
    let _ = s.set_write_timeout(Some(ctx.frame_timeout));
    if ctx.enforce {
        match peer_uid(&s) {
            Some(u) if ctx.policy.callers.contains(&u) => {}
            other => {
                tracing::warn!(uid = ?other, "caller refused");
                let _ = proto::write_frame(
                    &mut s,
                    &Reply::err(0, Code::Denied, "this account may not use the helper"),
                );
                return;
            }
        }
    }
    for _ in 0..MAX_REQUESTS_PER_CONNECTION {
        // waiting for the first byte of a request may take long; the rest of the frame may not
        match readable(&s) {
            Ok(true) => {}
            _ => return,
        }
        let _ = s.set_read_timeout(Some(ctx.frame_timeout));
        // the whole frame has FRAME_TIMEOUT per read; a trickle cannot extend it past MAX_FRAME bytes
        match proto::read_frame(&mut s) {
            Ok(Some(req)) => {
                // an operation that can tell how far it is (an image conversion) sends interim frames before its answer
                let id = req.id;
                let listens = matches!(
                    req.call,
                    crate::proto::Op::ImageConvert { progress: true, .. }
                );
                if let (true, Ok(mut w)) = (listens, s.try_clone()) {
                    crate::ops::own::set_progress_sink(Some(Box::new(move |p| {
                        let _ = proto::write_frame(&mut w, &Reply::progress(id, p));
                    })));
                }
                let reply = execute(ctx, req);
                crate::ops::own::set_progress_sink(None);
                if proto::write_frame(&mut s, &reply).is_err() {
                    return;
                }
            }
            Ok(None) => return,
            Err(ProtoError::Truncated) | Err(ProtoError::Io(_)) => return,
            Err(e) => {
                let code = if matches!(e, ProtoError::Refused(_)) {
                    Code::Refused
                } else {
                    Code::Malformed
                };
                let _ = proto::write_frame(&mut s, &Reply::err(0, code, e.to_string()));
                // after a bad frame the stream position is unknown: close
                return;
            }
        }
    }
}

/// Wait until the peer has sent something (or closed), without consuming it. `Ok(false)` = idle timeout.
fn readable(s: &UnixStream) -> std::io::Result<bool> {
    let mut fds = [nix::poll::PollFd::new(
        std::os::fd::AsFd::as_fd(s),
        nix::poll::PollFlags::POLLIN,
    )];
    let ms = IDLE_TIMEOUT.as_millis().min(u16::MAX as u128) as u16;
    let n = nix::poll::poll(&mut fds, nix::poll::PollTimeout::from(ms))
        .map_err(std::io::Error::from)?;
    Ok(n > 0)
}

//! Hand a console WebSocket to the unprivileged `horcrux-relay` process.
//!
//! The API (root) checks the ticket, opens the guest end itself (a loopback
//! TCP connection to VNC, or the serial Unix socket), answers the browser's
//! WebSocket handshake and from then on only copies opaque bytes between the
//! browser connection and the relay. WebSocket framing, size and rate limits
//! and the guest's bytes are handled in the relay, which owns nothing.
//!
//! No relay socket on this host (a development run, an install from before
//! the split): the callers fall back to the old in-process relay. A relay
//! socket that exists but does not answer is an error, never a silent
//! fallback to root.
use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::Response;
use base64::Engine;
use horcrux_relay::Kind;
use sha1::{Digest, Sha1};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::{debug, error, warn};

/// Where the relay listens (`HORCRUX_RELAY_SOCKET` overrides it).
pub const DEFAULT_SOCKET: &str = "/run/horcrux-relay/relay.sock";

/// The relay's socket when one is there.
pub fn socket_path() -> Option<PathBuf> {
    use std::os::unix::fs::FileTypeExt;
    let p = std::env::var_os("HORCRUX_RELAY_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET));
    match std::fs::symlink_metadata(&p) {
        Ok(m) if m.file_type().is_socket() => Some(p),
        _ => None,
    }
}

/// What to connect the guest end to.
pub enum Target {
    /// VNC (or SPICE-over-WebSocket) on this host's loopback.
    Loopback(u16),
    /// A serial console Unix socket.
    Unix(PathBuf),
}

impl Target {
    fn kind(&self) -> Kind {
        match self {
            Target::Loopback(_) => Kind::Vnc,
            Target::Unix(_) => Kind::Serial,
        }
    }
}

fn status(code: StatusCode, msg: &'static str) -> Response {
    Response::builder()
        .status(code)
        .body(Body::from(msg))
        .expect("static response")
}

/// RFC 6455 `Sec-WebSocket-Accept` for a key.
pub fn accept_key(key: &str) -> String {
    let mut h = Sha1::new();
    h.update(key.trim().as_bytes());
    h.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64::engine::general_purpose::STANDARD.encode(h.finalize())
}

fn has_token(h: &HeaderMap, name: header::HeaderName, token: &str) -> bool {
    h.get_all(name).iter().any(|v| {
        v.to_str()
            .map(|s| s.split(',').any(|t| t.trim().eq_ignore_ascii_case(token)))
            .unwrap_or(false)
    })
}

/// The browser's key when this is a valid WebSocket upgrade request.
pub fn upgrade_key(method: &Method, h: &HeaderMap) -> Option<String> {
    if method != Method::GET
        || !has_token(h, header::CONNECTION, "upgrade")
        || !has_token(h, header::UPGRADE, "websocket")
        || h.get(header::SEC_WEBSOCKET_VERSION).map(|v| v.as_bytes()) != Some(b"13")
    {
        return None;
    }
    let k = h.get(header::SEC_WEBSOCKET_KEY)?.to_str().ok()?.trim();
    // 16 random bytes, base64: 24 characters
    (k.len() == 24).then(|| k.to_string())
}

async fn open_guest(target: &Target) -> std::io::Result<OwnedFd> {
    let connect = async {
        Ok::<OwnedFd, std::io::Error>(match target {
            Target::Loopback(port) => tokio::net::TcpStream::connect(("127.0.0.1", *port))
                .await?
                .into_std()?
                .into(),
            Target::Unix(p) => tokio::net::UnixStream::connect(p).await?.into_std()?.into(),
        })
    };
    tokio::time::timeout(Duration::from_secs(5), connect)
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "connect timed out"))?
}

/// Answer the upgrade and pass the connection to the relay.
pub async fn serve(mut req: Request, relay: &Path, target: Target) -> Response {
    let Some(key) = upgrade_key(req.method(), req.headers()) else {
        return status(StatusCode::BAD_REQUEST, "Not a WebSocket upgrade request");
    };
    let guest = match open_guest(&target).await {
        Ok(fd) => fd,
        Err(e) => {
            error!("console: cannot reach the guest: {e}");
            return status(StatusCode::BAD_GATEWAY, "Cannot reach the VM's console");
        }
    };
    let kind = target.kind();
    let relay_path = relay.to_path_buf();
    let handed = tokio::task::spawn_blocking(move || {
        let s = horcrux_relay::client::handoff(&relay_path, kind, guest.as_fd())?;
        s.set_nonblocking(true)?;
        Ok::<_, std::io::Error>(s)
    })
    .await;
    let relay_stream = match handed {
        Ok(Ok(s)) => match tokio::net::UnixStream::from_std(s) {
            Ok(s) => s,
            Err(e) => {
                error!("console relay: {e}");
                return status(StatusCode::SERVICE_UNAVAILABLE, "Console relay unavailable");
            }
        },
        Ok(Err(e)) => {
            warn!("console relay did not take the session: {e}");
            return status(StatusCode::SERVICE_UNAVAILABLE, "Console relay unavailable");
        }
        Err(_) => return status(StatusCode::SERVICE_UNAVAILABLE, "Console relay unavailable"),
    };
    let on_upgrade = hyper::upgrade::on(&mut req);
    tokio::spawn(async move {
        let Ok(up) = on_upgrade.await else {
            return;
        };
        let mut up = hyper_util::rt::TokioIo::new(up);
        let mut relay_stream = relay_stream;
        let r = tokio::io::copy_bidirectional(&mut up, &mut relay_stream).await;
        debug!("console session ended: {r:?}");
    });
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_ACCEPT, accept_key(&key))
        .body(Body::empty())
        .expect("static response")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_key_matches_rfc_6455() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    fn hdrs(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(
                header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        h
    }

    #[test]
    fn upgrade_request_validation() {
        let ok = hdrs(&[
            ("connection", "keep-alive, Upgrade"),
            ("upgrade", "websocket"),
            ("sec-websocket-version", "13"),
            ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
        ]);
        assert!(upgrade_key(&Method::GET, &ok).is_some());
        assert!(upgrade_key(&Method::POST, &ok).is_none());
        for drop in 0..4 {
            let mut v = vec![
                ("connection", "Upgrade"),
                ("upgrade", "websocket"),
                ("sec-websocket-version", "13"),
                ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ];
            v.remove(drop);
            assert!(upgrade_key(&Method::GET, &hdrs(&v)).is_none(), "{drop}");
        }
        let bad = hdrs(&[
            ("connection", "Upgrade"),
            ("upgrade", "websocket"),
            ("sec-websocket-version", "8"),
            ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
        ]);
        assert!(upgrade_key(&Method::GET, &bad).is_none());
        let short = hdrs(&[
            ("connection", "Upgrade"),
            ("upgrade", "websocket"),
            ("sec-websocket-version", "13"),
            ("sec-websocket-key", "abc"),
        ]);
        assert!(upgrade_key(&Method::GET, &short).is_none());
    }
}

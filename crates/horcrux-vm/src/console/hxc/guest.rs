//! The node's end of the Horcrux guest tools port (virtio-serial socket,
//! wire format in `horcrux-guest-proto`).
//!
//! A session connects when it starts, sends `HostHello` and waits up to
//! `guest_tools_wait_ms` for the tools' `Hello`. Without an answer the
//! session uses the node's own capture (QEMU D-Bus display + host
//! encode); nothing depends on the tools being installed.
use horcrux_guest_proto::{Decoder, Hello, HostHello, Msg, VERSION};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

pub struct GuestLink {
    pub hello: Hello,
    /// Messages to the guest tools.
    pub tx: mpsc::Sender<Msg>,
    /// Messages from the guest tools (after Hello).
    pub rx: mpsc::Receiver<Msg>,
    /// Ends the port reader (and so the connection) with the link.
    pub reader: ReaderGuard,
}

/// Aborts the task reading the port when dropped. QEMU's socket chardev
/// serves one connection at a time: a reader left blocked on a silent
/// guest (no tools) kept the connection, so no later session or retry
/// could reach the tools once they were installed (connect: EAGAIN).
pub struct ReaderGuard(tokio::task::JoinHandle<()>);

impl Drop for ReaderGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl GuestLink {
    pub fn can_capture(&self) -> bool {
        self.hello.caps.codecs.iter().any(|c| c == "h264") && !self.hello.caps.capture.is_empty()
    }
}

/// Connect and handshake. `Ok(None)`: the port exists but no guest tools
/// answered in time (or another session holds the port).
pub async fn connect(
    socket: &Path,
    wait: Duration,
    hh: HostHello,
) -> Result<Option<GuestLink>, String> {
    connect_as(socket, wait, hh, None).await
}

/// [`connect`], and with `uid` the process serving the socket must run as
/// that user (a host desktop's agent: the session's own user, never a
/// socket someone else put there).
pub async fn connect_as(
    socket: &Path,
    wait: Duration,
    hh: HostHello,
    uid: Option<u32>,
) -> Result<Option<GuestLink>, String> {
    let stream = match UnixStream::connect(socket).await {
        Ok(s) => s,
        Err(e) => return Err(format!("{}: {e}", socket.display())),
    };
    if let Some(want) = uid {
        let got = stream
            .peer_cred()
            .map(|c| c.uid())
            .map_err(|e| e.to_string())?;
        if got != want {
            return Err(format!(
                "{}: served by uid {got}, not the session's user ({want})",
                socket.display()
            ));
        }
    }
    let (mut rd, mut wr) = stream.into_split();
    let (to_guest, mut from_node) = mpsc::channel::<Msg>(256);
    let (to_node, mut from_guest) = mpsc::channel::<Msg>(256);
    tokio::spawn(async move {
        while let Some(m) = from_node.recv().await {
            let (k, p) = m.encode();
            if wr
                .write_all(&horcrux_guest_proto::frame(k, &p))
                .await
                .is_err()
            {
                break;
            }
        }
    });
    let reader = ReaderGuard(tokio::spawn(async move {
        let mut dec = Decoder::default();
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = match rd.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let Ok(msgs) = dec.push(&buf[..n]) else {
                tracing::warn!("console guest tools: malformed frame, closing the port");
                break;
            };
            for m in msgs {
                if to_node.send(m).await.is_err() {
                    return;
                }
            }
        }
    }));
    to_guest
        .send(Msg::HostHello(HostHello { v: VERSION, ..hh }))
        .await
        .map_err(|e| e.to_string())?;
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match tokio::time::timeout_at(deadline, from_guest.recv()).await {
            Ok(Some(Msg::Hello(hello))) => {
                // Drain a duplicate Hello (one sent when the tools opened
                // the port, one in answer to HostHello) without blocking.
                return Ok(Some(GuestLink {
                    hello,
                    tx: to_guest,
                    rx: from_guest,
                    reader,
                }));
            }
            Ok(Some(_)) => continue,
            Ok(None) | Err(_) => return Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_guest_proto::{read_msg, write_msg, Caps};

    #[tokio::test]
    async fn handshake_and_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("g.sock");
        let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        // a fake guest: answers HostHello with Hello, then echoes a Pong
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let m = read_msg(&mut s).unwrap();
            assert!(matches!(
                m,
                Msg::HostHello(HostHello {
                    clipboard_max_bytes: 77,
                    virtual_display: true,
                    ..
                })
            ));
            let hello = Hello {
                v: 1,
                os: "linux".into(),
                caps: Caps {
                    codecs: vec!["h264".into()],
                    capture: vec!["kmsgrab".into()],
                    ..Default::default()
                },
                ..Default::default()
            };
            write_msg(&mut s, &Msg::Hello(hello)).unwrap();
            let m = read_msg(&mut s).unwrap();
            assert_eq!(m, Msg::Ping(5));
            write_msg(&mut s, &Msg::Pong(5)).unwrap();
            // keep the port open but silent, like a guest without tools
            let l2 = l;
            let (mut s2, _) = l2.accept().unwrap();
            s2.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut b = [0u8; 256];
            loop {
                match std::io::Read::read(&mut s2, &mut b) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(e) => panic!("the node kept a silent guest's connection: {e}"),
                }
            }
        });
        let hh = |c, v| HostHello {
            clipboard_max_bytes: c,
            virtual_display: v,
            ..Default::default()
        };
        let mut g = connect(&sock, Duration::from_secs(2), hh(77, true))
            .await
            .unwrap()
            .expect("tools answered");
        assert!(g.can_capture());
        g.tx.send(Msg::Ping(5)).await.unwrap();
        assert_eq!(g.rx.recv().await, Some(Msg::Pong(5)));
        drop(g);
        let none = connect(&sock, Duration::from_millis(300), hh(1, false))
            .await
            .unwrap();
        assert!(none.is_none(), "no Hello -> no tools");
        // ...and the node let go of the connection (the fake guest sees EOF;
        // join off the runtime thread so the aborted reader can finish)
        tokio::task::spawn_blocking(move || t.join().unwrap())
            .await
            .unwrap();
        assert!(connect(
            &dir.path().join("missing"),
            Duration::from_millis(10),
            hh(1, false)
        )
        .await
        .is_err());
    }
}

//! One console session: WebSocket (server role) <-> the guest descriptor.
use crate::Kind;
use futures::{SinkExt, StreamExt};
use horcrux_common::wslimits::{StreamLimit, MAX_WS_FRAME, MAX_WS_MESSAGE};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;
use tracing::debug;

/// Run a session until the browser leaves. `client` carries the WebSocket
/// bytes (the API already did the HTTP handshake); `guest` is the connected
/// VNC/serial socket.
///
/// When the guest side ends first (the VM exited) the WebSocket stays open,
/// so the viewer keeps its last picture; only the browser leaving ends it.
pub async fn run<C, G>(client: C, guest: G, kind: Kind)
where
    C: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    G: AsyncRead + AsyncWrite + Send + 'static,
{
    let cfg = WebSocketConfig {
        max_message_size: Some(MAX_WS_MESSAGE),
        max_frame_size: Some(MAX_WS_FRAME),
        ..Default::default()
    };
    let ws = WebSocketStream::from_raw_socket(client, Role::Server, Some(cfg)).await;
    let (mut ws_tx, mut ws_rx) = ws.split();
    let (mut g_rx, mut g_tx) = tokio::io::split(guest);

    let to_guest = async move {
        let mut limit = match kind {
            Kind::Vnc => StreamLimit::client(),
            Kind::Serial => StreamLimit::terminal(),
        };
        while let Some(msg) = ws_rx.next().await {
            let data: Vec<u8> = match msg {
                Ok(Message::Binary(d)) => d,
                // plain-text terminal input (xterm.js style) only for serial
                Ok(Message::Text(t)) if kind == Kind::Serial => t.into_bytes(),
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => continue,
            };
            if !limit.allow(data.len()) {
                debug!("console input over the limit: closing the session");
                break;
            }
            if g_tx.write_all(&data).await.is_err() {
                break;
            }
        }
    };
    let to_browser = async move {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match g_rx.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if ws_tx
                        .send(Message::Binary(buf[..n].to_vec()))
                        .await
                        .is_err()
                    {
                        return true;
                    }
                }
            }
        }
        false
    };
    tokio::pin!(to_guest);
    tokio::pin!(to_browser);
    tokio::select! {
        _ = &mut to_guest => {}
        gone = &mut to_browser => {
            // guest ended: keep the socket until the browser leaves
            if !gone {
                (&mut to_guest).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    async fn browser(c: tokio::io::DuplexStream) -> WebSocketStream<tokio::io::DuplexStream> {
        WebSocketStream::from_raw_socket(c, Role::Client, None).await
    }

    #[tokio::test]
    async fn bytes_flow_both_ways() {
        let (c_api, c_relay) = duplex(1 << 16);
        let (g_relay, mut g_vm) = duplex(1 << 16);
        let h = tokio::spawn(run(c_relay, g_relay, Kind::Vnc));
        let mut b = browser(c_api).await;
        b.send(Message::Binary(b"RFB 003.008\n".to_vec()))
            .await
            .unwrap();
        let mut got = [0u8; 12];
        g_vm.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"RFB 003.008\n");
        g_vm.write_all(b"hello").await.unwrap();
        match b.next().await.unwrap().unwrap() {
            Message::Binary(d) => assert_eq!(d, b"hello"),
            m => panic!("{m:?}"),
        }
        b.close(None).await.unwrap();
        h.await.unwrap();
    }

    #[tokio::test]
    async fn vnc_ignores_text_serial_takes_it() {
        for (kind, want) in [(Kind::Vnc, 0usize), (Kind::Serial, 2)] {
            let (c_api, c_relay) = duplex(1 << 16);
            let (g_relay, mut g_vm) = duplex(1 << 16);
            let h = tokio::spawn(run(c_relay, g_relay, kind));
            let mut b = browser(c_api).await;
            b.send(Message::Text("ls".into())).await.unwrap();
            b.send(Message::Binary(vec![])).await.unwrap();
            b.close(None).await.unwrap();
            h.await.unwrap();
            let mut all = Vec::new();
            g_vm.read_to_end(&mut all).await.unwrap();
            assert_eq!(all.len(), want, "{kind:?}");
        }
    }

    #[tokio::test]
    async fn oversized_message_ends_the_session() {
        let (c_api, c_relay) = duplex(8 << 20);
        let (g_relay, _g_vm) = duplex(1 << 16);
        let h = tokio::spawn(run(c_relay, g_relay, Kind::Serial));
        let mut b = browser(c_api).await;
        let _ = b.send(Message::Binary(vec![0; MAX_WS_MESSAGE + 1])).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), h)
            .await
            .expect("session must end")
            .unwrap();
    }

    #[tokio::test]
    async fn serial_input_flood_is_cut() {
        let (c_api, c_relay) = duplex(8 << 20);
        let (g_relay, mut g_vm) = duplex(8 << 20);
        let h = tokio::spawn(run(c_relay, g_relay, Kind::Serial));
        let mut b = browser(c_api).await;
        // terminal burst is 1 MiB: 4 MiB in 64 KiB pieces must be cut
        for _ in 0..64 {
            if b.send(Message::Binary(vec![b'a'; 64 * 1024]))
                .await
                .is_err()
            {
                break;
            }
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), h)
            .await
            .expect("session must end")
            .unwrap();
        let mut n = 0usize;
        let mut buf = vec![0; 1 << 16];
        while let Ok(Ok(k)) =
            tokio::time::timeout(std::time::Duration::from_millis(50), g_vm.read(&mut buf)).await
        {
            if k == 0 {
                break;
            }
            n += k;
        }
        assert!(n <= 2 * 1024 * 1024, "{n}");
    }

    #[tokio::test]
    async fn guest_exit_keeps_the_socket_until_the_browser_leaves() {
        let (c_api, c_relay) = duplex(1 << 16);
        let (g_relay, g_vm) = duplex(1 << 16);
        let h = tokio::spawn(run(c_relay, g_relay, Kind::Vnc));
        let mut b = browser(c_api).await;
        drop(g_vm);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(!h.is_finished(), "closed with the guest");
        b.close(None).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), h)
            .await
            .unwrap()
            .unwrap();
    }
}

//! WebSocket bridge for VM serial consoles
//!
//! Mirrors the noVNC WebSocket proxy (`console::novnc`), but bridges to the
//! Unix domain socket QEMU exposes for `-serial unix:...,server,nowait`
//! instead of a TCP VNC port.
use axum::{
    extract::{
        ws::{Message, WebSocket},
        Path, State, WebSocketUpgrade,
    },
    response::Response,
};
use futures::{SinkExt, StreamExt};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tracing::{debug, error, info};

use super::ConsoleManager;

/// Handle WebSocket upgrade for a serial console proxy
pub async fn handle_serial_websocket(
    req: axum::extract::Request,
    Path(ticket_id): Path<String>,
    State(console_manager): State<Arc<ConsoleManager>>,
) -> Response {
    info!("Serial WebSocket upgrade request for a console ticket");
    // A request that is no WebSocket upgrade must not burn the ticket.
    if super::relay_handoff::upgrade_key(req.method(), req.headers()).is_none() {
        return axum::response::Response::builder()
            .status(axum::http::StatusCode::BAD_REQUEST)
            .body(axum::body::Body::from("Not a WebSocket upgrade request"))
            .unwrap();
    }

    // Verify the ticket
    let ticket = match console_manager.redeem_ticket(&ticket_id).await {
        Ok(ticket) => ticket,
        Err(e) => {
            error!("Invalid serial ticket: {}", e);
            return axum::response::Response::builder()
                .status(axum::http::StatusCode::UNAUTHORIZED)
                .body(axum::body::Body::from("Invalid or expired ticket"))
                .unwrap();
        }
    };

    // QEMU VM with an unprivileged relay on this host: the API only opens
    // the socket; the relay parses the WebSocket and the guest's bytes.
    if ticket.instance.is_none() {
        if let (Some(sock), Some(path)) = (
            super::relay_handoff::socket_path(),
            ticket.serial_socket.clone(),
        ) {
            return super::relay_handoff::serve(
                req,
                &sock,
                super::relay_handoff::Target::Unix(path),
            )
            .await;
        }
    }

    use axum::extract::FromRequest;
    let ws = match WebSocketUpgrade::from_request(req, &()).await {
        Ok(ws) => ws,
        Err(rej) => return axum::response::IntoResponse::into_response(rej),
    };

    // LXD/Incus VM: the daemon's text console (with its log history).
    #[cfg(any(feature = "lxd", feature = "incus"))]
    if let Some(target) = ticket.instance.clone() {
        return ws
            .max_message_size(horcrux_common::wslimits::MAX_WS_MESSAGE)
            .max_frame_size(horcrux_common::wslimits::MAX_WS_FRAME)
            .on_upgrade(move |socket| handle_instance_console(socket, target));
    }

    // The ticket names the Unix socket QEMU was started with.
    let socket_path = match &ticket.serial_socket {
        Some(path) => path.to_string_lossy().to_string(),
        None => {
            return axum::response::Response::builder()
                .status(axum::http::StatusCode::BAD_REQUEST)
                .body(axum::body::Body::from("Not a serial console ticket"))
                .unwrap();
        }
    };

    info!(
        "Valid serial ticket for VM {} (socket {})",
        ticket.vm_id, socket_path
    );

    ws.max_message_size(horcrux_common::wslimits::MAX_WS_MESSAGE)
        .max_frame_size(horcrux_common::wslimits::MAX_WS_FRAME)
        .on_upgrade(move |socket| handle_serial_connection(socket, socket_path))
}

/// Handle the WebSocket connection and proxy to the VM's serial Unix socket
async fn handle_serial_connection(ws_socket: WebSocket, socket_path: String) {
    info!("Establishing serial connection to {}", socket_path);

    let unix_stream = match UnixStream::connect(&socket_path).await {
        Ok(stream) => stream,
        Err(e) => {
            error!("Failed to connect to serial socket {}: {}", socket_path, e);
            return;
        }
    };

    info!("Connected to serial socket at {}", socket_path);

    let (mut ws_sender, mut ws_receiver) = ws_socket.split();
    let (mut unix_reader, mut unix_writer) = unix_stream.into_split();

    // Task 1: Forward WebSocket -> serial socket
    let ws_to_serial = tokio::spawn(async move {
        let mut limit = horcrux_common::wslimits::StreamLimit::terminal();
        while let Some(msg) = ws_receiver.next().await {
            let len = match &msg {
                Ok(Message::Binary(d)) => d.len(),
                Ok(Message::Text(t)) => t.len(),
                _ => 0,
            };
            if len > 0 && !limit.allow(len) {
                debug!("Serial input over the rate limit: closing the session");
                break;
            }
            match msg {
                Ok(Message::Binary(data)) => {
                    if let Err(e) = unix_writer.write_all(&data).await {
                        debug!("Error writing to serial socket: {}", e);
                        break;
                    }
                }
                Ok(Message::Text(text)) => {
                    // Allow plain-text terminal input too (xterm.js style clients)
                    if let Err(e) = unix_writer.write_all(text.as_bytes()).await {
                        debug!("Error writing to serial socket: {}", e);
                        break;
                    }
                }
                Ok(Message::Close(_)) => {
                    debug!("WebSocket closed by client");
                    break;
                }
                Ok(_) => {}
                Err(e) => {
                    debug!("WebSocket error: {}", e);
                    break;
                }
            }
        }
        debug!("WebSocket -> serial forwarding stopped");
    });

    // Task 2: Forward serial socket -> WebSocket
    let serial_to_ws = tokio::spawn(async move {
        let mut buffer = vec![0u8; 8192];
        loop {
            match unix_reader.read(&mut buffer).await {
                Ok(0) => {
                    debug!("Serial socket closed");
                    break;
                }
                Ok(n) => {
                    if ws_sender
                        .send(Message::Binary(buffer[..n].to_vec()))
                        .await
                        .is_err()
                    {
                        debug!("Error sending to WebSocket");
                        break;
                    }
                }
                Err(e) => {
                    debug!("Error reading from serial socket: {}", e);
                    break;
                }
            }
        }
        debug!("Serial -> WebSocket forwarding stopped");
    });

    let serial_task = serial_to_ws.abort_handle();
    tokio::select! {
        _ = ws_to_serial => {
            debug!("WebSocket to serial task completed");
            serial_task.abort();
        }
        _ = serial_to_ws => {
            debug!("Serial to WebSocket task completed");
        }
    }

    info!(
        "Serial WebSocket proxy connection closed for {}",
        socket_path
    );
}

/// Serial console of an LXD/Incus VM: the console log so far, then the live
/// `type=console` session, interactive both ways.
#[cfg(any(feature = "lxd", feature = "incus"))]
async fn handle_instance_console(mut ws_socket: WebSocket, target: super::InstanceTarget) {
    use super::lxd::{bridge, Client, ConsoleKind};
    let session = async {
        let client = Client::new(target.backend()?);
        // Read the history first: on VMs reading the log drains the
        // daemon's ring buffer, which then feeds the live session.
        let history = client.console_log(&target.name).await.unwrap_or_default();
        let session = client.open_console(&target.name, ConsoleKind::Text).await?;
        Ok::<_, horcrux_common::Error>((history, session))
    }
    .await;
    match session {
        Ok((history, session)) => {
            info!(
                "Console of {:?} instance {} attached",
                target.hypervisor, target.name
            );
            bridge(ws_socket, session, history, false).await;
        }
        Err(e) => {
            error!("Console of {}: {}", target.name, e);
            let _ = ws_socket
                .send(Message::Text(format!("[error] {e}\r\n")))
                .await;
        }
    }
}

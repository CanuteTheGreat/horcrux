//! Bridges one ordered WebRTC channel to a VM's hot-plugged usb-redir device.
use crate::vm::display::qmp_command;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

pub(super) const CHUNK: usize = 16 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct Bridge {
    pub to_vm: mpsc::Sender<Vec<u8>>,
    pub from_vm: mpsc::Receiver<Vec<u8>>,
    pub pending: Option<Vec<u8>>,
    pub finished: oneshot::Receiver<Result<(), String>>,
    // Dropping the sender cancels I/O even if either queue is full.
    stop: Option<oneshot::Sender<()>>,
}

impl Bridge {
    pub fn start(qmp: PathBuf) -> Self {
        let (to_vm, input) = mpsc::channel(32);
        let (output, from_vm) = mpsc::channel(8);
        let (stop_tx, stop) = oneshot::channel();
        let (done, finished) = oneshot::channel();
        tokio::spawn(async move {
            let _ = done.send(run(qmp, input, output, stop).await);
        });
        Self {
            to_vm,
            from_vm,
            pending: None,
            finished,
            stop: Some(stop_tx),
        }
    }

    pub fn stopping(&self) -> bool {
        self.stop.is_none()
    }

    pub fn stop(&mut self) {
        self.pending = None;
        self.stop.take();
    }

    pub fn receive(&self, binary: bool, data: &[u8]) -> bool {
        binary
            && !data.is_empty()
            && data.len() <= CHUNK
            && self.to_vm.try_send(data.to_vec()).is_ok()
    }
}

async fn qmp(socket: &Path, msg: Value) -> Result<Value, String> {
    timeout(TIMEOUT, qmp_command(socket, msg))
        .await
        .map_err(|_| "QEMU did not answer the USB redirection request".to_string())?
        .map_err(|e| e.to_string())
}

async fn run(
    qmp_path: PathBuf,
    input: mpsc::Receiver<Vec<u8>>,
    output: mpsc::Sender<Vec<u8>>,
    mut stop: oneshot::Receiver<()>,
) -> Result<(), String> {
    // A private socket also prevents a local process from replacing the peer
    // between the QMP hotplug and accept.
    let dir = tempfile::Builder::new()
        .prefix("hx-usb-")
        .tempdir()
        .map_err(|e| e.to_string())?;
    let path = dir.path().join("redir");
    let listener = UnixListener::bind(&path).map_err(|e| e.to_string())?;
    // an isolated QEMU connects to it as its own account
    crate::vm::isolation::grant_for_socket(&qmp_path, &path, crate::vm::isolation::Access::Rw)?;
    let id = format!("hxc-usb-{}", uuid::Uuid::new_v4().simple());
    let chr = json!({"execute":"chardev-add","arguments":{"id":id,"backend":{
        "type":"socket","data":{"addr":{"type":"unix","data":{"path":path}},
        "server":false}}}});
    let device = json!({"execute":"device_add","arguments":{
        "driver":"usb-redir","bus":"hxusb.0","chardev":id,"id":id}});
    let result = async {
        qmp(&qmp_path, chr).await?;
        if stop
            .try_recv()
            .is_err_and(|e| e == oneshot::error::TryRecvError::Closed)
        {
            return Ok(());
        }
        qmp(&qmp_path, device).await?;
        let socket = timeout(TIMEOUT, listener.accept())
            .await
            .map_err(|_| "QEMU did not connect to the USB bridge".to_string())?
            .map_err(|e| e.to_string())?
            .0;
        tokio::select! {
            _ = &mut stop => Ok(()),
            result = relay(socket, input, output) => result.map_err(|e| e.to_string()),
        }
    }
    .await;
    // Attempt both removals even after a failed/ambiguous QMP reply. Dropping
    // the socket removes the remote USB device from the guest immediately.
    let _ = qmp(
        &qmp_path,
        json!({"execute":"device_del","arguments":{"id":id}}),
    )
    .await;
    let _ = qmp(
        &qmp_path,
        json!({"execute":"chardev-remove","arguments":{"id":id}}),
    )
    .await;
    result
}

async fn relay(
    socket: UnixStream,
    mut input: mpsc::Receiver<Vec<u8>>,
    output: mpsc::Sender<Vec<u8>>,
) -> std::io::Result<()> {
    let (mut r, mut w) = socket.into_split();
    tokio::select! {
        r = async {
            let mut buf = vec![0; CHUNK];
            loop {
                let n = r.read(&mut buf).await?;
                if n == 0 || output.send(buf[..n].to_vec()).await.is_err() {
                    break;
                }
            }
            Ok(())
        } => r,
        r = async {
            while let Some(data) = input.recv().await {
                w.write_all(&data).await?;
            }
            Ok(())
        } => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn relay_preserves_bytes_in_both_directions() {
        let (node, mut guest) = UnixStream::pair().unwrap();
        let (input, rx) = mpsc::channel(1);
        let (tx, mut output) = mpsc::channel(1);
        let task = tokio::spawn(relay(node, rx, tx));
        guest.write_all(b"guest").await.unwrap();
        assert_eq!(output.recv().await.unwrap(), b"guest");
        input.send(b"client".to_vec()).await.unwrap();
        let mut received = [0; 6];
        guest.read_exact(&mut received).await.unwrap();
        assert_eq!(&received, b"client");
        drop(input);
        task.await.unwrap().unwrap();
    }
}

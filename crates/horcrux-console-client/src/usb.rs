//! Local byte stream for a usbredir host. The caller owns the local device;
//! the session owns the ordered, reliable channel to its VM.
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

pub const CHUNK: usize = 16 * 1024;

#[derive(Debug)]
pub struct Port {
    pub send: mpsc::Sender<Vec<u8>>,
    pub recv: mpsc::Receiver<Vec<u8>>,
}

/// A request can be cloned, but the local stream can only be claimed once.
#[derive(Clone, Debug)]
pub struct Request(Arc<Mutex<Option<Port>>>);

impl Request {
    pub(crate) fn take(&self) -> Option<Port> {
        self.0.lock().ok()?.take()
    }
}

pub fn stream() -> (Request, Port) {
    let (to_vm, from_host) = mpsc::channel(8);
    let (to_host, from_vm) = mpsc::channel(32);
    (
        Request(Arc::new(Mutex::new(Some(Port {
            send: to_host,
            recv: from_host,
        })))),
        Port {
            send: to_vm,
            recv: from_vm,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_is_claimed_once_and_closes_when_dropped() {
        let (request, mut host) = stream();
        let copy = request.clone();
        let mut session = request.take().unwrap();
        assert!(copy.take().is_none());
        host.send.try_send(b"hello".to_vec()).unwrap();
        assert_eq!(session.recv.try_recv().unwrap(), b"hello");
        drop(session);
        assert!(host.send.is_closed());
        assert_eq!(
            host.recv.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        );
    }
}

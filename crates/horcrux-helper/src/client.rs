//! What horcrux-api uses: one call, one answer. Two backends behind the same call:
//! * `Direct`: the operations run in this process (a root API, today's behaviour, no policy check);
//! * `Socket`: the root helper daemon answers (an API that runs as its own account). A helper that does not answer is an error,
//!   never a silent fall back to doing it here.
use crate::ops::{execute, Ctx};
use crate::proto::{self, Code, Op, Reply, Request, VERSION};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct HelperError {
    pub code: Code,
    pub message: String,
    /// The helper was not reachable (no answer at all).
    pub unreachable: bool,
}

impl std::fmt::Display for HelperError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for HelperError {}

#[derive(Clone)]
pub enum Backend {
    Direct(Arc<Ctx>),
    Socket(PathBuf),
}

static BACKEND: OnceLock<Backend> = OnceLock::new();
static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The node's backend, chosen once: `HORCRUX_HELPER=on` (the service switch: API as its own account) selects the socket
/// (`HORCRUX_HELPER_SOCKET`, default `/run/horcrux-helper/helper.sock`); anything else runs the operations in-process.
pub fn backend() -> &'static Backend {
    BACKEND.get_or_init(|| {
        if remote_requested() {
            Backend::Socket(
                std::env::var_os("HORCRUX_HELPER_SOCKET")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| crate::policy::DEFAULT_SOCKET.into()),
            )
        } else {
            Backend::Direct(Arc::new(Ctx::direct()))
        }
    })
}

pub fn remote_requested() -> bool {
    matches!(
        std::env::var("HORCRUX_HELPER").as_deref(),
        Ok("on") | Ok("1") | Ok("true") | Ok("yes")
    )
}

/// True when privileged operations go to the helper daemon (the API does not run as root).
pub fn is_remote() -> bool {
    matches!(backend(), Backend::Socket(_))
}

impl Backend {
    pub fn call(&self, op: Op) -> Result<serde_json::Value, HelperError> {
        self.call_within(op, Duration::from_secs(900))
    }

    pub fn call_within(&self, op: Op, limit: Duration) -> Result<serde_json::Value, HelperError> {
        self.call_progress(op, limit, None)
    }

    /// As [`call_within`](Self::call_within); `progress` gets the percentage (0 to 100) of an operation that reports one (an image
    /// conversion), in the daemon from its interim frames, in process from the same code.
    pub fn call_progress(
        &self,
        op: Op,
        limit: Duration,
        progress: Option<Box<dyn FnMut(f32)>>,
    ) -> Result<serde_json::Value, HelperError> {
        let req = Request {
            v: VERSION,
            id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            call: op,
        };
        let reply = match self {
            Backend::Direct(ctx) => {
                crate::ops::own::set_progress_sink(progress);
                let r = execute(ctx, req);
                crate::ops::own::set_progress_sink(None);
                r
            }
            Backend::Socket(p) => roundtrip(p, &req, limit, progress)?,
        };
        if reply.code == Code::Ok {
            Ok(reply.data)
        } else {
            Err(HelperError {
                code: reply.code,
                message: reply.message,
                unreachable: false,
            })
        }
    }
}

fn unreachable(m: impl Into<String>) -> HelperError {
    HelperError {
        code: Code::Failed,
        message: format!("the privileged helper does not answer: {}", m.into()),
        unreachable: true,
    }
}

fn roundtrip(
    path: &std::path::Path,
    req: &Request,
    limit: Duration,
    mut progress: Option<Box<dyn FnMut(f32)>>,
) -> Result<Reply, HelperError> {
    let mut s =
        UnixStream::connect(path).map_err(|e| unreachable(format!("{}: {e}", path.display())))?;
    s.set_write_timeout(Some(Duration::from_secs(10))).ok();
    s.set_read_timeout(Some(limit)).ok();
    proto::write_frame(&mut s, req).map_err(|e| unreachable(e.to_string()))?;
    loop {
        let reply: Reply = read_reply(&mut s)?;
        if reply.code == Code::Progress {
            if let (Some(f), Some(p)) = (progress.as_mut(), reply.data["percent"].as_f64()) {
                f(p as f32);
            }
            continue;
        }
        return Ok(reply);
    }
}

fn read_reply(s: &mut UnixStream) -> Result<Reply, HelperError> {
    use std::io::Read;
    let mut hdr = [0u8; 4];
    s.read_exact(&mut hdr)
        .map_err(|e| unreachable(e.to_string()))?;
    let n = u32::from_be_bytes(hdr) as usize;
    if n == 0 || n > proto::MAX_FRAME {
        return Err(unreachable("answer of a wrong size"));
    }
    let mut body = vec![0u8; n];
    s.read_exact(&mut body)
        .map_err(|e| unreachable(e.to_string()))?;
    serde_json::from_slice(&body).map_err(|e| unreachable(e.to_string()))
}

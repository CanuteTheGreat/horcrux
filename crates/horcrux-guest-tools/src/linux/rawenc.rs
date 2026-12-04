//! H.264 encode of raw frames (host desktop, C6): the PipeWire frames
//! ([`super::pwcap::Frame`]) go to an FFmpeg child on its stdin with the
//! same low-delay encoder settings as every other Linux capture
//! ([`super::video::ffmpeg_args`]). The child is restarted when the frame
//! size or format changes and for a keyframe (the last frame is fed again,
//! so a still desktop still gets its picture).
use super::pwcap::Frame;
use super::video::{self, Backend, Capture, RawInput};
use crate::agent::Out;
use crate::config::Config;
use horcrux_guest_proto::{Msg, StartVideo, VideoStatus};
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Encoder {
    stop: Arc<AtomicBool>,
    restart: Arc<AtomicBool>,
    size: Arc<Mutex<(u32, u32)>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Encoder {
    pub fn keyframe(&self) {
        self.restart.store(true, Ordering::Relaxed);
    }

    /// The picture's size (the last frame's).
    pub fn size(&self) -> (u32, u32) {
        self.size.lock().map(|s| *s).unwrap_or((0, 0))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Running {
    child: Child,
    stdin: ChildStdin,
    input: RawInput,
    reader: std::thread::JoinHandle<u64>,
    err: Arc<Mutex<String>>,
}

impl Running {
    fn end(mut self) -> (u64, String) {
        drop(self.stdin);
        let _ = self.child.kill();
        let _ = self.child.wait();
        let sent = self.reader.join().unwrap_or(0);
        let e = self.err.lock().map(|e| e.clone()).unwrap_or_default();
        (sent, e)
    }
}

fn spawn(
    cfg: &Config,
    sv: &StartVideo,
    backend: Backend,
    input: RawInput,
    out: &Out,
    size: &Arc<Mutex<(u32, u32)>>,
) -> Result<Running, String> {
    let args = video::ffmpeg_args(cfg, sv, Capture::Raw, backend, None, Some(input));
    let mut child = Command::new(&cfg.ffmpeg)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", cfg.ffmpeg))?;
    let stdin = child.stdin.take().ok_or("no stdin")?;
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    let err = Arc::new(Mutex::new(String::new()));
    if let Some(mut e) = child.stderr.take() {
        let err = err.clone();
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = e.read_to_string(&mut s);
            if let Ok(mut g) = err.lock() {
                *g = s;
            }
        });
    }
    let (out, size) = (out.clone(), size.clone());
    let reader = std::thread::spawn(move || video::pump(&mut stdout, &out, &size));
    Ok(Running {
        child,
        stdin,
        input,
        reader,
        err,
    })
}

/// Start encoding the frames that arrive on `frames`.
pub fn start(
    cfg: &Config,
    sv: &StartVideo,
    out: Out,
    frames: Receiver<Frame>,
) -> Result<Encoder, String> {
    let backend = video::pick_backend(cfg)?;
    let stop = Arc::new(AtomicBool::new(false));
    let restart = Arc::new(AtomicBool::new(false));
    let size = Arc::new(Mutex::new((0u32, 0u32)));
    let (cfg, sv) = (cfg.clone(), sv.clone());
    let (stop2, restart2, size2) = (stop.clone(), restart.clone(), size.clone());
    let thread = std::thread::Builder::new()
        .name("hx-encode".into())
        .spawn(move || {
            let mut run: Option<Running> = None;
            let mut last: Option<Frame> = None;
            let mut reported = false;
            while !stop2.load(Ordering::Relaxed) {
                let next = match frames.recv_timeout(Duration::from_millis(100)) {
                    Ok(f) => Some(f),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                let again = restart2.swap(false, Ordering::Relaxed);
                let frame = match next {
                    Some(f) => {
                        last = Some(f.clone());
                        f
                    }
                    // a keyframe for a still desktop: the last frame again
                    None if again => match &last {
                        Some(f) => f.clone(),
                        None => continue,
                    },
                    None => continue,
                };
                let input = RawInput {
                    width: frame.width,
                    height: frame.height,
                    pix: frame.pix,
                };
                if again || run.as_ref().map(|r| r.input != input).unwrap_or(true) {
                    if let Some(r) = run.take() {
                        let (sent, e) = r.end();
                        if sent == 0 && !again && !reported {
                            reported = true;
                            let _ = out.send(Msg::VideoStatus(VideoStatus {
                                error: Some(format!("encoder exited: {}", e.trim())),
                                ..Default::default()
                            }));
                        }
                    }
                    if let Ok(mut s) = size2.lock() {
                        *s = (frame.width, frame.height);
                    }
                    match spawn(&cfg, &sv, backend, input, &out, &size2) {
                        Ok(r) => run = Some(r),
                        Err(e) => {
                            let _ = out.send(Msg::VideoStatus(VideoStatus {
                                error: Some(e),
                                ..Default::default()
                            }));
                            break;
                        }
                    }
                }
                let ok = run
                    .as_mut()
                    .map(|r| r.stdin.write_all(&frame.data).is_ok())
                    .unwrap_or(false);
                if !ok {
                    // the encoder died: a new one with the next frame
                    if let Some(r) = run.take() {
                        let (_, e) = r.end();
                        eprintln!("encoder: {}", e.trim());
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
            if let Some(r) = run.take() {
                r.end();
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Encoder {
        stop,
        restart,
        size,
        thread: Some(thread),
    })
}

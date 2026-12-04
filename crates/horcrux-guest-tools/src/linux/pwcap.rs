//! PipeWire video stream consumer (host desktop, C6): takes the screen
//! cast stream the portal or Mutter created and hands each new frame, as
//! packed 32-bit pixels, to the encoder ([`super::rawenc`]). Shared-memory
//! buffers only (no DMA-BUF modifiers are offered, so the compositor copies
//! into memfd buffers we can map). A busy encoder drops frames here instead
//! of queueing them (latency over completeness).
//!
//! Built with the `pipewire` feature (links the system libpipewire-0.3);
//! without it [`start`] explains that this agent cannot capture a Wayland
//! desktop.
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;

/// One captured frame: rows packed (stride = width * 4).
#[derive(Debug, Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// FFmpeg pixel format name (`bgr0`, `bgra`, `rgb0`, `rgba`).
    pub pix: &'static str,
    pub data: Vec<u8>,
}

/// The consumer thread.
pub struct Capture {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Capture {
    /// The stream ended (the compositor removed it).
    pub fn ended(&self) -> bool {
        self.thread
            .as_ref()
            .map(|t| t.is_finished())
            .unwrap_or(true)
    }
}

/// Copy `rows` rows of `row_bytes` from `src` (rows `stride` apart,
/// starting at `offset`) into a packed buffer; None when `src` is short.
#[cfg_attr(not(feature = "pipewire"), allow(dead_code))]
pub fn pack(
    src: &[u8],
    offset: usize,
    stride: usize,
    row_bytes: usize,
    rows: usize,
) -> Option<Vec<u8>> {
    if rows == 0 || row_bytes == 0 || stride < row_bytes {
        return None;
    }
    let need = offset + stride * (rows - 1) + row_bytes;
    if src.len() < need {
        return None;
    }
    if stride == row_bytes {
        return Some(src[offset..offset + row_bytes * rows].to_vec());
    }
    let mut v = Vec::with_capacity(row_bytes * rows);
    for r in 0..rows {
        let s = offset + r * stride;
        v.extend_from_slice(&src[s..s + row_bytes]);
    }
    Some(v)
}

/// Why a Wayland desktop cannot be captured without the feature.
pub const MISSING: &str = "this horcrux-guest-agent was built without PipeWire support (cargo \
feature `pipewire`; Gentoo: USE=wayland): it cannot show a Wayland desktop";

#[cfg(not(feature = "pipewire"))]
pub fn available() -> bool {
    false
}

#[cfg(not(feature = "pipewire"))]
pub fn start(
    _fd: Option<OwnedFd>,
    _node: u32,
    _want: (u32, u32),
    _frames: SyncSender<Frame>,
) -> Result<Capture, String> {
    Err(MISSING.into())
}

#[cfg(feature = "pipewire")]
pub fn available() -> bool {
    true
}

#[cfg(feature = "pipewire")]
pub fn start(
    fd: Option<OwnedFd>,
    node: u32,
    want: (u32, u32),
    frames: SyncSender<Frame>,
) -> Result<Capture, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let stop2 = stop.clone();
    let thread = std::thread::Builder::new()
        .name("hx-pipewire".into())
        .spawn(move || {
            if let Err(e) = run(fd, node, want, frames, stop2, &ready_tx) {
                let _ = ready_tx.send(Err(e));
            }
        })
        .map_err(|e| e.to_string())?;
    match ready_rx.recv_timeout(std::time::Duration::from_secs(10)) {
        Ok(Ok(())) => Ok(Capture {
            stop,
            thread: Some(thread),
        }),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => {
            stop.store(true, Ordering::Relaxed);
            Err("PipeWire did not connect the screen stream".into())
        }
    }
}

#[cfg(feature = "pipewire")]
fn run(
    fd: Option<OwnedFd>,
    node: u32,
    want: (u32, u32),
    frames: SyncSender<Frame>,
    stop: Arc<AtomicBool>,
    ready: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    use pipewire as pw;
    use pw::spa;
    use pw::spa::param::video::VideoFormat;
    use pw::spa::pod::Pod;

    pw::init();
    let mainloop = pw::main_loop::MainLoopBox::new(None).map_err(|e| format!("PipeWire: {e}"))?;
    let context = pw::context::ContextBox::new(mainloop.loop_(), None)
        .map_err(|e| format!("PipeWire: {e}"))?;
    let core = match fd {
        Some(fd) => context.connect_fd(fd, None),
        None => context.connect(None),
    }
    .map_err(|e| format!("PipeWire connect: {e}"))?;
    struct Data {
        format: spa::param::video::VideoInfoRaw,
        frames: SyncSender<Frame>,
        gone: bool,
    }
    let stream = pw::stream::StreamBox::new(
        &core,
        "horcrux-console-desktop",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )
    .map_err(|e| format!("PipeWire stream: {e}"))?;
    let _listener = stream
        .add_local_listener_with_user_data(Data {
            format: Default::default(),
            frames,
            gone: false,
        })
        .param_changed(|_, d, id, param| {
            let Some(param) = param else { return };
            if id != pw::spa::param::ParamType::Format.as_raw() {
                return;
            }
            if let Ok((mt, ms)) = pw::spa::param::format_utils::parse_format(param) {
                if mt == pw::spa::param::format::MediaType::Video
                    && ms == pw::spa::param::format::MediaSubtype::Raw
                {
                    let _ = d.format.parse(param);
                }
            }
        })
        .process(|stream, d| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                return;
            };
            let (w, h) = (d.format.size().width, d.format.size().height);
            let pix = match d.format.format() {
                VideoFormat::BGRx => "bgr0",
                VideoFormat::BGRA => "bgra",
                VideoFormat::RGBx => "rgb0",
                VideoFormat::RGBA => "rgba",
                _ => return,
            };
            let (offset, stride, size) = {
                let c = data.chunk();
                (c.offset() as usize, c.stride(), c.size() as usize)
            };
            if size == 0 || w == 0 || h == 0 {
                return; // a cursor-only update or a corrupted buffer
            }
            let stride = if stride > 0 {
                stride as usize
            } else {
                w as usize * 4
            };
            let Some(bytes) = data.data() else { return };
            let Some(packed) = pack(bytes, offset, stride, w as usize * 4, h as usize) else {
                return;
            };
            let f = Frame {
                width: w,
                height: h,
                pix,
                data: packed,
            };
            match d.frames.try_send(f) {
                Ok(()) | Err(std::sync::mpsc::TrySendError::Full(_)) => {}
                Err(_) => d.gone = true,
            }
        })
        .register()
        .map_err(|e| format!("PipeWire listener: {e}"))?;
    // what we take: packed 32-bit RGB in shared memory; the size the
    // virtual monitor gets (Mutter) or anything (a real monitor)
    let (pw_, ph) = (want.0.max(1), want.1.max(1));
    let obj = pw::spa::pod::object!(
        pw::spa::utils::SpaTypes::ObjectParamFormat,
        pw::spa::param::ParamType::EnumFormat,
        pw::spa::pod::property!(
            pw::spa::param::format::FormatProperties::MediaType,
            Id,
            pw::spa::param::format::MediaType::Video
        ),
        pw::spa::pod::property!(
            pw::spa::param::format::FormatProperties::MediaSubtype,
            Id,
            pw::spa::param::format::MediaSubtype::Raw
        ),
        pw::spa::pod::property!(
            pw::spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA
        ),
        pw::spa::pod::property!(
            pw::spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            pw::spa::utils::Rectangle {
                width: pw_,
                height: ph
            },
            pw::spa::utils::Rectangle {
                width: 1,
                height: 1
            },
            pw::spa::utils::Rectangle {
                width: 8192,
                height: 8192
            }
        ),
        pw::spa::pod::property!(
            pw::spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            pw::spa::utils::Fraction { num: 60, denom: 1 },
            pw::spa::utils::Fraction { num: 0, denom: 1 },
            pw::spa::utils::Fraction { num: 360, denom: 1 }
        ),
    );
    let values: Vec<u8> = pw::spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &pw::spa::pod::Value::Object(obj),
    )
    .map_err(|e| format!("PipeWire format: {e:?}"))?
    .0
    .into_inner();
    let mut params = [Pod::from_bytes(&values).ok_or("PipeWire format pod")?];
    stream
        .connect(
            spa::utils::Direction::Input,
            Some(node),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(|e| format!("PipeWire stream connect: {e}"))?;
    let _ = ready.send(Ok(()));
    let mut last_state_ok = std::time::Instant::now();
    while !stop.load(Ordering::Relaxed) {
        mainloop.loop_().iterate(pw::loop_::Timeout::Finite(
            std::time::Duration::from_millis(100),
        ));
        match stream.state() {
            pw::stream::StreamState::Error(e) => return Err(format!("PipeWire stream: {e}")),
            pw::stream::StreamState::Unconnected => {
                // gone for good after a moment (the compositor removed it)
                if last_state_ok.elapsed() > std::time::Duration::from_secs(3) {
                    return Ok(());
                }
            }
            _ => last_state_ok = std::time::Instant::now(),
        }
    }
    let _ = stream.disconnect();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_packed() {
        // 2x2 pixels, stride 12 (4 bytes of padding per row), offset 2
        let mut src = vec![0u8; 2];
        src.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0]);
        src.extend_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16]);
        let p = pack(&src, 2, 12, 8, 2).unwrap();
        assert_eq!(p, (1..=16).collect::<Vec<u8>>());
        // packed already
        assert_eq!(pack(&p, 0, 8, 8, 2).unwrap(), p);
        // too short, or a stride shorter than a row
        assert!(pack(&src, 2, 12, 8, 3).is_none());
        assert!(pack(&src, 0, 4, 8, 2).is_none());
    }
}

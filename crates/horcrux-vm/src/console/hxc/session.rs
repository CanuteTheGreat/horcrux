//! One Horcrux Console viewer session: QEMU D-Bus display -> host encoder
//! -> WebRTC (str0m) to the client, and input back from the client's data
//! channels into the guest.
//!
//! Tasks per session:
//! * the **compositor** keeps the guest framebuffer (Scanout/Update from
//!   the D-Bus listener), paces frames at the profile's rate (damage-driven,
//!   plus an idle refresh) into the encoder and forwards cursor changes;
//! * the **transport loop** owns the `str0m::Rtc` (sans-IO), the UDP
//!   sockets (one per host candidate address) and writes encoded frames as
//!   RTP; data-channel messages are decoded here;
//! * the **input** task turns client input into D-Bus keyboard/mouse calls,
//!   only when the session holds `VM.Console.Input`.
//!
//! Wire format of the data channels: docs/design/horcrux-console.md
//! section 4 (`ctl` JSON, `keys` JSON, `input` binary, `cursor` JSON).
use super::abr::{self, Abr, AbrConfig};
use super::encode::{self, EncodeParams, EncodedFrame, Encoder, PixelFormat, VideoCodec};
use super::guest::{self, GuestLink};
use super::input_route::{InputRouter, Routed};
use super::keymap;
use super::qemu_dbus::{DbusDisplay, DisplayEvent, GuestInput};
use base64::Engine as _;
use horcrux_common::console::{ConsoleProfile, ConsoleSettings};
use horcrux_guest_proto as gproto;
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use str0m::bwe::{Bitrate, BweKind};
use str0m::change::SdpOffer;
use str0m::channel::{ChannelId, Reliability};
use str0m::format::Codec;
use str0m::media::{MediaKind, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::rtp::Extension;
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

/// Mints a fresh resume grant for a live session (cluster console, C4):
/// the signed grant and its expiry (unix seconds).
pub type GrantRenew = Arc<dyn Fn() -> Option<(String, i64)> + Send + Sync>;

/// Told about every finished (or failed) file transfer of a session, for
/// the audit log (C5).
pub type FileHook = Arc<dyn Fn(super::files::FileEvent) + Send + Sync>;

/// Everything a session needs to start.
pub struct SessionRequest {
    pub session_id: String,
    pub vm_id: String,
    pub user: String,
    pub profile: ConsoleProfile,
    pub allow_input: bool,
    pub allow_mic: bool,
    pub settings: ConsoleSettings,
    pub qmp_socket: PathBuf,
    pub candidate_ips: Vec<IpAddr>,
    pub offer_sdp: String,
    pub encoder_caps: encode::EncoderCaps,
    /// Clipboard sync allowed (VM.Console.Clipboard).
    pub allow_clipboard: bool,
    /// File/drive transfer and print jobs allowed (VM.Console.Files; the
    /// node's `files.enabled` is checked here too).
    pub allow_files: bool,
    /// Ticket permits this interactive viewer to redirect local USB devices.
    pub allow_usb: bool,
    /// Finished file transfers (audit).
    pub on_file: Option<FileHook>,
    /// Host end of the guest-tools port, when this VM run has one.
    pub guest_tools_socket: Option<PathBuf>,
    /// Host end of the VM's serial console (the `console` channel).
    pub serial_socket: Option<PathBuf>,
    /// QEMU guest agent socket (automatic guest tools install).
    pub qga_socket: Option<PathBuf>,
    /// The guest tools CD is attached to this VM run.
    pub guest_tools_cd: bool,
    /// The ticket's relay credentials tag (revoked when the session ends).
    pub relay_tag: Option<String>,
    /// Ask the guest tools for Horcrux virtual monitors
    /// (`virtual_display` setting + the GPU hand-off record).
    pub virtual_display: bool,
    /// Renews the session's resume grant every `cluster.grant_renew_secs`
    /// (ctl `{"t":"grant"}`), so a client that loses the session (node
    /// failure, migration) can re-establish it. None: no resume.
    pub grant_renew: Option<GrantRenew>,
    /// Record this session (the VM's `record_console` display setting):
    /// the client is told in `hello`, the node writes what it sends.
    pub record: bool,
}

/// Live numbers of a session (GET .../sessions, ctl `stats`).
#[derive(Debug, Clone, Default, Serialize)]
pub struct SessionStats {
    pub connected: bool,
    pub codec: Option<VideoCodec>,
    pub encoder: Option<encode::EncoderBackend>,
    pub guest_width: u32,
    pub guest_height: u32,
    pub frames_sent: u64,
    pub bytes_sent: u64,
    /// Mean time from handing a frame to the encoder until it is on the
    /// wire (ms, last 60 frames).
    pub encode_ms_avg: f64,
    pub keys_in: u64,
    pub pointer_in: u64,
    pub input_denied: u64,
    /// Data-channel round trip measured by the client's pings (ms).
    pub client_rtt_ms: Option<f64>,
    /// Last client-reported input-to-picture latency (ms).
    pub client_input_to_frame_ms: Option<f64>,
    pub end_reason: Option<String>,
    /// `guest` (guest tools capture + encode, forwarded without
    /// transcoding) or `host` (QEMU display encoded on the node).
    pub video_source: String,
    /// Guest tools that answered: OS and agent version.
    pub guest_tools: Option<String>,
    /// Encoder the guest tools use (nvenc, amf, qsv, vaapi,
    /// mediafoundation-software, software).
    pub guest_encoder: Option<String>,
    /// Median guest capture-to-port time (ms) over the last 60 frames.
    pub guest_encode_ms: Option<f64>,
    pub clipboard_in: u64,
    pub clipboard_out: u64,
    /// Files moved into the guest / out of it (downloads and print jobs).
    pub files_in: u64,
    pub files_out: u64,
    pub file_bytes_in: u64,
    pub file_bytes_out: u64,
    /// Id of this session's recording (C5), when it is recorded.
    pub recording: Option<String>,
    pub audio_packets: u64,
    pub microphone_packets: u64,
    /// Gamepad states handed to the guest tools.
    pub gamepad_in: u64,
    /// Gamepad states received from the client (whether or not a guest
    /// tools agent was there to take them).
    pub gamepad_rx: u64,
    /// `direct` or `relay` (the node's TURN relay, WAN).
    pub path: Option<String>,
    /// Congestion-control estimate of the link (kbit/s).
    pub link_estimate_kbps: Option<u32>,
    /// What adaptation currently sends.
    pub target: Option<abr::Target>,
    /// Video actually sent over the last stats interval (kbit/s).
    pub sent_kbps: Option<u32>,
    /// The sender is not filling the pipe (a still picture sends next to
    /// nothing): congestion control can only measure what is sent, so the
    /// estimate says nothing about the link and must not be reported as its
    /// limit.
    pub app_limited: bool,
    /// Round trip and loss reported by the client's receiver reports.
    pub rtt_ms: Option<f64>,
    pub loss_pct: Option<f64>,
    pub nacks: u64,
    /// Refresh rate of the client's display (frames are paced to it).
    pub client_refresh_hz: Option<u32>,
    /// Caps the client asked for (`ctl` `limits`: the mobile data saver):
    /// video kbit/s and frames per second.
    pub client_max_kbps: Option<u32>,
    pub client_max_fps: Option<u32>,
    /// Node encoder starts (each one begins with a keyframe) and what the
    /// running one produces: [width, height, fps, kbit/s].
    pub encoder_starts: u64,
    pub encoded: Option<[u32; 4]>,
    /// `libx264` (in-process: rate changes and keyframes without a
    /// restart) or `ffmpeg` (the FFmpeg program).
    pub encoder_impl: Option<String>,
    /// Rate changes applied to the running encoder without a restart.
    pub rate_changes: u64,
    /// Encoder restarts for a new picture size (link adaptation).
    pub size_changes: u64,
    /// FlexFEC negotiated with the client / protecting now / repair packets sent.
    pub fec: bool,
    pub fec_active: bool,
    pub fec_packets: u64,
    /// Keys and buttons handed to the guest tools' input devices instead of
    /// QEMU's emulated keyboard (tools connected and offering it).
    pub keys_via_tools: u64,
    /// Absolute pointer positions handed to the guest tools.
    pub pointer_via_tools: u64,
    /// Running input-to-picture probe (node stages, see `probe.rs`).
    #[serde(skip)]
    pub probe: super::probe::LatencyProbe,
}

pub struct SessionHandle {
    pub id: String,
    pub vm_id: String,
    pub user: String,
    pub profile: ConsoleProfile,
    pub started: chrono::DateTime<chrono::Utc>,
    pub stats: Arc<Mutex<SessionStats>>,
    stop: watch::Sender<bool>,
    pub done: watch::Receiver<bool>,
}

impl SessionHandle {
    /// A handle for a session that is not a WebRTC one (the same-host
    /// viewer, `local.rs`): returns the handle, the stop signal to watch
    /// and the sender that marks the session done.
    pub fn new_local(
        id: String,
        vm_id: String,
        user: String,
        profile: ConsoleProfile,
        stats: SessionStats,
    ) -> (SessionHandle, watch::Receiver<bool>, watch::Sender<bool>) {
        let (stop_tx, stop_rx) = watch::channel(false);
        let (done_tx, done_rx) = watch::channel(false);
        (
            SessionHandle {
                id,
                vm_id,
                user,
                profile,
                started: chrono::Utc::now(),
                stats: Arc::new(Mutex::new(stats)),
                stop: stop_tx,
                done: done_rx,
            },
            stop_rx,
            done_tx,
        )
    }

    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }
    pub fn finished(&self) -> bool {
        *self.done.borrow()
    }
}

/// What the transport loop is told by the other tasks.
enum ToRtc {
    /// An encoded frame, when it went into the encoder, and the input probe
    /// it answers (the first picture change after an input).
    Frame(EncodedFrame, Instant, Option<super::probe::FrameTiming>),
    /// An access unit encoded in the guest, forwarded as it is.
    GuestFrame(Vec<u8>, Instant),
    Ctl(String),
    CursorShape(String),
    CursorPosition(String),
    SourceChanged(String),
    Clip(String),
    /// A file message of the guest tools (C5).
    Files(gproto::Msg),
    /// The owner answered a held file request (policy "ask"): (kind, id, allowed).
    FileAnswer((u8, u32), bool),
    /// What the guest tools can do changed: send `hello` again.
    Rehello,
    Console(Vec<u8>),
    Audio(Vec<u8>),
    MicrophoneReady(ChannelId, Option<super::microphone::Source>),
    /// The guest tools answered after the session started (just
    /// installed, or started at logon): start the guest streams.
    GuestLinked,
}

/// What the compositor is told.
enum ToCompositor {
    KeyframeRequest,
    /// Adaptation changed the bitrate, output size or frame rate.
    Rate,
}

/// Client input, decoded from the data channels.
#[derive(Debug, PartialEq)]
pub enum InputEvent {
    Key { code: String, down: bool },
    Button { button: u8, down: bool },
    Abs { x: u32, y: u32 },
    Rel { dx: i32, dy: i32 },
    Wheel { dx: i32, dy: i32 },
}

/// `keys` channel JSON: `{"t":"down"|"up","code":"KeyA"}`,
/// `{"t":"btn","b":0,"down":true}`, `{"t":"wheel","dx":0,"dy":-1}`.
pub fn parse_keys(text: &str) -> Option<InputEvent> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    match v.get("t")?.as_str()? {
        t @ ("down" | "up") => Some(InputEvent::Key {
            code: v.get("code")?.as_str()?.chars().take(32).collect(),
            down: t == "down",
        }),
        "btn" => Some(InputEvent::Button {
            button: v.get("b")?.as_u64()?.min(255) as u8,
            down: v.get("down")?.as_bool()?,
        }),
        "wheel" => Some(InputEvent::Wheel {
            dx: v.get("dx").and_then(|x| x.as_i64()).unwrap_or(0).signum() as i32,
            dy: v.get("dy").and_then(|x| x.as_i64()).unwrap_or(0).signum() as i32,
        }),
        _ => None,
    }
}

/// `input` channel binary: kind u8 (1 = absolute, 2 = relative), seq u32
/// LE, then x and y as i32 LE (guest framebuffer pixels for absolute).
pub fn parse_motion(b: &[u8]) -> Option<InputEvent> {
    if b.len() < 13 {
        return None;
    }
    let x = i32::from_le_bytes(b[5..9].try_into().ok()?);
    let y = i32::from_le_bytes(b[9..13].try_into().ok()?);
    match b[0] {
        1 => Some(InputEvent::Abs {
            x: x.max(0) as u32,
            y: y.max(0) as u32,
        }),
        2 => Some(InputEvent::Rel {
            dx: x.clamp(-4096, 4096),
            dy: y.clamp(-4096, 4096),
        }),
        _ => None,
    }
}

/// `pad` channel binary: index u8, buttons u32 LE (W3C standard order),
/// lx, ly, rx, ry as i16 LE, lt u8, rt u8 (16 bytes).
pub fn parse_pad(b: &[u8]) -> Option<gproto::Gamepad> {
    if b.len() < 16 {
        return None;
    }
    let i16_at = |o: usize| i16::from_le_bytes([b[o], b[o + 1]]);
    Some(gproto::Gamepad {
        index: b[0].min(3),
        buttons: u32::from_le_bytes(b[1..5].try_into().ok()?),
        lx: i16_at(5),
        ly: i16_at(7),
        rx: i16_at(9),
        ry: i16_at(11),
        lt: b[13],
        rt: b[14],
    })
}

/// `ctl` resize request -> the layout asked of the guest tools:
/// `{"t":"resize","width":W,"height":H,"refresh_hz":R}` or
/// `{"t":"resize","monitors":[{...}, ...]}` (sizes clamped to the node's
/// max_width/max_height).
pub fn parse_resize(v: &serde_json::Value, max_w: u32, max_h: u32) -> Option<gproto::Layout> {
    let one = |m: &serde_json::Value| -> Option<gproto::Monitor> {
        let w = m.get("width")?.as_u64()? as u32;
        let h = m.get("height")?.as_u64()? as u32;
        if w < 64 || h < 64 {
            return None;
        }
        Some(gproto::Monitor {
            x: m.get("x").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
            y: m.get("y").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
            width: w.min(max_w) & !1,
            height: h.min(max_h) & !1,
            refresh_hz: m
                .get("refresh_hz")
                .and_then(|x| x.as_u64())
                .unwrap_or(0)
                .min(500) as u32,
            primary: m.get("primary").and_then(|x| x.as_bool()).unwrap_or(false),
            virtual_display: false,
        })
    };
    let monitors: Vec<gproto::Monitor> = match v.get("monitors").and_then(|m| m.as_array()) {
        Some(list) => list.iter().take(16).filter_map(one).collect(),
        None => one(v).into_iter().collect(),
    };
    (!monitors.is_empty()).then_some(gproto::Layout { monitors })
}

/// What the guest tools are asked to encode for this profile.
pub fn start_audio_for(s: &ConsoleSettings) -> gproto::StartAudio {
    gproto::StartAudio {
        codec: "opus".into(),
        sample_rate: 48000,
        channels: 2,
        bitrate_kbps: s.audio_bitrate_kbps,
        frame_ms: 10,
    }
}

pub fn start_video_for(p: &horcrux_common::console::ProfileSettings) -> gproto::StartVideo {
    let fps = p.max_fps.max(1);
    gproto::StartVideo {
        codec: "h264".into(),
        width: 0,
        height: 0,
        fps,
        bitrate_kbps: p.bitrate_kbps,
        max_bitrate_kbps: p.max_bitrate_kbps,
        keyframe_interval_frames: fps * p.keyframe_interval_secs.max(1),
        low_delay: true,
        fixed_rate: p.fixed_rate,
        chroma: p.chroma.clone(),
        hdr: p.hdr,
        intra_refresh: p.intra_refresh,
        monitor: 0,
    }
}

/// Our video payload type: the first codec in the node's preference list
/// that the encoder can produce and the client offered. For H.264 the
/// browser's non-interleaved (packetization-mode 1) constrained-baseline
/// entry is preferred, since that is what the encoders produce.
fn choose_pt(
    rtc: &mut Rtc,
    mid: Mid,
    prefs: &[String],
    caps: &encode::EncoderCaps,
) -> Option<(Pt, VideoCodec)> {
    let writer = rtc.writer(mid)?;
    let params: Vec<_> = writer.payload_params().cloned().collect();
    let available = caps.codecs();
    for name in prefs {
        let Some(codec) = VideoCodec::parse(name) else {
            continue;
        };
        if !available.contains(&codec) {
            continue;
        }
        let want = match codec {
            VideoCodec::H264 => Codec::H264,
            VideoCodec::Vp8 => Codec::Vp8,
        };
        let mut best: Option<(i32, Pt)> = None;
        for p in &params {
            let spec = p.spec();
            if spec.codec != want {
                continue;
            }
            let mut score = 0;
            if codec == VideoCodec::H264 {
                if spec.format.packetization_mode == Some(1) {
                    score += 2;
                }
                if spec
                    .format
                    .profile_level_id
                    .map(|id| id >> 16 == 0x42)
                    .unwrap_or(false)
                {
                    score += 1;
                }
            }
            if best.map(|(s, _)| score > s).unwrap_or(true) {
                best = Some((score, p.pt()));
            }
        }
        if let Some((_, pt)) = best {
            return Some((pt, codec));
        }
    }
    None
}

/// Bind one UDP socket per candidate address, each on the first free port
/// of the configured range.
async fn bind_sockets(ips: &[IpAddr], min: u16, max: u16) -> Result<Vec<Arc<UdpSocket>>, String> {
    let mut out = Vec::new();
    for ip in ips {
        let mut bound = None;
        for port in min..=max {
            if let Ok(s) = UdpSocket::bind(SocketAddr::new(*ip, port)).await {
                bound = Some(s);
                break;
            }
        }
        match bound {
            Some(s) => out.push(Arc::new(s)),
            None => tracing::warn!("console: no free UDP port {min}-{max} on {ip}"),
        }
    }
    if out.is_empty() {
        return Err(format!(
            "no free UDP port in {min}-{max} on any console address (settings udp_port_min/max)"
        ));
    }
    Ok(out)
}

fn install_crypto() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        str0m::crypto::from_feature_flags().install_process_default();
    });
}

/// Start a session: returns its handle and the SDP answer for the client.
pub async fn start(req: SessionRequest) -> Result<(SessionHandle, String), String> {
    install_crypto();
    let offer = SdpOffer::from_sdp_string(&req.offer_sdp).map_err(|e| format!("bad offer: {e}"))?;
    let sockets = bind_sockets(
        &req.candidate_ips,
        req.settings.udp_port_min,
        req.settings.udp_port_max,
    )
    .await?;

    let caps = &req.encoder_caps;
    let mut cfg = Rtc::builder().set_ice_lite(true).clear_codecs();
    for name in &req.settings.codecs {
        match VideoCodec::parse(name) {
            Some(VideoCodec::H264) if caps.codecs().contains(&VideoCodec::H264) => {
                cfg = cfg.enable_h264(true)
            }
            Some(VideoCodec::Vp8) if caps.codecs().contains(&VideoCodec::Vp8) => {
                cfg = cfg.enable_vp8(true)
            }
            _ => {}
        }
    }
    if req.settings.audio {
        cfg = cfg.enable_opus(true, false);
    }
    let profile = req.settings.profile(req.profile);
    if req.settings.wan.adaptive {
        cfg = cfg.enable_bwe(Some(Bitrate::kbps(profile.bitrate_kbps as u64)));
    }
    // FlexFEC when the client offers it: str0m must know the payload type to
    // send it, and hands out the sent packets the repairs are built from.
    let fec_offer = req
        .settings
        .wan
        .fec
        .then(|| super::fec::offered(&req.offer_sdp))
        .flatten();
    if let Some(o) = &fec_offer {
        cfg.codec_config().add_config(
            o.pt.into(),
            None,
            Codec::Unknown,
            str0m::media::Frequency::NINETY_KHZ,
            None,
            str0m::format::FormatParams::default(),
        );
        cfg = cfg.enable_raw_packets(true);
    }
    if profile.low_latency_playout {
        // ids 1..=14 are one-byte header extensions; str0m's defaults use
        // 1..=4 and 10..=13
        cfg.extension_map()
            .set(PLAYOUT_DELAY_EXT_ID, Extension::PlayoutDelay);
    }
    // room for a whole file-transfer window plus control traffic (str0m's
    // default is 128 KiB, less than one window)
    let sctp_room = (req.settings.files.window_kib as usize * 1024 + 256 * 1024).max(512 * 1024);
    cfg = cfg
        .set_sctp_max_buffered_amount(sctp_room)
        .set_send_buffer_video(req.settings.wan.nack_history_packets as usize)
        .set_stats_interval(Some(Duration::from_secs(1)));
    let mut rtc = cfg.build(Instant::now());
    for s in &sockets {
        let addr = s.local_addr().map_err(|e| e.to_string())?;
        let c = Candidate::host(addr, "udp").map_err(|e| format!("candidate {addr}: {e}"))?;
        rtc.add_local_candidate(c);
    }
    let answer = rtc
        .sdp_api()
        .accept_offer(offer)
        .map_err(|e| format!("offer not acceptable: {e}"))?;
    let mut answer_sdp = answer.to_sdp_string();
    let mut fec: Option<FecTx> = None;
    if let Some(o) = &fec_offer {
        let mid = Mid::from(o.mid.as_str());
        // the one send stream str0m made for the video m-line (no repair yet)
        let media = rtc
            .direct_api()
            .stream_tx_by_mid(mid, None)
            .map(|s| (s.ssrc(), s.rtx()));
        let repair_ssrc: u32 = rand::random::<u32>() | 1;
        match media.and_then(|(m, rtx)| {
            super::fec::answer(&answer_sdp, o, *m, repair_ssrc).map(|a| (m, rtx, a))
        }) {
            Some((m, rtx, a)) => {
                answer_sdp = a;
                let mut api = rtc.direct_api();
                // re-key the media stream under its own RID (see FecTx)
                api.remove_stream_tx(m);
                api.declare_stream_tx(m, rtx, mid, Some(super::fec::MEDIA_RID.into()));
                api.declare_stream_tx(
                    repair_ssrc.into(),
                    None,
                    mid,
                    Some(super::fec::REPAIR_RID.into()),
                );
                fec = Some(FecTx {
                    pt: o.pt.into(),
                    ssrc: repair_ssrc.into(),
                    protector: horcrux_media::flexfec::Protector::new(
                        *m,
                        req.settings.wan.fec_overhead_percent,
                    ),
                    seq: (rand::random::<u16>() & 0x7fff) as u64,
                });
                tracing::info!(
                    "console: FlexFEC pt {} repair SSRC {} protects media SSRC {}",
                    o.pt,
                    repair_ssrc,
                    *m
                );
            }
            None => tracing::warn!(
                "console: FlexFEC offered but the answer has no video SSRC/CNAME; not used"
            ),
        }
    }

    // Video pacing (only matters with link adaptation, i.e. str0m's BWE).
    if !req.settings.wan.pace_video {
        let mut api = rtc.direct_api();
        if let Some(mid) = super::fec::video_mid(&answer_sdp).map(|m| Mid::from(m.as_str())) {
            for rid in [
                None,
                Some(super::fec::MEDIA_RID.into()),
                Some(super::fec::REPAIR_RID.into()),
            ] {
                if let Some(st) = api.stream_tx_by_mid(mid, rid) {
                    st.set_unpaced(true);
                }
            }
        }
    }
    // The connection to the guest's display is made before answering, so
    // a VM without the D-Bus display fails the request, not the session.
    let (disp_tx, disp_rx) = mpsc::channel::<DisplayEvent>(64);
    // Audio from QEMU (`-audiodev dbus`) is encoded on the node unless the
    // guest tools send their own.
    let display = DbusDisplay::connect(
        &req.qmp_socket,
        &req.session_id,
        disp_tx,
        req.settings.audio,
        req.settings.profile(req.profile).display_poll_mhz(),
    )
    .await?;
    // Guest tools, when the VM has the port and the tools answer in time.
    let link = match &req.guest_tools_socket {
        Some(sock) if req.settings.guest_tools && sock.exists() => {
            let wait = Duration::from_millis(req.settings.guest_tools_wait_ms as u64);
            match guest::connect(sock, wait, host_hello(&req)).await {
                Ok(l) => l,
                Err(e) => {
                    tracing::debug!("console guest tools: {e}");
                    None
                }
            }
        }
        _ => None,
    };
    if let (Some(link), Some(qga)) = (&link, &req.qga_socket) {
        super::deliver::remember_version(
            &req.vm_id,
            qga,
            format!(
                "{} {} (agent {})",
                link.hello.os, link.hello.os_version, link.hello.agent_version
            ),
        );
    }
    let install = if link.is_none() && req.guest_tools_cd && req.settings.guest_tools_auto_install {
        req.qga_socket.clone().and_then(|qga| {
            super::deliver::spawn_install(
                req.vm_id.clone(),
                qga,
                req.settings.guest_tools_install_timeout_secs.into(),
                req.settings.guest_tools_auto_install_retry_secs.into(),
            )
        })
    } else {
        None
    };

    let stats = Arc::new(Mutex::new(SessionStats {
        video_source: "host".into(),
        fec: fec.is_some(),
        guest_tools: link.as_ref().map(|l| {
            format!(
                "{} {} (agent {})",
                l.hello.os, l.hello.os_version, l.hello.agent_version
            )
        }),
        ..Default::default()
    }));
    let (stop_tx, stop_rx) = watch::channel(false);
    let (done_tx, done_rx) = watch::channel(false);
    let handle = SessionHandle {
        id: req.session_id.clone(),
        vm_id: req.vm_id.clone(),
        user: req.user.clone(),
        profile: req.profile,
        started: chrono::Utc::now(),
        stats: stats.clone(),
        stop: stop_tx,
        done: done_rx,
    };

    let (to_rtc_tx, to_rtc_rx) = mpsc::channel::<ToRtc>(8);
    let (to_comp_tx, to_comp_rx) = mpsc::channel::<ToCompositor>(4);
    let (input_tx, input_rx) = mpsc::channel::<InputEvent>(256);

    let absolute = display.absolute;
    let linked = link.is_some();
    let (guest_tx, guest_rx, guest_caps, reader) = match link {
        Some(GuestLink {
            hello,
            tx,
            rx,
            reader,
        }) => (Some(tx), Some(rx), Some(hello.caps), Some(reader)),
        None => (None, None, None, None),
    };
    let relay_addrs = super::relay::relay_candidates(&req.offer_sdp);
    let ctx = Ctx {
        relay_addrs,
        req,
        stats: stats.clone(),
        guest_tx: Mutex::new(guest_tx),
        guest_caps: Mutex::new(guest_caps),
        guest_reader: Mutex::new(reader),
        guest_video: AtomicBool::new(false),
        guest_audio: AtomicBool::new(false),
        guest_started: Mutex::new(Vec::new()),
    };
    let ctx = Arc::new(ctx);
    if let Some(rx) = guest_rx {
        tokio::spawn(guest_task(ctx.clone(), rx, to_rtc_tx.clone()));
    }
    if let Some(job) = install {
        let to_rtc = to_rtc_tx.clone();
        let vm = ctx.req.vm_id.clone();
        tokio::spawn(async move {
            let _ = to_rtc
                .send(ToRtc::Ctl(
                    serde_json::json!({"t": "guest_tools", "state": "installing"}).to_string(),
                ))
                .await;
            let (state, detail) = match job.await {
                Ok(Ok(m)) => ("installed", m),
                Ok(Err(e))
                    if super::deliver::last_install(&vm).is_some_and(|s| s.state == "stopped") =>
                {
                    ("waiting", e)
                }
                Ok(Err(e)) => ("install_failed", e),
                Err(e) => ("install_failed", e.to_string()),
            };
            let _ = to_rtc
                .send(ToRtc::Ctl(
                    serde_json::json!({"t": "guest_tools", "state": state, "detail": detail})
                        .to_string(),
                ))
                .await;
        });
    }
    // Without tools now, keep checking: they may have just been installed
    // (above) or start when a user logs on; the session switches to them.
    let retry = ctx.req.settings.guest_tools_retry_secs;
    if !linked && ctx.req.settings.guest_tools && retry > 0 {
        if let Some(sock) = ctx.req.guest_tools_socket.clone() {
            tokio::spawn(link_watch(
                ctx.clone(),
                sock,
                Duration::from_secs(retry as u64),
                to_rtc_tx.clone(),
                stop_rx.clone(),
            ));
        }
    }
    tokio::spawn(input_task(display, input_rx, stats.clone()));
    tokio::spawn(compositor(
        ctx.clone(),
        disp_rx,
        to_comp_rx,
        to_rtc_tx.clone(),
        stop_rx.clone(),
    ));
    let to_rtc_self = to_rtc_tx.clone();
    tokio::spawn(async move {
        let reason = transport(
            ctx.clone(),
            rtc,
            sockets,
            to_rtc_rx,
            to_comp_tx,
            input_tx,
            stop_rx,
            absolute,
            to_rtc_self,
            fec,
        )
        .await;
        if let Ok(mut s) = ctx.stats.lock() {
            s.end_reason = Some(reason);
            s.connected = false;
        }
        // Release the guest-tools port. `guest_task` holds `ctx` while it
        // waits on the port, and `ctx` holds the reader guard, so without
        // this the connection (QEMU's chardev serves ONE client) outlived
        // the session and every later session got EAGAIN on connect.
        if let Ok(mut g) = ctx.guest_tx.lock() {
            g.take();
        }
        if let Ok(mut g) = ctx.guest_reader.lock() {
            g.take();
        }
        if let Some(tag) = ctx.req.relay_tag.as_deref() {
            super::relay::revoke(tag);
        }
        let _ = done_tx.send(true);
    });
    Ok((handle, answer_sdp))
}

/// The FlexFEC repair stream of a session.
///
/// str0m resolves send streams by MID + RID, and a lookup with RID `None`
/// matches *any* stream of the MID (its writer, pacer and padding walk a
/// `HashMap`). With a second (repair) stream on the video MID, frames went
/// out on the repair SSRC or sat in a queue the pacer never polled. So when
/// FlexFEC is negotiated, the media stream is re-declared under an internal
/// RID too ([`super::fec::MEDIA_RID`]) and the video is written with it:
/// every lookup is then exact. Browsers demultiplex by MID first, so the
/// RID header extension on those packets changes nothing for them.
/// Header extension id of the playout-delay extension (when the profile asks
/// for low-latency playout).
const PLAYOUT_DELAY_EXT_ID: u8 = 5;

struct FecTx {
    pt: Pt,
    ssrc: str0m::rtp::Ssrc,
    protector: horcrux_media::flexfec::Protector,
    seq: u64,
}

/// Write one encoded video frame (with the media RID when a repair stream
/// shares the MID, see [`FecTx`]).
fn write_video(
    rtc: &mut Rtc,
    fec: &Option<FecTx>,
    low_latency: bool,
    (mid, pt): (Mid, Pt),
    now: Instant,
    rtp: MediaTime,
    data: Vec<u8>,
) {
    let Some(mut w) = rtc.writer(mid) else { return };
    if fec.is_some() {
        w = w.rid(super::fec::MEDIA_RID.into());
    }
    if low_latency {
        // playout delay 0/0: the browser renders each frame on decode
        let zero = MediaTime::new(0, str0m::media::Frequency::HUNDREDTHS);
        w = w.playout_delay(zero, zero);
    }
    if let Err(e) = w.write(pt, now, rtp, data) {
        tracing::debug!("console video write: {e}");
    }
}

struct Ctx {
    req: SessionRequest,
    /// The client's relayed ICE candidates (media from them = WAN path).
    relay_addrs: Vec<SocketAddr>,
    stats: Arc<Mutex<SessionStats>>,
    /// To the guest tools, when they answered.
    guest_tx: Mutex<Option<mpsc::Sender<gproto::Msg>>>,
    guest_caps: Mutex<Option<gproto::Caps>>,
    /// Keeps the port connection while the session holds the tools.
    guest_reader: Mutex<Option<guest::ReaderGuard>>,
    /// The guest tools are capturing + encoding: the node's encoder rests.
    guest_video: AtomicBool,
    /// The guest tools send Opus audio: the node's audio encoder rests.
    guest_audio: AtomicBool,
    /// What the guest tools were asked to run, re-sent when they say
    /// Hello again (their end of the port was reopened).
    guest_started: Mutex<Vec<gproto::Msg>>,
}

impl Ctx {
    /// Start a guest stream and remember it for a re-Hello.
    fn start_in_guest(&self, m: gproto::Msg) -> bool {
        if let Ok(mut v) = self.guest_started.lock() {
            v.push(m.clone());
        }
        self.to_guest(m)
    }
    fn to_guest(&self, m: gproto::Msg) -> bool {
        let tx = self.guest_tx.lock().ok().and_then(|g| g.clone());
        match tx {
            Some(tx) => tx.try_send(m).is_ok(),
            None => false,
        }
    }
    fn guest_can(&self, f: impl Fn(&gproto::Caps) -> bool) -> bool {
        self.guest_caps
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(f))
            .unwrap_or(false)
    }
    fn has_guest(&self) -> bool {
        self.guest_caps.lock().map(|g| g.is_some()).unwrap_or(false)
    }
}

/// What the node tells the guest tools when a session links up.
fn host_hello(req: &SessionRequest) -> gproto::HostHello {
    let f = &req.settings.files;
    let files = req.allow_files && f.enabled;
    gproto::HostHello {
        v: gproto::VERSION,
        clipboard_max_bytes: req.settings.clipboard_max_bytes,
        virtual_display: req.virtual_display,
        files,
        print: files && f.print,
        file_window: f.window_kib.saturating_mul(1024),
        file_chunk: f.chunk_kib.saturating_mul(1024),
        file_max_bytes: f.max_file_mib as u64 * 1024 * 1024,
    }
}

/// A session that started without the guest tools checks every `every`
/// whether they answer now and then hands the link to the session.
async fn link_watch(
    ctx: Arc<Ctx>,
    sock: PathBuf,
    every: Duration,
    to_rtc: mpsc::Sender<ToRtc>,
    mut stop: watch::Receiver<bool>,
) {
    let wait = Duration::from_millis(ctx.req.settings.guest_tools_wait_ms.max(500) as u64);
    loop {
        tokio::select! {
            _ = stop.changed() => return,
            _ = tokio::time::sleep(every) => {}
        }
        if to_rtc.is_closed() || !sock.exists() {
            return;
        }
        let link = match guest::connect(&sock, wait, host_hello(&ctx.req)).await {
            Ok(Some(l)) => l,
            Ok(None) => continue,
            Err(e) => {
                tracing::debug!("console guest tools: {e}");
                continue;
            }
        };
        tracing::info!(
            "console session {}: guest tools answered ({} {}, agent {})",
            ctx.req.session_id,
            link.hello.os,
            link.hello.os_version,
            link.hello.agent_version
        );
        if let Some(qga) = &ctx.req.qga_socket {
            super::deliver::remember_version(
                &ctx.req.vm_id,
                qga,
                format!(
                    "{} {} (agent {})",
                    link.hello.os, link.hello.os_version, link.hello.agent_version
                ),
            );
        }
        if let Ok(mut s) = ctx.stats.lock() {
            s.guest_tools = Some(format!(
                "{} {} (agent {})",
                link.hello.os, link.hello.os_version, link.hello.agent_version
            ));
        }
        let GuestLink {
            hello,
            tx,
            rx,
            reader,
        } = link;
        if let Ok(mut g) = ctx.guest_reader.lock() {
            *g = Some(reader);
        }
        if let Ok(mut g) = ctx.guest_caps.lock() {
            *g = Some(hello.caps);
        }
        if let Ok(mut g) = ctx.guest_tx.lock() {
            *g = Some(tx);
        }
        tokio::spawn(guest_task(ctx.clone(), rx, to_rtc.clone()));
        let _ = to_rtc.send(ToRtc::GuestLinked).await;
        return;
    }
}

/// Messages from the guest tools: encoded frames go straight to the
/// transport (no transcoding), the rest becomes data-channel messages.
async fn guest_task(
    ctx: Arc<Ctx>,
    mut rx: mpsc::Receiver<gproto::Msg>,
    to_rtc: mpsc::Sender<ToRtc>,
) {
    let mut enc: VecDeque<f64> = VecDeque::new();
    let linked_at = Instant::now();
    // a guest that copies in a loop: 5 a second, bursts of 10
    let mut clip_bucket = super::frame_guard::Bucket::new(5.0, 10.0);
    while let Some(m) = rx.recv().await {
        match m {
            gproto::Msg::Video(p) => {
                if !ctx.guest_video.load(Ordering::Relaxed) {
                    // first packet must be decodable on its own
                    if !p.keyframe {
                        let _ = ctx.to_guest(gproto::Msg::Keyframe);
                        continue;
                    }
                    ctx.guest_video.store(true, Ordering::Relaxed);
                    if let Ok(mut s) = ctx.stats.lock() {
                        s.video_source = "guest".into();
                        if p.width > 0 {
                            s.guest_width = p.width;
                            s.guest_height = p.height;
                        }
                    }
                    let msg = serde_json::json!({"t": "source", "video": "guest", "width": p.width, "height": p.height}).to_string();
                    let _ = to_rtc.send(ToRtc::SourceChanged(msg)).await;
                }
                enc.push_back(p.encode_us as f64 / 1000.0);
                if enc.len() > 60 {
                    enc.pop_front();
                }
                if let Ok(mut s) = ctx.stats.lock() {
                    let mut v: Vec<f64> = enc.iter().copied().collect();
                    v.sort_by(|a, b| a.total_cmp(b));
                    s.guest_encode_ms = v.get(v.len() / 2).copied();
                }
                // a full queue drops the frame rather than adding delay
                let _ = to_rtc.try_send(ToRtc::GuestFrame(p.data, Instant::now()));
            }
            gproto::Msg::VideoStatus(st) => {
                if let Ok(mut s) = ctx.stats.lock() {
                    if st.running {
                        s.guest_encoder = Some(st.encoder.clone());
                    }
                }
                if let Some(e) = &st.error {
                    tracing::info!("console guest tools video: {e}; using the node's capture");
                    ctx.guest_video.store(false, Ordering::Relaxed);
                    if let Ok(mut s) = ctx.stats.lock() {
                        s.video_source = "host".into();
                    }
                }
                let msg = serde_json::json!({"t": "guest_video", "status": st}).to_string();
                let _ = to_rtc.send(ToRtc::Ctl(msg)).await;
            }
            gproto::Msg::Clipboard(c) => {
                if ctx.req.allow_clipboard
                    && c.text.len() <= ctx.req.settings.clipboard_max_bytes as usize
                    && clip_bucket.allow()
                {
                    let n = c.text.chars().count();
                    let preview = super::frame_guard::clean_preview(&c.text);
                    let g = super::frame_guard::check(
                        &ctx.req.vm_id,
                        super::frame_guard::Dir::Out,
                        super::frame_guard::Kind::Clipboard,
                        format!("text, {n} characters"),
                        &c.text,
                        c.text.len(),
                    );
                    let msg = serde_json::json!({"t": "text", "text": c.text}).to_string();
                    match g {
                        super::frame_guard::Gated::Open => {
                            if let Ok(mut s) = ctx.stats.lock() {
                                s.clipboard_out += 1;
                            }
                            let _ = to_rtc.send(ToRtc::Clip(msg)).await;
                        }
                        super::frame_guard::Gated::Blocked => {
                            let _ = to_rtc
                                .send(ToRtc::Ctl(
                                    r#"{"t":"denied","what":"clipboard","why":"policy"}"#.into(),
                                ))
                                .await;
                        }
                        super::frame_guard::Gated::Wait(id, rx) => {
                            let ask = serde_json::json!({"t":"ask","id":id,"dir":"out","kind":"clipboard","summary":format!("text, {n} characters"),"preview":preview}).to_string();
                            let _ = to_rtc.send(ToRtc::Ctl(ask)).await;
                            let (ctx2, to2) = (ctx.clone(), to_rtc.clone());
                            tokio::spawn(async move {
                                // the answer, or nobody (timeout / dropped): never delivered
                                if let Ok(Ok(true)) =
                                    tokio::time::timeout(Duration::from_secs(125), rx).await
                                {
                                    if let Ok(mut s) = ctx2.stats.lock() {
                                        s.clipboard_out += 1;
                                    }
                                    let _ = to2.send(ToRtc::Clip(msg)).await;
                                }
                            });
                        }
                    }
                }
            }
            m @ (gproto::Msg::FileListing(_)
            | gproto::Msg::FileOpen(_)
            | gproto::Msg::FileData(_)
            | gproto::Msg::FileStatus(_)
            | gproto::Msg::FileCancel(_)) => {
                // waits for room: the receiver's acknowledgements bound
                // how much is in flight
                if to_rtc.send(ToRtc::Files(m)).await.is_err() {
                    break;
                }
            }
            gproto::Msg::Layout(l) => {
                let msg =
                    serde_json::json!({"t": "guest_layout", "monitors": l.monitors}).to_string();
                let _ = to_rtc.send(ToRtc::Ctl(msg)).await;
            }
            gproto::Msg::Audio(a) => {
                ctx.guest_audio.store(true, Ordering::Relaxed);
                let _ = to_rtc.try_send(ToRtc::Audio(a.data));
            }
            // the duplicate Hello of the handshake (one sent when the tools
            // opened the port, one answering HostHello) is not a reopen,
            // but its capabilities are the newer ones (input devices made
            // ready in between)
            gproto::Msg::Hello(h) if linked_at.elapsed() < Duration::from_secs(2) => {
                let was = (
                    ctx.guest_can(|c| c.files),
                    ctx.guest_can(|c| c.print),
                    ctx.guest_can(|c| c.clipboard),
                );
                let now = (h.caps.files, h.caps.print, h.caps.clipboard);
                if let Ok(mut g) = ctx.guest_caps.lock() {
                    *g = Some(h.caps);
                }
                // the file folder or the printer appeared: tell the client
                if was != now {
                    let _ = to_rtc.send(ToRtc::Rehello).await;
                }
            }
            gproto::Msg::Hello(h) => {
                let was = (
                    ctx.guest_can(|c| c.files),
                    ctx.guest_can(|c| c.print),
                    ctx.guest_can(|c| c.clipboard),
                );
                let now = (h.caps.files, h.caps.print, h.caps.clipboard);
                if let Ok(mut g) = ctx.guest_caps.lock() {
                    *g = Some(h.caps);
                }
                if was != now {
                    let _ = to_rtc.send(ToRtc::Rehello).await;
                }
                let again: Vec<gproto::Msg> = ctx
                    .guest_started
                    .lock()
                    .map(|v| v.clone())
                    .unwrap_or_default();
                for m in again {
                    let _ = ctx.to_guest(m);
                }
            }
            gproto::Msg::Log(l) => tracing::debug!("console guest tools: {l}"),
            _ => {}
        }
    }
    // tools went away: back to the node's own capture
    ctx.guest_video.store(false, Ordering::Relaxed);
    if let Ok(mut s) = ctx.stats.lock() {
        s.video_source = "host".into();
    }
}

/// The VM's serial console for the `console` channel.
async fn serial_task(
    sock: PathBuf,
    mut input: mpsc::Receiver<Vec<u8>>,
    to_rtc: mpsc::Sender<ToRtc>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let s = match tokio::net::UnixStream::connect(&sock).await {
        Ok(s) => s,
        Err(e) => {
            let msg = serde_json::json!({"t": "error", "message": format!("serial console: {e} (another serial viewer may be open)")}).to_string();
            let _ = to_rtc.send(ToRtc::Ctl(msg)).await;
            return;
        }
    };
    let (mut rd, mut wr) = s.into_split();
    let w = tokio::spawn(async move {
        while let Some(b) = input.recv().await {
            if wr.write_all(&b).await.is_err() {
                break;
            }
        }
    });
    let mut buf = vec![0u8; 4096];
    loop {
        match rd.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if to_rtc
                    .send(ToRtc::Console(buf[..n].to_vec()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }
    }
    w.abort();
}

impl Ctx {
    fn profile(&self) -> &horcrux_common::console::ProfileSettings {
        self.req.settings.profile(self.req.profile)
    }
}

pub(super) async fn input_task(
    display: DbusDisplay,
    mut rx: mpsc::Receiver<InputEvent>,
    stats: Arc<Mutex<SessionStats>>,
) {
    // Last pointer position the client asked for: when the guest's current
    // pointer is relative (PS/2 before a tablet driver runs, firmware), an
    // absolute move becomes the difference to it. QEMU switches between
    // the two at run time, so every move tries absolute first.
    let mut last: Option<(u32, u32)> = None;
    let mut mode: Option<bool> = None;
    while let Some(ev) = rx.recv().await {
        let r = match ev {
            InputEvent::Key { code, down } => match keymap::qnum(&code) {
                Some(q) if down => display.input(GuestInput::KeyPress(q)).await,
                Some(q) => display.input(GuestInput::KeyRelease(q)).await,
                None => Ok(()),
            },
            InputEvent::Button { button, down } => match keymap::mouse_button(button) {
                Some(b) if down => display.input(GuestInput::ButtonPress(b)).await,
                Some(b) => display.input(GuestInput::ButtonRelease(b)).await,
                None => Ok(()),
            },
            InputEvent::Abs { x, y } => {
                let prev = last.replace((x, y));
                match display.input(GuestInput::Abs(x, y)).await {
                    Ok(()) => {
                        if mode != Some(true) {
                            mode = Some(true);
                            tracing::debug!("console pointer: absolute");
                        }
                        Ok(())
                    }
                    Err(e) => {
                        if mode != Some(false) {
                            mode = Some(false);
                            tracing::debug!("console pointer: relative ({e})");
                        }
                        match prev {
                            Some((px, py)) => {
                                display
                                    .input(GuestInput::Rel(
                                        x as i32 - px as i32,
                                        y as i32 - py as i32,
                                    ))
                                    .await
                            }
                            None => Ok(()),
                        }
                    }
                }
            }
            InputEvent::Rel { dx, dy } => display.input(GuestInput::Rel(dx, dy)).await,
            InputEvent::Wheel { dx, dy } => {
                let mut r = Ok(());
                for b in [
                    (dy < 0).then_some(keymap::WHEEL_UP),
                    (dy > 0).then_some(keymap::WHEEL_DOWN),
                    (dx < 0).then_some(keymap::WHEEL_LEFT),
                    (dx > 0).then_some(keymap::WHEEL_RIGHT),
                ]
                .into_iter()
                .flatten()
                {
                    r = display.input(GuestInput::ButtonPress(b)).await;
                    if r.is_ok() {
                        r = display.input(GuestInput::ButtonRelease(b)).await;
                    }
                }
                r
            }
        };
        if let Err(e) = r {
            tracing::debug!("console input: {e}");
        } else if let Ok(mut s) = stats.lock() {
            s.probe.mark_injected(Instant::now());
        }
    }
    drop(stats);
    // Dropping the display closes the D-Bus connections; QEMU unregisters
    // the listener.
    drop(display);
}

/// Guest framebuffer in the scanout's own pixel format, tightly packed.
struct Framebuffer {
    width: u32,
    height: u32,
    format: PixelFormat,
    pixels: Vec<u8>,
}

impl Framebuffer {
    fn scanout(width: u32, height: u32, stride: u32, format: PixelFormat, data: &[u8]) -> Self {
        let bpp = format.bytes_per_pixel();
        let row = width as usize * bpp;
        let mut pixels = vec![0u8; row * height as usize];
        for y in 0..height as usize {
            let src = y * stride as usize;
            if src + row <= data.len() {
                pixels[y * row..(y + 1) * row].copy_from_slice(&data[src..src + row]);
            }
        }
        Self {
            width,
            height,
            format,
            pixels,
        }
    }

    fn update(&mut self, x: i32, y: i32, w: i32, h: i32, stride: u32, data: &[u8]) {
        let bpp = self.format.bytes_per_pixel();
        let (x, y) = (x.max(0) as usize, y.max(0) as usize);
        let w = (w.max(0) as usize).min((self.width as usize).saturating_sub(x));
        let h = (h.max(0) as usize).min((self.height as usize).saturating_sub(y));
        let row = self.width as usize * bpp;
        for r in 0..h {
            let src = r * stride as usize;
            let dst = (y + r) * row + x * bpp;
            let n = w * bpp;
            if src + n <= data.len() && dst + n <= self.pixels.len() {
                self.pixels[dst..dst + n].copy_from_slice(&data[src..src + n]);
            }
        }
    }
}

#[derive(Serialize)]
struct CursorShape<'a> {
    t: &'a str,
    w: i32,
    h: i32,
    hx: i32,
    hy: i32,
    /// Little-endian ARGB32 (bytes B, G, R, A), base64.
    bgra: String,
}

/// The guest's display changed: note it on a running input probe; the first
/// change after the input is the picture that answers it.
fn mark_update(ctx: &Ctx, answer: &mut Option<super::probe::LatencyProbe>) {
    if let Ok(mut s) = ctx.stats.lock() {
        if s.probe.mark_update(Instant::now()) {
            *answer = s.probe.take();
        }
    }
}

async fn compositor(
    ctx: Arc<Ctx>,
    mut disp: mpsc::Receiver<DisplayEvent>,
    mut ctl: mpsc::Receiver<ToCompositor>,
    to_rtc: mpsc::Sender<ToRtc>,
    mut stop: watch::Receiver<bool>,
) {
    let settings = &ctx.req.settings;
    let profile = ctx.profile().clone();
    let mut fb: Option<Framebuffer> = None;
    let mut encoder: Option<Encoder> = None;
    let (enc_tx, mut enc_rx) = mpsc::channel::<EncodedFrame>(8);
    let mut submitted: VecDeque<(u64, Instant)> = VecDeque::new();
    let mut dirty = false;
    let mut last_sent = Instant::now() - Duration::from_secs(3600);
    // repeat of the picture after a burst (ProfileSettings::settle_frame)
    let mut settle_at: Option<Instant> = None;
    // frame-rate cap (average over `frame_burst` frames, see pace.rs)
    let mut pacer =
        super::pace::FramePacer::new(profile.max_fps, profile.frame_burst, Instant::now());
    // adaptation target (bitrate, output size, frame rate), when set
    let mut rate: Option<abr::Target> = None;
    let mut guest_source = false;
    // (kbit/s, output width, output height, fps) of the running encoder
    let mut running: Option<(u32, u32, u32, u32)> = None;
    let idle_gap = (profile.idle_refresh_fps > 0)
        .then(|| Duration::from_secs_f64(1.0 / profile.idle_refresh_fps as f64));
    // Wake often and send as soon as the guest drew something and the
    // frame-rate cap allows it, instead of waiting for the next frame slot
    // (up to one frame interval of extra latency).
    let mut tick = tokio::time::interval(pacer.gap().min(Duration::from_millis(4)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut codec: Option<(VideoCodec, encode::EncoderBackend)> = None;
    // QEMU audio voices (id -> format, encoder once data flows)
    let mut voices: HashMap<u64, (super::audio::PcmFormat, Option<super::audio::Encoder>)> =
        HashMap::new();
    let mut last_keyframe_restart = Instant::now() - Duration::from_secs(60);
    let mut size_refused = false;
    let mut cursor_bucket = super::frame_guard::Bucket::new(30.0, 60.0);
    // Input probe: the first display change after an input (`answer`) and
    // the submitted frame that carries it (`timed`).
    let mut answer: Option<super::probe::LatencyProbe> = None;
    let mut timed: Option<(u64, super::probe::FrameTiming)> = None;

    loop {
        tokio::select! {
            _ = stop.changed() => break,
            ev = disp.recv() => {
                let Some(ev) = ev else { break };
                match ev {
                    DisplayEvent::Scanout { width, height, stride, format, data } => {
                        if !super::frame_guard::scanout_ok(width, height) {
                            // a size nobody can use (or one that would eat the node's memory): keep the last good picture
                            if !size_refused {
                                size_refused = true;
                                tracing::warn!("console: guest picture size {width}x{height} refused");
                                let msg = serde_json::json!({"t": "guest-size", "ok": false, "width": width, "height": height}).to_string();
                                let _ = to_rtc.send(ToRtc::Ctl(msg)).await;
                            }
                            continue;
                        }
                        if size_refused {
                            size_refused = false;
                            let _ = to_rtc.send(ToRtc::Ctl(r#"{"t":"guest-size","ok":true}"#.into())).await;
                        }
                        let Some(pf) = PixelFormat::from_pixman(format) else {
                            tracing::warn!("console: unsupported pixel format {format:#x}");
                            continue;
                        };
                        let resized = fb.as_ref().map(|f| (f.width, f.height, f.format) != (width, height, pf)).unwrap_or(true);
                        fb = Some(Framebuffer::scanout(width, height, stride, pf, &data));
                        if resized {
                            encoder = None;
                            submitted.clear();
                            if let Ok(mut s) = ctx.stats.lock() {
                                s.guest_width = width;
                                s.guest_height = height;
                            }
                            let msg = serde_json::json!({"t": "layout", "width": width, "height": height}).to_string();
                            let _ = to_rtc.send(ToRtc::SourceChanged(msg)).await;
                        }
                        dirty = true;
                        mark_update(&ctx, &mut answer);
                    }
                    DisplayEvent::Update { x, y, width, height, stride, format, data } => {
                        if let Some(f) = fb.as_mut() {
                            if PixelFormat::from_pixman(format) == Some(f.format) {
                                f.update(x, y, width, height, stride, &data);
                                tracing::trace!(target: "hxc_frames", "update {x},{y} {width}x{height}");
                                dirty = true;
                                mark_update(&ctx, &mut answer);
                            }
                        }
                    }
                    DisplayEvent::Disable => {
                        let _ = to_rtc.send(ToRtc::Ctl(r#"{"t":"disabled"}"#.into())).await;
                    }
                    DisplayEvent::CursorDefine { width, height, hot_x, hot_y, data } => {
                        let in_domain = super::frame_guard::is_domain(&ctx.req.vm_id);
                        if !cursor_bucket.allow() {
                            // a flood of cursor images: the newest one is not worth more than the host's time
                        } else if !super::frame_guard::cursor_ok(width, height, hot_x, hot_y, data.len(), in_domain) {
                            // an image that is too big (it could paint over the host's frame) or malformed: the plain arrow
                            let _ = to_rtc.send(ToRtc::CursorShape(r#"{"t":"reset"}"#.into())).await;
                        } else {
                            let msg = CursorShape {
                                t: "shape", w: width, h: height, hx: hot_x, hy: hot_y,
                                bgra: base64::engine::general_purpose::STANDARD.encode(&data),
                            };
                            if let Ok(s) = serde_json::to_string(&msg) {
                                let _ = to_rtc.send(ToRtc::CursorShape(s)).await;
                            }
                        }
                    }
                    DisplayEvent::MouseSet { x, y, on } => {
                        let msg = serde_json::json!({"t": "pos", "x": x, "y": y, "on": on != 0}).to_string();
                        let _ = to_rtc.send(ToRtc::CursorPosition(msg)).await;
                    }
                    DisplayEvent::AudioInit { id, bits, is_signed, is_float, freq, channels } => {
                        let f = super::audio::PcmFormat { bits, is_signed, is_float, freq, channels };
                        voices.insert(id, (f, None));
                    }
                    DisplayEvent::AudioFini { id } => {
                        voices.remove(&id);
                    }
                    DisplayEvent::AudioEnabled { id, enabled } => {
                        if !enabled {
                            if let Some(v) = voices.get_mut(&id) { v.1 = None; }
                        }
                    }
                    DisplayEvent::AudioData { id, data } => {
                        if !settings.audio || ctx.guest_audio.load(Ordering::Relaxed) {
                            continue;
                        }
                        let Some((fmt, enc)) = voices.get_mut(&id) else { continue };
                        if enc.as_mut().map(|e| !e.alive()).unwrap_or(false) {
                            *enc = None;
                        }
                        if enc.is_none() {
                            let tx = to_rtc.clone();
                            let c2 = ctx.clone();
                            match super::audio::Encoder::spawn(
                                &settings.ffmpeg_path,
                                fmt,
                                settings.audio_bitrate_kbps,
                                settings.audio_frame_ms,
                                move |p| {
                                    if c2.guest_audio.load(Ordering::Relaxed) {
                                        return true;
                                    }
                                    !matches!(tx.try_send(ToRtc::Audio(p)), Err(mpsc::error::TrySendError::Closed(_)))
                                },
                            ) {
                                Ok(e) => *enc = Some(e),
                                Err(e) => {
                                    tracing::info!("console audio: {e}");
                                    voices.remove(&id);
                                    continue;
                                }
                            }
                        }
                        if let Some(e) = enc.as_ref() {
                            let _ = e.push(data);
                        }
                    }
                }
            }
            c = ctl.recv() => {
                match c {
                    Some(ToCompositor::KeyframeRequest) if ctx.guest_video.load(Ordering::Relaxed) => {
                        let _ = ctx.to_guest(gproto::Msg::Keyframe);
                    }
                    Some(ToCompositor::KeyframeRequest) => {
                        // The in-process encoder makes the next frame an IDR.
                        // FFmpeg's program can't be asked for one mid-stream;
                        // a fresh encoder starts with one. Rate-limited.
                        if encoder.as_mut().map(|e| e.request_keyframe()).unwrap_or(false) {
                            dirty = true;
                        } else if last_keyframe_restart.elapsed() > Duration::from_millis(500) {
                            last_keyframe_restart = Instant::now();
                            encoder = None;
                            submitted.clear();
                            dirty = true;
                        }
                    }
                    Some(ToCompositor::Rate) => {
                        // wake-up only: the target is read from the session stats below,
                        // so a full channel never loses one
                    }
                    None => break,
                }
            }
            out = enc_rx.recv() => {
                let Some(frame) = out else { continue };
                let mut at = Instant::now();
                while let Some((seq, t)) = submitted.front().copied() {
                    if seq <= frame.seq { submitted.pop_front(); }
                    if seq == frame.seq { at = t; break; }
                    if seq > frame.seq { break; }
                }
                // the probe's picture: this frame or a later one carries it
                let timing = match timed {
                    Some((seq, mut ft)) if seq <= frame.seq
                        && ft.submitted.elapsed() < super::probe::PROBE_WINDOW => {
                        timed = None;
                        ft.encoded = Some(Instant::now());
                        Some(ft)
                    }
                    Some((_, ft)) if ft.submitted.elapsed() >= super::probe::PROBE_WINDOW => {
                        timed = None;
                        None
                    }
                    _ => None,
                };
                if to_rtc.send(ToRtc::Frame(frame, at, timing)).await.is_err() { break; }
            }
            _ = tick.tick() => {
                if to_rtc.is_closed() { break; }
                if ctx.guest_video.load(Ordering::Relaxed) {
                    // the guest tools encode; the node's encoder rests
                    if encoder.is_some() {
                        encoder = None;
                        submitted.clear();
                    }
                    continue;
                }
                let Some(f) = fb.as_ref() else { continue };
                if profile.fixed_rate {
                    dirty = true;
                }
                let idle_due = idle_gap.map(|g| last_sent.elapsed() >= g).unwrap_or(false);
                let settle_due = settle_at.map(|t| Instant::now() >= t).unwrap_or(false);
                if !dirty && !idle_due && !settle_due { continue; }
                if !pacer.ready(Instant::now()) {
                    tracing::trace!(target: "hxc_frames", "held by the frame cap");
                    continue;
                }
                if encoder.as_mut().map(|e| !e.alive()).unwrap_or(false) {
                    encoder = None;
                }
                if encoder.is_none() {
                    // pick codec/backend once the transport knows the PT
                    let chosen = ctx.stats.lock().ok().and_then(|s| s.codec.zip(s.encoder));
                    let Some((c, b)) = chosen.or(codec) else { continue };
                    codec = Some((c, b));
                    let mut params = EncodeParams::new(c, b, f.width, f.height, f.format, &profile, settings);
                    if let Some(t) = rate {
                        params.bitrate_kbps = t.kbps.max(100);
                        params.max_bitrate_kbps = t.kbps.max(100);
                        // the in-process encoder opens at the profile's frame
                        // rate (the ceiling) and gets the target's below
                        if !(settings.x264_in_process && c == VideoCodec::H264 && b == encode::EncoderBackend::Software) {
                            params.fps = t.fps.max(1);
                        }
                        let (w, h) = encode::fit(f.width, f.height, t.width.max(2), t.height.max(2));
                        params.out_width = params.out_width.min(w);
                        params.out_height = params.out_height.min(h);
                    }
                    running = Some((params.bitrate_kbps, params.out_width, params.out_height, params.fps));
                    let mut encoded = [params.out_width, params.out_height, params.fps, params.bitrate_kbps];
                    match Encoder::spawn(settings, params, enc_tx.clone()) {
                        Ok(mut e) => {
                            if let Some(t) = rate {
                                // the in-process encoder opened at the ceiling:
                                // the target's slower rate is a frame budget
                                if t.fps.max(1) < e.params().fps && e.set_rate(t.kbps.max(100), t.fps.max(1)) {
                                    encoded[2] = t.fps.max(1);
                                }
                            }
                            if let Ok(mut s) = ctx.stats.lock() {
                                s.encoder_starts += 1;
                                s.encoded = Some(encoded);
                                s.encoder_impl = Some(e.kind().to_string());
                            }
                            encoder = Some(e)
                        }
                        Err(e) => {
                            tracing::warn!("console: encoder did not start: {e}");
                            let msg = serde_json::json!({"t": "error", "message": format!("encoder did not start: {e}")}).to_string();
                            let _ = to_rtc.send(ToRtc::Ctl(msg)).await;
                            break;
                        }
                    }
                }
                if let Some(e) = encoder.as_mut() {
                    if let Some(seq) = e.submit(f.pixels.clone()) {
                        let now = Instant::now();
                        tracing::trace!(target: "hxc_frames", "submit {seq} dirty={dirty} settle={settle_due}");
                        // After a change, the picture goes out once more one
                        // frame interval after the last changed frame (see
                        // ProfileSettings::settle_frame); a newer change moves
                        // it, the repeat itself never schedules another.
                        settle_at = if profile.settle_frame && !profile.fixed_rate && dirty {
                            Some(now + pacer.gap())
                        } else if settle_due {
                            None
                        } else {
                            settle_at
                        };
                        submitted.push_back((seq, now));
                        if submitted.len() > 120 { submitted.pop_front(); }
                        dirty = false;
                        last_sent = now;
                        pacer.sent(now);
                        if let Some(probe) = answer.take() {
                            timed = Some((seq, super::probe::FrameTiming { probe, submitted: now, encoded: None }));
                        }
                    }
                }
            }
        }
        // Apply the newest link-adaptation target (set by the transport).
        let want = ctx.stats.lock().ok().and_then(|s| s.target);
        let guest = ctx.guest_video.load(Ordering::Relaxed);
        let guest_started = guest && !guest_source;
        guest_source = guest;
        if let Some(t) = want.filter(|t| Some(*t) != rate || (guest_started && t.manual)) {
            pacer.set_fps(t.fps, Instant::now());
            let was_manual = rate.is_some_and(|r| r.manual);
            rate = Some(t);
            if guest {
                // the guest encoder restarts with the new rate
                let mut sv = start_video_for(&profile);
                sv.bitrate_kbps = t.kbps;
                sv.max_bitrate_kbps = t.kbps;
                if t.manual {
                    (sv.width, sv.height) =
                        encode::fit(t.width, t.height, settings.max_width, settings.max_height);
                }
                sv.fps = t.fps.max(1);
                sv.keyframe_interval_frames = sv.fps * profile.keyframe_interval_secs.max(1);
                let _ = ctx.to_guest(gproto::Msg::StartVideo(sv));
            } else if let (Some((kbps, ow, oh, fps)), Some(f)) = (running, fb.as_ref()) {
                let (w, h) = encode::fit(f.width, f.height, t.width.max(2), t.height.max(2));
                let (mw, mh) =
                    encode::fit(f.width, f.height, settings.max_width, settings.max_height);
                let size = (w.min(mw), h.min(mh)) != (ow, oh);
                // The in-process encoder takes a new bitrate and frame rate
                // between two frames (its frame rate is the ceiling it was
                // opened with; slower pacing gets a per-frame budget):
                // only a new size restarts it.
                let enc_fps = encoder.as_ref().map(|e| e.params().fps).unwrap_or(fps);
                let in_stream = !size
                    && t.fps.max(1) <= enc_fps
                    && encoder
                        .as_mut()
                        .map(|e| e.set_rate(t.kbps.max(100), t.fps.max(1)))
                        .unwrap_or(false);
                if in_stream {
                    running = Some((t.kbps.max(100), ow, oh, fps));
                    if let Ok(mut s) = ctx.stats.lock() {
                        s.rate_changes += 1;
                        s.encoded = Some([ow, oh, t.fps.max(1), t.kbps.max(100)]);
                    }
                // FFmpeg's program can't change rate or size in-stream and
                // a restart costs a keyframe: restart for a new size or
                // frame rate, or a bitrate change of -30% / +50%.
                } else if size
                    || ((t.manual || was_manual) && t.kbps != kbps)
                    || t.fps.max(1) != fps
                    || t.kbps * 10 < kbps * 7
                    || t.kbps * 10 > kbps * 15
                {
                    if size {
                        if let Ok(mut s) = ctx.stats.lock() {
                            s.size_changes += 1;
                        }
                    }
                    encoder = None;
                    submitted.clear();
                    dirty = true;
                }
            }
        }
    }
}

/// The `ctl` hello: what this session offers the client. Sent again when
/// the guest tools link up mid-session.
fn hello_msg(ctx: &Ctx, audio: bool, absolute: bool, microphone: bool) -> String {
    let (codec, backend, w, h) = ctx
        .stats
        .lock()
        .map(|s| (s.codec, s.encoder, s.guest_width, s.guest_height))
        .unwrap_or_default();
    serde_json::json!({
        "t": "hello", "v": 1,
        "session": ctx.req.session_id,
        "vm": ctx.req.vm_id,
        "profile": ctx.req.profile,
        "quality": true,
        "codec": codec, "encoder": backend,
        "width": w, "height": h,
        "input": ctx.req.allow_input,
        "absolute": absolute,
        // C2 (guest tools) adds clipboard/resize/audio.
        "clipboard": ctx.req.allow_clipboard && ctx.guest_can(|c| c.clipboard),
        // C5: file/drive transfer and the guest printer
        "usb": ctx.req.allow_usb,
        "files": ctx.req.allow_files && ctx.req.settings.files.enabled && ctx.guest_can(|c| c.files),
        "print": ctx.req.allow_files && ctx.req.settings.files.enabled && ctx.req.settings.files.print
            && ctx.guest_can(|c| c.print),
        // Host-side audio (QEMU D-Bus) serves guests without tools too.
        "audio": audio && (ctx.req.settings.audio || ctx.guest_can(|c| c.audio)),
        "microphone": microphone,
        "gamepad": ctx.req.allow_input && ctx.guest_can(|c| c.gamepad),
        "resize": ctx.req.allow_input && ctx.guest_can(|c| c.resize),
        "relative": ctx.guest_can(|c| c.relative_mouse),
        "guest_tools": ctx.has_guest(),
        "console": ctx.req.serial_socket.is_some(),
        // phones and tablets: touch, key bar, zoom, gamepad, data saver
        "mobile": ctx.req.settings.mobile,
        // the session is recorded: every client shows it (C5)
        "recording": ctx.req.record,
    })
    .to_string()
}

/// Frame-rate cap from the profile, the client's display refresh and the
/// client's own limit (data saver), whichever is lowest.
fn fps_cap(profile_max: u32, display_hz: Option<u32>, client_fps: Option<u32>) -> u32 {
    [Some(profile_max), display_hz, client_fps]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(profile_max)
        .max(1)
}

/// `ctl` `{"t":"limits","max_kbps":K,"max_fps":F}`: the client's caps
/// (kbit/s clamped to 100..=100000, fps to 1..=500); 0 or absent = none.
fn parse_limits(v: &serde_json::Value) -> (Option<u32>, Option<u32>) {
    let get = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_u64())
            .filter(|x| *x > 0)
            .map(|x| x.min(u32::MAX as u64) as u32)
    };
    (
        get("max_kbps").map(|k| k.clamp(100, 100_000)),
        get("max_fps").map(|f| f.clamp(1, 500)),
    )
}

/// Validate a complete quality selection. Ignore an invalid manual
/// message so a malformed packet cannot clear the current selection.
fn parse_quality(v: &serde_json::Value) -> Option<Option<abr::ManualQuality>> {
    match v.get("mode")?.as_str()? {
        "auto" => Some(None),
        "manual" => {
            let setting = |key, min, max| v.get(key)?.as_u64().map(|n| n.clamp(min, max) as u32);
            Some(Some(abr::ManualQuality {
                kbps: setting("kbps", 100, 100_000)?,
                fps: setting("fps", 1, 500)?,
                scale_pct: setting("scale_pct", 25, 100)?,
            }))
        }
        _ => None,
    }
}

/// Re-plan with the last link estimate after a cap changed (path, display
/// rate): estimates only arrive when the link changes.
fn replan(
    abr: &mut Abr,
    ctx: &Ctx,
    to_comp: &mpsc::Sender<ToCompositor>,
    pending_ctl: &mut Vec<String>,
    link_msg: &dyn Fn(&SessionStats) -> String,
    fallback_kbps: Option<u32>,
) {
    if abr.last_estimate_kbps == 0 && fallback_kbps.is_none() {
        return;
    }
    if let Ok(mut s) = ctx.stats.lock() {
        abr.set_source(s.guest_width, s.guest_height);
        let target = if abr.last_estimate_kbps > 0 {
            abr.on_estimate(abr.last_estimate_kbps, Instant::now())
        } else {
            fallback_kbps
                .filter(|_| s.guest_width > 0)
                .map(|k| abr::plan(&abr.cfg, k))
        };
        if let Some(t) = target.filter(|t| s.target != Some(*t)) {
            s.target = Some(t);
            let _ = to_comp.try_send(ToCompositor::Rate);
            pending_ctl.push(link_msg(&s));
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn transport(
    ctx: Arc<Ctx>,
    mut rtc: Rtc,
    sockets: Vec<Arc<UdpSocket>>,
    mut from_tasks: mpsc::Receiver<ToRtc>,
    to_comp: mpsc::Sender<ToCompositor>,
    input: mpsc::Sender<InputEvent>,
    mut stop: watch::Receiver<bool>,
    absolute: bool,
    to_rtc_self: mpsc::Sender<ToRtc>,
    mut fec: Option<FecTx>,
) -> String {
    let (net_tx, mut net_rx) = mpsc::channel::<(Vec<u8>, SocketAddr, SocketAddr)>(256);
    let mut readers = Vec::new();
    for s in &sockets {
        let s = s.clone();
        let tx = net_tx.clone();
        readers.push(tokio::spawn(async move {
            let local = match s.local_addr() {
                Ok(a) => a,
                Err(_) => return,
            };
            let mut buf = vec![0u8; 2048];
            while let Ok((n, src)) = s.recv_from(&mut buf).await {
                if tx.send((buf[..n].to_vec(), src, local)).await.is_err() {
                    break;
                }
            }
        }));
    }
    let by_addr: HashMap<SocketAddr, Arc<UdpSocket>> = sockets
        .iter()
        .filter_map(|s| s.local_addr().ok().map(|a| (a, s.clone())))
        .collect();
    let settings = &ctx.req.settings;
    let idle_timeout = Duration::from_secs(settings.session_idle_timeout_secs as u64);
    let mut last_rx = Instant::now();
    let mut video: Option<(Mid, Pt, VideoCodec)> = None;
    let mut audio: Option<(Mid, Pt)> = None;
    let mut mic_channel = None;
    let mut microphone = None::<super::microphone::Source>;
    // session recording (C5): started with the first picture
    let mut rec: Option<super::record::Recorder> = None;
    let mut rec_failed = false;
    let mut pending_out: VecDeque<(&'static str, Vec<u8>, bool)> = VecDeque::new();
    let mut usb: Option<(ChannelId, super::usb::Bridge)> = None;
    let mut serial_tx: Option<mpsc::Sender<Vec<u8>>> = None;
    let allow_clipboard = ctx.req.allow_clipboard;
    let mut clip_in_bucket = super::frame_guard::Bucket::new(5.0, 10.0);
    let mut files = super::files::Relay::new(
        ctx.req.allow_files && settings.files.enabled,
        settings.files.max_file_mib,
    );
    files.gate_for(&ctx.req.vm_id);
    let mut channels: HashMap<String, ChannelId> = HashMap::new();
    let mut labels: HashMap<ChannelId, String> = HashMap::new();
    let mut pending_ctl: Vec<String> = Vec::new();
    let mut cursor_shape: Option<String> = None;
    let mut cursor_position: Option<String> = None;
    let start = Instant::now();
    let low_latency = ctx.profile().low_latency_playout;
    // keyboard/pointer: guest tools devices or QEMU (input_route.rs)
    let mut router = InputRouter::default();
    let mut enc_lat: VecDeque<f64> = VecDeque::new();
    let mut stats_tick = tokio::time::interval(Duration::from_secs(2));
    let grant_every = Duration::from_secs(settings.cluster.grant_renew_secs.max(5) as u64);
    // A VM run by this node has a pidfile; when its QEMU is gone (stopped,
    // crashed, migrated away: the QMP socket file can stay behind) the
    // session ends, so the client resumes wherever the VM runs now.
    let watch_pid = std::path::Path::new(&crate::vm::qemu::pidfile(&ctx.req.vm_id)).exists();
    let mut grant_at = Instant::now() + grant_every;
    let allow_input = ctx.req.allow_input;
    let mut denied_reported = false;
    let wan = &settings.wan;
    let tprofile = ctx.profile().clone();
    let mut abr = Abr::new(AbrConfig::new(
        wan,
        tprofile.max_bitrate_kbps,
        tprofile.max_fps,
        ctx.req.profile == ConsoleProfile::Gaming,
    ));
    let mut path: Option<&'static str> = None;
    // frame-rate caps from the client: its display refresh and its own
    // limit (data saver)
    let mut display_hz: Option<u32> = None;
    let mut client_fps: Option<u32> = None;
    let mut client_selected_quality = false;
    let link_msg = |stats: &SessionStats| {
        serde_json::json!({"t": "link", "path": stats.path, "estimate_kbps": stats.link_estimate_kbps,
            "usable_kbps": stats.link_estimate_kbps.map(|e| abr::usable_kbps(e, wan.headroom_pct)),
            "target": stats.target, "uplink_kbps": wan.uplink_kbps, "rtt_ms": stats.rtt_ms,
            "sent_kbps": stats.sent_kbps, "app_limited": stats.app_limited,
            "loss_pct": stats.loss_pct, "adaptive": wan.adaptive && !stats.target.is_some_and(|t| t.manual)})
        .to_string()
    };

    let mut inline_timeouts = 0u32;
    let mut sent_mark: (Instant, u64) = (Instant::now(), 0);
    let reason = loop {
        // Drain str0m's output until it asks for a timeout.
        let timeout = loop {
            match rtc.poll_output() {
                Ok(Output::Timeout(t)) => break t,
                Ok(Output::Transmit(t)) => {
                    let sock = by_addr.get(&t.source).or_else(|| sockets.first());
                    if let Some(s) = sock {
                        let _ = s.try_send_to(&t.contents, t.destination);
                    }
                }
                Ok(Output::Event(e)) => match e {
                    Event::Connected => {
                        if let Ok(mut s) = ctx.stats.lock() {
                            s.connected = true;
                        }
                        if wan.adaptive {
                            rtc.bwe().set_bitrate(
                                Bitrate::kbps(wan.min_kbps as u64),
                                Bitrate::kbps(tprofile.max_bitrate_kbps as u64),
                            );
                        }
                    }
                    Event::EgressBitrateEstimate(BweKind::Twcc { estimate, .. }) => {
                        let kbps = (estimate.as_u64() / 1000).min(u32::MAX as u64) as u32;
                        if let Ok(mut s) = ctx.stats.lock() {
                            s.link_estimate_kbps = Some(kbps);
                            abr.set_source(s.guest_width, s.guest_height);
                            if let Some(t) = abr.on_estimate(kbps, Instant::now()) {
                                s.target = Some(t);
                                let _ = to_comp.try_send(ToCompositor::Rate);
                                pending_ctl.push(link_msg(&s));
                            }
                        }
                    }
                    // the repair stream shares the MID: its stats (no NACKs,
                    // no loss) must not overwrite the media stream's
                    Event::MediaEgressStats(m)
                        if video.map(|v| v.0 == m.mid).unwrap_or(false)
                            && m.rid.as_deref() != Some(super::fec::REPAIR_RID) =>
                    {
                        if let Ok(mut s) = ctx.stats.lock() {
                            s.rtt_ms = m.rtt.map(|d| d.as_secs_f64() * 1000.0).or(s.rtt_ms);
                            s.loss_pct = m.loss.map(|l| l as f64 * 100.0).or(s.loss_pct);
                            s.nacks = m.nacks;
                        }
                    }
                    Event::RawPacket(p) => {
                        if let (Some(f), str0m::rtp::RawPacket::RtpTx(_, buf)) = (fec.as_mut(), *p)
                        {
                            let (rtt, was) = ctx
                                .stats
                                .lock()
                                .map(|s| (s.rtt_ms, s.fec_active))
                                .unwrap_or((None, false));
                            let on = super::fec::active(wan.fec, rtt, wan.fec_min_rtt_ms);
                            if on != was {
                                if let Ok(mut s) = ctx.stats.lock() {
                                    s.fec_active = on;
                                }
                            }
                            if !on {
                                f.protector.reset();
                                continue;
                            }
                            let repairs = f.protector.push(&buf);
                            let n = repairs.len() as u64;
                            if let Some(st) = rtc.direct_api().stream_tx(&f.ssrc) {
                                for (ts, payload) in repairs {
                                    st.write_rtp(str0m::rtp::RtpWrite::new(
                                        f.pt,
                                        f.seq.into(),
                                        ts,
                                        Instant::now(),
                                        payload,
                                    ));
                                    f.seq += 1;
                                }
                            }
                            if n > 0 {
                                if let Ok(mut s) = ctx.stats.lock() {
                                    s.fec_packets += n;
                                }
                            }
                        }
                    }
                    Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                        rtc.disconnect();
                    }
                    Event::MediaAdded(m) if m.kind == MediaKind::Video && video.is_none() => {
                        let caps = &ctx.req.encoder_caps;
                        if let Some((pt, codec)) =
                            choose_pt(&mut rtc, m.mid, &settings.codecs, caps)
                        {
                            let backend = match codec {
                                VideoCodec::H264 => caps
                                    .h264_backend(settings.encoder)
                                    .unwrap_or(encode::EncoderBackend::Software),
                                VideoCodec::Vp8 => encode::EncoderBackend::Software,
                            };
                            video = Some((m.mid, pt, codec));
                            if let Ok(mut s) = ctx.stats.lock() {
                                s.codec = Some(codec);
                                s.encoder = Some(backend);
                            }
                            // guest tools encode H.264 in the guest
                            if codec == VideoCodec::H264
                                && ctx.profile().guest_capture
                                && ctx.guest_can(|c| {
                                    c.codecs.iter().any(|x| x == "h264") && !c.capture.is_empty()
                                })
                            {
                                let sv = start_video_for(ctx.profile());
                                let _ = ctx.start_in_guest(gproto::Msg::StartVideo(sv));
                            }
                        }
                    }
                    Event::MediaAdded(m) if m.kind == MediaKind::Audio && audio.is_none() => {
                        let opus = rtc.writer(m.mid).and_then(|w| {
                            w.payload_params()
                                .find(|p| p.spec().codec == Codec::Opus)
                                .map(|p| p.pt())
                        });
                        if let Some(pt) = opus {
                            audio = Some((m.mid, pt));
                            if settings.audio && ctx.guest_can(|c| c.audio) {
                                let _ = ctx.start_in_guest(gproto::Msg::StartAudio(
                                    start_audio_for(settings),
                                ));
                            }
                        }
                    }
                    Event::KeyframeRequest(_) => {
                        let _ = to_comp.try_send(ToCompositor::KeyframeRequest);
                    }
                    Event::ChannelOpen(id, label) => {
                        if label == "usb" {
                            let reliable = rtc
                                .channel(id)
                                .and_then(|ch| {
                                    ch.config().map(|cfg| {
                                        cfg.ordered && cfg.reliability == Reliability::Reliable
                                    })
                                })
                                .unwrap_or(false);
                            let refusal = if !ctx.req.allow_usb {
                                Some("USB redirection requires VM.Console.Input and VM.Console.USB")
                            } else if !reliable {
                                Some("USB redirection requires an ordered, reliable channel")
                            } else if usb.is_some() {
                                Some("Wait for the current USB device to disconnect")
                            } else {
                                None
                            };
                            if let Some(message) = refusal {
                                pending_ctl.push(
                                    serde_json::json!({"t":"usb-error","message":message})
                                        .to_string(),
                                );
                                rtc.direct_api().close_data_channel(id);
                            } else {
                                usb = Some((
                                    id,
                                    super::usb::Bridge::start(ctx.req.qmp_socket.clone()),
                                ));
                            }
                            continue;
                        }
                        channels.insert(label.clone(), id);
                        labels.insert(id, label.clone());
                        if label == "ctl" {
                            let hello =
                                hello_msg(&ctx, audio.is_some(), absolute, microphone.is_some());
                            pending_ctl.insert(0, hello);
                        }
                        if label == "audio_in"
                            && mic_channel.is_none()
                            && ctx.req.allow_input
                            && ctx.req.allow_mic
                            && settings.audio
                        {
                            mic_channel = Some(id);
                            let tx = to_rtc_self.clone();
                            let socket = ctx.req.qmp_socket.clone();
                            let session = ctx.req.session_id.clone();
                            tokio::spawn(async move {
                                let source = super::qemu_dbus::microphone(&socket, session).await;
                                let _ = tx.send(ToRtc::MicrophoneReady(id, source)).await;
                            });
                        }
                        if label == "console" && serial_tx.is_none() {
                            if let Some(sock) = ctx.req.serial_socket.clone() {
                                let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
                                serial_tx = Some(tx);
                                tokio::spawn(serial_task(sock, rx, to_rtc_self.clone()));
                            }
                        }
                        // A new viewer needs a keyframe.
                        let _ = to_comp.try_send(ToCompositor::KeyframeRequest);
                    }
                    Event::ChannelClose(id) => {
                        if let Some((_, bridge)) = usb.as_mut().filter(|(ch, _)| *ch == id) {
                            bridge.stop();
                        }
                        if mic_channel == Some(id) {
                            mic_channel = None;
                            microphone = None;
                            pending_ctl.push(hello_msg(&ctx, audio.is_some(), absolute, false));
                        }
                    }
                    Event::ChannelData(d) => {
                        if let Some((id, bridge)) = usb.as_mut().filter(|(id, _)| *id == d.id) {
                            if !bridge.stopping() && !bridge.receive(d.binary, &d.data) {
                                rtc.direct_api().close_data_channel(*id);
                                bridge.stop();
                                pending_ctl.push(r#"{"t":"usb-error","message":"USB channel received invalid data or became congested"}"#.into());
                            }
                            continue;
                        }
                        if mic_channel == Some(d.id) {
                            if d.binary && microphone.as_ref().is_some_and(|m| m.push(&d.data)) {
                                if let Ok(mut s) = ctx.stats.lock() {
                                    s.microphone_packets += 1;
                                }
                            }
                            continue;
                        }
                        let label = labels.get(&d.id).map(String::as_str).unwrap_or("");
                        if label == "files" {
                            let acts = files.from_client(&d.data, d.binary);
                            file_actions(&ctx, &files, acts, &mut pending_out, &to_rtc_self);
                            continue;
                        }
                        let ev = match label {
                            "keys" => std::str::from_utf8(&d.data).ok().and_then(parse_keys),
                            "input" => parse_motion(&d.data),
                            "clip" => {
                                let text = serde_json::from_slice::<serde_json::Value>(&d.data)
                                    .ok()
                                    .and_then(|v| {
                                        v.get("text").and_then(|t| t.as_str()).map(str::to_string)
                                    });
                                match text {
                                    Some(t)
                                        if allow_clipboard
                                            && t.len() <= settings.clipboard_max_bytes as usize =>
                                    {
                                        let n = t.chars().count();
                                        let preview = super::frame_guard::clean_preview(&t);
                                        let g = if clip_in_bucket.allow() {
                                            super::frame_guard::check(
                                                &ctx.req.vm_id,
                                                super::frame_guard::Dir::In,
                                                super::frame_guard::Kind::Clipboard,
                                                format!("text, {n} characters"),
                                                &t,
                                                t.len(),
                                            )
                                        } else {
                                            super::frame_guard::Gated::Blocked
                                        };
                                        let msg = gproto::Msg::Clipboard(gproto::Clipboard {
                                            mime: "text/plain".into(),
                                            text: t,
                                        });
                                        match g {
                                            super::frame_guard::Gated::Open => {
                                                if ctx.to_guest(msg) {
                                                    if let Ok(mut s) = ctx.stats.lock() {
                                                        s.clipboard_in += 1;
                                                    }
                                                }
                                            }
                                            super::frame_guard::Gated::Blocked => {
                                                pending_ctl.push(r#"{"t":"denied","what":"clipboard","why":"policy"}"#.into());
                                            }
                                            super::frame_guard::Gated::Wait(id, rx) => {
                                                pending_ctl.push(serde_json::json!({"t":"ask","id":id,"dir":"in","kind":"clipboard","summary":format!("text, {n} characters"),"preview":preview}).to_string());
                                                let ctx2 = ctx.clone();
                                                tokio::spawn(async move {
                                                    if let Ok(Ok(true)) = tokio::time::timeout(
                                                        Duration::from_secs(125),
                                                        rx,
                                                    )
                                                    .await
                                                    {
                                                        if ctx2.to_guest(msg) {
                                                            if let Ok(mut s) = ctx2.stats.lock() {
                                                                s.clipboard_in += 1;
                                                            }
                                                        }
                                                    }
                                                });
                                            }
                                        }
                                    }
                                    Some(_) if !allow_clipboard => {
                                        pending_ctl.push(r#"{"t":"denied","what":"clipboard","privilege":"VM.Console.Clipboard"}"#.into());
                                    }
                                    _ => {}
                                }
                                None
                            }
                            "pad" => {
                                if let Some(g) = parse_pad(&d.data) {
                                    if let Ok(mut s) = ctx.stats.lock() {
                                        s.gamepad_rx += 1;
                                    }
                                    if allow_input {
                                        if ctx
                                            .to_guest(gproto::Msg::Input(gproto::Input::Gamepad(g)))
                                        {
                                            if let Ok(mut s) = ctx.stats.lock() {
                                                s.gamepad_in += 1;
                                            }
                                        }
                                    } else if let Ok(mut s) = ctx.stats.lock() {
                                        s.input_denied += 1;
                                    }
                                }
                                None
                            }
                            "console" => {
                                if allow_input {
                                    if let Some(tx) = &serial_tx {
                                        let _ = tx.try_send(d.data.to_vec());
                                    }
                                } else if let Ok(mut s) = ctx.stats.lock() {
                                    s.input_denied += 1;
                                }
                                None
                            }
                            "ctl" => {
                                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&d.data)
                                {
                                    match v.get("t").and_then(|t| t.as_str()) {
                                        // the page is going away: end now instead of
                                        // waiting for ICE consent to time out (which also
                                        // holds the session's relay allocations)
                                        Some("bye") => rtc.disconnect(),
                                        Some("ping") => {
                                            let pong =
                                                serde_json::json!({"t": "pong", "id": v.get("id")});
                                            pending_ctl.push(pong.to_string());
                                        }
                                        Some("report") => {
                                            if let Ok(mut s) = ctx.stats.lock() {
                                                s.client_rtt_ms = v
                                                    .get("rtt_ms")
                                                    .and_then(|x| x.as_f64())
                                                    .or(s.client_rtt_ms);
                                                s.client_input_to_frame_ms = v
                                                    .get("input_to_frame_ms")
                                                    .and_then(|x| x.as_f64())
                                                    .or(s.client_input_to_frame_ms);
                                            }
                                        }
                                        Some("keyframe") => {
                                            let _ = to_comp.try_send(ToCompositor::KeyframeRequest);
                                        }
                                        Some("display") => {
                                            // pace frames to the client's display
                                            if let Some(hz) =
                                                v.get("refresh_hz").and_then(|x| x.as_u64())
                                            {
                                                let hz = (hz as u32).clamp(1, 500);
                                                if let Ok(mut s) = ctx.stats.lock() {
                                                    s.client_refresh_hz = Some(hz);
                                                }
                                                display_hz = Some(hz);
                                                abr.set_max_fps(fps_cap(
                                                    tprofile.max_fps,
                                                    display_hz,
                                                    client_fps,
                                                ));
                                                replan(
                                                    &mut abr,
                                                    &ctx,
                                                    &to_comp,
                                                    &mut pending_ctl,
                                                    &link_msg,
                                                    client_selected_quality
                                                        .then_some(tprofile.bitrate_kbps),
                                                );
                                            }
                                        }
                                        Some("limits") => {
                                            // the client's own caps (mobile data
                                            // saver); 0 or absent = no cap
                                            let (kbps, fps) = parse_limits(&v);
                                            client_fps = fps;
                                            if let Ok(mut s) = ctx.stats.lock() {
                                                s.client_max_kbps = kbps;
                                                s.client_max_fps = fps;
                                            }
                                            abr.set_client_cap(kbps);
                                            abr.set_max_fps(fps_cap(
                                                tprofile.max_fps,
                                                display_hz,
                                                client_fps,
                                            ));
                                            replan(
                                                &mut abr,
                                                &ctx,
                                                &to_comp,
                                                &mut pending_ctl,
                                                &link_msg,
                                                (!wan.adaptive || client_selected_quality)
                                                    .then_some(tprofile.bitrate_kbps),
                                            );
                                        }
                                        Some("quality") => {
                                            if let Some(manual) = parse_quality(&v) {
                                                client_selected_quality = true;
                                                abr.set_manual(manual);
                                                replan(
                                                    &mut abr,
                                                    &ctx,
                                                    &to_comp,
                                                    &mut pending_ctl,
                                                    &link_msg,
                                                    Some(tprofile.bitrate_kbps),
                                                );
                                            }
                                        }
                                        Some("resize") if allow_input => {
                                            if let Some(l) = parse_resize(
                                                &v,
                                                settings.max_width,
                                                settings.max_height,
                                            ) {
                                                if !ctx.to_guest(gproto::Msg::SetLayout(l)) {
                                                    pending_ctl.push(r#"{"t":"resize_unavailable","reason":"no Horcrux guest tools in this VM"}"#.into());
                                                }
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                None
                            }
                            _ => None,
                        };
                        if let Some(ev) = ev {
                            if allow_input {
                                let starts_probe = matches!(
                                    ev,
                                    InputEvent::Key { down: true, .. }
                                        | InputEvent::Button { down: true, .. }
                                        | InputEvent::Abs { .. }
                                        | InputEvent::Rel { .. }
                                        | InputEvent::Wheel { .. }
                                );
                                if let Ok(mut s) = ctx.stats.lock() {
                                    match ev {
                                        InputEvent::Key { .. } | InputEvent::Button { .. } => {
                                            s.keys_in += 1
                                        }
                                        _ => s.pointer_in += 1,
                                    }
                                    if starts_probe {
                                        tracing::trace!(target: "hxc_frames", "input");
                                        s.probe.mark_input(Instant::now());
                                    }
                                }
                                // raw relative motion through the guest tools
                                // (no pointer acceleration in Linux uinput)
                                let via_guest = matches!(ev, InputEvent::Rel { .. })
                                    && ctx.guest_can(|c| c.relative_mouse);
                                if let (true, InputEvent::Rel { dx, dy }) = (via_guest, &ev) {
                                    if ctx.to_guest(gproto::Msg::Input(gproto::Input::Rel {
                                        dx: *dx,
                                        dy: *dy,
                                    })) {
                                        if let Ok(mut s) = ctx.stats.lock() {
                                            s.probe.mark_injected(Instant::now());
                                        }
                                    }
                                } else {
                                    let caps = settings
                                        .input_via_guest_tools
                                        .then(|| ctx.guest_caps.lock().ok().and_then(|g| g.clone()))
                                        .flatten();
                                    let mut is_key = false;
                                    match router.route(ev, caps.as_ref(), |i| {
                                        is_key = matches!(
                                            i,
                                            gproto::Input::Key { .. }
                                                | gproto::Input::Button { .. }
                                        );
                                        ctx.to_guest(gproto::Msg::Input(i))
                                    }) {
                                        Routed::Tools => {
                                            if let Ok(mut s) = ctx.stats.lock() {
                                                if is_key {
                                                    s.keys_via_tools += 1
                                                } else {
                                                    s.pointer_via_tools += 1
                                                }
                                                s.probe.mark_injected(Instant::now());
                                            }
                                        }
                                        Routed::Qemu(ev) => {
                                            let _ = input.try_send(ev);
                                        }
                                    }
                                }
                            } else {
                                if let Ok(mut s) = ctx.stats.lock() {
                                    s.input_denied += 1;
                                }
                                if !denied_reported {
                                    denied_reported = true;
                                    pending_ctl.push(r#"{"t":"denied","what":"input","privilege":"VM.Console.Input"}"#.into());
                                }
                            }
                        }
                    }
                    _ => {}
                },
                Err(e) => {
                    tracing::debug!("console rtc: {e}");
                    rtc.disconnect();
                    break Instant::now();
                }
            }
        };
        if !rtc.is_alive() {
            break "connection closed".to_string();
        }
        // Queued data-channel messages (one mutation per drain).
        if !pending_ctl.is_empty() {
            if let Some(id) = channels.get("ctl").copied() {
                let msg = pending_ctl.remove(0);
                if let Some(mut ch) = rtc.channel(id) {
                    let _ = ch.write(false, msg.as_bytes());
                }
                continue;
            }
        }
        if let Some((label, data, binary)) = pending_out.pop_front() {
            if let Some(id) = channels.get(label).copied() {
                if let Some(mut ch) = rtc.channel(id) {
                    // a full SCTP buffer takes nothing (Ok(false)): the
                    // message waits for the next turn instead of being lost
                    // (a file download would get a hole)
                    if matches!(ch.write(binary, &data), Ok(false)) {
                        pending_out.push_front((label, data, binary));
                    } else {
                        continue;
                    }
                }
            }
        }
        if let Some((id, bridge)) = &mut usb {
            if let Some(data) = bridge.pending.take() {
                match rtc.channel(*id).map(|mut c| c.write(true, &data)) {
                    Some(Ok(true)) => continue,
                    Some(Ok(false)) => bridge.pending = Some(data),
                    _ => bridge.stop(),
                }
            }
        }
        if let Some(mut ch) = channels.get("cursor").and_then(|id| rtc.channel(*id)) {
            let mut written = false;
            for pending in [&mut cursor_shape, &mut cursor_position] {
                if let Some(msg) = pending.take() {
                    match ch.write(false, msg.as_bytes()) {
                        Ok(true) => written = true,
                        Ok(false) => {
                            *pending = Some(msg);
                            break;
                        }
                        Err(e) => tracing::debug!("console cursor channel: {e}"),
                    }
                }
            }
            if written {
                continue;
            }
        }
        if last_rx.elapsed() > idle_timeout {
            break "client went silent (session_idle_timeout_secs)".to_string();
        }
        // str0m's pacer (on whenever link adaptation runs) asks for a timeout
        // 1 us after the last one for every packet it releases. Going through
        // tokio's timer for those costs a full timer tick (~1 ms) per packet,
        // so a 15-packet frame left the node ~15 ms late (adaptive LAN median
        // 76 ms vs 57 ms fixed-rate, where str0m's null pacer drains a frame
        // in one go). Timeouts that are already due are handled inline; the
        // bound only keeps the other select branches served during a burst
        // (an anti-starvation limit, not a tunable).
        const MAX_INLINE_TIMEOUTS: u32 = 256;
        let now = Instant::now();
        if timeout <= now && inline_timeouts < MAX_INLINE_TIMEOUTS {
            inline_timeouts += 1;
            let _ = rtc.handle_input(Input::Timeout(now));
            continue;
        }
        inline_timeouts = 0;
        let wait = timeout
            .saturating_duration_since(now)
            .min(Duration::from_millis(250));
        let (usb_finished, usb_data) = match usb.as_mut() {
            Some((_, bridge)) => {
                let ready = !bridge.stopping()
                    && bridge.pending.is_none()
                    && (!bridge.from_vm.is_closed() || !bridge.from_vm.is_empty());
                (
                    Some(&mut bridge.finished),
                    ready.then_some(&mut bridge.from_vm),
                )
            }
            None => (None, None),
        };
        tokio::select! {
            _ = stop.changed() => break "stopped".to_string(),
            result = async {
                match usb_finished {
                    Some(done) => done.await,
                    None => std::future::pending().await,
                }
            } => {
                let stopping = usb.as_ref().is_some_and(|(_, bridge)| bridge.stopping());
                if let Some((id, _)) = usb.take() {
                    rtc.direct_api().close_data_channel(id);
                }
                if let (false, Ok(Err(message))) = (stopping, result) {
                    tracing::debug!(%message, "console USB redirection ended");
                    pending_ctl.push(serde_json::json!({"t":"usb-error","message":
                        "USB redirection failed. Check that the VM has a USB controller and QEMU supports usbredir."}).to_string());
                }
            }
            data = async {
                match usb_data {
                    Some(rx) => rx.recv().await,
                    _ => std::future::pending().await,
                }
            } => {
                if let Some((_, bridge)) = &mut usb {
                    bridge.pending = data;
                }
            }
            _ = tokio::time::sleep(wait) => {
                let _ = rtc.handle_input(Input::Timeout(Instant::now()));
            }
            pkt = net_rx.recv() => {
                let Some((data, source, destination)) = pkt else { break "sockets closed".into() };
                last_rx = Instant::now();
                let p = if ctx.relay_addrs.contains(&source) { "relay" } else { "direct" };
                if path != Some(p) {
                    path = Some(p);
                    abr.set_uplink((p == "relay" && wan.uplink_kbps > 0).then_some(wan.uplink_kbps));
                    if let Ok(mut s) = ctx.stats.lock() {
                        s.path = Some(p.to_string());
                        pending_ctl.push(link_msg(&s));
                    }
                    replan(&mut abr, &ctx, &to_comp, &mut pending_ctl, &link_msg,
                        client_selected_quality.then_some(tprofile.bitrate_kbps));
                }
                if let Ok(contents) = data.as_slice().try_into() {
                    let input = Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination, contents });
                    if rtc.accepts(&input) {
                        if let Err(e) = rtc.handle_input(input) {
                            tracing::debug!("console rtc input: {e}");
                        }
                    }
                }
            }
            _ = stats_tick.tick() => {
                if !ctx.req.qmp_socket.exists()
                    || (watch_pid && !crate::vm::qemu::QemuManager::process_running(&ctx.req.vm_id))
                {
                    break "the VM stopped".to_string();
                }
                if let Ok(mut s) = ctx.stats.lock() {
                    let dt = sent_mark.0.elapsed().as_secs_f64();
                    if dt >= 1.0 {
                        let kbps = (s.bytes_sent.saturating_sub(sent_mark.1) as f64 * 8.0 / dt / 1000.0) as u32;
                        sent_mark = (Instant::now(), s.bytes_sent);
                        let limited = abr::is_app_limited(kbps, s.target.map(|t| t.kbps));
                        let flipped = s.app_limited != limited;
                        s.sent_kbps = Some(kbps);
                        s.app_limited = limited;
                        if flipped {
                            pending_ctl.push(link_msg(&s));
                        }
                    }
                    let msg = serde_json::json!({"t": "stats", "frames": s.frames_sent, "bytes": s.bytes_sent,
                        "sent_kbps": s.sent_kbps, "app_limited": s.app_limited,
                        "encode_ms": s.encode_ms_avg, "codec": s.codec, "encoder": s.encoder,
                        "width": s.guest_width, "height": s.guest_height, "path": s.path,
                        "estimate_kbps": s.link_estimate_kbps, "target": s.target,
                        "rtt_ms": s.rtt_ms, "loss_pct": s.loss_pct, "nacks": s.nacks,
                        "encoded": s.encoded, "encoder_starts": s.encoder_starts,
                        "encoder_impl": s.encoder_impl, "rate_changes": s.rate_changes,
                        "size_changes": s.size_changes,
                        "fec": s.fec, "fec_active": s.fec_active, "fec_packets": s.fec_packets});
                    pending_ctl.push(msg.to_string());
                }
                if Instant::now() >= grant_at {
                    grant_at = Instant::now() + grant_every;
                    if let Some((g, exp)) = ctx.req.grant_renew.as_ref().and_then(|f| f()) {
                        pending_ctl.push(serde_json::json!({"t": "grant", "grant": g, "expires_at": exp}).to_string());
                    }
                }
                let _ = rtc.handle_input(Input::Timeout(Instant::now()));
            }
            m = from_tasks.recv() => {
                match m {
                    Some(ToRtc::GuestFrame(data, at)) => {
                        if let Some((mid, pt, VideoCodec::H264)) = video {
                            let now = Instant::now();
                            let rtp = MediaTime::new(
                                // temp-name-ok: an elapsed time turned into a media timestamp (90 kHz / 48 kHz), not a name
                                (now - start).as_micros() as u64 * 90 / 1000,
                                str0m::media::Frequency::NINETY_KHZ,
                            );
                            let len = data.len();
                            if let Err(e) = record_au(&ctx, &mut rec, &mut rec_failed, VideoCodec::H264, &data) {
                                break e;
                            }
                            write_video(&mut rtc, &fec, low_latency, (mid, pt), now, rtp, data);
                            let _ = at;
                            if let Ok(mut s) = ctx.stats.lock() {
                                s.frames_sent += 1;
                                s.bytes_sent += len as u64;
                            }
                        }
                    }
                    Some(ToRtc::Audio(data)) => {
                        if let Some((mid, pt)) = audio {
                            let now = Instant::now();
                            let t = MediaTime::new(
                                // temp-name-ok: an elapsed time turned into a media timestamp (90 kHz / 48 kHz), not a name
                                (now - start).as_micros() as u64 * 48 / 1000,
                                str0m::media::Frequency::FORTY_EIGHT_KHZ,
                            );
                            if let Some(w) = rtc.writer(mid) {
                                let _ = w.write(pt, now, t, data);
                            }
                            if let Ok(mut s) = ctx.stats.lock() {
                                s.audio_packets += 1;
                            }
                        }
                    }
                    Some(ToRtc::Clip(m)) => pending_out.push_back(("clip", m.into_bytes(), false)),
                    Some(ToRtc::MicrophoneReady(id, source)) => {
                        if mic_channel == Some(id) {
                            microphone = source;
                            pending_ctl.push(hello_msg(&ctx, audio.is_some(), absolute, microphone.is_some()));
                        }
                    }
                    Some(ToRtc::Rehello) => pending_ctl.push(hello_msg(&ctx, audio.is_some(), absolute, microphone.is_some())),
                    Some(ToRtc::Files(m)) => {
                        let acts = files.from_guest(m);
                        file_actions(&ctx, &files, acts, &mut pending_out, &to_rtc_self);
                    }
                    Some(ToRtc::FileAnswer(key, allow)) => {
                        let acts = files.release(key, allow);
                        file_actions(&ctx, &files, acts, &mut pending_out, &to_rtc_self);
                    }
                    Some(ToRtc::Console(b)) => {
                        if pending_out.len() < 256 {
                            pending_out.push_back(("console", b, true));
                        }
                    }
                    Some(ToRtc::Frame(_, _, _)) if ctx.guest_video.load(Ordering::Relaxed) => {}
                    Some(ToRtc::Frame(frame, at, timing)) => {
                        if let Some((mid, pt, codec)) = video {
                            if let Err(e) = record_au(&ctx, &mut rec, &mut rec_failed, codec, &frame.data) {
                                break e;
                            }
                            let now = Instant::now();
                            let rtp = MediaTime::new(
                                // temp-name-ok: an elapsed time turned into a media timestamp (90 kHz / 48 kHz), not a name
                                (now - start).as_micros() as u64 * 90 / 1000,
                                str0m::media::Frequency::NINETY_KHZ,
                            );
                            let len = frame.data.len();
                            tracing::trace!(target: "hxc_frames", "send {} {len} B", frame.seq);
                            write_video(&mut rtc, &fec, low_latency, (mid, pt), now, rtp, frame.data);
                            if let Some(m) = timing.and_then(|t| t.message(Instant::now())) {
                                if let Ok(s) = serde_json::to_string(&m) {
                                    pending_ctl.push(s);
                                }
                            }
                            enc_lat.push_back((now - at).as_secs_f64() * 1000.0);
                            if enc_lat.len() > 60 { enc_lat.pop_front(); }
                            if let Ok(mut s) = ctx.stats.lock() {
                                s.frames_sent += 1;
                                s.bytes_sent += len as u64;
                                // median: encoder (re)starts take ~1 s and
                                // would dominate a mean
                                let mut v: Vec<f64> = enc_lat.iter().copied().collect();
                                v.sort_by(|a, b| a.total_cmp(b));
                                s.encode_ms_avg = v[v.len() / 2];
                            }
                        }
                    }
                    Some(ToRtc::Ctl(m)) => pending_ctl.push(m),
                    Some(ToRtc::SourceChanged(m)) => {
                        if client_selected_quality {
                            // A scanout or guest video may have arrived after the quality request.
                            replan(&mut abr, &ctx, &to_comp, &mut pending_ctl, &link_msg,
                                Some(tprofile.bitrate_kbps));
                        }
                        pending_ctl.push(m);
                    }
                    Some(ToRtc::GuestLinked) => {
                        if let Some((_, _, VideoCodec::H264)) = video {
                            if ctx.profile().guest_capture
                                && ctx.guest_can(|c| {
                                    c.codecs.iter().any(|x| x == "h264") && !c.capture.is_empty()
                                })
                            {
                                let sv = start_video_for(ctx.profile());
                                let _ = ctx.start_in_guest(gproto::Msg::StartVideo(sv));
                            }
                        }
                        if audio.is_some() && settings.audio && ctx.guest_can(|c| c.audio) {
                            let _ = ctx.start_in_guest(gproto::Msg::StartAudio(start_audio_for(settings)));
                        }
                        pending_ctl.push(hello_msg(&ctx, audio.is_some(), absolute, microphone.is_some()));
                    }
                    Some(ToRtc::CursorShape(m)) => cursor_shape = Some(m),
                    Some(ToRtc::CursorPosition(m)) => cursor_position = Some(m),
                    None => break "session ended".into(),
                }
            }
        }
    };
    drop(usb);
    for r in readers {
        r.abort();
    }
    let acts = files.close();
    file_actions(&ctx, &files, acts, &mut pending_out, &to_rtc_self);
    if let Some(r) = rec.take() {
        let info = tokio::task::spawn_blocking(move || r.finish()).await.ok();
        if let (Some(info), Ok(mut s)) = (info, ctx.stats.lock()) {
            s.recording = Some(info.id);
        }
    }
    reason
}

/// Carry out what the file relay asked for.
fn file_actions(
    ctx: &Ctx,
    relay: &super::files::Relay,
    acts: Vec<super::files::Action>,
    out: &mut VecDeque<(&'static str, Vec<u8>, bool)>,
    to_rtc: &mpsc::Sender<ToRtc>,
) {
    use super::files::Action;
    for a in acts {
        match a {
            Action::Guest(m) => {
                let id = match &m {
                    gproto::Msg::FileData(d) => Some(d.id),
                    gproto::Msg::FileOpen(o) => Some(o.id),
                    _ => None,
                };
                if !ctx.to_guest(m) {
                    // no tools, or their queue is full: the transfer fails
                    // rather than lose bytes in the middle of a file
                    if let Some(id) = id {
                        let msg = serde_json::json!({"t": "status", "id": id,
                            "error": "the guest tools are not answering"});
                        out.push_back(("files", msg.to_string().into_bytes(), false));
                    }
                }
            }
            Action::ClientText(t) => out.push_back(("files", t.into_bytes(), false)),
            Action::ClientData(b) => out.push_back(("files", b, true)),
            Action::Wait(w) => {
                let super::files::Waiting {
                    key,
                    ask,
                    summary,
                    preview,
                    out: is_out,
                    rx,
                } = *w;
                let note = serde_json::json!({"t":"ask","id":ask,"dir":if is_out {"out"} else {"in"},"kind":"file","summary":summary,"preview":preview}).to_string();
                let tx = to_rtc.clone();
                tokio::spawn(async move {
                    let _ = tx.send(ToRtc::Ctl(note)).await;
                    let yes = matches!(
                        tokio::time::timeout(Duration::from_secs(125), rx).await,
                        Ok(Ok(true))
                    );
                    let _ = tx.send(ToRtc::FileAnswer(key, yes)).await;
                });
            }
            Action::Event(e) => {
                if let Ok(mut s) = ctx.stats.lock() {
                    if e.ok {
                        if e.direction == "upload" {
                            s.files_in += 1;
                        } else {
                            s.files_out += 1;
                        }
                    }
                }
                if let Some(h) = &ctx.req.on_file {
                    h(e);
                }
            }
        }
    }
    if let Ok(mut s) = ctx.stats.lock() {
        s.file_bytes_in = relay.bytes_in;
        s.file_bytes_out = relay.bytes_out;
    }
}

/// Hand one sent access unit to the session's recording, starting it with
/// the first. A session that must be recorded and cannot be ends (Err):
/// nothing is shown unrecorded.
fn record_au(
    ctx: &Ctx,
    rec: &mut Option<super::record::Recorder>,
    failed: &mut bool,
    codec: VideoCodec,
    au: &[u8],
) -> Result<(), String> {
    if !ctx.req.record || *failed {
        return Ok(());
    }
    if rec.is_none() {
        if codec != VideoCodec::H264 {
            *failed = true;
            return Err(
                "this VM's console sessions are recorded, which needs H.264 video in the client"
                    .into(),
            );
        }
        let s = &ctx.req.settings;
        match super::record::Recorder::start(
            &s.recording,
            &s.ffmpeg_path,
            &ctx.req.vm_id,
            &ctx.req.user,
            &ctx.req.session_id,
        ) {
            Ok(r) => {
                if let Ok(mut st) = ctx.stats.lock() {
                    st.recording = Some(r.id().to_string());
                }
                *rec = Some(r);
            }
            Err(e) => {
                *failed = true;
                return Err(format!(
                    "the session must be recorded and the recording did not start: {e}"
                ));
            }
        }
    }
    if let Some(r) = rec.as_mut() {
        r.write(au);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_messages_validate_mode_and_manual_settings() {
        assert_eq!(
            parse_quality(&serde_json::json!({"mode": "auto"})),
            Some(None)
        );
        assert_eq!(
            parse_quality(&serde_json::json!({"mode": "manual", "kbps": 2000})),
            None
        );
        assert_eq!(
            parse_quality(
                &serde_json::json!({"mode": "manual", "kbps": 10, "fps": 700, "scale_pct": 110})
            ),
            Some(Some(abr::ManualQuality {
                kbps: 100,
                fps: 500,
                scale_pct: 100
            })),
        );
    }

    #[test]
    fn client_limits_and_fps_caps() {
        let v = serde_json::json!({"t": "limits", "max_kbps": 2500, "max_fps": 30});
        assert_eq!(parse_limits(&v), (Some(2500), Some(30)));
        let off = serde_json::json!({"t": "limits", "max_kbps": 0, "max_fps": 0});
        assert_eq!(parse_limits(&off), (None, None));
        let wild = serde_json::json!({"t": "limits", "max_kbps": 5, "max_fps": 100000});
        assert_eq!(parse_limits(&wild), (Some(100), Some(500)));
        assert_eq!(
            parse_limits(&serde_json::json!({"t": "limits"})),
            (None, None)
        );
        assert_eq!(fps_cap(120, Some(60), Some(30)), 30);
        assert_eq!(fps_cap(60, Some(120), None), 60);
        assert_eq!(fps_cap(120, None, None), 120);
    }

    #[test]
    fn keys_channel() {
        assert_eq!(
            parse_keys(r#"{"t":"down","code":"KeyA"}"#),
            Some(InputEvent::Key {
                code: "KeyA".into(),
                down: true
            })
        );
        assert_eq!(
            parse_keys(r#"{"t":"btn","b":2,"down":false}"#),
            Some(InputEvent::Button {
                button: 2,
                down: false
            })
        );
        assert_eq!(
            parse_keys(r#"{"t":"wheel","dy":-120}"#),
            Some(InputEvent::Wheel { dx: 0, dy: -1 })
        );
        assert_eq!(parse_keys("not json"), None);
        assert_eq!(parse_keys(r#"{"t":"paste","text":"x"}"#), None);
    }

    #[test]
    fn motion_channel() {
        let mut b = vec![1u8];
        b.extend_from_slice(&7u32.to_le_bytes());
        b.extend_from_slice(&100i32.to_le_bytes());
        b.extend_from_slice(&(-5i32).to_le_bytes());
        assert_eq!(parse_motion(&b), Some(InputEvent::Abs { x: 100, y: 0 }));
        b[0] = 2;
        assert_eq!(parse_motion(&b), Some(InputEvent::Rel { dx: 100, dy: -5 }));
        assert_eq!(parse_motion(&b[..12]), None);
    }

    #[test]
    fn framebuffer_updates_land_in_place() {
        // 4x2 BGRX, stride 20 (padded rows)
        let mut data = vec![0u8; 40];
        data[20] = 9; // row 1, pixel 0, blue
        let mut fb = Framebuffer::scanout(4, 2, 20, PixelFormat::Bgrx, &data);
        assert_eq!(fb.pixels.len(), 32);
        assert_eq!(fb.pixels[16], 9);
        // 1x1 update at (3,1)
        fb.update(3, 1, 1, 1, 4, &[1, 2, 3, 4]);
        assert_eq!(&fb.pixels[28..32], &[1, 2, 3, 4]);
        // out-of-range updates are clipped, not panics
        fb.update(3, 1, 10, 10, 40, &[7u8; 400]);
        fb.update(-5, -5, 2, 2, 8, &[7u8; 16]);
    }

    // ---- the guest tools' clipboard through the policy gate (real guest_task, fake gate) ----
    use super::super::frame_guard::{self as fg, fake::*, Dir, Kind, Verdict};

    fn test_ctx(vm: &str) -> Arc<Ctx> {
        Arc::new(Ctx {
            req: SessionRequest {
                session_id: "s".into(),
                vm_id: vm.into(),
                user: "u".into(),
                profile: ConsoleProfile::default(),
                allow_input: true,
                allow_mic: false,
                settings: horcrux_common::console::ConsoleSettings::default(),
                qmp_socket: PathBuf::new(),
                candidate_ips: vec![],
                offer_sdp: String::new(),
                encoder_caps: encode::EncoderCaps::default(),
                allow_clipboard: true,
                allow_files: false,
                allow_usb: false,
                on_file: None,
                guest_tools_socket: None,
                serial_socket: None,
                qga_socket: None,
                guest_tools_cd: false,
                relay_tag: None,
                virtual_display: false,
                grant_renew: None,
                record: false,
            },
            relay_addrs: vec![],
            stats: Arc::new(Mutex::new(SessionStats::default())),
            guest_tx: Mutex::new(None),
            guest_caps: Mutex::new(None),
            guest_reader: Mutex::new(None),
            guest_video: AtomicBool::new(false),
            guest_audio: AtomicBool::new(false),
            guest_started: Mutex::new(vec![]),
        })
    }

    fn clip(t: &str) -> gproto::Msg {
        gproto::Msg::Clipboard(gproto::Clipboard {
            mime: "text/plain".into(),
            text: t.into(),
        })
    }

    /// Feed `msgs` as the guest tools; return what the viewer is sent (clipboard text, control messages) after `settle`.
    async fn run_guest(
        ctx: Arc<Ctx>,
        msgs: Vec<gproto::Msg>,
        after: impl FnOnce(),
    ) -> (Vec<String>, Vec<String>) {
        let (gtx, grx) = mpsc::channel(4096);
        let (to_rtc, mut from) = mpsc::channel(4096);
        let h = tokio::spawn(guest_task(ctx, grx, to_rtc));
        for m in msgs {
            gtx.send(m).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        after();
        tokio::time::sleep(Duration::from_millis(300)).await;
        drop(gtx);
        let _ = h.await;
        let (mut clips, mut ctl) = (vec![], vec![]);
        while let Ok(m) = from.try_recv() {
            match m {
                ToRtc::Clip(c) => clips.push(c),
                ToRtc::Ctl(c) => ctl.push(c),
                _ => {}
            }
        }
        (clips, ctl)
    }

    #[allow(clippy::await_holding_lock)] // the lock serialises use of the process-wide gate
    #[tokio::test]
    async fn a_domain_guest_copy_is_denied_asked_or_allowed_by_the_policy_and_flooding_is_cut() {
        let _l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let g = Arc::new(FakeGate::default());
        fg::set_gate(Some(g.clone()));

        // default deny: nothing reaches the viewer, the viewer is told "policy"
        let (clips, ctl) = run_guest(test_ctx("dom1"), vec![clip("secret")], || {}).await;
        assert!(
            clips.is_empty(),
            "denied copy reached the viewer: {clips:?}"
        );
        assert!(
            ctl.iter().any(|c| c.contains("\"why\":\"policy\"")),
            "{ctl:?}"
        );

        // ask: held; the viewer gets a question (with a clean preview), the text only after the owner said yes
        g.set(Dir::Out, Kind::Clipboard, Verdict::Ask);
        let gg = g.clone();
        let (clips, ctl) = run_guest(
            test_ctx("dom1"),
            vec![clip("hello\u{202e}there")],
            move || gg.answer(true),
        )
        .await;
        let q = ctl
            .iter()
            .find(|c| c.contains("\"t\":\"ask\""))
            .expect("a question was sent");
        assert!(
            q.contains("\"dir\":\"out\"") && q.contains("text, 11 characters"),
            "{q}"
        );
        assert!(!q.contains('\u{202e}'), "the preview has no bidi override");
        assert_eq!(clips.len(), 1, "delivered after the yes: {clips:?}");

        // ask, answered no: nothing
        let gg = g.clone();
        let (clips, _) =
            run_guest(test_ctx("dom1"), vec![clip("x")], move || gg.answer(false)).await;
        assert!(clips.is_empty(), "{clips:?}");

        // ask, nobody answers before the session ends: nothing (the question's sender is dropped with the gate entry)
        let g2 = Arc::new(FakeGate::default());
        g2.set(Dir::Out, Kind::Clipboard, Verdict::Ask);
        fg::set_gate(Some(g2.clone()));
        let (clips, _) = run_guest(test_ctx("dom1"), vec![clip("x")], || {}).await;
        assert!(clips.is_empty());
        g2.asks.lock().unwrap().clear();

        // allow: delivered at once, and noted
        let g3 = Arc::new(FakeGate::default());
        g3.set(Dir::Out, Kind::Clipboard, Verdict::Allow);
        fg::set_gate(Some(g3.clone()));
        let (clips, _) = run_guest(test_ctx("dom1"), vec![clip("ok")], || {}).await;
        assert_eq!(clips.len(), 1);
        assert_eq!(g3.notes.lock().unwrap().len(), 1);

        // a flood of copies from a hostile guest: at most the burst gets through
        let (clips, _) = run_guest(
            test_ctx("dom1"),
            (0..2000).map(|i| clip(&format!("t{i}"))).collect(),
            || {},
        )
        .await;
        assert!(clips.len() <= 12, "{} copies passed a flood", clips.len());

        // a VM that is not a domain is not gated at all
        let (clips, ctl) = run_guest(test_ctx("plain-vm"), vec![clip("free")], || {}).await;
        assert_eq!(clips.len(), 1);
        assert!(!ctl.iter().any(|c| c.contains("ask")));
        fg::set_gate(None);
    }
}

//! Horcrux Console desktop client.
//!
//! The same protocol as the web client: log in, get a console ticket bound
//! to the API WebSocket connection, offer WebRTC on that socket, then
//! H.264 video plus the `ctl`/`keys`/`input`/`pad`/... data channels over
//! the direct path or the node's relay. The window adds what a browser
//! cannot do well: raw relative mouse motion while captured, gamepads read
//! from the system, and frames shown the moment they are decoded at the
//! monitor's refresh rate.
//!
//! Without a node and VM to connect to (or with a `horcrux-console://`
//! link) the window starts as the connection window (`ui`): node, user,
//! password, then the node's VMs that can be shown, and a profile.
// A window application on Windows (no console window of its own); command
// line use attaches to the parent's console (see `attach_console`).
#![cfg_attr(windows, windows_subsystem = "windows")]
mod askui;
mod audio;
mod clipboard;
mod compose;
mod config;
mod cursor;
mod filesrun;
mod filesui;
mod gamepad;
#[cfg(target_os = "macos")]
mod macos_link;
use filesui::key_label;
use horcrux_console_client::{
    ask::{self, AskQueue},
    files::FileEvent,
    follow::{ClipSync, ResizeFollow},
    frame::Frame,
    keys::text_keys,
    net, session, sessions,
};
mod quality;
mod ui;
mod usb;
mod usbui;

use clap::Parser;
use config::{Args, Recent, Settings};
use horcrux_media::decoder::{self, Decoder};
use horcrux_media::yuv;
use serde_json::{json, Value};
use session::{FromSession, ToSession};
use std::collections::HashSet;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use winit::application::ApplicationHandler;
use winit::event::{
    DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{CursorGrabMode, Fullscreen, Window, WindowId};

/// W3C `KeyboardEvent.code` for a winit key (winit uses the same names
/// except for the Meta keys).
fn w3c_code(k: KeyCode) -> String {
    match k {
        KeyCode::SuperLeft => "MetaLeft".into(),
        KeyCode::SuperRight => "MetaRight".into(),
        other => format!("{other:?}"),
    }
}

fn decoder_config(s: &Settings) -> decoder::Config {
    decoder::Config {
        backend: s.decoder.clone(),
        hardware: s.hardware_decode,
        avcodec: s.avcodec.clone(),
        avutil: s.avutil.clone(),
    }
}

fn env_password(s: &Settings) -> Option<String> {
    std::env::var(&s.password_env).ok()
}

fn terminal_password(s: &Settings) -> Result<String, String> {
    rpassword::prompt_password(format!("Password for {}@{}: ", s.user, s.node))
        .map_err(|e| e.to_string())
}

/// A decoded I420 picture as a binary PPM.
fn ppm(y: &[u8], u: &[u8], v: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut px = vec![0u32; w * h];
    yuv::i420_to_xrgb(
        y,
        w,
        u,
        w.div_ceil(2),
        v,
        w.div_ceil(2),
        w,
        h,
        &mut px,
        w,
        h,
    );
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for p in px {
        out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
    }
    out
}

fn pct(v: &mut [f64], p: f64) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(v[((v.len() - 1) as f64 * p).round() as usize])
}

/// A picture as owned I420 planes and its size.
type I420 = (Vec<u8>, Vec<u8>, Vec<u8>, usize, usize);

#[derive(Default)]
struct Counters {
    playback: Option<audio::Playback>,
    microphone: Option<cpal::Stream>,
    decoded: u64,
    errors: u64,
    size: (usize, usize),
    connected_ms: Option<u64>,
    last_err: Option<String>,
    /// the last picture, kept for --snapshot
    last: Option<I420>,
    /// lost/resumed sessions (cluster failover, migration), with the time
    /// since start and the frames decoded until then
    events: Vec<Value>,
    resumes: u32,
    /// frames decoded since the last resume
    since_resume: u64,
    /// the session's hello (what it allows)
    hello: Option<Value>,
    /// file events not yet looked at, and the guest's print jobs so far
    file_events: std::collections::VecDeque<FileEvent>,
    prints: Vec<FileEvent>,
    /// `guest_layout` messages (the guest's displays after a resize) and
    /// the guest's clipboard texts, for the scripted checks
    layouts: Vec<Value>,
    clips: Vec<String>,
    /// the node's questions seen (`--ask-answer`) and what became of each
    asks: Vec<Value>,
    ask_results: Vec<String>,
}

/// No window: connect, decode, measure, report JSON (CI e2e).
fn headless(
    s: &Settings,
    args: &Args,
    rt: &tokio::runtime::Runtime,
    api: &net::Api,
    st: session::Started,
) -> Result<Value, String> {
    let mut dec = Decoder::open(&decoder_config(s))?;
    let keep = args.snapshot.is_some() || args.window_snapshot.is_some();
    let t0 = Instant::now();
    let mut c = Counters::default();
    if args.play_audio {
        let volume = if s.audio_muted { 0 } else { s.audio_volume };
        c.playback = Some(audio::Playback::open(volume)?);
    }
    let step = |c: &mut Counters,
                dec: &mut Decoder,
                wait: Duration|
     -> Result<Option<Instant>, String> {
        match st.from.recv_timeout(wait) {
            Ok(FromSession::Frame(au, at)) => {
                match dec.decode(&au, |p| {
                    c.size = (p.width, p.height);
                    if keep {
                        let (w, h, cw) = (p.width, p.height, p.width.div_ceil(2));
                        let ch = h.div_ceil(2);
                        let copy = |src: &[u8], stride: usize, w: usize, h: usize| {
                            let mut d = vec![0u8; w * h];
                            for r in 0..h {
                                d[r * w..(r + 1) * w]
                                    .copy_from_slice(&src[r * stride..r * stride + w]);
                            }
                            d
                        };
                        c.last = Some((
                            copy(p.y, p.y_stride, w, h),
                            copy(p.u, p.u_stride, cw, ch),
                            copy(p.v, p.v_stride, cw, ch),
                            w,
                            h,
                        ));
                    }
                }) {
                    Ok(true) => {
                        c.decoded += 1;
                        c.since_resume += 1;
                        Ok(Some(at))
                    }
                    Ok(false) => Ok(None),
                    Err(e) => {
                        c.errors += 1;
                        c.last_err = Some(e);
                        let _ = st.to.send(ToSession::Keyframe);
                        Ok(None)
                    }
                }
            }
            Ok(FromSession::Connected) => {
                c.connected_ms
                    .get_or_insert(t0.elapsed().as_millis() as u64);
                Ok(None)
            }
            Ok(FromSession::Closed(r)) => Err(r),
            Ok(FromSession::Ctl(v)) if v["t"] == "reconnecting" || v["t"] == "resumed" => {
                let ms = t0.elapsed().as_millis() as u64;
                c.microphone = None;
                if v["t"] == "resumed" {
                    c.resumes += 1;
                    c.since_resume = 0;
                    // a new decoder state: start from the next keyframe
                    let _ = st.to.send(ToSession::Keyframe);
                }
                eprintln!(
                    "HXC {} {} at_ms={ms} frames={}",
                    v["t"].as_str().unwrap_or(""),
                    v,
                    c.decoded
                );
                let mut e = v.clone();
                e["at_ms"] = json!(ms);
                e["frames_before"] = json!(c.decoded);
                c.events.push(e);
                Ok(None)
            }
            Ok(FromSession::Ctl(v)) if v["t"] == "usb-error" && args.usb_device.is_some() => Err(v
                ["message"]
                .as_str()
                .unwrap_or("USB redirection failed")
                .into()),
            Ok(FromSession::Ctl(v)) if v["t"] == "hello" => {
                if v["microphone"] == true && args.microphone {
                    if c.microphone.is_none() {
                        c.microphone = Some(audio::microphone(st.mic.clone())?);
                    }
                } else {
                    c.microphone = None;
                }
                c.hello = Some(v);
                Ok(None)
            }
            Ok(FromSession::Ctl(v)) if v["t"] == "guest_layout" => {
                c.layouts.push(v);
                Ok(None)
            }
            Ok(FromSession::Ctl(v)) if v["t"] == "ask" => {
                // the node's question: answered as `--ask-answer` says ("allow,deny" = first yes, then no, the last one repeats);
                // "none" lets it time out, as a viewer that is closed would
                let n = c.asks.len();
                c.asks.push(json!({"id": v["id"], "dir": v["dir"], "kind": v["kind"], "summary": v["summary"], "preview": v["preview"]}));
                let plan: Vec<&str> = args.ask_answer.split(',').collect();
                let how = plan.get(n).or(plan.last()).copied().unwrap_or("none");
                if matches!(how, "allow" | "deny") {
                    if let Some(id) = v["id"].as_str() {
                        let r = rt.block_on(ask::answer(api, &s.vm, id, how == "allow"));
                        c.ask_results.push(match r {
                            ask::Answer::Sent(r) => format!("{how}:{r}"),
                            ask::Answer::OnlyOwner => format!("{how}:403"),
                            ask::Answer::Failed(e) => format!("{how}:failed {e}"),
                        });
                    }
                }
                Ok(None)
            }
            Ok(FromSession::Clip(v)) => {
                if let Some(t) = v["text"].as_str().filter(|_| v["t"] == "text") {
                    c.clips.push(t.to_string());
                }
                Ok(None)
            }
            Ok(FromSession::Audio(packet, at)) => {
                if at.elapsed() < Duration::from_millis(100) {
                    if let Some(playback) = &mut c.playback {
                        playback.packet(&packet);
                    }
                }
                Ok(None)
            }
            Ok(FromSession::File(e @ FileEvent::Print { .. })) => {
                c.prints.push(e);
                Ok(None)
            }
            Ok(FromSession::File(e)) => {
                c.file_events.push_back(e);
                Ok(None)
            }
            Ok(_) => Ok(None),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(_) => Err("session ended".into()),
        }
    };
    let _ = st.to.send(ToSession::Ctl(
        json!({"t": "display", "refresh_hz": if s.refresh_hz > 0 { s.refresh_hz } else { 60 }}),
    ));
    let warm_end = Instant::now() + Duration::from_secs(args.warmup_secs);
    while Instant::now() < warm_end {
        step(&mut c, &mut dec, Duration::from_millis(50))?;
    }
    let attached = if let Some(id) = &args.usb_device {
        let end = Instant::now() + Duration::from_millis(s.connect_timeout_ms);
        while c.hello.is_none() && Instant::now() < end {
            step(&mut c, &mut dec, Duration::from_millis(50))?;
        }
        if !c.hello.as_ref().is_some_and(|v| v["usb"] == true) {
            return Err("This session does not allow USB redirection".into());
        }
        let device = usb::devices()?
            .into_iter()
            .find(|d| &d.id() == id)
            .ok_or_else(|| format!("USB device {id} is not connected"))?;
        Some(usb::attach(device, &st.to)?)
    } else {
        None
    };
    let warm_frames = c.decoded;
    if let Some(t) = &args.type_text {
        // a literal backslash-n is Enter too (handy from scripts)
        for (code, shift) in text_keys(&t.replace("\\n", "\n"))? {
            if shift {
                let _ = st.to.send(ToSession::Key("ShiftLeft".into(), true));
            }
            let _ = st.to.send(ToSession::Key(code.clone(), true));
            let _ = st.to.send(ToSession::Key(code, false));
            if shift {
                let _ = st.to.send(ToSession::Key("ShiftLeft".into(), false));
            }
            step(&mut c, &mut dec, Duration::from_millis(30))?;
        }
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            step(&mut c, &mut dec, Duration::from_millis(20))?;
        }
    }
    // key-to-picture: press a key, time to the next decoded frame (the
    // node sends nothing new for an unchanged screen)
    let mut lat = Vec::new();
    for i in 0..args.trials {
        // drain, then wait for a quiet screen
        let quiet = Instant::now() + Duration::from_millis(400);
        while Instant::now() < quiet {
            step(&mut c, &mut dec, Duration::from_millis(20))?;
        }
        let code = if i % 2 == 0 { "KeyA" } else { "Backspace" };
        let sent = Instant::now();
        let _ = st.to.send(ToSession::Key(code.into(), true));
        let _ = st.to.send(ToSession::Key(code.into(), false));
        let end = sent + Duration::from_secs(2);
        while Instant::now() < end {
            if let Some(at) = step(&mut c, &mut dec, Duration::from_millis(5))? {
                lat.push(at.saturating_duration_since(sent).as_secs_f64() * 1000.0);
                break;
            }
        }
    }
    if args.exercise_input {
        let pad = gamepad::Pad {
            buttons: gamepad::bit::A,
            lx: 12000,
            ..Default::default()
        };
        let _ = st.to.send(ToSession::Pad(pad.bytes()));
        let _ = st.to.send(ToSession::Pad(gamepad::Pad::default().bytes()));
        let _ = st.to.send(ToSession::Motion(2, 5, -5));
        let _ = st.to.send(ToSession::Ctl(json!({"t": "ping", "id": 1})));
        let end = Instant::now() + Duration::from_secs(1);
        while Instant::now() < end {
            step(&mut c, &mut dec, Duration::from_millis(20))?;
        }
    }
    let files = if args.files_list.is_some()
        || !args.upload.is_empty()
        || !args.download.is_empty()
        || args.wait_print > 0
    {
        Some(headless_files(args, &st, &mut c, &mut dec, &step)?)
    } else {
        None
    };
    let sync = if args.clip_send.is_some()
        || args.clip_wait > 0
        || args.resize.is_some()
        || args.keys.is_some()
    {
        Some(headless_sync(args, &st, &mut c, &mut dec, &step)?)
    } else {
        None
    };
    if args.hold_secs > 0 {
        eprintln!(
            "HXC holding session={} node={} frames={}",
            st.session, st.node, c.decoded
        );
        let end = Instant::now() + Duration::from_secs(args.hold_secs);
        while Instant::now() < end {
            step(&mut c, &mut dec, Duration::from_millis(50))?;
            if let Some(result) = attached.as_ref().and_then(|a| a.finished.try_recv().ok()) {
                return Err(result
                    .err()
                    .unwrap_or_else(|| "USB device disconnected".into()));
            }
            // pictures again after the wanted number of resumes: done
            if args.hold_until_resumes > 0
                && c.resumes >= args.hold_until_resumes
                && c.since_resume >= 5
            {
                break;
            }
        }
    }
    c.microphone = None;
    drop(attached);
    let total = t0.elapsed().as_secs_f64();
    // the node's view of this session (input counters, path, encoder)
    let node = rt
        .block_on(api.get(&format!("/console/{}/hxc/sessions", s.vm)))
        .ok()
        .and_then(|v| {
            v.as_array()?
                .iter()
                .find(|x| x["id"] == st.session.as_str())
                .cloned()
        })
        .unwrap_or(Value::Null);
    if let (Some(path), Some((y, u, v, w, h))) = (&args.snapshot, &c.last) {
        std::fs::write(path, ppm(y, u, v, *w, *h)).map_err(|e| format!("{path}: {e}"))?;
    }
    if let Some(path) = &args.window_snapshot {
        let (w, h) = args
            .window_size
            .split_once('x')
            .and_then(|(w, h)| Some((w.parse::<usize>().ok()?, h.parse::<usize>().ok()?)))
            .filter(|(w, h)| (1..=8192).contains(w) && (1..=8192).contains(h))
            .ok_or("--window-size wants WIDTHxHEIGHT")?;
        let mut buf = vec![0u32; w * h];
        let pic = c.last.as_ref().map(|(y, u, v, pw, ph)| compose::Pic {
            y,
            u,
            v,
            w: *pw,
            h: *ph,
        });
        compose::compose(
            &mut buf,
            w,
            h,
            1,
            &st.frame,
            pic.as_ref(),
            &quality::Quality::default(),
            0,
            None,
            &cursor::Cursor::default(),
            (0, 0),
            &mut |_, _| {},
        );
        let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
        for p in buf {
            out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
        std::fs::write(path, out).map_err(|e| format!("{path}: {e}"))?;
    }
    let _ = st.to.send(ToSession::Bye);
    // the session ends on its own; give the bye a moment
    rt.block_on(async { tokio::time::sleep(Duration::from_millis(300)).await });
    let mut l2 = lat.clone();
    Ok(json!({
        "session": st.session,
        "path": st.path,
        "relay_transport": st.relay_transport,
        "decoder": dec.describe(),
        "connected_ms": c.connected_ms,
        "frames_decoded": c.decoded,
        "warmup_frames": warm_frames,
        "decode_errors": c.errors,
        "last_decode_error": c.last_err,
        "width": c.size.0,
        "height": c.size.1,
        "seconds": total,
        "key_to_frame_ms": lat,
        "key_to_frame_median_ms": pct(&mut l2.clone(), 0.5),
        "key_to_frame_p90_ms": pct(&mut l2, 0.9),
        "node": node,
        "first_node": st.node,
        "resumes": c.resumes,
        "frames_since_last_resume": c.since_resume,
        "events": c.events,
        "files": files,
        "sync": sync,
        "microphone_allowed": c.hello.as_ref().is_some_and(|h| h["microphone"] == true),
        "frame": {
            "line": st.frame.line(),
            "hides_picture": st.frame.hides_picture(),
            "draws": st.frame.draws(),
            "view": st.frame.to_json(),
        },
        "asks": c.asks,
        // every text the guest delivered during the whole run (a text that arrived twice shows twice)
        "clips": c.clips,
        "ask_results": c.ask_results,
    }))
}

/// The scripted clipboard and dynamic-resolution checks (`--clip-send`,
/// `--clip-wait`, `--resize`): what the hello allows, what was sent, what
/// the guest answered with; the report's `sync` object.
#[allow(clippy::type_complexity)]
fn headless_sync(
    args: &Args,
    st: &session::Started,
    c: &mut Counters,
    dec: &mut Decoder,
    step: &dyn Fn(&mut Counters, &mut Decoder, Duration) -> Result<Option<Instant>, String>,
) -> Result<Value, String> {
    let pump =
        |c: &mut Counters, dec: &mut Decoder, ms: u64| step(c, dec, Duration::from_millis(ms));
    let end = Instant::now() + Duration::from_secs(15);
    while c.hello.is_none() && Instant::now() < end {
        pump(c, dec, 20)?;
    }
    // the guest tools link up a moment after a session starts (right after
    // the previous session ended it can take seconds); the node then sends
    // a newer hello with the tools' channels, so report the newest one
    // The wait is for the tools (hello.guest_tools), not for one channel of them: a session that may not use the clipboard never gets
    // `clipboard: true`, and a hello that says the tools are linked is the newest word on resize as well.
    let waited = Instant::now();
    let tools_end = waited + Duration::from_secs(args.tools_wait_secs);
    while c.hello.as_ref().is_some_and(|h| h["guest_tools"] != true) && Instant::now() < tools_end {
        pump(c, dec, 20)?;
    }
    let hello = c.hello.clone().unwrap_or(Value::Null);
    let mut report = json!({
        "clipboard_allowed": hello["clipboard"].as_bool().unwrap_or(false),
        "resize_allowed": hello["resize"].as_bool().unwrap_or(false),
        // what the test prints when an offer is missing: the hello the answers come from and how long the tools took to link
        "hello": hello,
        "tools_linked_ms": waited.elapsed().as_millis() as u64,
    });
    if let Some(r) = &args.resize {
        let (w, h) = r
            .split_once('x')
            .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
            .ok_or("--resize wants WIDTHxHEIGHT")?;
        let before = c.size;
        c.layouts.clear();
        let _ = st.to.send(ToSession::Ctl(
            json!({"t": "resize", "width": w, "height": h, "refresh_hz": 0}),
        ));
        // the guest reports its layout, then pictures of the new size arrive
        let end = Instant::now() + Duration::from_secs(args.files_timeout_secs.min(60));
        let want = (w as usize & !1, h as usize & !1);
        while Instant::now() < end && c.size != want {
            pump(c, dec, 50)?;
        }
        report["resize"] = json!({
            "asked": [w, h],
            "size_before": [before.0, before.1],
            "decoded_size": [c.size.0, c.size.1],
            "layouts": c.layouts,
            "followed": c.size == want,
        });
    }
    if let Some(t) = &args.clip_send {
        let _ = st.to.send(ToSession::Clip(t.clone()));
        // let it travel (a question may come first: --ask-answer); a guest that echoes nothing is fine
        let end = Instant::now()
            + Duration::from_millis(if args.ask_answer == "none" {
                1500
            } else {
                4000
            });
        while Instant::now() < end {
            pump(c, dec, 50)?;
        }
        report["clip_sent"] = json!(t);
    }
    if let Some(spec) = &args.keys {
        for step_spec in spec.split(';').filter(|x| !x.is_empty()) {
            let chords: Vec<(String, bool)> = match step_spec.strip_prefix("text:") {
                Some(t) => text_keys(t)?,
                None => vec![(step_spec.to_string(), false)],
            };
            for (code, shift) in chords {
                let mut codes: Vec<String> = code.split('+').map(String::from).collect();
                if shift {
                    codes.insert(0, "ShiftLeft".into());
                }
                for k in &codes {
                    let _ = st.to.send(ToSession::Key(k.clone(), true));
                }
                for k in codes.iter().rev() {
                    let _ = st.to.send(ToSession::Key(k.clone(), false));
                }
                let end = Instant::now() + Duration::from_millis(60);
                while Instant::now() < end {
                    pump(c, dec, 10)?;
                }
            }
            // let the guest act on it (a Run box opens, a copy lands)
            let end = Instant::now() + Duration::from_millis(args.keys_settle_ms);
            while Instant::now() < end {
                pump(c, dec, 20)?;
            }
        }
        report["keys"] = json!(spec);
    }
    if args.clip_wait > 0 {
        let end = Instant::now() + Duration::from_secs(args.clip_wait);
        while Instant::now() < end && c.clips.is_empty() {
            pump(c, dec, 50)?;
        }
        report["clip_received"] = json!(c.clips);
    }
    Ok(report)
}

/// The scripted file checks (`--files-list`, `--upload`, `--download`,
/// `--wait-print`) after the session is up; the report's `files` object.
/// Transfers run one after the other, each ended by its own Done/Failed
/// (or `--files-timeout-secs`).
#[allow(clippy::type_complexity)]
fn headless_files(
    args: &Args,
    st: &session::Started,
    c: &mut Counters,
    dec: &mut Decoder,
    step: &dyn Fn(&mut Counters, &mut Decoder, Duration) -> Result<Option<Instant>, String>,
) -> Result<Value, String> {
    use horcrux_console_client::files::FileCmd;
    let pump = |c: &mut Counters, dec: &mut Decoder| step(c, dec, Duration::from_millis(20));
    // the hello says what the session allows
    let end = Instant::now() + Duration::from_secs(15);
    while c.hello.is_none() && Instant::now() < end {
        pump(c, dec)?;
    }
    let hello = c.hello.clone().unwrap_or(Value::Null);
    let timeout = Duration::from_secs(args.files_timeout_secs);
    let wait = |c: &mut Counters, dec: &mut Decoder, pred: &dyn Fn(&FileEvent) -> bool| {
        let end = Instant::now() + timeout;
        loop {
            while let Some(e) = c.file_events.pop_front() {
                if pred(&e) {
                    return Ok::<_, String>(Some(e));
                }
            }
            if Instant::now() >= end {
                return Ok(None);
            }
            pump(c, dec)?;
        }
    };
    let mut report = json!({
        "allowed": hello["files"].as_bool().unwrap_or(false),
        "print": hello["print"].as_bool().unwrap_or(false),
        "listing": null,
        "uploads": [],
        "downloads": [],
        "prints": [],
        "error": null,
    });
    if report["allowed"] != true {
        report["error"] = json!("the session does not allow files (hello.files is false)");
        return Ok(report);
    }
    let send = |cmd: FileCmd| {
        let _ = st.to.send(ToSession::Files(cmd));
    };
    let mut id = 1000u32;
    if let Some(path) = &args.files_list {
        send(FileCmd::List {
            req: id,
            path: path.trim_matches('/').to_string(),
        });
        let ev = wait(
            c,
            dec,
            &|e| matches!(e, FileEvent::Listing { req, .. } if *req == id),
        )?;
        report["listing"] = filesrun::listing_entry(ev.as_ref());
        id += 1;
    }
    let mut ups = Vec::new();
    for spec in &args.upload {
        let (local, dir) = filesrun::parse_upload(spec)?;
        let t0 = Instant::now();
        send(FileCmd::Upload {
            id,
            local: local.clone(),
            dir,
        });
        let me = id;
        let ev = wait(c, dec, &|e| match e {
            FileEvent::Done { id, .. } | FileEvent::Failed { id, .. } => *id == me,
            _ => false,
        })?;
        if ev.is_none() {
            send(FileCmd::Cancel { id });
        }
        ups.push(filesrun::upload_entry(
            &local,
            ev.as_ref(),
            t0.elapsed().as_secs_f64(),
        ));
        id += 1;
    }
    report["uploads"] = json!(ups);
    let mut downs = Vec::new();
    for spec in &args.download {
        let (path, dest) = filesrun::parse_download(spec)?;
        std::fs::create_dir_all(&dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        let t0 = Instant::now();
        send(FileCmd::Download {
            id,
            path: path.clone(),
            dest,
        });
        let me = id;
        let ev = wait(c, dec, &|e| match e {
            FileEvent::Done { id, .. } | FileEvent::Failed { id, .. } => *id == me,
            _ => false,
        })?;
        if ev.is_none() {
            send(FileCmd::Cancel { id });
        }
        downs.push(filesrun::download_entry(
            &path,
            ev.as_ref(),
            t0.elapsed().as_secs_f64(),
        ));
        id += 1;
    }
    report["downloads"] = json!(downs);
    if args.wait_print > 0 {
        if report["print"] != true {
            report["error"] = json!("the session has no guest printer (hello.print is false)");
        } else {
            // the caller starts the print job when it sees this line
            eprintln!("HXC files: waiting for a print job ({} s)", args.wait_print);
            let end = Instant::now() + Duration::from_secs(args.wait_print);
            while c.prints.is_empty() && Instant::now() < end {
                pump(c, dec)?;
            }
            if c.prints.is_empty() {
                report["error"] = json!("no print job came");
            }
        }
    }
    report["prints"] = json!(c
        .prints
        .iter()
        .map(filesrun::print_entry)
        .collect::<Vec<_>>());
    Ok(report)
}

/// How to change a new window so it fits on its monitor.
#[derive(Debug, PartialEq, Default)]
struct Fit {
    inner: Option<(u32, u32)>,
    position: Option<(i32, i32)>,
}

/// `monitor` = (x, y, width, height), `pos` = the window's outer position
/// (None where the system does not tell, e.g. Wayland: it places windows
/// itself), `inner`/`outer` = the window's sizes, all in physical pixels.
/// The inner size shrinks to 90 % of the monitor; a window that would then
/// stick out of the monitor is centred on it.
fn fit_on_monitor(
    monitor: (i32, i32, u32, u32),
    pos: Option<(i32, i32)>,
    inner: (u32, u32),
    outer: (u32, u32),
) -> Fit {
    let (mx, my, mw, mh) = monitor;
    if mw == 0 || mh == 0 {
        return Fit::default();
    }
    let (lw, lh) = (mw * 9 / 10, mh * 9 / 10);
    let new_inner = (inner.0.min(lw), inner.1.min(lh));
    let mut fit = Fit::default();
    if new_inner != inner {
        fit.inner = Some(new_inner);
    }
    // frame and title bar keep their size
    let frame = (
        outer.0.saturating_sub(inner.0),
        outer.1.saturating_sub(inner.1),
    );
    let (ow, oh) = (
        (new_inner.0 + frame.0).min(mw) as i32,
        (new_inner.1 + frame.1).min(mh) as i32,
    );
    if let Some((x, y)) = pos {
        let inside = x >= mx && y >= my && x + ow <= mx + mw as i32 && y + oh <= my + mh as i32;
        if !inside {
            fit.position = Some((mx + (mw as i32 - ow) / 2, my + (mh as i32 - oh) / 2));
        }
    }
    fit
}

/// A failed login, with the fingerprint of an untrusted certificate.
struct LoginFail {
    msg: String,
    fingerprint: Option<String>,
}

type LoggedIn = Result<(Arc<net::Api>, Vec<ui::VmEntry>, usize), LoginFail>;

enum UserEvent {
    Session(FromSession),
    LoggedIn(LoggedIn),
    Started(Box<Result<(session::Started, Settings), String>>),
    /// The node's answer to the user's click on a question.
    AskAnswered(ask::Answer),
    /// A `horcrux-console://` link the system handed to the running app
    /// (macOS sends clicked links as an Apple Event, see `macos_link`).
    #[cfg(target_os = "macos")]
    Link(String),
}

#[derive(PartialEq)]
enum Mode {
    Connect,
    Console,
}

struct App {
    s: Settings,
    rt: Arc<tokio::runtime::Runtime>,
    proxy: EventLoopProxy<UserEvent>,
    mode: Mode,
    form: ui::Form,
    layout: ui::Layout,
    recent: Recent,
    recent_path: Option<PathBuf>,
    api: Option<Arc<net::Api>>,
    /// The console was opened from the connection window: go back to it
    /// when the console closes.
    from_window: bool,
    /// Open `form.want_vm` right after the login (a link or a configured
    /// VM).
    auto_open: bool,
    /// The certificate pin used for the last login came from `recent`.
    pinned_from_recent: bool,
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    to: Option<UnboundedSender<ToSession>>,
    /// Where gamepad threads send (the current session, if any).
    pads: Arc<Mutex<Option<UnboundedSender<ToSession>>>>,
    gamepads_started: bool,
    dec: Option<Decoder>,
    playback: Option<audio::Playback>,
    mic_allowed: bool,
    mic_sender: Option<tokio::sync::mpsc::Sender<session::MicPacket>>,
    mic_stream: Option<cpal::Stream>,
    /// last decoded picture
    pic: I420,
    shown: yuv::Rect,
    guest_size: (usize, usize),
    guest_cursor: cursor::Cursor,
    guest_input: bool,
    quality: quality::Quality,
    quality_height: i32,
    guest_buttons: HashSet<u32>,

    captured: bool,
    relative_ok: bool,
    /// The node records this session (the VM's setting).
    recording: bool,
    status: String,
    title_at: Instant,
    frames: u64,
    cursor: (f64, f64),
    pointer_inside: bool,
    host_cursor_visible: bool,
    mods: ModifiersState,
    /// The Files window and the session's transfers (C5).
    files: filesui::Files,
    usb: usbui::Picker,
    /// Last file/print message and when it came (shown over the picture
    /// for `files_notice_secs`, and in the title).
    notice: String,
    notice_at: Instant,
    notice_error: bool,
    /// Keys the guest has seen pressed and not released: released when the
    /// Files window takes the keyboard.
    down: HashSet<String>,
    /// Files dropped before the guest folder for uploads was known.
    drops: Vec<PathBuf>,
    /// Dynamic resolution: the guest follows the window (hello.resize).
    resize: ResizeFollow,
    resize_ok: bool,
    /// The session sends no input (the user's rights or --view-only).
    view_only: bool,
    /// Clipboard text sync (hello.clipboard) and the system clipboard.
    clip: ClipSync,
    clip_ok: bool,
    sysclip: Option<Box<dyn clipboard::Clip>>,
    clip_polled: Instant,
    /// The frame and label of this VM, from the node's record (see horcrux_console_client::frame), and where things were laid out.
    frame: Frame,
    /// An empty cursor, for the moments the guest's own is not drawn (the client's windows are open).
    no_cursor: cursor::Cursor,
    geom: horcrux_console_client::frame::Geometry,
    quality_y: i32,
    /// The node's open questions and where their box and buttons are drawn.
    asks: AskQueue,
    ask_ui: Option<(ui::Rect, askui::Hit)>,
}

/// How often the local clipboard is looked at while a session is open.
const CLIP_POLL: Duration = Duration::from_millis(400);

impl App {
    /// The session's hello says what it allows: switch dynamic resolution
    /// and clipboard sync on or off, and match the guest to the window.
    fn sync_hello(&mut self, hello: &Value) {
        self.view_only = !hello["input"].as_bool().unwrap_or(true);
        self.resize_ok = self.s.follow_window
            && hello["resize"].as_bool().unwrap_or(false)
            && hello["input"].as_bool().unwrap_or(false);
        self.resize = ResizeFollow::new(Duration::from_millis(self.s.follow_window_delay_ms));
        self.clip_ok = self.s.clipboard && hello["clipboard"].as_bool().unwrap_or(false);
        self.clip = ClipSync::new(self.s.clipboard_max_bytes);
        self.sysclip = None;
        if self.clip_ok {
            self.sysclip = clipboard::SystemClip::open().map(|c| Box::new(c) as _);
            if self.sysclip.is_none() {
                tracing::warn!("clipboard sync is on but no system clipboard is reachable");
            }
        }
        self.note_window_size();
    }

    fn note_window_size(&mut self) {
        if let (true, Some(w)) = (self.resize_ok, self.window.as_ref()) {
            let sz = w.inner_size();
            self.resize.window_size(sz.width, sz.height, Instant::now());
        }
    }

    /// Timers of the session: a settled window size is asked of the guest,
    /// the local clipboard is looked at. Returns when to be called next.
    fn sync_tick(&mut self) -> Option<Instant> {
        if self.mode != Mode::Console || self.to.is_none() {
            return None;
        }
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        if self.resize_ok {
            let hz = if self.s.refresh_hz > 0 {
                self.s.refresh_hz
            } else {
                60
            };
            if let Some(m) = self.resize.poll(now, hz) {
                self.send(ToSession::Ctl(m));
            }
            next = self.resize.due_at();
        }
        if self.clip_ok && self.sysclip.is_some() {
            if now.saturating_duration_since(self.clip_polled) >= CLIP_POLL {
                self.clip_polled = now;
                let mut sys = self.sysclip.take();
                if let Some(c) = sys.as_mut() {
                    if let Some(t) = clipboard::step(&mut self.clip, c.as_mut(), None) {
                        self.send(ToSession::Clip(t));
                    }
                }
                self.sysclip = sys;
            }
            let at = self.clip_polled + CLIP_POLL;
            next = Some(next.map_or(at, |n| n.min(at)));
        }
        next
    }

    fn send(&self, m: ToSession) {
        // a picture that is hidden (record missing or wrong) gets nothing that acts on it
        if self.mode == Mode::Console
            && self.frame.hides_picture()
            && !compose::allowed_when_hidden(&m)
        {
            return;
        }
        if let Some(to) = &self.to {
            let _ = to.send(m);
        }
    }

    fn set_capture(&mut self, on: bool) {
        let Some(w) = self.window.as_ref() else {
            return;
        };
        if on {
            // Locked: macOS, X11/Wayland pointer lock; Windows has only
            // Confined (ClipCursor): raw WM_INPUT motion keeps coming at
            // the clip edge, so relative motion is unaffected.
            let ok = w
                .set_cursor_grab(CursorGrabMode::Locked)
                .or_else(|_| w.set_cursor_grab(CursorGrabMode::Confined))
                .is_ok();
            self.captured = ok;
        } else {
            let _ = w.set_cursor_grab(CursorGrabMode::None);
            self.captured = false;
        }
        self.update_cursor_visibility();
        self.title();
    }

    /// The pointer is inside the rectangle the guest's picture may use (not on the bar, a strip, a box).
    fn in_picture_rect(&self) -> bool {
        let g = &self.geom;
        !g.hidden
            && self.cursor.0 >= f64::from(g.picture.x)
            && self.cursor.0 < f64::from(g.picture.x + g.picture.w)
            && self.cursor.1 >= f64::from(g.picture.y)
            && self.cursor.1 < f64::from(g.picture.y + g.picture.h)
    }

    fn on_picture(&self) -> bool {
        let r = self.shown;
        let (x, y) = self.cursor;
        self.pointer_inside
            && x >= r.x as f64
            && x < (r.x + r.w) as f64
            && y >= r.y as f64
            && y < (r.y + r.h) as f64
    }

    fn update_cursor_visibility(&mut self) {
        let visible = self.mode == Mode::Connect
            || self.files.open
            || (!self.captured && !(self.on_picture() && self.guest_cursor.replaces_host()));
        if visible != self.host_cursor_visible {
            if let Some(w) = &self.window {
                w.set_cursor_visible(visible);
            }
            self.host_cursor_visible = visible;
        }
    }

    fn display_size(&self) -> (usize, usize) {
        if self.guest_size.0 > 0 && self.guest_size.1 > 0 {
            self.guest_size
        } else {
            (self.pic.3, self.pic.4)
        }
    }

    fn title(&self) {
        let Some(w) = &self.window else { return };
        if self.mode == Mode::Connect {
            w.set_title("Horcrux Console - connect");
            return;
        }
        let cap = if self.captured {
            format!(" - mouse captured ({} releases)", self.s.release_key)
        } else {
            String::new()
        };
        let rec = match (self.recording, self.view_only) {
            (true, true) => "[REC: recorded] [VIEW ONLY] ",
            (true, false) => "[REC: this session is recorded] ",
            (false, true) => "[VIEW ONLY] ",
            (false, false) => "",
        };
        let files = if self.files.allowed {
            format!(" - Files: Ctrl+Alt+{}", key_label(&self.s.files_key))
        } else {
            String::new()
        };
        let usb = if self.usb.allowed && cfg!(target_os = "linux") {
            " - USB: Ctrl+Alt+U"
        } else {
            ""
        };
        let mic = if self.mic_stream.is_some() {
            " - Mic on (Ctrl+Alt+M)"
        } else if self.mic_allowed {
            " - Mic off (Ctrl+Alt+M)"
        } else {
            ""
        };
        let note = if self.notice.is_empty() {
            String::new()
        } else {
            format!(" - {}", self.notice)
        };
        // the node's label in the title too: what the task bar shows when the window is not in front
        let label = match self.frame.line() {
            l if l.is_empty() => String::new(),
            l => format!("[{l}] "),
        };
        w.set_title(&format!(
            "{label}{rec}{} - Horcrux Console{cap}{files}{usb}{mic} {}{note}",
            self.s.vm, self.status
        ));
    }

    fn ui_scale(&self) -> i32 {
        if self.s.ui_scale > 0 {
            return self.s.ui_scale as i32;
        }
        let f = self
            .window
            .as_ref()
            .map(|w| w.scale_factor())
            .unwrap_or(1.0);
        ((2.0 * f).round() as i32).clamp(1, 4)
    }

    /// Fill the connection window from a `horcrux-console://` link: node,
    /// user, profile and the VM to open once logged in. The password is
    /// always asked for (any web page can open a link). A running console
    /// keeps going; the window shows the link's node when it closes.
    fn apply_link(&mut self, l: config::Link) {
        let user = l.user.clone().unwrap_or_else(|| self.s.user.clone());
        let mut form = ui::Form::new(&l.node, &user, l.profile.as_deref().unwrap_or_default());
        form.want_vm = Some(l.vm);
        self.form = form;
        self.auto_open = true;
        if self.mode == Mode::Connect {
            self.api = None;
        }
    }

    /// The line over the picture: a running transfer, else a recent
    /// message.
    fn toast_text(&self) -> Option<(String, bool)> {
        if self.mode != Mode::Console || self.files.open {
            return None;
        }
        if let Some(t) = self
            .files
            .transfers
            .iter()
            .rev()
            .find(|t| t.state == filesui::State::Running)
        {
            return Some((t.line(), false));
        }
        (!self.notice.is_empty()
            && self.notice_at.elapsed() < Duration::from_secs(self.s.files_notice_secs))
        .then(|| (self.notice.clone(), self.notice_error))
    }

    fn present(&mut self) {
        let scale = self.ui_scale();
        let guest_size = self.display_size();
        let toast = self.toast_text();
        let (Some(w), Some(surf)) = (self.window.as_ref(), self.surface.as_mut()) else {
            return;
        };
        let size = w.inner_size();
        let (Some(dw), Some(dh)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return;
        };
        if surf.resize(dw, dh).is_err() {
            return;
        }
        let Ok(mut buf) = surf.buffer_mut() else {
            return;
        };
        if self.mode == Mode::Connect {
            let (cw, ch) = (dw.get() as i32, dh.get() as i32);
            self.layout = ui::Layout::new(&self.form, cw, ch, scale);
            ui::draw(
                &self.form,
                &self.layout,
                &mut ui::Canvas {
                    px: &mut buf,
                    w: cw,
                    h: ch,
                },
            );
            let _ = buf.present();
            return;
        }
        self.quality_height = self.quality.height(scale).min(dh.get() as i32 / 2);
        let (cw, chh) = (dw.get() as i32, dh.get() as i32);
        let pic = (self.pic.3 > 0).then(|| compose::Pic {
            y: &self.pic.0,
            u: &self.pic.1,
            v: &self.pic.2,
            w: self.pic.3,
            h: self.pic.4,
        });
        let who = {
            let (text, _, name) = self.frame.parts();
            format!("{text} ({name})")
        };
        let question = self.asks.front().map(|a| compose::Question {
            ask: a,
            who: &who,
            more: self.asks.len() - 1,
        });
        let (usb, files) = (&mut self.usb, &mut self.files);
        let (usb_open, files_open) = (usb.open, files.open);
        let out = compose::compose(
            &mut buf,
            dw.get() as usize,
            dh.get() as usize,
            scale,
            &self.frame,
            pic.as_ref(),
            &self.quality,
            self.quality_height,
            question.as_ref(),
            // the guest's cursor is drawn by `compose` inside the picture rectangle, and not under the client's own windows
            if usb_open || files_open {
                &self.no_cursor
            } else {
                &self.guest_cursor
            },
            guest_size,
            &mut |canvas, _| {
                if usb.open {
                    usb.draw(canvas, scale);
                } else if files.open {
                    files.resize(cw, chh, scale);
                    files.draw(canvas);
                } else if let Some((t, err)) = &toast {
                    filesui::draw_toast(canvas, scale, t, *err);
                }
            },
        );
        self.shown = out.shown;
        self.geom = out.geometry;
        self.quality_y = out.quality.0;
        self.ask_ui = out.ask;
        let _ = buf.present();
        self.update_cursor_visibility();
    }

    /// The user's answer to the first open question: sent to the node, which delivers (or not) and checks that this user may answer.
    fn answer_ask(&mut self, allow: bool) {
        let Some(a) = self.asks.take_front() else {
            return;
        };
        if let Some(api) = self.api.clone() {
            let (vm, proxy) = (self.s.vm.clone(), self.proxy.clone());
            self.rt.spawn(async move {
                let r = ask::answer(&api, &vm, &a.id, allow).await;
                let _ = proxy.send_event(UserEvent::AskAnswered(r));
            });
        } else {
            self.say(
                "The answer could not be sent: no connection to the node (no).".into(),
                true,
            );
        }
        self.present();
    }

    fn say(&mut self, text: String, error: bool) {
        self.notice = text;
        self.notice_error = error;
        self.notice_at = Instant::now();
        self.title();
    }

    fn send_files(&self, c: horcrux_console_client::files::FileCmd) {
        self.send(ToSession::Files(c));
    }

    /// Open or close the Files window. Opening takes the keyboard and the
    /// mouse from the guest: held keys are released there first.
    fn set_files_open(&mut self, on: bool) {
        if on == self.files.open {
            return;
        }
        if on {
            if self.captured {
                self.set_capture(false);
            }
            let held: Vec<String> = self.down.drain().collect();
            for k in held {
                self.send(ToSession::Key(k, false));
            }
            let buttons: Vec<u32> = self.guest_buttons.drain().collect();
            for b in buttons {
                self.send(ToSession::Button(b, false));
            }
        }
        if let Some(c) = self.files.set_open(on) {
            self.send_files(c);
        }
        self.present();
    }

    fn files_act(&mut self, a: filesui::Act) {
        match a {
            filesui::Act::None => {}
            filesui::Act::Close => self.set_files_open(false),
            filesui::Act::List(p) => {
                let c = self.files.list_cmd(p);
                self.send_files(c);
            }
            filesui::Act::Download(p) => {
                let dir = self.s.download_path();
                if let Err(e) = std::fs::create_dir_all(&dir) {
                    self.say(format!("Cannot save to {}: {e}", dir.display()), true);
                } else {
                    let c = self.files.download_cmd(&p, dir);
                    self.send_files(c);
                }
            }
        }
        self.present();
    }

    /// Dropped files wait for the guest folder they go to.
    fn flush_drops(&mut self) {
        let Some(dir) = self.files.upload_target(self.s.upload_folder()) else {
            return;
        };
        for f in std::mem::take(&mut self.drops) {
            let c = self.files.upload_cmd(f, dir.clone());
            self.send_files(c);
        }
        self.present();
    }

    fn dropped(&mut self, path: PathBuf) {
        if !self.files.allowed {
            self.say(
                "This session does not allow files (VM.Console.Files)".into(),
                true,
            );
            self.set_files_open(true);
            return;
        }
        self.drops.push(path);
        self.flush_drops();
    }

    fn file_event(&mut self, ev: FileEvent) {
        let root_probe =
            matches!(&ev, FileEvent::Listing { req, .. } if *req == filesui::RESOLVE_REQ);
        match self.files.on_event(&ev) {
            filesui::Note::None => {}
            filesui::Note::Text(t) => {
                let err = matches!(ev, FileEvent::Failed { .. });
                self.say(t, err);
            }
            filesui::Note::Refresh(t) => {
                self.say(t, false);
                if self.files.open {
                    let p = self.files.path().to_string();
                    let c = self.files.list_cmd(p);
                    self.send_files(c);
                }
            }
            filesui::Note::Print { name, path } => {
                let mut t = format!("Printed in the guest: {name}, saved to {}", path.display());
                if self.s.open_print_jobs {
                    if let Err(e) = open_with_system(&path) {
                        t = format!("{t} (cannot open it: {e})");
                    }
                }
                self.say(t, false);
            }
        }
        if root_probe {
            self.flush_drops();
        }
        self.present();
    }

    /// Keys while the Files window is open (it has the keyboard).
    fn files_key(&mut self, ev: &winit::event::KeyEvent) {
        if ev.state != ElementState::Pressed {
            return;
        }
        for k in self.ui_key(ev) {
            let a = self.files.key(k);
            self.files_act(a);
        }
        self.present();
    }

    fn guest_xy(&self, x: f64, y: f64) -> Option<(i32, i32)> {
        let r = self.shown;
        let (gw, gh) = self.display_size();
        if r.w == 0 || gw == 0 || gh == 0 {
            return None;
        }
        let gx = ((x - r.x as f64) * gw as f64 / r.w as f64).clamp(0.0, gw as f64 - 1.0);
        let gy = ((y - r.y as f64) * gh as f64 / r.h as f64).clamp(0.0, gh as f64 - 1.0);
        Some((gx as i32, gy as i32))
    }

    fn send_display(&self) {
        let hz = if self.s.refresh_hz > 0 {
            self.s.refresh_hz
        } else {
            self.window
                .as_ref()
                .and_then(|w| w.current_monitor())
                .and_then(|m| m.refresh_rate_millihertz())
                .map(|m| m.div_ceil(1000))
                .unwrap_or(60)
        };
        self.send(ToSession::Ctl(json!({"t": "display", "refresh_hz": hz})));
    }

    fn start_gamepads(&mut self) {
        if self.gamepads_started || !self.s.gamepads {
            return;
        }
        self.gamepads_started = true;
        let pads = self.pads.clone();
        let n = gamepad::spawn(
            move |p| {
                if let Some(to) = pads.lock().ok().and_then(|g| g.clone()) {
                    let _ = to.send(ToSession::Pad(p.bytes()));
                }
            },
            self.s.gamepad_poll_hz,
        );
        tracing::info!("{n} gamepad(s)");
    }

    /// A session is up: switch the window to the console.
    fn begin_console(&mut self, st: session::Started, s: Settings) {
        let dec = match Decoder::open(&decoder_config(&s)) {
            Ok(d) => d,
            Err(e) => {
                let _ = st.to.send(ToSession::Bye);
                self.fail(format!("H.264 decoder: {e}"));
                return;
            }
        };
        tracing::info!("decoder: {}", dec.describe());
        self.s = s;
        let frame = st.frame.clone();
        tracing::info!("frame: {}", frame.line());
        self.mic_sender = Some(st.mic);
        self.mic_allowed = false;
        forward(st.from, self.proxy.clone());
        if let Ok(mut g) = self.pads.lock() {
            *g = (!frame.hides_picture()).then(|| st.to.clone());
        }
        self.to = Some(st.to);
        self.dec = Some(dec);
        self.pic = (vec![], vec![], vec![], 0, 0);
        self.mode = Mode::Console;
        self.files.reset();
        self.guest_cursor = cursor::Cursor::default();
        self.guest_size = (0, 0);
        self.guest_input = false;
        self.quality = quality::Quality::default();
        self.guest_buttons.clear();
        self.down.clear();
        self.drops.clear();
        self.notice.clear();
        self.frame = frame;
        self.asks.clear();
        self.ask_ui = None;
        self.status = "connecting".into();
        self.send_display();
        self.start_gamepads();
        self.title();
        self.present();
    }

    fn audio_volume(&self) -> u8 {
        if self.s.audio_muted {
            0
        } else {
            self.s.audio_volume
        }
    }

    fn audio_key(&mut self, key: KeyCode, repeat: bool) -> bool {
        match key {
            KeyCode::KeyM if self.mic_allowed => {
                if !repeat {
                    if self.mic_stream.take().is_none() {
                        if let Some(sender) = &self.mic_sender {
                            match audio::microphone(sender.clone()) {
                                Ok(stream) => self.mic_stream = Some(stream),
                                Err(e) => self.say(format!("Microphone: {e}"), true),
                            }
                        }
                    }
                    self.title();
                }
            }
            KeyCode::KeyS | KeyCode::ArrowUp | KeyCode::ArrowDown if self.playback.is_some() => {
                if key == KeyCode::KeyS {
                    if !repeat {
                        self.s.audio_muted = !self.s.audio_muted;
                    }
                } else {
                    self.s.audio_muted = false;
                    self.s.audio_volume = if key == KeyCode::ArrowUp {
                        self.s.audio_volume.saturating_add(10).min(100)
                    } else {
                        self.s.audio_volume.saturating_sub(10)
                    };
                }
                let volume = self.audio_volume();
                if let Some(playback) = &self.playback {
                    playback.volume(volume);
                }
                let text = if self.s.audio_muted {
                    "Audio muted".into()
                } else {
                    format!("Audio volume: {volume}%")
                };
                self.say(text, false);
            }
            _ => return false,
        }
        true
    }

    fn end_console(&mut self, why: String) {
        if self.captured {
            self.set_capture(false);
        }
        if let Ok(mut g) = self.pads.lock() {
            *g = None;
        }
        self.to = None;
        self.frame = Frame::None;
        self.asks.clear();
        self.ask_ui = None;
        self.dec = None;
        self.playback = None;
        self.mic_stream = None;
        self.mic_sender = None;
        self.files.reset();
        self.resize_ok = false;
        self.clip_ok = false;
        self.sysclip = None;
        self.usb = usbui::Picker::default();
        self.mode = Mode::Connect;
        self.update_cursor_visibility();
        self.form.busy = false;
        self.form.error = true;
        self.form.status = format!("Console closed: {why}");
        self.title();
        self.present();
    }

    fn fail(&mut self, msg: String) {
        self.form.busy = false;
        self.form.error = true;
        self.form.status = msg;
        self.present();
    }

    fn save_recent(&mut self) {
        if !self.s.remember_connection {
            return;
        }
        if let Some(p) = &self.recent_path {
            if let Err(e) = self.recent.save(p) {
                tracing::warn!("{e}");
            }
        }
    }

    /// The settings for a connection from the window's fields.
    fn window_settings(&mut self) -> Result<Settings, String> {
        let mut s = self.s.clone();
        s.node = norm_node(&self.form.node);
        s.user = self.form.user.trim().to_string();
        s.vm = self
            .form
            .selected_vm()
            .map(|v| v.id.clone())
            .unwrap_or_else(|| "x".into());
        s.profile = self.form.profile_name().into();
        s.validate_target()?;
        self.pinned_from_recent = false;
        if s.ca_file.is_empty() && s.cert_sha256.is_empty() {
            if let Some(fp) = self.recent.trusted.get(&s.node) {
                s.cert_sha256 = fp.clone();
                self.pinned_from_recent = true;
            }
        }
        Ok(s)
    }

    fn connect(&mut self) {
        let s = match self.window_settings() {
            Ok(s) => s,
            Err(e) => return self.fail(e),
        };
        if s.user.is_empty() {
            return self.fail("Enter a user name".into());
        }
        let t = match net::tls(&s.client()) {
            Ok(t) => t,
            Err(e) => return self.fail(e),
        };
        self.form.busy = true;
        self.form.error = false;
        self.form.detail.clear();
        self.form.status = format!("Logging in to {} ...", s.node);
        self.present();
        let pw = self.form.password.clone();
        let proxy = self.proxy.clone();
        let pinned_by_user =
            !s.ca_file.is_empty() || (!s.cert_sha256.is_empty() && !self.pinned_from_recent);
        let from_recent = self.pinned_from_recent;
        self.rt.spawn(async move {
            let r: LoggedIn = async {
                let api = net::Api::login(&s.client(), &t, &pw).await.map_err(|msg| {
                    // offer to trust the certificate only when nothing was
                    // pinned; a pinned one that changed is just refused
                    let fp = t.seen().filter(|_| !pinned_by_user && !from_recent);
                    LoginFail {
                        msg: if fp.is_some() {
                            "The node's certificate is not trusted yet. Compare its SHA-256 with the node (System > Certificates) before trusting it:".into()
                        } else if from_recent && t.seen().is_some() {
                            format!("The node's certificate changed since you trusted it ({msg})")
                        } else {
                            msg
                        },
                        fingerprint: fp,
                    }
                })?;
                let (vms, hidden) = api.console_vms().await.map_err(|msg| LoginFail {
                    msg: format!("VM list: {msg}"),
                    fingerprint: None,
                })?;
                Ok((Arc::new(api), vms, hidden))
            }
            .await;
            let _ = proxy.send_event(UserEvent::LoggedIn(r));
        });
    }

    fn open(&mut self) {
        let (Some(api), Some(vm)) = (self.api.clone(), self.form.selected_vm().cloned()) else {
            return;
        };
        let s = match self.window_settings() {
            Ok(s) => s,
            Err(e) => return self.fail(e),
        };
        self.form.busy = true;
        self.form.error = false;
        self.form.status = format!("Opening {} ...", vm.name);
        self.present();
        let proxy = self.proxy.clone();
        self.rt.spawn(async move {
            let r = session::start(&s.client(), &api).await.map(|st| (st, s));
            let _ = proxy.send_event(UserEvent::Started(Box::new(r)));
        });
    }

    fn act(&mut self, el: &ActiveEventLoop, a: ui::Action) {
        match a {
            ui::Action::None => {}
            ui::Action::Quit => el.exit(),
            ui::Action::Connect => self.connect(),
            ui::Action::Open => self.open(),
            ui::Action::Trust => {
                if let Some(fp) = self.form.untrusted.take() {
                    let node = norm_node(&self.form.node);
                    self.recent.trusted.insert(node, fp);
                    self.save_recent();
                    self.form.detail.clear();
                    self.connect();
                }
            }
        }
        self.present();
    }

    /// Ctrl+Alt+`files_key`: opens and closes the Files window.
    fn files_chord(&self, ev: &winit::event::KeyEvent) -> bool {
        self.mods.control_key()
            && self.mods.alt_key()
            && matches!(ev.physical_key, PhysicalKey::Code(k) if w3c_code(k) == self.s.files_key)
    }

    fn ui_key(&self, ev: &winit::event::KeyEvent) -> Vec<ui::Key> {
        let shift = self.mods.shift_key();
        match &ev.logical_key {
            Key::Named(NamedKey::Tab) if shift => vec![ui::Key::BackTab],
            Key::Named(NamedKey::Tab) => vec![ui::Key::Tab],
            Key::Named(NamedKey::Enter) => vec![ui::Key::Enter],
            Key::Named(NamedKey::Backspace) => vec![ui::Key::Backspace],
            Key::Named(NamedKey::Escape) => vec![ui::Key::Escape],
            Key::Named(NamedKey::ArrowUp) => vec![ui::Key::Up],
            Key::Named(NamedKey::ArrowDown) => vec![ui::Key::Down],
            Key::Named(NamedKey::ArrowLeft) => vec![ui::Key::Left],
            Key::Named(NamedKey::ArrowRight) => vec![ui::Key::Right],
            _ => ev
                .text
                .as_ref()
                .map(|t| t.chars().map(ui::Key::Char).collect())
                .unwrap_or_default(),
        }
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let title = if self.mode == Mode::Connect {
            "Horcrux Console - connect".to_string()
        } else {
            format!("{} - Horcrux Console", self.s.vm)
        };
        let mut attrs = Window::default_attributes()
            .with_title(title)
            .with_inner_size(winit::dpi::LogicalSize::new(self.s.width, self.s.height));
        if self.s.fullscreen && self.mode == Mode::Console {
            attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(None)));
        }
        let w = match el.create_window(attrs) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                eprintln!("window: {e}");
                el.exit();
                return;
            }
        };
        // a window bigger than the screen hides its own controls: shrink it
        // to 90 % of the monitor (the settings' size stays the upper bound)
        // and move it so it is wholly on that monitor (systems place new
        // windows cascaded, which pushed a large window off the screen)
        if w.fullscreen().is_none() {
            if let Some(mon) = w.current_monitor() {
                let (mp, ms) = (mon.position(), mon.size());
                let (is, os) = (w.inner_size(), w.outer_size());
                let fit = fit_on_monitor(
                    (mp.x, mp.y, ms.width, ms.height),
                    w.outer_position().ok().map(|p| (p.x, p.y)),
                    (is.width, is.height),
                    (os.width, os.height),
                );
                if let Some((iw, ih)) = fit.inner {
                    let _ = w.request_inner_size(winit::dpi::PhysicalSize::new(iw, ih));
                }
                if let Some((x, y)) = fit.position {
                    w.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
                }
            }
        }
        let ctx = match softbuffer::Context::new(w.clone()) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("display connection: {e}");
                el.exit();
                return;
            }
        };
        match softbuffer::Surface::new(&ctx, w.clone()) {
            Ok(s) => self.surface = Some(s),
            Err(e) => {
                eprintln!("window surface: {e}");
                el.exit();
                return;
            }
        }
        self.window = Some(w);
        if self.mode == Mode::Console {
            self.send_display();
            self.status = "connecting".into();
        }
        self.title();
        self.present();
    }

    fn user_event(&mut self, el: &ActiveEventLoop, ev: UserEvent) {
        let m = match ev {
            UserEvent::LoggedIn(r) => {
                self.form.busy = false;
                match r {
                    Ok((api, vms, hidden)) => {
                        let n = vms.len();
                        self.api = Some(api);
                        self.form.set_vms(vms, hidden);
                        self.form.error = false;
                        self.form.detail.clear();
                        self.form.status = format!(
                            "Logged in as {} - {n} VM{} can be shown",
                            self.form.user.trim(),
                            if n == 1 { "" } else { "s" }
                        );
                        self.recent.node = norm_node(&self.form.node);
                        self.recent.user = self.form.user.trim().into();
                        self.save_recent();
                        let wanted = self.form.want_vm.clone();
                        if self.auto_open
                            && wanted.is_some()
                            && self
                                .form
                                .selected_vm()
                                .map(|v| Some(&v.id) == wanted.as_ref())
                                == Some(true)
                        {
                            self.auto_open = false;
                            self.open();
                        }
                    }
                    Err(f) => {
                        self.form.error = true;
                        self.form.status = f.msg;
                        self.form.detail = f.fingerprint.clone().unwrap_or_default();
                        self.form.untrusted = f.fingerprint;
                        if self.form.untrusted.is_some() {
                            self.form.focus = Some(ui::Field::Trust);
                        }
                    }
                }
                self.present();
                return;
            }
            UserEvent::AskAnswered(a) => {
                match a {
                    ask::Answer::Sent(_) => {}
                    ask::Answer::OnlyOwner => self.say(ask::ONLY_OWNER.into(), true),
                    ask::Answer::Failed(e) => self.say(
                        format!("The answer was not delivered ({e}); it stays a no."),
                        true,
                    ),
                }
                self.present();
                return;
            }
            UserEvent::Started(r) => {
                self.form.busy = false;
                match *r {
                    Ok((st, s)) => {
                        self.recent.vm = s.vm.clone();
                        self.recent.profile = s.profile.clone();
                        self.save_recent();
                        self.from_window = true;
                        self.begin_console(st, s);
                    }
                    Err(e) => self.fail(e),
                }
                return;
            }
            #[cfg(target_os = "macos")]
            UserEvent::Link(url) => {
                match config::parse_link(&url) {
                    Ok(l) => self.apply_link(l),
                    Err(e) => {
                        tracing::warn!("refused link: {e}");
                        if self.mode == Mode::Connect {
                            self.form.error = true;
                            self.form.status = format!("Link refused: {e}");
                        }
                    }
                }
                self.present();
                return;
            }
            UserEvent::Session(m) => m,
        };
        match m {
            FromSession::Frame(au, _) => {
                let Some(dec) = self.dec.as_mut() else { return };
                let mut got = None;
                match dec.decode(&au, |p| {
                    let (w, h) = (p.width, p.height);
                    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
                    let mut y = vec![0u8; w * h];
                    let mut u = vec![0u8; cw * ch];
                    let mut v = vec![0u8; cw * ch];
                    for r in 0..h {
                        y[r * w..(r + 1) * w]
                            .copy_from_slice(&p.y[r * p.y_stride..r * p.y_stride + w]);
                    }
                    for r in 0..ch {
                        u[r * cw..(r + 1) * cw]
                            .copy_from_slice(&p.u[r * p.u_stride..r * p.u_stride + cw]);
                        v[r * cw..(r + 1) * cw]
                            .copy_from_slice(&p.v[r * p.v_stride..r * p.v_stride + cw]);
                    }
                    got = Some((y, u, v, w, h));
                }) {
                    Ok(_) => {
                        if let Some(p) = got {
                            self.pic = p;
                            self.frames += 1;
                            self.present();
                        }
                    }
                    Err(_) => self.send(ToSession::Keyframe),
                }
                if self.title_at.elapsed() > Duration::from_secs(1) {
                    self.title_at = Instant::now();
                    self.status = format!("{}x{} {} fps", self.pic.3, self.pic.4, self.frames);
                    self.frames = 0;
                    self.title();
                }
            }
            FromSession::Connected => {
                self.status = "connected".into();
                self.title();
            }
            FromSession::Ctl(v) => {
                if matches!(v["t"].as_str(), Some("hello" | "layout" | "source")) {
                    let (w, h) = (
                        v["width"].as_u64().unwrap_or(0),
                        v["height"].as_u64().unwrap_or(0),
                    );
                    if w > 0 && h > 0 {
                        self.guest_size = (w as usize, h as usize);
                    }
                }
                if v["t"] == "hello" {
                    self.mic_allowed = v["microphone"] == true;
                    if !self.mic_allowed {
                        self.mic_stream = None;
                    }
                    if v["audio"] == true && self.playback.is_none() {
                        match audio::Playback::open(self.audio_volume()) {
                            Ok(out) => self.playback = Some(out),
                            Err(e) => self.say(format!("Audio output: {e}"), true),
                        }
                    }
                    let available = v["quality"].as_bool().unwrap_or(false);
                    if available && !self.quality.available && self.quality.manual() {
                        self.send(ToSession::Ctl(self.quality.message()));
                    }
                    self.quality.available = available;
                    self.guest_input = v["input"].as_bool().unwrap_or(false);
                    self.usb.allowed = v["usb"].as_bool().unwrap_or(false);
                    if !self.usb.allowed {
                        self.usb.detach();
                    }
                    // guest tools can take raw relative motion
                    self.relative_ok = v["relative"].as_bool().unwrap_or(false);
                    // the node records this session: shown in the title
                    self.recording = v["recording"].as_bool().unwrap_or(false);
                    self.sync_hello(&v);
                    if self.files.set_hello(v["files"].as_bool().unwrap_or(false)) {
                        // what the guest's root holds decides where drops go
                        self.send_files(horcrux_console_client::files::FileCmd::List {
                            req: filesui::RESOLVE_REQ,
                            path: String::new(),
                        });
                    }
                    self.title();
                    self.present();
                } else if v["t"] == "ask" {
                    // from the node only (the guest has no way onto this channel)
                    if self.asks.push(&v, Instant::now()) {
                        self.present();
                    }
                } else if v["t"] == "guest_layout" {
                    if let Some(m) = v["monitors"].get(0) {
                        if let (Some(w), Some(h)) = (m["width"].as_u64(), m["height"].as_u64()) {
                            self.resize.guest_size(w as u32, h as u32);
                        }
                    }
                } else if v["t"] == "usb-error" {
                    let message = v["message"].as_str().unwrap_or("USB redirection failed");
                    self.usb.error(message);
                    self.say(message.into(), true);
                    self.present();
                } else if v["t"] == "disabled" {
                    self.guest_cursor = cursor::Cursor::default();
                    self.present();
                } else if v["t"] == "reconnecting" {
                    self.usb.allowed = false;
                    self.usb.detach();
                    self.mic_allowed = false;
                    self.mic_stream = None;
                    if let Some(playback) = &mut self.playback {
                        playback.reset();
                    }
                    self.guest_cursor = cursor::Cursor::default();
                    self.guest_size = (0, 0);
                    self.quality.available = false;
                    self.present();
                    // transfers on the lost connection do not finish
                    self.files.abort_running("connection lost");
                    // the guest's node failed or the guest moved: the
                    // session comes back by itself on its new node
                    self.status = format!(
                        "reconnecting ({})",
                        v["reason"].as_str().unwrap_or("connection lost")
                    );
                    self.title();
                } else if v["t"] == "resumed" {
                    self.status = match v["node"].as_str() {
                        Some(n) if !n.is_empty() => format!("connected (on {n})"),
                        _ => "connected".into(),
                    };
                    self.send_display();
                    self.send(ToSession::Keyframe);
                    self.resize.reset();
                    self.clip.reset();
                    self.note_window_size();
                    self.title();
                }
            }
            FromSession::File(ev) => self.file_event(ev),
            FromSession::Clip(v) => {
                if self.clip_ok {
                    if let Some(mut c) = self.sysclip.take() {
                        let out = clipboard::step(&mut self.clip, c.as_mut(), Some(&v));
                        self.sysclip = Some(c);
                        if let Some(t) = out {
                            self.send(ToSession::Clip(t));
                        }
                    }
                }
            }
            FromSession::Cursor(v) => {
                self.guest_cursor.update(&v);
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            FromSession::Audio(packet, at) => {
                if at.elapsed() < Duration::from_millis(100) {
                    if let Some(playback) = &mut self.playback {
                        playback.packet(&packet);
                    }
                }
            }
            FromSession::Closed(r) => {
                eprintln!("console closed: {r}");
                if self.from_window {
                    self.end_console(r);
                } else {
                    el.exit();
                }
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, ev: WindowEvent) {
        match ev {
            WindowEvent::CloseRequested => {
                self.send(ToSession::Bye);
                el.exit();
                return;
            }
            WindowEvent::Resized(sz) => {
                if self.resize_ok && self.mode == Mode::Console {
                    self.resize.window_size(sz.width, sz.height, Instant::now());
                }
                self.present();
                return;
            }
            WindowEvent::RedrawRequested => {
                self.present();
                return;
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                self.present();
                return;
            }
            WindowEvent::ModifiersChanged(m) => {
                self.mods = m.state();
                return;
            }
            WindowEvent::CursorEntered { .. } => self.pointer_inside = true,
            WindowEvent::CursorLeft { .. } => {
                self.pointer_inside = false;
                self.update_cursor_visibility();
            }
            _ => {}
        }
        if self.mode == Mode::Connect {
            match ev {
                WindowEvent::KeyboardInput { event, .. }
                    if event.state == ElementState::Pressed =>
                {
                    for k in self.ui_key(&event) {
                        let a = self.form.key(k);
                        self.act(el, a);
                    }
                    self.present();
                }
                WindowEvent::CursorMoved { position, .. } => {
                    self.cursor = (position.x, position.y);
                }
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    button: MouseButton::Left,
                    ..
                } => {
                    let a = self.form.click(
                        self.cursor.0 as i32,
                        self.cursor.1 as i32,
                        &self.layout.clone(),
                    );
                    self.act(el, a);
                    self.present();
                }
                _ => {}
            }
            return;
        }
        if cfg!(target_os = "linux") && !self.files.open {
            if let WindowEvent::KeyboardInput { event, .. } = &ev {
                if event.physical_key == PhysicalKey::Code(KeyCode::KeyU)
                    && event.state == ElementState::Pressed
                    && self.mods.control_key()
                    && self.mods.alt_key()
                {
                    if !event.repeat {
                        self.usb.open = !self.usb.open;
                        if self.usb.open {
                            self.set_capture(false);
                            for key in std::mem::take(&mut self.down) {
                                self.send(ToSession::Key(key, false));
                            }
                            self.usb.refresh();
                        }
                        self.present();
                    }
                    return;
                }
            }
        }
        if self.usb.open {
            match ev {
                WindowEvent::KeyboardInput { event, .. }
                    if event.state == ElementState::Pressed =>
                {
                    if let PhysicalKey::Code(key) = event.physical_key {
                        match key {
                            KeyCode::Escape => self.usb.open = false,
                            KeyCode::ArrowUp => self.usb.move_selection(-1),
                            KeyCode::ArrowDown => self.usb.move_selection(1),
                            KeyCode::KeyR if !event.repeat => self.usb.refresh(),
                            KeyCode::Enter if !event.repeat => self.usb.activate(self.to.as_ref()),
                            _ => {}
                        }
                    }
                    self.present();
                }
                WindowEvent::CursorMoved { position, .. } => self.cursor = (position.x, position.y),
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    button: MouseButton::Left,
                    ..
                } => {
                    self.usb.click(self.cursor.0 as i32, self.cursor.1 as i32);
                    self.present();
                }
                _ => {}
            }
            return;
        }
        if let WindowEvent::DroppedFile(p) = ev {
            self.dropped(p);
            return;
        }
        if self.files.open {
            // the Files window has the keyboard and the mouse: nothing
            // reaches the guest
            match ev {
                WindowEvent::KeyboardInput { event, .. } => {
                    let chord = event.state == ElementState::Pressed
                        && !event.repeat
                        && self.files_chord(&event);
                    if chord {
                        self.set_files_open(false);
                    } else {
                        self.files_key(&event);
                    }
                }
                WindowEvent::CursorMoved { position, .. } => {
                    self.cursor = (position.x, position.y);
                }
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    button: MouseButton::Left,
                    ..
                } => {
                    let a = self.files.click(self.cursor.0 as i32, self.cursor.1 as i32);
                    self.files_act(a);
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    let dy = match delta {
                        MouseScrollDelta::LineDelta(_, y) => -y.signum() as i32 * 3,
                        MouseScrollDelta::PixelDelta(p) => -p.y.signum() as i32 * 3,
                    };
                    self.files.wheel(dy);
                    self.present();
                }
                _ => {}
            }
            return;
        }
        match ev {
            WindowEvent::Focused(false) => {
                if self.captured {
                    self.set_capture(false);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                // The node's question has the keyboard: Enter and Escape say no, only the chord Ctrl+Shift+Y says yes (a click on
                // Allow does too). Nothing else reaches the guest, so typing in the guest when a question appears cannot answer it.
                if !self.asks.is_empty() {
                    if let PhysicalKey::Code(k) = event.physical_key {
                        let code = w3c_code(k);
                        if event.state == ElementState::Pressed && !event.repeat {
                            if matches!(k, KeyCode::Escape | KeyCode::Enter | KeyCode::NumpadEnter)
                            {
                                self.answer_ask(false);
                            } else if k == KeyCode::KeyY
                                && self.mods.control_key()
                                && self.mods.shift_key()
                            {
                                self.answer_ask(true);
                            }
                        } else if event.state == ElementState::Released && self.down.remove(&code) {
                            self.send(ToSession::Key(code, false));
                        }
                    }
                    return;
                }
                if self.files_chord(&event) && event.state == ElementState::Pressed {
                    if !event.repeat {
                        self.set_files_open(true);
                    }
                    return;
                }
                if let PhysicalKey::Code(k) = event.physical_key {
                    if self.mods.control_key()
                        && self.mods.alt_key()
                        && event.state == ElementState::Pressed
                        && self.audio_key(k, event.repeat)
                    {
                        return;
                    }
                    let code = w3c_code(k);
                    if self.captured
                        && code == self.s.release_key
                        && event.state == ElementState::Pressed
                    {
                        self.set_capture(false);
                        return;
                    }
                    if event.repeat {
                        return;
                    }
                    let pressed = event.state == ElementState::Pressed;
                    if pressed {
                        self.down.insert(code.clone());
                    } else if !self.down.remove(&code) {
                        // the guest never saw it pressed (the Files
                        // window had the keyboard)
                        return;
                    }
                    self.send(ToSession::Key(code, pressed));
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x, position.y);
                self.pointer_inside = true;
                if !self.captured && self.guest_input && self.in_picture_rect() {
                    if let Some((x, y)) = self.guest_xy(position.x, position.y) {
                        self.send(ToSession::Motion(1, x, y));
                        self.guest_cursor.move_to(x, y);
                        if self.guest_cursor.replaces_host() {
                            if let Some(w) = &self.window {
                                w.request_redraw();
                            }
                        }
                    }
                }
                self.update_cursor_visibility();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let b = match button {
                    MouseButton::Left => 0,
                    MouseButton::Middle => 1,
                    MouseButton::Right => 2,
                    MouseButton::Back => 3,
                    MouseButton::Forward => 4,
                    MouseButton::Other(n) => n as u32,
                };
                let pressed = state == ElementState::Pressed;
                if !pressed {
                    if self.guest_buttons.remove(&b) {
                        self.send(ToSession::Button(b, false));
                    }
                    return;
                }
                // the node's question: only a click on one of its buttons answers it
                if button == MouseButton::Left {
                    if let Some((region, hit)) = self.ask_ui {
                        match hit.click(region, self.cursor.0 as i32, self.cursor.1 as i32) {
                            askui::Click::Allow => {
                                self.answer_ask(true);
                                return;
                            }
                            askui::Click::Deny => {
                                self.answer_ask(false);
                                return;
                            }
                            askui::Click::Box => return,
                            askui::Click::Outside => {}
                        }
                    }
                }
                let over_quality = self.quality_height > 0
                    && self.cursor.1 >= f64::from(self.quality_y)
                    && self.cursor.1 < f64::from(self.quality_y + self.quality_height);
                if !self.captured && over_quality {
                    if let Some(w) = &self.window {
                        if matches!(button, MouseButton::Left | MouseButton::Right)
                            && self.quality.click(
                                self.cursor.0 as i32,
                                w.inner_size().width as i32,
                                button == MouseButton::Right,
                            )
                        {
                            self.send(ToSession::Ctl(self.quality.message()));
                            self.present();
                        }
                    }
                    return;
                }
                // the label bar, the frame strips and the question box are never the guest's
                if !self.captured && !self.in_picture_rect() {
                    return;
                }
                let want_capture = !self.frame.hides_picture()
                    && match self.s.relative_mouse.as_str() {
                        "on" => true,
                        "auto" => self.relative_ok,
                        _ => false,
                    };
                if state == ElementState::Pressed && !self.captured && want_capture {
                    self.set_capture(true);
                }
                self.guest_buttons.insert(b);
                self.send(ToSession::Button(b, true));
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if !self.captured && !self.in_picture_rect() {
                    return;
                }
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x.signum() as i32, -y.signum() as i32),
                    MouseScrollDelta::PixelDelta(p) => (p.x.signum() as i32, -p.y.signum() as i32),
                };
                self.send(ToSession::Wheel(dx, dy));
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if self.usb.poll() {
            self.present();
        }
        let mut tick = self.sync_tick();
        if self.usb.running() {
            let poll = Instant::now() + Duration::from_millis(250);
            tick = Some(tick.map_or(poll, |t| t.min(poll)));
        }
        // a message over the picture ends by itself
        let hold =
            !self.notice.is_empty() && self.mode == Mode::Console && self.files.running() == 0;
        let mut wake = tick;
        if hold {
            let end = self.notice_at + Duration::from_secs(self.s.files_notice_secs);
            if Instant::now() >= end {
                self.notice.clear();
                self.title();
                self.present();
            } else {
                wake = Some(wake.map_or(end, |w| w.min(end)));
            }
        }
        if self.asks.expire(Instant::now()) {
            self.present();
        }
        if let Some(a) = self.asks.front() {
            let end = a.at + ask::TTL;
            wake = Some(wake.map_or(end, |w| w.min(end)));
        }
        match wake {
            Some(at) => el.set_control_flow(ControlFlow::WaitUntil(at)),
            None => el.set_control_flow(ControlFlow::Wait),
        }
    }

    fn device_event(&mut self, _el: &ActiveEventLoop, _id: DeviceId, ev: DeviceEvent) {
        // raw, unaccelerated motion while the mouse is captured (WM_INPUT
        // on Windows, XInput2 raw events / relative-pointer on Linux,
        // CGEvent deltas on macOS)
        if let DeviceEvent::MouseMotion { delta } = ev {
            if self.captured {
                self.send(ToSession::Motion(
                    2,
                    delta.0.round() as i32,
                    delta.1.round() as i32,
                ));
            }
        }
    }
}

/// Open a file with the system's default application (a print job's PDF).
/// The viewer runs on its own; nothing waits for it.
fn open_with_system(path: &std::path::Path) -> Result<(), String> {
    let mut cmd = if cfg!(windows) {
        // explorer opens the file with its default application and does
        // not interpret the name
        std::process::Command::new("explorer.exe")
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else {
        std::process::Command::new("xdg-open")
    };
    let mut child = cmd
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn forward(rx: std::sync::mpsc::Receiver<FromSession>, proxy: EventLoopProxy<UserEvent>) {
    std::thread::spawn(move || {
        while let Ok(m) = rx.recv() {
            let end = matches!(m, FromSession::Closed(_));
            if proxy.send_event(UserEvent::Session(m)).is_err() || end {
                return;
            }
        }
    });
}

/// Windows: the program is a window application, so a command-line start
/// (headless runs, --print-defaults, --help, errors) attaches to the
/// console it was started from; redirected output keeps its handles.
#[cfg(windows)]
fn attach_console() {
    use windows::Win32::System::Console::{
        AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
    };
    // SAFETY: plain console API calls.
    unsafe {
        let redirected = GetStdHandle(STD_OUTPUT_HANDLE)
            .map(|h| !h.is_invalid() && !h.0.is_null())
            .unwrap_or(false);
        if !redirected {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(not(windows))]
fn attach_console() {}

fn main() {
    attach_console();
    let args = Args::parse();
    if args.print_defaults {
        print!(
            "{}",
            toml::to_string(&Settings::default()).expect("defaults serialize")
        );
        return;
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let code = match real_main(args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("horcrux-console: {e}");
            1
        }
    };
    std::process::exit(code);
}

/// `--self-test`: decode the built-in test stream with the configured
/// decoder; when the GPU's decoder fails, say whether the software decoder
/// works (then `hardware_decode = false` is the fix).
fn self_test(s: &Settings) -> Result<(), String> {
    let c = decoder_config(s);
    match decoder::self_test(&c) {
        Ok(m) => {
            println!(
                "horcrux-console {}: self-test ok: {m}",
                env!("CARGO_PKG_VERSION")
            );
            Ok(())
        }
        Err(e) => {
            let hint = if cfg!(windows) {
                "Windows decodes H.264 with Media Foundation: on Windows N editions install the Media Feature Pack"
            } else if cfg!(target_os = "macos") {
                "macOS decodes H.264 with VideoToolbox"
            } else {
                "install FFmpeg's libavcodec with an H.264 decoder (or OpenH264 for Fedora's ffmpeg-free)"
            };
            let soft = if c.hardware && cfg!(any(windows, target_os = "macos")) {
                let sw = decoder::Config {
                    hardware: false,
                    ..c.clone()
                };
                match decoder::self_test(&sw) {
                    Ok(m) => format!("; the software decoder works ({m}): set hardware_decode = false in the settings"),
                    Err(e2) => format!("; the software decoder fails too: {e2}"),
                }
            } else {
                String::new()
            };
            Err(format!(
                "self-test: the system H.264 decoder does not work: {e}{soft} ({hint})"
            ))
        }
    }
}

fn real_main(args: Args) -> Result<(), String> {
    let s = Settings::load(&args)?;
    if args.self_test {
        return self_test(&s);
    }
    let link = args.url.as_deref().map(config::parse_link).transpose()?;
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?,
    );
    if args.list_sessions || args.end_session.is_some() {
        s.validate()?;
        let pw = match env_password(&s) {
            Some(p) => p,
            None => terminal_password(&s)?,
        };
        let t = net::tls(&s.client())?;
        return rt.block_on(async {
            let api = net::Api::login(&s.client(), &t, &pw).await?;
            if let Some(id) = &args.end_session {
                sessions::end(&api, &s.vm, id).await?;
                println!("{}", json!({"ended": id}));
            }
            if args.list_sessions {
                let rows = sessions::list(&api, &s.vm).await?;
                let out: Vec<Value> = rows
                    .iter()
                    .map(|r| {
                        json!({"id": r.id, "user": r.user, "profile": r.profile, "started": r.started,
                               "connected": r.connected, "video_source": r.video_source,
                               "input_denied": r.input_denied})
                    })
                    .collect();
                println!("{}", json!({"sessions": out}));
            }
            Ok::<(), String>(())
        });
    }
    if args.headless {
        s.validate()?;
        let pw = match env_password(&s) {
            Some(p) => p,
            None => terminal_password(&s)?,
        };
        let mut options = s.client();
        options.audio = args.play_audio;
        options.microphone = args.microphone;
        let t = net::tls(&options)?;
        let (api, st) = rt.block_on(async {
            let api = net::Api::login(&options, &t, &pw).await?;
            let st = session::start(&options, &api).await?;
            Ok::<_, String>((api, st))
        })?;
        let report = headless(&s, &args, &rt, &api, st)?;
        println!("{report}");
        return Ok(());
    }
    let recent_path = Recent::path(Settings::file(&args).as_deref());
    let recent = match (&recent_path, s.remember_connection) {
        (Some(p), true) => Recent::load(p),
        _ => Recent::default(),
    };
    let el = EventLoop::<UserEvent>::with_user_event()
        .build()
        .map_err(|e| e.to_string())?;
    // Connect at once only with a node, a VM and the password in the
    // environment, never for a link (any web page can open one; the
    // window always asks for the password there).
    let direct = link.is_none() && !args.connect_window && s.has_target();
    let direct_pw = if direct { env_password(&s) } else { None };
    let mut app = App {
        s: s.clone(),
        rt: rt.clone(),
        proxy: el.create_proxy(),
        mode: Mode::Connect,
        form: ui::Form::default(),
        layout: ui::Layout::default(),
        recent,
        recent_path,
        api: None,
        from_window: false,
        auto_open: false,
        pinned_from_recent: false,
        window: None,
        surface: None,
        to: None,
        pads: Arc::new(Mutex::new(None)),
        gamepads_started: false,
        dec: None,
        playback: None,
        mic_allowed: false,
        mic_sender: None,
        mic_stream: None,
        pic: (vec![], vec![], vec![], 0, 0),
        shown: yuv::Rect::default(),
        guest_size: (0, 0),
        guest_cursor: cursor::Cursor::default(),
        guest_input: false,
        quality: quality::Quality::default(),
        quality_height: 0,
        guest_buttons: HashSet::new(),
        captured: false,
        relative_ok: false,
        recording: false,
        status: String::new(),
        title_at: Instant::now(),
        frames: 0,
        cursor: (0.0, 0.0),
        pointer_inside: false,
        host_cursor_visible: true,
        mods: ModifiersState::empty(),
        files: filesui::Files::default(),
        usb: usbui::Picker::default(),
        notice: String::new(),
        notice_at: Instant::now(),
        notice_error: false,
        down: HashSet::new(),
        drops: Vec::new(),
        resize: ResizeFollow::new(Duration::from_millis(s.follow_window_delay_ms)),
        resize_ok: false,
        view_only: false,
        clip: ClipSync::new(s.clipboard_max_bytes),
        clip_ok: false,
        sysclip: None,
        clip_polled: Instant::now(),
        frame: Frame::None,
        no_cursor: cursor::Cursor::default(),
        geom: horcrux_console_client::frame::geometry(&Frame::None, 0, 0, 1, 0),
        quality_y: 0,
        asks: AskQueue::default(),
        ask_ui: None,
    };
    if let Some(pw) = direct_pw {
        s.validate()?;
        let t = net::tls(&s.client())?;
        let (api, st) = rt.block_on(async {
            let api = net::Api::login(&s.client(), &t, &pw).await?;
            let st = session::start(&s.client(), &api).await?;
            Ok::<_, String>((api, st))
        })?;
        app.api = Some(Arc::new(api));
        app.frame = st.frame.clone();
        drop(pw);
        let dec = Decoder::open(&decoder_config(&s))?;
        tracing::info!("decoder: {}", dec.describe());
        forward(st.from, el.create_proxy());
        if let Ok(mut g) = app.pads.lock() {
            *g = (!app.frame.hides_picture()).then(|| st.to.clone());
        }
        app.to = Some(st.to);
        app.dec = Some(dec);
        app.mode = Mode::Console;
        app.start_gamepads();
    } else {
        let r = &app.recent;
        let (node, user, profile, vm) = match &link {
            Some(_) => Default::default(),
            None if !s.node.is_empty() => (
                s.node.clone(),
                s.user.clone(),
                s.profile.clone(),
                (!s.vm.is_empty()).then(|| s.vm.clone()),
            ),
            None => (
                r.node.clone(),
                if r.user.is_empty() {
                    s.user.clone()
                } else {
                    r.user.clone()
                },
                r.profile.clone(),
                (!r.vm.is_empty()).then(|| r.vm.clone()),
            ),
        };
        app.auto_open = s.has_target();
        app.form = ui::Form::new(&node, &user, &profile);
        app.form.want_vm = vm;
        if let Some(l) = link {
            app.apply_link(l);
        }
    }
    // macOS hands clicked links to the running app as an Apple Event, not
    // on the command line: install the handler before the event loop runs
    // (the launch's own link arrives while it finishes launching).
    #[cfg(target_os = "macos")]
    macos_link::install(el.create_proxy());
    el.run_app(&mut app).map_err(|e| e.to_string())
}

/// What the user typed for the node, made into `https://host[:port]`
/// (as typed when it cannot be: the connection then says why).
fn norm_node(typed: &str) -> String {
    horcrux_console_client::addr::normalize(typed).unwrap_or_else(|_| typed.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_are_w3c_codes() {
        assert_eq!(w3c_code(KeyCode::KeyA), "KeyA");
        assert_eq!(w3c_code(KeyCode::Digit1), "Digit1");
        assert_eq!(w3c_code(KeyCode::ControlRight), "ControlRight");
        assert_eq!(w3c_code(KeyCode::SuperLeft), "MetaLeft");
        assert_eq!(w3c_code(KeyCode::ArrowUp), "ArrowUp");
        assert_eq!(w3c_code(KeyCode::F11), "F11");
    }

    #[test]
    fn new_windows_fit_on_their_monitor() {
        // the Windows eval VM: 1024x768, default 1280x800 window cascaded to
        // (164, 157) with an 8+31 px frame
        let f = fit_on_monitor(
            (0, 0, 1024, 768),
            Some((164, 157)),
            (1280, 800),
            (1296, 839),
        );
        assert_eq!(f.inner, Some((921, 691)));
        let (x, y) = f.position.unwrap();
        assert_eq!((x, y), ((1024 - 937) / 2, (768 - 730) / 2));
        // fits already: nothing changes
        let f = fit_on_monitor(
            (0, 0, 2560, 1440),
            Some((100, 100)),
            (1280, 800),
            (1296, 839),
        );
        assert_eq!(f, Fit::default());
        // a second monitor to the left (negative coordinates)
        let f = fit_on_monitor(
            (-1920, 0, 1920, 1080),
            Some((-200, 50)),
            (1280, 800),
            (1296, 839),
        );
        assert_eq!(f.inner, None);
        assert_eq!(
            f.position,
            Some((-1920 + (1920 - 1296) / 2, (1080 - 839) / 2))
        );
        // the system does not report positions (Wayland): size only
        let f = fit_on_monitor((0, 0, 1024, 768), None, (1280, 800), (1280, 800));
        assert_eq!((f.inner, f.position), (Some((921, 691)), None));
        assert_eq!(
            fit_on_monitor((0, 0, 0, 0), None, (1, 1), (1, 1)),
            Fit::default()
        );
    }

    #[test]
    fn percentiles() {
        assert_eq!(pct(&mut [], 0.5), None);
        assert_eq!(pct(&mut [3.0, 1.0, 2.0], 0.5), Some(2.0));
        assert_eq!(
            pct(
                &mut [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0],
                0.9
            ),
            Some(9.0)
        );
    }

    #[test]
    fn typing_text() {
        let k = text_keys("Ab1 _\n").unwrap();
        let want: Vec<(String, bool)> = [
            ("KeyA", true),
            ("KeyB", false),
            ("Digit1", false),
            ("Space", false),
            ("Minus", true),
            ("Enter", false),
        ]
        .iter()
        .map(|(c, s)| (c.to_string(), *s))
        .collect();
        assert_eq!(k, want);
        assert_eq!(text_keys(">").unwrap(), vec![("Period".to_string(), true)]);
        assert_eq!(text_keys("\"").unwrap(), vec![("Quote".to_string(), true)]);
        assert_eq!(
            text_keys("\\").unwrap(),
            vec![("Backslash".to_string(), false)]
        );
        assert!(text_keys("\u{e9}").is_err());
        let p = ppm(&[235; 4], &[128], &[128], 2, 2);
        assert!(p.starts_with(b"P6\n2 2\n255\n"));
        assert_eq!(p.len(), 11 + 12);
    }

    #[test]
    fn decoder_settings_pass_through() {
        let s = Settings {
            decoder: "avcodec".into(),
            hardware_decode: false,
            ..Default::default()
        };
        let c = decoder_config(&s);
        assert_eq!((c.backend.as_str(), c.hardware), ("avcodec", false));
        assert_eq!(c.avcodec, s.avcodec);
    }
}

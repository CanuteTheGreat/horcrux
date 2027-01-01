//! Settings of the desktop client: a TOML file with a default for every
//! value, each overridable on the command line. Per-user file:
//! `$XDG_CONFIG_HOME/horcrux/console.toml` (Linux and other Unix),
//! `%APPDATA%\horcrux\console.toml` (Windows),
//! `~/Library/Application Support/horcrux/console.toml` (macOS).
use clap::Parser;
use horcrux_media::decoder::{default_avcodec, default_avutil};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Node URL (`https://host:8006`).
    pub node: String,
    pub user: String,
    /// Environment variable holding the password (asked on the terminal
    /// when it is not set).
    pub password_env: String,
    /// VM to view.
    pub vm: String,
    /// Console profile to ask for (`desktop`, `gaming`, `console`); empty:
    /// the VM's own.
    pub profile: String,
    /// PEM file with the node's CA (System > Certificates > CA, or
    /// `/api/tls/ca.pem`).
    pub ca_file: String,
    /// Or: the SHA-256 fingerprint (hex) of the node's certificate.
    pub cert_sha256: String,
    /// H.264 decoder: `auto` (the system's own: libavcodec on Linux, Media
    /// Foundation on Windows, VideoToolbox on macOS), `avcodec`,
    /// `mediafoundation` or `videotoolbox`.
    pub decoder: String,
    /// Decode on the GPU where the decoder can (DXVA, VideoToolbox).
    pub hardware_decode: bool,
    /// `avcodec` decoder: FFmpeg libraries, tried in order.
    pub avcodec: Vec<String>,
    pub avutil: Vec<String>,
    /// Key that releases a captured mouse (W3C `code` name).
    pub release_key: String,
    /// Mouse capture with raw relative motion: `auto` (gaming profile with
    /// guest tools: on click), `on`, `off`.
    pub relative_mouse: String,
    pub fullscreen: bool,
    pub audio_volume: u8,
    pub audio_muted: bool,
    pub gamepads: bool,
    /// How often gamepads are read where the system is polled (XInput on
    /// Windows, GameController on macOS); Linux reads evdev events.
    pub gamepad_poll_hz: u32,
    /// Refresh rate reported to the node (frames are paced to it); 0: the
    /// monitor's.
    pub refresh_hz: u32,
    /// Initial window size.
    pub width: u32,
    pub height: u32,
    /// Milliseconds to wait for the relay or the media connection.
    pub connect_timeout_ms: u64,
    /// Connection window: remember the last node, user, VM and profile (and
    /// certificates trusted there) in `recent.toml` next to this file.
    pub remember_connection: bool,
    /// Connection window text size (1-4); 0: from the monitor's scale.
    pub ui_scale: u32,
    /// Where files downloaded from the guest go; empty: the user's
    /// Downloads folder.
    pub download_dir: String,
    /// Where the guest printer's jobs (PDF) are saved; empty: `download_dir`.
    pub print_dir: String,
    /// Open a received print job with the system's viewer.
    pub open_print_jobs: bool,
    /// Guest folder (relative to the guest's file root) that dropped files
    /// are uploaded to; empty: `Downloads` if the guest root has it, else
    /// the root.
    pub upload_dir: String,
    /// Key (W3C `code` name) that opens the Files window together with
    /// Ctrl and Alt.
    pub files_key: String,
    /// Seconds a file or print message stays over the picture (running
    /// transfers stay until they end).
    pub files_notice_secs: u64,
    /// Text clipboard sync with the guest (needs the guest tools and
    /// VM.Console.Clipboard; the session's hello says whether it is on).
    pub clipboard: bool,
    /// Largest clipboard text sent to the guest, in bytes.
    pub clipboard_max_bytes: usize,
    /// The guest's display follows the window size (dynamic resolution;
    /// needs the guest tools and VM.Console.Input).
    pub follow_window: bool,
    /// How long the window must keep its size before the guest is asked to
    /// change its display (ms).
    pub follow_window_delay_ms: u64,
    /// Open sessions view-only (watch without input, microphone or USB).
    pub view_only: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            node: String::new(),
            user: "root".into(),
            password_env: "HORCRUX_PASSWORD".into(),
            vm: String::new(),
            profile: String::new(),
            ca_file: String::new(),
            cert_sha256: String::new(),
            decoder: "auto".into(),
            hardware_decode: true,
            avcodec: default_avcodec(),
            avutil: default_avutil(),
            release_key: "ControlRight".into(),
            relative_mouse: "auto".into(),
            fullscreen: false,
            audio_volume: 100,
            audio_muted: false,
            gamepads: true,
            gamepad_poll_hz: 250,
            refresh_hz: 0,
            width: 1280,
            height: 800,
            connect_timeout_ms: 15_000,
            remember_connection: true,
            ui_scale: 0,
            download_dir: String::new(),
            print_dir: String::new(),
            open_print_jobs: true,
            upload_dir: String::new(),
            files_key: "KeyF".into(),
            files_notice_secs: 6,
            clipboard: true,
            clipboard_max_bytes: 1 << 20,
            follow_window: true,
            follow_window_delay_ms: 400,
            view_only: false,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "horcrux-console",
    version,
    about = "Horcrux Console desktop client"
)]
pub struct Args {
    /// Settings file (TOML).
    #[arg(long)]
    pub config: Option<String>,
    #[arg(long)]
    pub node: Option<String>,
    #[arg(long)]
    pub user: Option<String>,
    #[arg(long)]
    pub vm: Option<String>,
    #[arg(long)]
    pub profile: Option<String>,
    #[arg(long)]
    pub ca_file: Option<String>,
    #[arg(long)]
    pub cert_sha256: Option<String>,
    #[arg(long)]
    pub fullscreen: bool,
    #[arg(long)]
    pub relative_mouse: Option<String>,
    #[arg(long)]
    pub refresh_hz: Option<u32>,
    /// Guest audio volume (0–100).
    #[arg(long)]
    pub volume: Option<u8>,
    /// Start with guest audio muted.
    #[arg(long)]
    pub mute: bool,
    /// Headless: play the guest audio on the default output device.
    #[arg(long, requires = "headless")]
    pub play_audio: bool,
    /// Headless: share the default microphone when the node permits it.
    #[arg(long, requires = "headless")]
    pub microphone: bool,
    /// Where downloads from the guest are saved.
    #[arg(long)]
    pub download_dir: Option<String>,
    /// Where guest print jobs are saved.
    #[arg(long)]
    pub print_dir: Option<String>,
    /// Guest folder that dropped files are uploaded to.
    #[arg(long)]
    pub upload_dir: Option<String>,
    /// Open received print jobs with the system's viewer (true/false).
    #[arg(long)]
    pub open_print_jobs: Option<bool>,
    /// No window: connect, decode, run the scripted checks below, print a
    /// JSON report (CI e2e and diagnostics).
    #[arg(long)]
    pub headless: bool,
    /// Headless Linux: redirect a local USB device by bus-address (e.g. 1-4).
    #[arg(long, requires = "headless")]
    pub usb_device: Option<String>,
    /// Headless: keystroke trials (key-to-picture latency).
    #[arg(long, default_value_t = 0)]
    pub trials: u32,
    /// Headless: seconds to run before the trials.
    #[arg(long, default_value_t = 5)]
    pub warmup_secs: u64,
    /// Headless: also send one gamepad state and one relative motion.
    #[arg(long)]
    pub exercise_input: bool,
    /// Headless: type this text (US layout; a newline or `\n` is Enter) after the
    /// warm-up, before the trials (e.g. to log in on a test guest).
    #[arg(long)]
    pub type_text: Option<String>,
    /// Headless: write the last decoded picture to this file (PPM).
    #[arg(long)]
    pub snapshot: Option<String>,
    /// Headless: write the whole WINDOW as the viewer would draw it (picture inside the frame, label bar, frame strips, the
    /// node's open question) to this file (PPM); `--window-size WxH`, default 1280x800, UI scale 1.
    #[arg(long)]
    pub window_snapshot: Option<String>,
    #[arg(long, default_value = "1280x800")]
    pub window_size: String,
    /// Headless: after the trials, stay connected this many seconds,
    /// riding out lost sessions (they are re-established on the guest's
    /// node: cluster failover or migration) and report each resume.
    #[arg(long, default_value_t = 0)]
    pub hold_secs: u64,
    /// Headless: stop holding once this many resumes brought pictures
    /// again (0 = hold the whole time).
    #[arg(long, default_value_t = 0)]
    pub hold_until_resumes: u32,
    /// Headless: list this guest folder ("" = the file root) and report it.
    #[arg(long)]
    pub files_list: Option<String>,
    /// Headless: upload LOCAL into the guest folder GUESTDIR (`LOCAL:GUESTDIR`,
    /// repeatable).
    #[arg(long)]
    pub upload: Vec<String>,
    /// Headless: download GUESTPATH into the local folder LOCALDIR
    /// (`GUESTPATH:LOCALDIR`, repeatable).
    #[arg(long)]
    pub download: Vec<String>,
    /// Headless: wait up to this many seconds for one guest print job.
    #[arg(long, default_value_t = 0)]
    pub wait_print: u64,
    /// Headless: seconds to wait for each file transfer or listing.
    #[arg(long, default_value_t = 120)]
    pub files_timeout_secs: u64,
    /// Open the session view-only: watch the guest without sending input.
    #[arg(long)]
    pub view_only: bool,
    /// List the console sessions of --vm that this user may see (JSON) and exit.
    #[arg(long)]
    pub list_sessions: bool,
    /// End console session ID of --vm and exit (your own; others need VM.PowerMgmt).
    #[arg(long)]
    pub end_session: Option<String>,
    /// Headless: put this text on the guest's clipboard (hello.clipboard
    /// must be true) and report it.
    #[arg(long)]
    pub clip_send: Option<String>,
    /// Headless: wait up to this many seconds for the guest's clipboard
    /// text and report what arrived (`clipboard.received`).
    #[arg(long, default_value_t = 0)]
    pub clip_wait: u64,
    /// Headless sync checks: how many seconds to wait for the guest tools' channels (the node's newer hello) after the session's
    /// first hello. A slow guest (Windows under nested virtualisation) links the tools later than a Linux one.
    #[arg(long, default_value_t = 12)]
    pub tools_wait_secs: u64,
    /// Headless `--keys`: milliseconds to let the guest act after each key step (a Run box opens, a copy lands).
    #[arg(long, default_value_t = 700)]
    pub keys_settle_ms: u64,
    /// Headless: how to answer the node's questions (policy `ask`) about the clipboard and files: `allow`, `deny`, `none` (no answer, as
    /// a closed viewer), or a list such as `deny,allow` (first one no, then yes; the last one repeats). The report has `asks` and
    /// `ask_results`.
    #[arg(long, default_value = "none")]
    pub ask_answer: String,
    /// Headless: ask the guest for a display of WIDTHxHEIGHT and report the
    /// layout the guest answered with (`resize`).
    #[arg(long)]
    pub resize: Option<String>,
    /// Headless, with `--clip-send/--clip-wait/--resize`: key steps run after
    /// `--clip-send` and before `--clip-wait`, separated by `;`: a chord such
    /// as `ControlLeft+KeyA` (W3C key codes, pressed in order, released in
    /// reverse) or `text:hello` (typed).
    #[arg(long)]
    pub keys: Option<String>,
    /// Print the default settings file and exit.
    #[arg(long)]
    pub print_defaults: bool,
    /// Decode a built-in test stream with the system H.264 decoder (the
    /// `decoder` setting) and exit: 0 = the console can show pictures on
    /// this machine, 1 = it cannot (the message says why). No node needed.
    #[arg(long)]
    pub self_test: bool,
    /// Always open the connection window (even when node and vm are set).
    #[arg(long)]
    pub connect_window: bool,
    /// A `horcrux-console://HOST[:PORT]/VM?profile=P&user=U` link (the web
    /// UI's "Open in the desktop app"): fills in the connection window,
    /// which then asks for the password.
    pub url: Option<String>,
}

/// The per-user settings directory (`horcrux` under the system's place
/// for application settings).
pub fn settings_dir() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join("Library").join("Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    }?;
    Some(base.join("horcrux"))
}

/// The user's Downloads folder: `XDG_DOWNLOAD_DIR` (environment, then
/// `user-dirs.dirs`) on Linux and other Unix, `Downloads` in the home
/// folder elsewhere; the system's temporary folder without a home.
pub fn default_download_dir() -> std::path::PathBuf {
    use std::path::PathBuf;
    let home = if cfg!(windows) {
        std::env::var_os("USERPROFILE")
    } else {
        std::env::var_os("HOME")
    }
    .map(PathBuf::from);
    if cfg!(all(unix, not(target_os = "macos"))) {
        if let Some(d) = std::env::var_os("XDG_DOWNLOAD_DIR").map(PathBuf::from) {
            if d.is_absolute() {
                return d;
            }
        }
        if let Some(h) = &home {
            let cfg = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| h.join(".config"));
            if let Ok(t) = std::fs::read_to_string(cfg.join("user-dirs.dirs")) {
                if let Some(d) = xdg_download_from(&t, h) {
                    return d;
                }
            }
        }
    }
    match home {
        Some(h) => h.join("Downloads"),
        // no home: a private folder of ours (a folder in the shared temporary folder under a fixed name could be
        // made, or be replaced by a link, by any other user); if even that cannot be made, the current folder
        None => horcrux_private_tmp::named_scratch_dir("console-downloads")
            .unwrap_or_else(|_| PathBuf::from(".")),
    }
}

/// `XDG_DOWNLOAD_DIR="$HOME/Downloads"` from a `user-dirs.dirs` file.
fn xdg_download_from(text: &str, home: &std::path::Path) -> Option<std::path::PathBuf> {
    let line = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("XDG_DOWNLOAD_DIR="))?;
    let v = line.trim().trim_matches('"');
    let p = match v.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => std::path::PathBuf::from(v),
    };
    (p.is_absolute() && p != home).then_some(p)
}

pub fn default_path() -> Option<std::path::PathBuf> {
    Some(settings_dir()?.join("console.toml"))
}

pub use horcrux_console_client::link::{parse_link, vm_id_ok, Link};

/// The connection window's memory (`recent.toml`): last connection and
/// certificates the user chose to trust, per node.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Recent {
    pub node: String,
    pub user: String,
    pub vm: String,
    pub profile: String,
    /// node URL -> SHA-256 fingerprint the user trusted.
    pub trusted: std::collections::BTreeMap<String, String>,
}

impl Recent {
    pub fn path(settings_file: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
        match settings_file {
            Some(p) => Some(p.with_file_name("recent.toml")),
            None => Some(settings_dir()?.join("recent.toml")),
        }
    }
    pub fn load(path: &std::path::Path) -> Recent {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, path: &std::path::Path) -> Result<(), String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, toml::to_string(self).map_err(|e| e.to_string())?)
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
    }
}

impl Settings {
    /// What the shared client core needs from these settings.
    pub fn client(&self) -> horcrux_console_client::Options {
        horcrux_console_client::Options {
            node: self.node.clone(),
            user: self.user.clone(),
            vm: self.vm.clone(),
            profile: self.profile.clone(),
            ca_file: self.ca_file.clone(),
            ca_pem: Vec::new(),
            cert_sha256: self.cert_sha256.clone(),
            connect_timeout_ms: self.connect_timeout_ms,
            audio: true,
            microphone: true,
            print_dir: self.print_path().to_string_lossy().into_owned(),
            view_only: self.view_only,
        }
    }

    /// The folder downloads go to.
    pub fn download_path(&self) -> std::path::PathBuf {
        if self.download_dir.is_empty() {
            default_download_dir()
        } else {
            self.download_dir.clone().into()
        }
    }

    /// The folder print jobs are saved to.
    pub fn print_path(&self) -> std::path::PathBuf {
        if self.print_dir.is_empty() {
            self.download_path()
        } else {
            self.print_dir.clone().into()
        }
    }

    /// The guest folder dropped files go to when it is set (no `/` at the
    /// ends); `None`: decided from the guest's root listing.
    pub fn upload_folder(&self) -> Option<String> {
        let d = self.upload_dir.trim().trim_matches('/');
        (!d.is_empty()).then(|| d.to_string())
    }

    pub fn load(args: &Args) -> Result<Settings, String> {
        let mut s = match Self::file(args) {
            Some(p) if p.exists() => {
                let text =
                    std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
                toml::from_str::<Settings>(&text).map_err(|e| format!("{}: {e}", p.display()))?
            }
            Some(p) if args.config.is_some() => {
                return Err(format!("{}: no such file", p.display()))
            }
            _ => Settings::default(),
        };
        let set = |dst: &mut String, v: &Option<String>| {
            if let Some(v) = v {
                *dst = v.clone();
            }
        };
        set(&mut s.node, &args.node);
        set(&mut s.user, &args.user);
        set(&mut s.vm, &args.vm);
        set(&mut s.profile, &args.profile);
        set(&mut s.ca_file, &args.ca_file);
        set(&mut s.cert_sha256, &args.cert_sha256);
        set(&mut s.relative_mouse, &args.relative_mouse);
        if args.view_only {
            s.view_only = true;
        }
        set(&mut s.download_dir, &args.download_dir);
        set(&mut s.print_dir, &args.print_dir);
        set(&mut s.upload_dir, &args.upload_dir);
        if let Some(b) = args.open_print_jobs {
            s.open_print_jobs = b;
        }
        if let Some(volume) = args.volume {
            s.audio_volume = volume;
        }
        s.audio_muted |= args.mute;
        if args.fullscreen {
            s.fullscreen = true;
        }
        if let Some(r) = args.refresh_hz {
            s.refresh_hz = r;
        }
        s.validate_values()?;
        Ok(s)
    }

    /// Where the settings were read from (or would be).
    pub fn file(args: &Args) -> Option<std::path::PathBuf> {
        args.config
            .clone()
            .map(std::path::PathBuf::from)
            .or_else(default_path)
    }

    /// Node and VM are set: connect without the window.
    pub fn has_target(&self) -> bool {
        !self.node.is_empty() && !self.vm.is_empty()
    }

    /// Everything, including a node and a VM to connect to.
    pub fn validate(&self) -> Result<(), String> {
        self.validate_target()?;
        self.validate_values()
    }

    pub fn validate_target(&self) -> Result<(), String> {
        horcrux_console_client::addr::parse(&self.node)?;
        if !vm_id_ok(&self.vm) {
            return Err("vm must be a VM id".into());
        }
        Ok(())
    }

    /// The values that have to be right whether or not a target is set.
    pub fn validate_values(&self) -> Result<(), String> {
        if self.audio_volume > 100 {
            return Err("audio_volume must be 0 to 100".into());
        }
        if !self.vm.is_empty() && !vm_id_ok(&self.vm) {
            return Err("vm must be a VM id".into());
        }
        if !["auto", "avcodec", "mediafoundation", "videotoolbox"].contains(&self.decoder.as_str())
        {
            return Err("decoder must be auto, avcodec, mediafoundation or videotoolbox".into());
        }
        if self.gamepad_poll_hz == 0 || self.gamepad_poll_hz > 1000 {
            return Err("gamepad_poll_hz must be 1 to 1000".into());
        }
        if self.ui_scale > 4 {
            return Err("ui_scale must be 0 (auto) to 4".into());
        }
        if !["", "desktop", "gaming", "console"].contains(&self.profile.as_str()) {
            return Err("profile must be desktop, gaming or console".into());
        }
        if !["auto", "on", "off"].contains(&self.relative_mouse.as_str()) {
            return Err("relative_mouse must be auto, on or off".into());
        }
        if !self.cert_sha256.is_empty()
            && (self.cert_sha256.replace(':', "").len() != 64
                || !self
                    .cert_sha256
                    .replace(':', "")
                    .chars()
                    .all(|c| c.is_ascii_hexdigit()))
        {
            return Err("cert_sha256 must be 64 hex digits".into());
        }
        let up = self.upload_dir.trim_matches('/');
        if up.contains('\\') || up.split('/').any(|p| p == ".." || p == ".") || up.contains("//") {
            return Err("upload_dir must be a folder inside the guest's file root".into());
        }
        if self.files_key.is_empty() || !self.files_key.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err("files_key must be a key name such as KeyF".into());
        }
        if self.clipboard_max_bytes == 0 || self.clipboard_max_bytes > (64 << 20) {
            return Err("clipboard_max_bytes must be 1 to 67108864".into());
        }
        if self.follow_window_delay_ms < 50 || self.follow_window_delay_ms > 10_000 {
            return Err("follow_window_delay_ms must be 50 to 10000".into());
        }
        if self.files_notice_secs == 0 || self.files_notice_secs > 3600 {
            return Err("files_notice_secs must be 1 to 3600".into());
        }
        if self.refresh_hz > 1000 || self.width < 64 || self.height < 64 {
            return Err("refresh_hz at most 1000, width/height at least 64".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The packaged example (packaging/linux/horcrux-console.toml) is the
    /// defaults: regenerate it with `horcrux-console --print-defaults`.
    #[test]
    fn packaged_example_is_the_defaults() {
        let text = include_str!("../../packaging/linux/horcrux-console.toml");
        let body: String = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            toml::from_str::<Settings>(&body).unwrap(),
            Settings::default()
        );
        assert_eq!(
            body.trim(),
            toml::to_string(&Settings::default()).unwrap().trim()
        );
    }

    #[test]
    fn defaults_round_trip_and_validate() {
        let d = Settings::default();
        let t = toml::to_string(&d).unwrap();
        assert_eq!(toml::from_str::<Settings>(&t).unwrap(), d);
        let mut s = d.clone();
        assert!(s.validate().is_err(), "no node");
        s.node = "https://n:8006".into();
        s.vm = "vm-1".into();
        assert!(s.validate().is_ok());
        s.cert_sha256 = "zz".into();
        assert!(s.validate().is_err());
        s.cert_sha256 = "ab".repeat(32);
        assert!(s.validate().is_ok());
        s.relative_mouse = "maybe".into();
        assert!(s.validate().is_err());
        // a partial file keeps the other defaults
        let p: Settings = toml::from_str("node = \"https://x\"\nvm = \"a\"\n").unwrap();
        assert_eq!(p.release_key, "ControlRight");
        // values are checked without a target (connection window start)
        let mut w = Settings::default();
        assert!(w.validate_values().is_ok() && !w.has_target());
        w.decoder = "ffmpeg.dll".into();
        assert!(w.validate_values().is_err());
        w.decoder = "mediafoundation".into();
        w.gamepad_poll_hz = 0;
        assert!(w.validate_values().is_err());
    }

    #[test]
    fn files_settings_defaults_and_overrides() {
        let d = Settings::default();
        assert!(d.download_dir.is_empty() && d.print_dir.is_empty());
        assert!(d.open_print_jobs && d.upload_dir.is_empty());
        assert_eq!((d.files_key.as_str(), d.files_notice_secs), ("KeyF", 6));
        // print jobs follow the downloads folder unless set
        assert_eq!(d.print_path(), d.download_path());
        assert_eq!(d.client().print_dir, d.download_path().to_string_lossy());
        let mut s = d.clone();
        s.download_dir = "/data/dl".into();
        assert_eq!(s.download_path(), std::path::PathBuf::from("/data/dl"));
        assert_eq!(s.print_path(), std::path::PathBuf::from("/data/dl"));
        s.print_dir = "/data/pr".into();
        assert_eq!(s.client().print_dir, "/data/pr");
        assert_eq!(s.upload_folder(), None);
        s.upload_dir = "/in/box/".into();
        assert_eq!(s.upload_folder().as_deref(), Some("in/box"));
        assert!(s.validate_values().is_ok());
        for bad in ["..", "a/../b", "a\\b", "a//b"] {
            s.upload_dir = bad.into();
            assert!(s.validate_values().is_err(), "{bad}");
        }
        s.upload_dir.clear();
        s.files_key = "Ctrl+F".into();
        assert!(s.validate_values().is_err());
        // command line wins over the file
        let a = Args::parse_from([
            "horcrux-console",
            "--download-dir",
            "/x",
            "--print-dir",
            "/y",
            "--upload-dir",
            "Up",
            "--open-print-jobs",
            "false",
            "--config",
            "/nonexistent/console.toml",
        ]);
        assert!(Settings::load(&a).is_err(), "named file must exist");
        let a = Args::parse_from([
            "horcrux-console",
            "--download-dir",
            "/x",
            "--print-dir",
            "/y",
            "--upload-dir",
            "Up",
            "--open-print-jobs",
            "false",
        ]);
        let s = Settings::load(&a).unwrap();
        assert_eq!(
            (
                s.download_dir.as_str(),
                s.print_dir.as_str(),
                s.upload_dir.as_str()
            ),
            ("/x", "/y", "Up")
        );
        assert!(!s.open_print_jobs);
    }

    #[test]
    fn xdg_user_dirs() {
        // absolute paths need a drive letter on Windows
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let home_buf = std::path::Path::new(root).join("home").join("u");
        let home = home_buf.as_path();
        let t = "XDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Herunterladen\"\n";
        assert_eq!(xdg_download_from(t, home), Some(home.join("Herunterladen")));
        let mnt = std::path::Path::new(root).join("mnt");
        assert_eq!(
            xdg_download_from(&format!("XDG_DOWNLOAD_DIR=\"{}\"\n", mnt.display()), home),
            Some(mnt)
        );
        // "$HOME/" means the home folder itself: not a downloads folder
        assert_eq!(
            xdg_download_from("XDG_DOWNLOAD_DIR=\"$HOME/\"\n", home),
            None
        );
        assert_eq!(xdg_download_from("", home), None);
    }

    #[test]
    fn console_links() {
        let l = parse_link("horcrux-console://node.example:8006/vm-101?profile=gaming&user=alice")
            .unwrap();
        assert_eq!(
            l,
            Link {
                node: "https://node.example:8006".into(),
                vm: "vm-101".into(),
                profile: Some("gaming".into()),
                user: Some("alice".into()),
            }
        );
        let l = parse_link("horcrux-console://[fd00::1]:8006/a_b.c/").unwrap();
        assert_eq!(
            (l.node.as_str(), l.vm.as_str()),
            ("https://[fd00::1]:8006", "a_b.c")
        );
        assert_eq!(
            parse_link("horcrux-console://n/v?user=bob%40corp")
                .unwrap()
                .user,
            Some("bob@corp".into())
        );
        for bad in [
            "https://n/v",
            "horcrux-console://n",
            "horcrux-console://n/",
            "horcrux-console://u:p@n/v",
            "horcrux-console://n/v#x",
            "horcrux-console://n/v?password=x",
            "horcrux-console://n/v?profile=evil",
            "horcrux-console://n/v/../w",
            "horcrux-console://n/v%2F..",
            "horcrux-console://n/v?user=a%2",
            "horcrux-console://n/v?user=a%20b",
        ] {
            assert!(parse_link(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn recent_round_trip() {
        let dir = std::env::temp_dir().join(format!("hxc-recent-{}", std::process::id()));
        let p = dir.join("recent.toml");
        assert_eq!(Recent::load(&p), Recent::default());
        let mut r = Recent {
            node: "https://n:8006".into(),
            vm: "v".into(),
            ..Default::default()
        };
        r.trusted.insert("https://n:8006".into(), "ab".repeat(32));
        r.save(&p).unwrap();
        assert_eq!(Recent::load(&p), r);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            Recent::path(Some(std::path::Path::new("/x/console.toml"))),
            Some(std::path::PathBuf::from("/x/recent.toml"))
        );
    }
}

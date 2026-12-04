//! Guest tools settings. Defaults here; `key = value` lines in the config
//! file override them; `--key value` / `--key=value` flags override both.
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct Config {
    /// Guest-tools port path. Linux: `/dev/virtio-ports/<name>`; Windows:
    /// `\\.\Global\<name>`.
    pub port: String,
    /// Connect over TCP instead (development and tests): `host:port`.
    pub connect: Option<String>,
    /// Listen on a Unix socket for the node instead of opening the port
    /// (system containers: the node reaches the agent through an Incus/LXD
    /// `proxy` device). `auto` (default): listen on [`DEFAULT_LISTEN`] when
    /// there is no guest-tools port and the agent runs in a container;
    /// `off`; or a socket path. One node connection at a time; each is one
    /// session. Resolved once at start ([`Config::resolve_listen`]).
    pub listen: String,
    /// How input is injected: `auto` (XTEST in listen mode or without
    /// /dev/uinput, else uinput), `uinput` (never in a container: uinput
    /// devices belong to the host kernel) or `xtest` (the X server's XTEST
    /// extension: reaches only that display).
    pub input_backend: String,
    /// X display to capture and inject into (`:0`); empty = the graphical
    /// session found (a process carrying DISPLAY, else the first live
    /// socket in /tmp/.X11-unix).
    pub x_display: String,
    /// Xauthority file for that display; empty = the X server's own
    /// `-auth` file, else none (servers without access control).
    pub x_authority: String,
    /// FFmpeg used for capture/encode on Linux (and the software fallback).
    pub ffmpeg: String,
    /// Capture method: `auto`, `kmsgrab`, `x11grab` (Linux), `dxgi`
    /// (Windows Desktop Duplication), `idd` (Horcrux virtual display).
    pub capture: String,
    /// Encoder: `auto` (hardware first), `software`, or a backend name
    /// (`vaapi`, `nvenc`, `qsv`, `amf`, `mediafoundation`).
    pub encoder: String,
    /// DRM card for kmsgrab (Linux).
    pub drm_card: String,
    /// VA-API render node (Linux).
    pub vaapi_device: String,
    /// x264 preset for the software encoder.
    pub x264_preset: String,
    /// Clipboard poll interval (ms) where the platform has no change event.
    pub clipboard_poll_ms: u64,
    /// Largest clipboard text sent (bytes); the node's limit also applies.
    pub clipboard_max_bytes: usize,
    /// Audio capture source. Linux: `default` or a PulseAudio/PipeWire
    /// source name. Windows: `default` (the default render endpoint, followed
    /// when it changes), an endpoint ID, or part of an endpoint's name.
    pub audio_source: String,
    /// Opus bitrate (kbit/s) when the node's StartAudio leaves it at 0.
    pub audio_bitrate_kbps: u32,
    /// Windows: Opus application (`lowdelay` = restricted low delay,
    /// `audio`, `voip`).
    pub audio_opus_application: String,
    /// Windows: WASAPI shared-mode buffer length (ms).
    pub audio_buffer_ms: u64,
    /// Windows: capture poll interval (ms).
    pub audio_poll_ms: u64,
    /// Windows: no samples from the endpoint for this long (ms) = idle, and
    /// silence is sent so the stream keeps its frame cadence.
    pub audio_idle_ms: u64,
    /// Windows: longest gap (ms) filled with silence at once; older time is
    /// skipped (after a stall).
    pub audio_max_fill_ms: u64,
    /// Windows: wait before reopening an endpoint that failed or vanished (ms).
    pub audio_retry_ms: u64,
    /// Windows: how often the default render endpoint is re-checked (ms).
    pub audio_device_check_ms: u64,
    /// Wait between reconnect attempts (ms).
    pub reconnect_ms: u64,
    /// Windows: largest single write to the virtio-serial port (bytes);
    /// larger messages go out in pieces (vioser fails writes spanning more
    /// pages than its ring has descriptors).
    pub port_write_max: u64,
    /// Windows: wait before retrying a write the port refused because its
    /// ring was full (ms).
    pub port_busy_wait_ms: u64,
    /// Windows: attempts per write piece before the connection is dropped.
    pub port_busy_tries: u64,
    /// Windows: an already open port handle inherited from the service
    /// (set by the service on the agent it launches; 0 = open `port`).
    pub port_handle: u64,
    /// Windows: a write the port has not taken after this long (ms) is
    /// cancelled and the message dropped (the node is not connected).
    pub port_write_timeout_ms: u64,
    /// Stop after one connection (tests).
    pub once: bool,
    /// Print the capability report and exit.
    pub print_caps: bool,
    /// List installed guest packages as JSON and exit (for VM vulnerability
    /// scanning of a running guest).
    pub inventory: bool,
    /// Name given to the virtual input devices.
    pub input_device_name: String,
    /// Offer the node keyboard, buttons and absolute pointer through the
    /// tools' own input devices (Linux uinput; the node then prefers them
    /// over QEMU's emulated keyboard while the tools run).
    pub offer_input: bool,
    /// Windows: run as a service that launches the agent in the console session.
    pub service: bool,
    /// Windows: BGRA->NV12 conversion threads (0 = up to 4, by CPU count).
    pub convert_threads: usize,
    /// Windows: GDI capture poll interval (ms).
    pub gdi_poll_ms: u64,
    /// Windows: idle wait for a changed frame before re-checking requests (ms).
    pub idle_poll_ms: u64,
    /// Windows: H.264 profile (`baseline`, `main`, `high`).
    pub h264_profile: String,
    /// Windows: longest wait for an asynchronous (hardware) MFT output (ms).
    pub mf_output_wait_ms: u64,
    /// Windows: how long StartVideo waits for capture + encoder init (ms).
    pub video_start_timeout_ms: u64,
    /// Windows: wheel scale in percent (negative inverts).
    pub wheel_scale_pct: i32,
    /// Windows: wait after a display mode change before reporting the layout (ms).
    pub layout_settle_ms: u64,
    /// Windows service: how often the console session is checked (ms).
    pub service_poll_ms: u64,
    /// Windows service: also run the agent (as SYSTEM) at the login screen.
    pub service_login_screen: bool,
    /// Write raw frames into the Horcrux frame ring (ivshmem) while a
    /// same-host viewer watches.
    pub shm_frames: bool,
    /// How often the frame ring is checked for a reader (ms).
    pub shm_poll_ms: u64,
    /// A reader whose clock stamp has not moved for this long is gone (ms).
    pub shm_reader_timeout_ms: u64,
    /// Linux: PCI sysfs directory searched for the ivshmem device.
    pub shm_pci_dir: String,
    /// Map the frame ring write-combined (Linux `resource2_wc` when the
    /// kernel offers it, the IVSHMEM driver's write-combined mode on
    /// Windows): the default uncached BAR mapping makes every frame write
    /// slow on hosts that honour the guest's memory types (AMD).
    pub shm_write_combine: bool,
    /// Windows: IVSHMEM driver device interface path override (empty =
    /// enumerate the driver's interface class).
    pub shm_device: String,
    /// Windows: print the frame ring writer's rate and per-frame capture and
    /// write times to stderr every this many seconds (0 = off).
    pub shm_stats_secs: u64,
    /// One-shot action instead of the service loop (`--hibernate-status`,
    /// `--hibernate-setup`, `--hibernate-enable`, `--hibernate`).
    pub action: Option<HibernateAction>,
    /// Does the install step (`--hibernate-setup`) prepare the guest for
    /// hibernation (swap/hiberfil, resume device)?
    pub hibernate_at_install: bool,
    /// Linux: command that hibernates the guest (split on spaces); empty =
    /// the first of systemctl / loginctl / pm-hibernate / s2disk found.
    pub hibernate_command: String,
    /// Wait between answering the host and starting the hibernate, so the
    /// answer is delivered before the guest freezes.
    pub hibernate_delay_ms: u64,
    /// Swap (Linux) the guest must have, as a percentage of its RAM; also
    /// the size of the swap file created by `--hibernate-enable`.
    pub hibernate_swap_pct: u64,
    /// Linux: swap file created when no active swap is big enough.
    pub hibernate_swapfile: String,
    /// Windows: hiberfil.sys size in percent of RAM (`powercfg /h /size`);
    /// 0 = leave the Windows default.
    pub hibernate_hiberfile_pct: u64,
    /// Linux: marker left by `--hibernate-enable` until the guest has been
    /// restarted with the new boot configuration.
    pub hibernate_pending_file: String,
    /// Windows: Horcrux virtual display (hxidd) use: `auto` (when the node
    /// asks for it: the guest's GPU has no monitor or no outputs), `on`
    /// (layouts always go to virtual monitors) or `off` (never; the
    /// installer then creates no virtual display adapter).
    pub virtual_display: String,
    /// Windows: modes every virtual monitor offers besides the one asked
    /// for (`WxH@HZ`, comma-separated; HZ may be fractional).
    pub virtual_display_modes: String,
    /// Windows: refresh rate for a layout monitor that names none (Hz).
    pub virtual_display_default_hz: u32,
    /// Windows: most virtual monitors created for a layout.
    pub virtual_display_max_monitors: usize,
    /// Windows: the virtual monitors come back at boot / on the sign-in screen.
    pub virtual_display_persist: bool,
    /// Windows: make the first virtual monitor the primary display.
    pub virtual_display_primary: bool,
    /// Windows: how long a layout waits for new virtual monitors (ms).
    pub virtual_display_wait_ms: u64,
    /// Windows: virtual gamepads created by `--drivers install`.
    pub gamepads: u32,
    /// Windows: directory holding the driver packages (default: `drivers`
    /// next to the agent).
    pub drivers_dir: String,
    /// Windows: subject (CN) of the per-guest driver signing certificate.
    pub driver_cert_subject: String,
    /// Windows: wait for a new software device to be created (ms).
    pub driver_device_timeout_ms: u64,
    /// Windows: `install`, `remove` or `status` of the guest drivers, then exit.
    pub drivers: Option<String>,
    /// Apply this layout (`WxH@HZ[,WxH@HZ...]`), print the result and exit (tests).
    pub layout: Option<String>,
    /// Drive virtual gamepad 0 through a fixed sequence and exit (tests).
    pub gamepad_test: bool,
    /// File and drive redirection (C5): list, download and upload files
    /// under `files_root` when the node allows it for the session.
    pub files: bool,
    /// `auto` (Linux: the home of the user of the active graphical session,
    /// else the first regular user's home, else root's; Windows: the
    /// profile of the user the agent runs as) or a directory.
    pub files_root: String,
    /// A sender that gets no acknowledgement for this long (ms) gives the
    /// transfer up.
    pub file_stall_ms: u64,
    /// Printer redirection: print jobs of the Horcrux printer go to the
    /// client.
    pub print: bool,
    /// Where the Horcrux printer leaves finished jobs (Linux: the CUPS
    /// backend `horcrux`; Windows: the printer's file port).
    pub print_spool: String,
    /// Name of the printer the tools add (Windows) or that the package
    /// adds (Linux, `lpadmin`).
    pub print_printer_name: String,
    /// How often the spool is checked for finished jobs (ms).
    pub print_poll_ms: u64,
    /// Host desktop (Horcrux Console C6): run as the signed-in user's
    /// desktop agent of a Horcrux node: `off` (default: the guest tools
    /// service of a VM or container), `on`, or `auto` (on when
    /// `host_desktop_marker` exists, i.e. this computer is a Horcrux node;
    /// the packaged user unit and autostart entry pass `auto`).
    pub host_desktop: String,
    /// What makes this computer a Horcrux node for `host_desktop = auto`.
    pub host_desktop_marker: String,
    /// The agent's socket for the node (0600, directory 0700): relative to
    /// `$XDG_RUNTIME_DIR`, or absolute. Only root (the node) may connect.
    pub host_socket: String,
    /// The node started this session headless for the viewer (no one else
    /// to ask): Mutter's own API with a virtual monitor, no consent.
    pub headless: bool,
    /// `auto` (Wayland: the portals, a headless session: Mutter, X11:
    /// x11grab), `portal`, `mutter` or `x11grab`.
    pub host_capture: String,
    /// Consent to being viewed: `remember` (the portal's restore token is
    /// kept per viewer: the next session of that viewer needs no dialog
    /// until the user revokes it) or `always` (ask every time).
    pub consent: String,
    /// How long the consent question waits for an answer (s); no answer =
    /// refused.
    pub consent_timeout_secs: u64,
    /// A portal answer this fast after a remembered consent was handed in
    /// means no dialog was shown (ms; for the audit's `restored`).
    pub consent_restored_ms: u64,
    /// X11: the dialog tool that asks (`auto` = the first of zenity,
    /// kdialog, yad, Xdialog, gxmessage, xmessage), or a command (the
    /// question is appended; exit 0 = allowed).
    pub consent_command: String,
    /// Where remembered consents (restore tokens) are kept: relative to
    /// `$XDG_STATE_HOME`, or absolute.
    pub consent_dir: String,
    /// Show a desktop notification naming the viewer when a session starts
    /// (besides the compositor's own screen-sharing indicator).
    pub notify_viewers: bool,
    /// Application id registered with xdg-desktop-portal (its dialog and
    /// permission store name it); empty = none.
    pub portal_app_id: String,
    /// Forget every remembered consent and exit (`--forget-consent`).
    pub forget_consent: bool,
    /// A headless session's virtual monitor before the viewer's window
    /// size is known (pixels).
    pub headless_width: u32,
    pub headless_height: u32,
    /// Largest virtual monitor a viewer's window may ask for.
    pub headless_max_width: u32,
    pub headless_max_height: u32,
}

/// What a one-shot invocation does (see [`crate::power`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HibernateAction {
    Status,
    Setup,
    Enable,
    Hibernate,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            port: default_port(),
            connect: None,
            listen: "auto".into(),
            input_backend: "auto".into(),
            x_display: String::new(),
            x_authority: String::new(),
            ffmpeg: "ffmpeg".into(),
            capture: "auto".into(),
            encoder: "auto".into(),
            drm_card: "/dev/dri/card0".into(),
            vaapi_device: "/dev/dri/renderD128".into(),
            x264_preset: "ultrafast".into(),
            clipboard_poll_ms: 500,
            clipboard_max_bytes: 1 << 20,
            audio_source: "default".into(),
            audio_bitrate_kbps: 128,
            audio_opus_application: "lowdelay".into(),
            audio_buffer_ms: 50,
            audio_poll_ms: 5,
            audio_idle_ms: 40,
            audio_max_fill_ms: 200,
            audio_retry_ms: 1000,
            audio_device_check_ms: 1000,
            reconnect_ms: 1000,
            port_write_max: 65536,
            port_busy_wait_ms: 5,
            port_busy_tries: 400,
            port_handle: 0,
            port_write_timeout_ms: 2000,
            once: false,
            print_caps: false,
            inventory: false,
            input_device_name: "Horcrux virtual input".into(),
            offer_input: true,
            service: false,
            convert_threads: 0,
            gdi_poll_ms: 8,
            idle_poll_ms: 33,
            h264_profile: "main".into(),
            mf_output_wait_ms: 100,
            video_start_timeout_ms: 15000,
            wheel_scale_pct: 100,
            layout_settle_ms: 500,
            service_poll_ms: 1000,
            service_login_screen: true,
            shm_frames: true,
            shm_poll_ms: 100,
            shm_reader_timeout_ms: 2000,
            shm_pci_dir: "/sys/bus/pci/devices".into(),
            shm_device: String::new(),
            shm_write_combine: true,
            shm_stats_secs: 0,
            action: None,
            hibernate_at_install: true,
            hibernate_command: String::new(),
            hibernate_delay_ms: 3000,
            hibernate_swap_pct: 100,
            hibernate_swapfile: "/swap-horcrux.img".into(),
            hibernate_hiberfile_pct: 0,
            hibernate_pending_file: "/var/lib/horcrux/hibernate-pending".into(),
            virtual_display: "auto".into(),
            virtual_display_modes:
                "3840x2160@60,3840x2160@120,2560x1440@60,2560x1440@144,2560x1440@240,\
1920x1080@60,1920x1080@144,1920x1080@240,1680x1050@60,1600x900@60,1366x768@60,1280x720@60"
                    .into(),
            virtual_display_default_hz: 60,
            virtual_display_max_monitors: 4,
            virtual_display_persist: true,
            virtual_display_primary: true,
            virtual_display_wait_ms: 5000,
            gamepads: 1,
            drivers_dir: String::new(),
            driver_cert_subject: "Horcrux Guest Drivers".into(),
            driver_device_timeout_ms: 30000,
            drivers: None,
            layout: None,
            gamepad_test: false,
            files: true,
            files_root: "auto".into(),
            file_stall_ms: 30000,
            print: true,
            print_spool: default_print_spool(),
            print_printer_name: "Horcrux".into(),
            print_poll_ms: 500,
            host_desktop: "off".into(),
            host_desktop_marker: "/usr/bin/horcrux-api".into(),
            host_socket: DEFAULT_HOST_SOCKET.into(),
            headless: false,
            host_capture: "auto".into(),
            consent: "remember".into(),
            consent_timeout_secs: 60,
            consent_restored_ms: 1500,
            consent_command: "auto".into(),
            consent_dir: "horcrux-console/consent".into(),
            notify_viewers: true,
            portal_app_id: "org.horcrux.ConsoleAgent".into(),
            forget_consent: false,
            headless_width: 1280,
            headless_height: 800,
            headless_max_width: 3840,
            headless_max_height: 2160,
        }
    }
}

/// Socket the agent listens on in a system container (`listen = auto`).
pub const DEFAULT_LISTEN: &str = "/run/horcrux-console/agent.sock";

/// Host desktop agent's socket, relative to `$XDG_RUNTIME_DIR`.
pub const DEFAULT_HOST_SOCKET: &str = "horcrux-console/agent.sock";

/// The user's own settings of the host desktop agent, relative to
/// `$XDG_CONFIG_HOME` (read after the system file in host desktop mode).
pub const USER_CONFIG: &str = "horcrux/console-agent.conf";

impl Config {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    /// Settle `listen`: `auto` becomes [`DEFAULT_LISTEN`] when there is no
    /// guest-tools port (and no `--connect`) and this runs in a container,
    /// else `off`.
    pub fn resolve_listen(&mut self, in_container: bool) {
        if self.listen == "auto" {
            let port = !self.port.is_empty() && std::path::Path::new(&self.port).exists();
            self.listen = if self.connect.is_none() && !port && in_container {
                DEFAULT_LISTEN.into()
            } else {
                "off".into()
            };
        }
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    /// The socket the agent listens on, when it does (after
    /// [`Config::resolve_listen`]).
    pub fn listen_path(&self) -> Option<&str> {
        (self.listen.starts_with('/') && self.connect.is_none()).then_some(self.listen.as_str())
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    /// Host desktop mode (after [`Config::resolve_host`]).
    pub fn host_mode(&self) -> bool {
        self.host_desktop == "on"
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    /// Settle `host_desktop = auto` (on when this computer is a Horcrux
    /// node) and, in host mode, the socket: `listen` becomes the absolute
    /// `host_socket` (under `$XDG_RUNTIME_DIR` when relative). Err: host
    /// mode without a runtime directory.
    pub fn resolve_host(&mut self) -> Result<(), String> {
        if self.host_desktop == "auto" {
            self.host_desktop = if std::path::Path::new(&self.host_desktop_marker).exists() {
                "on"
            } else {
                "off"
            }
            .into();
        }
        if !self.host_mode() {
            return Ok(());
        }
        let sock = if self.host_socket.starts_with('/') {
            self.host_socket.clone()
        } else {
            let rt = std::env::var("XDG_RUNTIME_DIR")
                .ok()
                .filter(|d| d.starts_with('/'))
                .ok_or("host desktop mode needs XDG_RUNTIME_DIR (run it in the user's session)")?;
            format!("{}/{}", rt.trim_end_matches('/'), self.host_socket)
        };
        self.listen = sock;
        self.connect = None;
        // no uinput (its devices belong to everyone's session), no KMS
        // grab, no frame ring, no printer for a user's agent
        self.input_backend = "xtest".into();
        self.shm_frames = false;
        self.print = false;
        Ok(())
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    /// Inject input through XTEST (not uinput)?
    pub fn use_xtest(&self, have_uinput: bool) -> bool {
        match self.input_backend.as_str() {
            "xtest" => true,
            // uinput devices are global to the host kernel: input from a
            // container's viewer would reach the host's own desktop
            "uinput" => self.listen_path().is_some(),
            _ => self.listen_path().is_some() || !have_uinput,
        }
    }
}

#[cfg(windows)]
fn default_print_spool() -> String {
    let base = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
    format!(r"{base}\Horcrux\print")
}
#[cfg(not(windows))]
fn default_print_spool() -> String {
    "/var/spool/horcrux-print".into()
}

#[cfg(windows)]
fn default_port() -> String {
    format!(r"\\.\Global\{}", horcrux_guest_proto::PORT_NAME)
}
#[cfg(not(windows))]
fn default_port() -> String {
    format!("/dev/virtio-ports/{}", horcrux_guest_proto::PORT_NAME)
}

#[cfg(windows)]
pub fn config_file() -> String {
    let base = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
    format!(r"{base}\Horcrux\guest-tools.conf")
}
#[cfg(not(windows))]
pub fn config_file() -> String {
    "/etc/horcrux/guest-tools.conf".into()
}

impl Config {
    pub fn load(args: Vec<String>) -> Result<Self, String> {
        let mut kv: HashMap<String, String> = HashMap::new();
        let mut file = config_file();
        // --config first, so the file can be chosen before it is read.
        let mut i = 0;
        let mut flags: Vec<(String, String)> = Vec::new();
        while i < args.len() {
            let a = &args[i];
            let Some(k) = a.strip_prefix("--") else {
                return Err(format!("unexpected argument {a}"));
            };
            let (k, v) = match k.split_once('=') {
                Some((k, v)) => (k.to_string(), v.to_string()),
                None if matches!(
                    k,
                    "once"
                        | "print-caps"
                        | "inventory"
                        | "help"
                        | "service"
                        | "hibernate"
                        | "hibernate-status"
                        | "hibernate-setup"
                        | "hibernate-enable"
                        | "gamepad-test"
                        | "headless"
                        | "forget-consent"
                ) =>
                {
                    (k.to_string(), "true".into())
                }
                None => {
                    i += 1;
                    let v = args.get(i).ok_or(format!("--{k} needs a value"))?;
                    (k.to_string(), v.clone())
                }
            };
            if k == "help" {
                return Err(HELP.into());
            }
            if k == "config" {
                file = v;
            } else {
                flags.push((k, v));
            }
            i += 1;
        }
        if let Ok(text) = std::fs::read_to_string(&file) {
            kv.extend(parse_file(&text));
        }
        // host desktop mode: the user's own file next (consent, notices)
        let host = flags
            .iter()
            .rev()
            .find(|(k, _)| k.replace('-', "_") == "host_desktop")
            .map(|(_, v)| v.clone())
            .or_else(|| kv.get("host_desktop").cloned())
            .unwrap_or_default();
        if host == "on" || host == "auto" {
            let base = std::env::var("XDG_CONFIG_HOME")
                .ok()
                .filter(|v| v.starts_with('/'))
                .or_else(|| std::env::var("HOME").ok().map(|h| format!("{h}/.config")));
            if let Some(base) = base {
                if let Ok(text) = std::fs::read_to_string(format!("{base}/{USER_CONFIG}")) {
                    kv.extend(
                        parse_file(&text)
                            .into_iter()
                            .filter(|(k, _)| USER_KEYS.contains(&k.as_str())),
                    );
                }
            }
        }
        for (k, v) in flags {
            kv.insert(k.replace('-', "_"), v);
        }
        let mut c = Config::default();
        for (k, v) in kv {
            c.set(&k, &v)?;
        }
        Ok(c)
    }

    fn set(&mut self, k: &str, v: &str) -> Result<(), String> {
        let num = |v: &str| {
            v.parse::<u64>()
                .map_err(|_| format!("{k}: not a number: {v}"))
        };
        let b = |v: &str| matches!(v, "true" | "1" | "yes" | "on");
        match k {
            "port" => self.port = v.into(),
            "connect" => self.connect = (!v.is_empty()).then(|| v.to_string()),
            "listen" => {
                if !(v == "auto" || v == "off" || v.starts_with('/')) {
                    return Err(format!(
                        "{k}: auto, off or an absolute socket path, not {v}"
                    ));
                }
                self.listen = v.into()
            }
            "input_backend" => {
                if !matches!(v, "auto" | "uinput" | "xtest") {
                    return Err(format!("{k}: auto, uinput or xtest, not {v}"));
                }
                self.input_backend = v.into()
            }
            "x_display" => self.x_display = v.into(),
            "x_authority" => self.x_authority = v.into(),
            "ffmpeg" => self.ffmpeg = v.into(),
            "capture" => self.capture = v.into(),
            "encoder" => self.encoder = v.into(),
            "drm_card" => self.drm_card = v.into(),
            "vaapi_device" => self.vaapi_device = v.into(),
            "x264_preset" => self.x264_preset = v.into(),
            "clipboard_poll_ms" => self.clipboard_poll_ms = num(v)?.max(50),
            "clipboard_max_bytes" => self.clipboard_max_bytes = num(v)? as usize,
            "audio_source" => self.audio_source = v.into(),
            "audio_bitrate_kbps" => self.audio_bitrate_kbps = num(v)?.clamp(6, 510) as u32,
            "audio_opus_application" => match v {
                "lowdelay" | "audio" | "voip" => self.audio_opus_application = v.into(),
                _ => return Err(format!("{k}: one of lowdelay, audio, voip")),
            },
            "audio_buffer_ms" => self.audio_buffer_ms = num(v)?.clamp(10, 2000),
            "audio_poll_ms" => self.audio_poll_ms = num(v)?.clamp(1, 100),
            "audio_idle_ms" => self.audio_idle_ms = num(v)?.max(5),
            "audio_max_fill_ms" => self.audio_max_fill_ms = num(v)?.max(20),
            "audio_retry_ms" => self.audio_retry_ms = num(v)?.max(100),
            "audio_device_check_ms" => self.audio_device_check_ms = num(v)?.max(100),
            "reconnect_ms" => self.reconnect_ms = num(v)?.max(100),
            "port_write_max" => self.port_write_max = num(v)?.clamp(512, 16 << 20),
            "port_busy_wait_ms" => self.port_busy_wait_ms = num(v)?.max(1),
            "port_busy_tries" => self.port_busy_tries = num(v)?.max(1),
            "port_handle" => self.port_handle = num(v)?,
            "port_write_timeout_ms" => self.port_write_timeout_ms = num(v)?.max(10),
            "once" => self.once = b(v),
            "print_caps" => self.print_caps = b(v),
            "inventory" => self.inventory = b(v),
            "input_device_name" => self.input_device_name = v.into(),
            "offer_input" => self.offer_input = b(v),
            "service" => self.service = b(v),
            "convert_threads" => self.convert_threads = num(v)? as usize,
            "gdi_poll_ms" => self.gdi_poll_ms = num(v)?.max(1),
            "idle_poll_ms" => self.idle_poll_ms = num(v)?.max(1),
            "h264_profile" => self.h264_profile = v.into(),
            "mf_output_wait_ms" => self.mf_output_wait_ms = num(v)?,
            "video_start_timeout_ms" => self.video_start_timeout_ms = num(v)?.max(1000),
            "wheel_scale_pct" => {
                self.wheel_scale_pct = v.parse().map_err(|_| format!("{k}: not a number: {v}"))?
            }
            "layout_settle_ms" => self.layout_settle_ms = num(v)?,
            "service_poll_ms" => self.service_poll_ms = num(v)?.max(100),
            "service_login_screen" => self.service_login_screen = b(v),
            "shm_frames" => self.shm_frames = b(v),
            "shm_poll_ms" => self.shm_poll_ms = num(v)?.clamp(1, 5000),
            "shm_reader_timeout_ms" => self.shm_reader_timeout_ms = num(v)?.max(100),
            "shm_pci_dir" => self.shm_pci_dir = v.into(),
            "shm_device" => self.shm_device = v.into(),
            "shm_write_combine" => self.shm_write_combine = b(v),
            "hibernate" if b(v) => self.action = Some(HibernateAction::Hibernate),
            "hibernate_status" if b(v) => self.action = Some(HibernateAction::Status),
            "hibernate_setup" if b(v) => self.action = Some(HibernateAction::Setup),
            "hibernate_enable" if b(v) => self.action = Some(HibernateAction::Enable),
            "hibernate" | "hibernate_status" | "hibernate_enable" | "hibernate_setup" => {}
            "hibernate_at_install" => self.hibernate_at_install = b(v),
            "hibernate_command" => self.hibernate_command = v.into(),
            "hibernate_delay_ms" => self.hibernate_delay_ms = num(v)?.min(600_000),
            "hibernate_swap_pct" => self.hibernate_swap_pct = num(v)?.clamp(10, 400),
            "hibernate_swapfile" => self.hibernate_swapfile = v.into(),
            "hibernate_pending_file" => self.hibernate_pending_file = v.into(),
            "hibernate_hiberfile_pct" => self.hibernate_hiberfile_pct = num(v)?.min(100),
            "shm_stats_secs" => self.shm_stats_secs = num(v)?.min(3600),
            "virtual_display" => {
                if !matches!(v, "auto" | "on" | "off") {
                    return Err(format!("{k}: auto, on or off, not {v}"));
                }
                self.virtual_display = v.into()
            }
            "virtual_display_modes" => self.virtual_display_modes = v.into(),
            "virtual_display_default_hz" => {
                self.virtual_display_default_hz = num(v)?.clamp(1, 1000) as u32
            }
            "virtual_display_max_monitors" => {
                self.virtual_display_max_monitors = num(v)?.clamp(1, 16) as usize
            }
            "virtual_display_persist" => self.virtual_display_persist = b(v),
            "virtual_display_primary" => self.virtual_display_primary = b(v),
            "virtual_display_wait_ms" => self.virtual_display_wait_ms = num(v)?,
            "gamepads" => self.gamepads = num(v)?.min(16) as u32,
            "drivers_dir" => self.drivers_dir = v.into(),
            "driver_cert_subject" => {
                if v.is_empty() || v.contains(['\'', ',', '=', '"']) {
                    return Err(format!("{k}: a plain name, not {v}"));
                }
                self.driver_cert_subject = v.into()
            }
            "driver_device_timeout_ms" => self.driver_device_timeout_ms = num(v)?.max(1000),
            "drivers" => {
                if !matches!(v, "install" | "remove" | "status") {
                    return Err(format!("{k}: install, remove or status, not {v}"));
                }
                self.drivers = Some(v.into())
            }
            "layout" => self.layout = Some(v.into()),
            "gamepad_test" => self.gamepad_test = b(v),
            "files" => self.files = b(v),
            "files_root" => self.files_root = v.into(),
            "file_stall_ms" => self.file_stall_ms = num(v)?.max(1000),
            "print" => self.print = b(v),
            "print_spool" => self.print_spool = v.into(),
            "print_printer_name" => {
                if v.is_empty() || v.contains(['"', '\'', '/', '\\', '#', ' ']) {
                    return Err(format!("{k}: a plain printer name, not {v}"));
                }
                self.print_printer_name = v.into()
            }
            "print_poll_ms" => self.print_poll_ms = num(v)?.clamp(50, 60000),
            "host_desktop" => {
                if !matches!(v, "off" | "on" | "auto") {
                    return Err(format!("{k}: off, on or auto, not {v}"));
                }
                self.host_desktop = v.into()
            }
            "host_desktop_marker" => self.host_desktop_marker = v.into(),
            "host_socket" => {
                if v.is_empty() || v.split('/').any(|c| c == "..") {
                    return Err(format!("{k}: a socket path, not {v}"));
                }
                self.host_socket = v.into()
            }
            "headless" => self.headless = b(v),
            "host_capture" => {
                if !matches!(v, "auto" | "portal" | "mutter" | "x11grab") {
                    return Err(format!("{k}: auto, portal, mutter or x11grab, not {v}"));
                }
                self.host_capture = v.into()
            }
            "consent" => {
                if !matches!(v, "remember" | "always") {
                    return Err(format!("{k}: remember or always, not {v}"));
                }
                self.consent = v.into()
            }
            "consent_timeout_secs" => self.consent_timeout_secs = num(v)?.clamp(5, 600),
            "consent_restored_ms" => self.consent_restored_ms = num(v)?.min(10_000),
            "consent_command" => {
                if v.trim().is_empty() {
                    return Err(format!("{k}: auto or a command"));
                }
                self.consent_command = v.into()
            }
            "consent_dir" => {
                if v.is_empty() || v.split('/').any(|c| c == "..") {
                    return Err(format!("{k}: a directory, not {v}"));
                }
                self.consent_dir = v.into()
            }
            "notify_viewers" => self.notify_viewers = b(v),
            "portal_app_id" => self.portal_app_id = v.into(),
            "forget_consent" => self.forget_consent = b(v),
            "headless_width" => self.headless_width = num(v)?.clamp(320, 8192) as u32,
            "headless_height" => self.headless_height = num(v)?.clamp(200, 8192) as u32,
            "headless_max_width" => self.headless_max_width = num(v)?.clamp(320, 8192) as u32,
            "headless_max_height" => self.headless_max_height = num(v)?.clamp(200, 8192) as u32,
            _ => return Err(format!("unknown setting {k}")),
        }
        Ok(())
    }
}

/// Settings a user's own file may change (their own consent and notices;
/// never where the agent listens or what it runs).
const USER_KEYS: &[&str] = &[
    "consent",
    "consent_timeout_secs",
    "notify_viewers",
    "clipboard_max_bytes",
    "x264_preset",
    "encoder",
];

fn parse_file(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| {
            (
                k.trim().replace('-', "_"),
                v.trim().trim_matches('"').to_string(),
            )
        })
        .collect()
}

const HELP: &str = "usage: horcrux-guest-agent [--config FILE] [--port PATH | --connect HOST:PORT | --listen auto|off|PATH] \
[--input-backend auto|uinput|xtest] [--x-display :N] \
[--host-desktop off|on|auto] [--headless] [--consent remember|always] [--forget-consent] \
[--capture auto|kmsgrab|x11grab|dxgi|idd] [--encoder auto|software|vaapi|nvenc|qsv|amf|mediafoundation] \
[--ffmpeg PATH] [--once] [--print-caps] [--inventory] \
[--hibernate-status | --hibernate-setup | --hibernate-enable | --hibernate] \
[--drivers install|remove|status] [--layout WxH@HZ[,...]] [--gamepad-test]";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_override_file_and_defaults() {
        let dir = std::env::temp_dir().join(format!("hxgt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("c.conf");
        std::fs::write(
            &f,
            "# c\nencoder = vaapi\nclipboard-poll-ms=250\ncapture=\"x11grab\"\n",
        )
        .unwrap();
        let c = Config::load(vec![
            "--config".into(),
            f.display().to_string(),
            "--capture=kmsgrab".into(),
            "--once".into(),
        ])
        .unwrap();
        assert_eq!(c.encoder, "vaapi");
        assert_eq!(c.clipboard_poll_ms, 250);
        assert_eq!(c.capture, "kmsgrab");
        assert!(c.once);
        assert_eq!(c.ffmpeg, "ffmpeg");
        assert!(Config::load(vec!["--bogus=1".into()]).is_err());
        assert_eq!(c.audio_opus_application, "lowdelay");
        assert_eq!((c.audio_bitrate_kbps, c.audio_idle_ms), (128, 40));
        let c = Config::load(vec![
            "--config=/nonexistent".into(),
            "--audio-opus-application=audio".into(),
            "--audio-bitrate-kbps=9999".into(),
        ])
        .unwrap();
        assert_eq!(
            (c.audio_opus_application.as_str(), c.audio_bitrate_kbps),
            ("audio", 510)
        );
        assert!(Config::load(vec![
            "--config=/nonexistent".into(),
            "--audio-opus-application=x".into()
        ])
        .is_err());
        assert!(Config::load(vec!["--virtual-display=maybe".into()]).is_err());
        assert!(Config::load(vec!["--drivers".into(), "nuke".into()]).is_err());
        assert!(Config::load(vec!["--driver-cert-subject=a,b".into()]).is_err());
        let d = Config::load(vec![
            "--drivers".into(),
            "install".into(),
            "--gamepads=40".into(),
        ])
        .unwrap();
        assert_eq!(d.drivers.as_deref(), Some("install"));
        assert_eq!(d.gamepads, 16);
        assert_eq!(d.virtual_display, "auto");
        assert!(!crate::hxdrv::parse_modes(&d.virtual_display_modes).is_empty());
        assert_eq!(
            crate::hxdrv::parse_modes(&d.virtual_display_modes).len(),
            d.virtual_display_modes.split(',').count(),
            "every default mode is valid"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn listen_mode_and_input_backend() {
        let base = || {
            Config::load(vec![
                "--config=/nonexistent".into(),
                "--port=/nonexistent/port".into(),
            ])
            .unwrap()
        };
        // a container without the port listens on the default socket
        let mut c = base();
        assert_eq!(c.listen, "auto");
        c.resolve_listen(true);
        assert_eq!(c.listen_path(), Some(DEFAULT_LISTEN));
        assert!(c.use_xtest(true), "listen mode never uses uinput");
        // a VM (or a host) does not
        let mut v = base();
        v.resolve_listen(false);
        assert_eq!(v.listen_path(), None);
        assert!(!v.use_xtest(true));
        assert!(v.use_xtest(false), "no /dev/uinput: XTEST");
        // uinput asked for in a container is still refused
        let mut u = Config::load(vec![
            "--config=/nonexistent".into(),
            "--port=/nonexistent/port".into(),
            "--input-backend=uinput".into(),
        ])
        .unwrap();
        u.resolve_listen(true);
        assert!(u.use_xtest(true));
        // an explicit path, and --connect wins over listening
        let mut p = Config::load(vec![
            "--config=/nonexistent".into(),
            "--listen=/tmp/x.sock".into(),
            "--connect=127.0.0.1:1".into(),
        ])
        .unwrap();
        p.resolve_listen(true);
        assert_eq!(p.listen_path(), None);
        assert!(Config::load(vec!["--listen=relative".into()]).is_err());
        assert!(Config::load(vec!["--input-backend=evdev".into()]).is_err());
        let x = Config::load(vec![
            "--config=/nonexistent".into(),
            "--x-display=:3".into(),
        ])
        .unwrap();
        assert_eq!(x.x_display, ":3");
    }

    #[test]
    fn host_desktop_mode() {
        let dir = std::env::temp_dir().join(format!("hxgt-host-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("horcrux-api");
        let load = |extra: &[&str]| {
            let mut a = vec![
                "--config=/nonexistent".to_string(),
                format!("--host-desktop-marker={}", marker.display()),
            ];
            a.extend(extra.iter().map(|s| s.to_string()));
            Config::load(a).unwrap()
        };
        // auto: off on a computer that is no Horcrux node
        let mut c = load(&["--host-desktop=auto"]);
        c.resolve_host().unwrap();
        assert!(!c.host_mode());
        std::fs::write(&marker, b"").unwrap();
        let mut c = load(&["--host-desktop=auto", "--host-socket=/run/x/a.sock"]);
        c.resolve_host().unwrap();
        assert!(c.host_mode());
        assert_eq!(c.listen_path(), Some("/run/x/a.sock"));
        assert!(c.use_xtest(true), "a user's agent never uses uinput");
        assert!(!c.shm_frames && !c.print);
        assert_eq!(c.consent, "remember");
        // the defaults, and what is refused
        let d = Config::default();
        assert_eq!(d.host_desktop, "off");
        assert_eq!(d.host_socket, DEFAULT_HOST_SOCKET);
        assert!(Config::load(vec!["--consent=never".into()]).is_err());
        assert!(Config::load(vec!["--host-socket=../../x".into()]).is_err());
        assert!(Config::load(vec!["--host-capture=kms".into()]).is_err());
        let h = load(&["--headless", "--forget-consent"]);
        assert!(h.headless && h.forget_consent);
        std::fs::remove_dir_all(dir).ok();
    }
}

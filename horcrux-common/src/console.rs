//! Horcrux Console settings (docs/design/horcrux-console.md section 9).
//!
//! One remote display for every guest: a console broker in horcrux-api
//! hands out short-lived tickets, a frame source (QEMU's D-Bus display in
//! phase C1) is encoded on the host and carried to the client over WebRTC.
//! Every value here is a typed setting with a default: `[console]` in
//! /etc/horcrux/config.toml gives the node's defaults, `PUT
//! /api/console/settings` and the declarative spec (`console:`) change them,
//! and the UI edits them under Settings. Nothing is baked into code.
use serde::{Deserialize, Serialize};

/// What a session is tuned for.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default, Hash)]
#[serde(rename_all = "lowercase")]
pub enum ConsoleProfile {
    /// Office/desktop VMs: crisp text, damage-driven updates, low idle bandwidth.
    #[default]
    Desktop,
    /// Gaming VMs (phase C2): fixed high frame rate, lowest latency.
    Gaming,
    /// Servers, installers, firmware screens: framebuffer plus text.
    Console,
}

impl ConsoleProfile {
    pub const ALL: [ConsoleProfile; 3] = [
        ConsoleProfile::Desktop,
        ConsoleProfile::Gaming,
        ConsoleProfile::Console,
    ];

    pub fn name(&self) -> &'static str {
        match self {
            ConsoleProfile::Desktop => "desktop",
            ConsoleProfile::Gaming => "gaming",
            ConsoleProfile::Console => "console",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == s)
    }
}

/// Which encoder family the host uses.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum EncoderPreference {
    /// Hardware when a working one is found (NVENC, then VA-API), else software.
    #[default]
    Auto,
    Software,
    Vaapi,
    Nvenc,
}

/// Rate control and pacing of one profile.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ProfileSettings {
    /// Highest frame rate sent; updates are damage-driven below it.
    pub max_fps: u32,
    /// Target bitrate the encoder starts at (kbit/s).
    pub bitrate_kbps: u32,
    /// Upper bound for the bitrate (kbit/s).
    pub max_bitrate_kbps: u32,
    /// Seconds between forced keyframes (a new viewer also gets one).
    pub keyframe_interval_secs: u32,
    /// Frames re-sent per second while the screen is idle, so a lossy
    /// first frame is refined and late joiners see a picture (0 = off).
    pub idle_refresh_fps: u32,
    /// Send frames at `max_fps` even when nothing changed (gaming) instead
    /// of only when the screen changed (desktop, console).
    pub fixed_rate: bool,
    /// Chroma subsampling: `420` (every client) or `444` (crisp text where
    /// the encoder and the client's decoder support it).
    pub chroma: String,
    /// Ask the guest tools for 10-bit HDR where the GPU and client allow.
    pub hdr: bool,
    /// Periodic intra refresh instead of large keyframes (smoother
    /// bitrate on lossy links).
    pub intra_refresh: bool,
    /// Capture and encode inside the guest when Horcrux guest tools are
    /// running (the node forwards the packets without transcoding);
    /// otherwise the node encodes QEMU's display.
    pub guest_capture: bool,
    /// Ask the browser to show each frame as soon as it is decoded (WebRTC
    /// playout delay 0): no smoothing buffer, lowest input-to-picture time.
    /// Off: the browser paces playout itself (smoother on jittery links).
    pub low_latency_playout: bool,
    /// How often QEMU looks for changes on display devices that do not
    /// report their own (std VGA, cirrus, QXL in VGA mode, virtio-vga before
    /// the guest's driver loads), in checks per second, while a viewer of
    /// this profile is connected. A change waits up to one interval before
    /// it reaches the node, so a higher rate means less delay between a
    /// keystroke and the picture. Independent of `max_fps` (the rate frames
    /// are sent at). Needs a QEMU whose D-Bus listener honours `RefreshRate`
    /// (other builds keep their own 30 ms interval). 0 = QEMU's default.
    pub display_poll_hz: u32,
    /// Frames the node's encoder may send back to back after a pause; the
    /// `max_fps` cap then holds on average over this many frames. 2 lets
    /// the frame that completes a change follow a frame that caught the
    /// guest mid-draw at once, instead of a whole frame interval later.
    /// 1 = a strict minimum interval between frames.
    pub frame_burst: u32,
    /// When the picture stops changing, send it once more one `max_fps`
    /// interval after the last changed frame. Browsers' WebRTC renderers can
    /// hold a frame that arrives sooner than the stream's recent pace (two
    /// frames close together after a still screen) until a newer frame
    /// comes; without a repeat that was the next idle refresh, so a typed
    /// character showed up to a second late. Costs one small frame per change.
    pub settle_frame: bool,
}

impl ProfileSettings {
    /// Upper bound for `display_poll_hz` (QEMU's timer works in whole ms).
    pub const MAX_DISPLAY_POLL_HZ: u32 = 1000;

    pub fn for_profile(p: ConsoleProfile) -> Self {
        match p {
            ConsoleProfile::Desktop => Self {
                max_fps: 30,
                bitrate_kbps: 4000,
                max_bitrate_kbps: 12000,
                keyframe_interval_secs: 4,
                idle_refresh_fps: 1,
                fixed_rate: false,
                chroma: "420".into(),
                hdr: false,
                intra_refresh: false,
                guest_capture: true,
                low_latency_playout: true,
                display_poll_hz: 120,
                frame_burst: 2,
                settle_frame: true,
            },
            ConsoleProfile::Gaming => Self {
                max_fps: 120,
                bitrate_kbps: 20000,
                max_bitrate_kbps: 50000,
                keyframe_interval_secs: 2,
                idle_refresh_fps: 0,
                fixed_rate: true,
                chroma: "420".into(),
                hdr: false,
                intra_refresh: false,
                guest_capture: true,
                low_latency_playout: true,
                display_poll_hz: 240,
                frame_burst: 1,
                settle_frame: true,
            },
            ConsoleProfile::Console => Self {
                max_fps: 15,
                bitrate_kbps: 1500,
                max_bitrate_kbps: 4000,
                keyframe_interval_secs: 4,
                idle_refresh_fps: 1,
                fixed_rate: false,
                chroma: "420".into(),
                hdr: false,
                intra_refresh: false,
                guest_capture: false,
                low_latency_playout: true,
                display_poll_hz: 60,
                frame_burst: 2,
                settle_frame: true,
            },
        }
    }

    pub fn validate(&self, name: &str) -> Result<(), String> {
        if self.max_fps == 0 || self.max_fps > 360 {
            return Err(format!("{name}.max_fps must be 1..=360"));
        }
        if self.bitrate_kbps < 100 || self.bitrate_kbps > self.max_bitrate_kbps {
            return Err(format!(
                "{name}.bitrate_kbps must be at least 100 and not above max_bitrate_kbps"
            ));
        }
        if self.max_bitrate_kbps > 500_000 {
            return Err(format!("{name}.max_bitrate_kbps must be at most 500000"));
        }
        if self.keyframe_interval_secs == 0 || self.keyframe_interval_secs > 600 {
            return Err(format!("{name}.keyframe_interval_secs must be 1..=600"));
        }
        if self.chroma != "420" && self.chroma != "444" {
            return Err(format!("{name}.chroma must be 420 or 444"));
        }
        if self.idle_refresh_fps > self.max_fps {
            return Err(format!("{name}.idle_refresh_fps must not exceed max_fps"));
        }
        if self.display_poll_hz > Self::MAX_DISPLAY_POLL_HZ {
            return Err(format!(
                "{name}.display_poll_hz must be 0..={}",
                Self::MAX_DISPLAY_POLL_HZ
            ));
        }
        if self.frame_burst == 0 || self.frame_burst > 8 {
            return Err(format!("{name}.frame_burst must be 1..=8"));
        }
        Ok(())
    }

    /// The `RefreshRate` (millihertz) the node's D-Bus display listener
    /// offers QEMU for this profile (0 = QEMU's default interval).
    pub fn display_poll_mhz(&self) -> u32 {
        self.display_poll_hz.min(Self::MAX_DISPLAY_POLL_HZ) * 1000
    }
}

impl Default for ProfileSettings {
    fn default() -> Self {
        Self::for_profile(ConsoleProfile::Desktop)
    }
}

fn desktop() -> ProfileSettings {
    ProfileSettings::for_profile(ConsoleProfile::Desktop)
}
fn gaming() -> ProfileSettings {
    ProfileSettings::for_profile(ConsoleProfile::Gaming)
}
fn console() -> ProfileSettings {
    ProfileSettings::for_profile(ConsoleProfile::Console)
}

/// WAN access and link adaptation (phase C3, docs/design/horcrux-console.md
/// section 12): the node's own relay (TURN) so clients outside the LAN reach
/// console sessions through one port, optional UPnP/NAT-PMP port mapping,
/// and adaptive bitrate/resolution/frame rate fitted to the measured link.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct WanSettings {
    /// Run the node's relay (TURN) so clients anywhere can connect. Off by
    /// default; a standalone machine needs nothing else (plus one forwarded
    /// port, or `upnp`).
    pub enabled: bool,
    /// Address the relay listens on (UDP, and TCP when `relay_tcp`).
    pub relay_listen_address: String,
    /// Relay port (UDP and TCP).
    pub relay_port: u16,
    /// Also accept TURN over TCP (networks that block UDP).
    pub relay_tcp: bool,
    /// With the relay on the unspecified address (0.0.0.0 / ::), answer
    /// each UDP request from the address it reached instead of the source
    /// address of the outgoing route (multi-homed nodes: several NICs, VM
    /// and container bridges, VPN interfaces). Turn off only to compare.
    pub relay_reply_from_request_address: bool,
    /// Name or address clients use for the relay (the router's public
    /// address or a DNS name). Empty: the address the client used to reach
    /// this node's web UI, or the external address UPnP/NAT-PMP reported.
    pub relay_public_address: String,
    /// Port clients use for the relay when the router forwards a different
    /// external port. 0: `relay_port` (or the mapped port).
    pub relay_public_port: u16,
    /// Address the relayed sockets bind to; the node's console sockets must
    /// reach it. Empty: the node's first non-loopback IPv4 address.
    pub relay_peer_address: String,
    /// Local UDP ports for relayed allocations (one per client).
    pub relay_port_min: u16,
    pub relay_port_max: u16,
    /// TURN realm.
    pub relay_realm: String,
    /// Seconds a session's relay credentials may be used for a new
    /// allocation (they are revoked when the session ends).
    pub relay_credential_lifetime_secs: u32,
    /// Concurrent relayed clients.
    pub relay_max_allocations: u32,
    /// Clients use the relay only (no direct attempts): hides the client
    /// address from the node's media sockets and proves the WAN path.
    pub force_relay: bool,
    /// Ask the router for a port mapping (UPnP IGD or NAT-PMP/PCP) for the
    /// relay port while WAN access is on. Opt-in.
    pub upnp: bool,
    /// Lease asked for a mapping (seconds); renewed at half-time.
    pub upnp_lease_secs: u32,
    /// Router to ask (`ip` or `ip:port` for NAT-PMP). Empty: the default
    /// route's gateway.
    pub upnp_gateway: String,
    /// Where UPnP discovery (SSDP) is sent.
    pub upnp_ssdp_address: String,
    /// The node's upload capacity (kbit/s). Relayed (WAN) sessions never
    /// exceed it; 0: unknown, the link estimate alone limits them.
    pub uplink_kbps: u32,
    /// Fit bitrate, resolution and frame rate to the measured link
    /// (congestion control estimate) instead of fixed profile rates.
    pub adaptive: bool,
    /// Lowest video bitrate adaptation goes to (kbit/s).
    pub min_kbps: u32,
    /// Share of the link estimate (percent) kept free for audio, RTCP and
    /// retransmissions: video plans with the rest.
    pub headroom_pct: u32,
    /// Picture quality floor in thousandths of a bit per pixel: below it the
    /// resolution (gaming: first) or the frame rate (desktop) is lowered.
    pub min_millibits_per_pixel: u32,
    /// Lowest frame rate desktop/console adaptation goes to.
    pub min_fps: u32,
    /// Milliseconds between two downward changes (an encoder change costs a
    /// keyframe).
    pub down_interval_ms: u32,
    /// Milliseconds the estimate must stay higher before stepping up.
    pub up_interval_ms: u32,
    /// Video packets kept for retransmission on a client's NACK (and for
    /// bandwidth probing); larger covers longer round trips at high rates.
    pub nack_history_packets: u32,
    /// Send FlexFEC (flexfec-03) repair packets for the video when the client
    /// offers FlexFEC: one lost packet per protected set is rebuilt at once
    /// instead of costing a retransmission round trip.
    pub fec: bool,
    /// Repair packets per 100 video packets (at least one per frame).
    pub fec_overhead_percent: u32,
    /// Protect only while the measured round trip is at least this long
    /// (ms); below it a retransmission is cheaper. 0: always.
    pub fec_min_rtt_ms: u32,
    /// Spread video packets over time at the link estimate (WebRTC pacer)
    /// while link adaptation runs. Off: each frame leaves at once.
    pub pace_video: bool,
}

impl Default for WanSettings {
    fn default() -> Self {
        WanSettings {
            enabled: false,
            relay_listen_address: "0.0.0.0".into(),
            relay_port: 3478,
            relay_tcp: true,
            relay_reply_from_request_address: true,
            relay_public_address: String::new(),
            relay_public_port: 0,
            relay_peer_address: String::new(),
            relay_port_min: 61300,
            relay_port_max: 61399,
            relay_realm: "horcrux".into(),
            relay_credential_lifetime_secs: 120,
            relay_max_allocations: 64,
            force_relay: false,
            upnp: false,
            upnp_lease_secs: 3600,
            upnp_gateway: String::new(),
            upnp_ssdp_address: "239.255.255.250:1900".into(),
            uplink_kbps: 0,
            adaptive: true,
            min_kbps: 250,
            headroom_pct: 10,
            min_millibits_per_pixel: 50,
            min_fps: 10,
            down_interval_ms: 1000,
            up_interval_ms: 4000,
            nack_history_packets: 4096,
            fec: true,
            fec_overhead_percent: 25,
            fec_min_rtt_ms: 40,
            pace_video: true,
        }
    }
}

impl WanSettings {
    pub fn validate(&self) -> Result<(), String> {
        if self
            .relay_listen_address
            .parse::<std::net::IpAddr>()
            .is_err()
        {
            return Err("wan.relay_listen_address must be an IP address".into());
        }
        if self.relay_port == 0 {
            return Err("wan.relay_port must not be 0".into());
        }
        if !self.relay_peer_address.is_empty()
            && self.relay_peer_address.parse::<std::net::IpAddr>().is_err()
        {
            return Err("wan.relay_peer_address must be empty or an IP address".into());
        }
        if self.relay_public_address.len() > 253
            || !self
                .relay_public_address
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c))
        {
            return Err("wan.relay_public_address must be a host name or an IP address".into());
        }
        if self.relay_port_min == 0 || self.relay_port_min > self.relay_port_max {
            return Err("wan.relay_port_min must be non-zero and not above relay_port_max".into());
        }
        if (self.relay_port_min..=self.relay_port_max).contains(&self.relay_port) {
            return Err("wan.relay_port must lie outside relay_port_min..relay_port_max".into());
        }
        if self.relay_realm.is_empty()
            || self.relay_realm.len() > 64
            || !self
                .relay_realm
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c))
        {
            return Err("wan.relay_realm must be 1-64 letters, digits, '.', '-' or '_'".into());
        }
        if !(10..=86_400).contains(&self.relay_credential_lifetime_secs) {
            return Err("wan.relay_credential_lifetime_secs must be 10..=86400".into());
        }
        if !(1..=4096).contains(&self.relay_max_allocations) {
            return Err("wan.relay_max_allocations must be 1..=4096".into());
        }
        if !(120..=86_400).contains(&self.upnp_lease_secs) {
            return Err("wan.upnp_lease_secs must be 120..=86400".into());
        }
        if !self.upnp_gateway.is_empty()
            && self.upnp_gateway.parse::<std::net::IpAddr>().is_err()
            && self.upnp_gateway.parse::<std::net::SocketAddr>().is_err()
        {
            return Err("wan.upnp_gateway must be empty, an IP address or ip:port".into());
        }
        if self
            .upnp_ssdp_address
            .parse::<std::net::SocketAddr>()
            .is_err()
        {
            return Err("wan.upnp_ssdp_address must be ip:port".into());
        }
        if self.uplink_kbps != 0 && self.uplink_kbps < 100 {
            return Err("wan.uplink_kbps must be 0 (unknown) or at least 100".into());
        }
        if !(50..=100_000).contains(&self.min_kbps) {
            return Err("wan.min_kbps must be 50..=100000".into());
        }
        if self.headroom_pct > 50 {
            return Err("wan.headroom_pct must be 0..=50".into());
        }
        if !(1..=2000).contains(&self.min_millibits_per_pixel) {
            return Err("wan.min_millibits_per_pixel must be 1..=2000".into());
        }
        if !(100..=65_536).contains(&self.nack_history_packets) {
            return Err("wan.nack_history_packets must be 100..=65536".into());
        }
        if !(1..=100).contains(&self.fec_overhead_percent) {
            return Err("wan.fec_overhead_percent must be 1..=100".into());
        }
        if self.fec_min_rtt_ms > 10_000 {
            return Err("wan.fec_min_rtt_ms must be at most 10000".into());
        }
        if !(1..=120).contains(&self.min_fps) {
            return Err("wan.min_fps must be 1..=120".into());
        }
        if !(100..=60_000).contains(&self.down_interval_ms)
            || !(100..=600_000).contains(&self.up_interval_ms)
        {
            return Err(
                "wan.down_interval_ms must be 100..=60000 and up_interval_ms 100..=600000".into(),
            );
        }
        Ok(())
    }
}

/// How a finger drives the guest's pointer on a phone or tablet.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum TouchMode {
    /// The finger is the pointer: a tap clicks where it lands.
    #[default]
    Touch,
    /// The screen is a trackpad moving an on-screen pointer; a tap clicks
    /// where the pointer is (precise work on a small screen).
    Trackpad,
}

/// A client feature that is on, off, or decided by the device.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum AutoSwitch {
    #[default]
    Auto,
    On,
    Off,
}

/// Phones and tablets (phase C7, docs/design/horcrux-console.md): touch
/// input, the key bar, pinch zoom, the virtual gamepad and the data saver
/// of the browser client (native mobile apps read the same values from the
/// session hello). Users can still switch the touch mode, the gamepad and
/// the data saver in the client; these are the values a session starts with.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct MobileSettings {
    /// Touch mode a touch device starts in.
    pub touch_mode: TouchMode,
    /// Trackpad mode: pointer travel per finger travel, in percent.
    pub trackpad_speed_pct: u32,
    /// A touch shorter than this (ms) that hardly moved is a tap (click).
    pub tap_max_ms: u32,
    /// Finger travel (CSS pixels) below which a touch still counts as a tap.
    pub tap_slop_px: u32,
    /// Trackpad mode: a touch this soon (ms) after a tap that then moves
    /// drags with the button held (tap, then touch and drag).
    pub double_tap_ms: u32,
    /// Two-finger travel (CSS pixels) per scroll-wheel step.
    pub scroll_step_px: u32,
    /// Largest pinch zoom of the remote screen, in percent (100 = no zoom).
    pub max_zoom_pct: u32,
    /// Show the virtual gamepad on touch devices: `auto` = gaming sessions
    /// whose guest takes gamepads, while no physical gamepad is connected.
    pub virtual_gamepad: AutoSwitch,
    /// Show the key bar (Esc, Tab, Ctrl, Alt, Shift, Win, arrows, F-keys,
    /// Ctrl+Alt+Del) with the on-screen keyboard.
    pub key_bar: bool,
    /// Data saver: `auto` = on cellular networks and when the device asks
    /// to save data (where the browser tells: Chrome on Android does, iOS
    /// Safari does not, so iPhones use the client switch or `on`).
    pub data_saver: AutoSwitch,
    /// Video bitrate cap (kbit/s) while the data saver is on.
    pub data_saver_max_kbps: u32,
    /// Frame-rate cap while the data saver is on.
    pub data_saver_max_fps: u32,
}

impl Default for MobileSettings {
    fn default() -> Self {
        MobileSettings {
            touch_mode: TouchMode::Touch,
            trackpad_speed_pct: 150,
            tap_max_ms: 250,
            tap_slop_px: 12,
            double_tap_ms: 300,
            scroll_step_px: 40,
            max_zoom_pct: 400,
            virtual_gamepad: AutoSwitch::Auto,
            key_bar: true,
            data_saver: AutoSwitch::Auto,
            data_saver_max_kbps: 2500,
            data_saver_max_fps: 30,
        }
    }
}

impl MobileSettings {
    pub fn validate(&self) -> Result<(), String> {
        if !(25..=1000).contains(&self.trackpad_speed_pct) {
            return Err("mobile.trackpad_speed_pct must be 25..=1000".into());
        }
        if !(50..=2000).contains(&self.tap_max_ms) {
            return Err("mobile.tap_max_ms must be 50..=2000".into());
        }
        if !(1..=200).contains(&self.tap_slop_px) {
            return Err("mobile.tap_slop_px must be 1..=200".into());
        }
        if !(50..=2000).contains(&self.double_tap_ms) {
            return Err("mobile.double_tap_ms must be 50..=2000".into());
        }
        if !(5..=500).contains(&self.scroll_step_px) {
            return Err("mobile.scroll_step_px must be 5..=500".into());
        }
        if !(100..=1600).contains(&self.max_zoom_pct) {
            return Err("mobile.max_zoom_pct must be 100..=1600".into());
        }
        if !(100..=100_000).contains(&self.data_saver_max_kbps) {
            return Err("mobile.data_saver_max_kbps must be 100..=100000".into());
        }
        if !(1..=240).contains(&self.data_saver_max_fps) {
            return Err("mobile.data_saver_max_fps must be 1..=240".into());
        }
        Ok(())
    }
}

/// Node-wide Horcrux Console settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ConsoleSettings {
    /// Start VMs with the D-Bus display so the Horcrux Console can show
    /// them. Off: only the classic consoles (VNC/SPICE/serial).
    pub enabled: bool,
    /// Profile for VMs that don't ask for one.
    pub default_profile: ConsoleProfile,
    /// Which console the UI opens first: the Horcrux Console or the
    /// VM's classic console.
    pub prefer_classic: bool,
    /// Seconds a console ticket may wait to be redeemed.
    pub ticket_lifetime_secs: u32,
    /// Concurrent viewers per guest.
    pub max_sessions_per_guest: u32,
    /// Video codecs in order of preference; the first one the client also
    /// offers wins. Known: h264, vp8.
    pub codecs: Vec<String>,
    pub encoder: EncoderPreference,
    /// DRM render node used for VA-API encoding.
    pub vaapi_device: String,
    /// Encoder program (FFmpeg). Bare names are looked up in PATH.
    pub ffmpeg_path: String,
    /// Software H.264 speed/quality trade-off (x264 preset name).
    pub x264_preset: String,
    /// Encode software H.264 in-process through the system libx264, so
    /// link adaptation changes the bitrate (and asks for keyframes) without
    /// restarting the encoder. Off, or no library found: the FFmpeg program.
    pub x264_in_process: bool,
    /// libx264 names or paths tried in order for the in-process encoder.
    pub x264_library: Vec<String>,
    /// UDP ports for the WebRTC media of console sessions (one per session).
    pub udp_port_min: u16,
    pub udp_port_max: u16,
    /// Addresses offered to clients as ICE host candidates. Empty: the
    /// address the client used to reach this node, plus its interface
    /// addresses.
    pub candidate_addresses: Vec<String>,
    /// Carry guest audio (Opus) when the VM has a sound card.
    pub audio: bool,
    /// Largest frame encoded; bigger guest screens are scaled down.
    pub max_width: u32,
    pub max_height: u32,
    /// Seconds without any packet from the client before a session ends.
    pub session_idle_timeout_secs: u32,
    /// Write session start/stop and denied-input events to the audit log.
    pub audit_sessions: bool,
    /// Give every VM the Horcrux guest-tools port (virtio-serial) and use
    /// the guest tools when they answer.
    pub guest_tools: bool,
    /// Send keyboard, mouse buttons, wheel and the absolute pointer through
    /// the guest tools' own input devices while they run and offer them
    /// (faster than QEMU's emulated PS/2 keyboard); QEMU's input before the
    /// tools start (firmware, boot loader, disk unlock) and when they stop.
    pub input_via_guest_tools: bool,
    /// Name of the guest-tools virtio-serial port (the guest tools open
    /// `/dev/virtio-ports/<name>` or `\\.\Global\<name>`).
    pub guest_tools_port: String,
    /// Milliseconds a new session waits for the guest tools to answer
    /// before it uses the node's own capture.
    pub guest_tools_wait_ms: u32,
    /// Seconds between checks, during a session that started without the
    /// guest tools, whether they answer now (just installed, or started at
    /// logon); the session then switches to them without reconnecting.
    /// 0 = only check when a session starts.
    pub guest_tools_retry_secs: u32,
    /// Guest tools CD image attached to console VMs (read-only, virtio-scsi)
    /// so the tools can be installed from inside the guest. Empty or a
    /// missing file: no CD.
    pub guest_tools_iso: String,
    /// Install the guest tools automatically through the QEMU guest agent
    /// when a viewer opens and the tools do not answer (Windows guests: the
    /// MSI from the tools CD; Linux guests: the distribution's package from
    /// the CD, .deb/.rpm/.apk).
    pub guest_tools_auto_install: bool,
    /// Longest wait for a guest tools installer started through the guest
    /// agent (s); a guest agent that stops answering for a moment while
    /// the installer runs is retried until then.
    pub guest_tools_install_timeout_secs: u32,
    /// After an automatic install attempt, the next viewer of the same VM
    /// does not try again for this long (s), so a guest whose install
    /// fails is not hammered on every viewer. The API action ignores it.
    pub guest_tools_auto_install_retry_secs: u32,
    /// Horcrux virtual display (Windows guest tools' virtual monitors):
    /// `auto` = when the VM's passed-through GPU had no monitor attached or
    /// has no display outputs at all (recorded at the GPU hand-off), so the
    /// guest still gets a desktop at the viewer's size and refresh rate;
    /// `always`; `never`.
    pub virtual_display: String,
    /// Largest clipboard text carried in either direction (bytes).
    pub clipboard_max_bytes: u32,
    /// What the classic (VNC) console's Paste button does: `type` (send
    /// the text as key presses; works everywhere, including BIOS, boot
    /// loader, installer and disk-unlock prompts), `clipboard` (set the
    /// guest clipboard; needs a clipboard agent in the guest) or `both`.
    pub paste_mode: String,
    /// Pause after each typed key, in milliseconds (guests drop keys that
    /// arrive faster than they poll the keyboard).
    pub paste_delay_ms: u32,
    /// Extra pause after each line break, in milliseconds.
    pub paste_line_delay_ms: u32,
    /// Refuse to paste more than this many characters.
    pub paste_max_chars: u32,
    /// Ask for confirmation before typing more than this many characters
    /// (0 = never ask).
    pub paste_confirm_chars: u32,
    /// Try characters outside Latin-1 with X11 Unicode keysyms; the VNC
    /// server types them only when the VM's keyboard layout has the key.
    pub paste_unicode_keysyms: bool,
    /// Opus bitrate for guest audio (kbit/s).
    pub audio_bitrate_kbps: u32,
    /// WAN access (relay, port mapping) and link adaptation.
    pub wan: WanSettings,
    /// Phones and tablets: touch input, key bar, zoom, virtual gamepad,
    /// data saver.
    pub mobile: MobileSettings,
    /// Give console VMs the Horcrux frame ring (an ivshmem device) so the
    /// guest tools can hand raw frames to the native viewer on the same
    /// host, with no encode.
    pub shm_frames: bool,
    /// Directory of the frame rings' backing files: tmpfs (`/dev/shm`) or
    /// a hugetlbfs mount (e.g. `/dev/hugepages`).
    pub shm_frames_dir: String,
    /// Size of one VM's frame ring in MiB (a power of two; 128 holds three
    /// 3840x2160 frames, 64 three 2560x1440 frames). Memory is used only
    /// as frames are written.
    pub shm_frames_size_mib: u32,
    /// Frame slots in the ring (2..=8; 3 lets the writer always find a
    /// free slot while the viewer copies).
    pub shm_frames_slots: u32,
    /// Unix socket where native viewers on this node redeem a local console
    /// ticket and receive the frame ring and an input channel.
    pub local_socket: String,
    /// Opus frame length for the node's (no guest tools) audio encode, in
    /// ms (5, 10, 20, 40 or 60; shorter = lower latency, more overhead).
    pub audio_frame_ms: u32,
    /// Cluster console endpoint (C4): the floating address clients use for
    /// the whole cluster, and how sessions survive a failover/migration.
    pub cluster: ClusterConsoleSettings,
    /// Session recording (opt-in per VM: display setting `record_console`).
    pub recording: RecordingSettings,
    /// File and drive transfer and the guest printer (C5; needs
    /// VM.Console.Files and the guest tools).
    pub files: FileSettings,
    /// The client's USB devices in the guest (C5; needs VM.Console.USB).
    pub usb: UsbSettings,
    /// System containers with a desktop (C6): Incus/LXD containers viewed
    /// through the desktop agent inside them.
    pub containers: ContainerConsoleSettings,
    /// This computer's own desktop (C6): the signed-in user's graphical
    /// session through their desktop agent, with their consent, or a
    /// headless login session.
    pub host_desktop: HostDesktopSettings,
    pub desktop: ProfileSettings,
    pub gaming: ProfileSettings,
    pub console: ProfileSettings,
}

/// Where console session recordings go and how long they stay (C5).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RecordingSettings {
    /// Directory of the recordings (created 0700, root only).
    pub dir: String,
    /// Recordings older than this many days are removed.
    pub retention_days: u32,
    /// Largest total size of all recordings (MiB); the oldest go first.
    pub max_total_mib: u32,
}

impl Default for RecordingSettings {
    fn default() -> Self {
        Self {
            dir: "/var/lib/horcrux/console-recordings".into(),
            retention_days: 30,
            max_total_mib: 20 * 1024,
        }
    }
}

impl RecordingSettings {
    pub fn validate(&self) -> Result<(), String> {
        if !self.dir.starts_with('/') || self.dir.contains("..") {
            return Err("recording.dir must be an absolute path".into());
        }
        if !(1..=3650).contains(&self.retention_days) {
            return Err("recording.retention_days must be 1..=3650".into());
        }
        if !(64..=16 * 1024 * 1024).contains(&self.max_total_mib) {
            return Err("recording.max_total_mib must be 64..=16777216".into());
        }
        Ok(())
    }
}

/// File and drive redirection and the guest printer (C5).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct FileSettings {
    /// Off: no session moves files, whatever the user's rights.
    pub enabled: bool,
    /// Print jobs of the guest's Horcrux printer go to the viewer (needs
    /// `enabled` and VM.Console.Files).
    pub print: bool,
    /// Largest file one transfer may carry (MiB, 0 = no limit).
    pub max_file_mib: u32,
    /// Unacknowledged bytes a sender keeps in flight (KiB): larger is
    /// faster on long links, smaller shares the link better with the
    /// picture.
    pub window_kib: u32,
    /// Size of one data message (KiB; 16-60, every browser takes 60).
    pub chunk_kib: u32,
    /// Audit every transfer (name, size, direction; never the content).
    pub audit: bool,
}

impl Default for FileSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            print: true,
            max_file_mib: 4096,
            window_kib: 1024,
            chunk_kib: 32,
            audit: true,
        }
    }
}

impl FileSettings {
    pub fn validate(&self) -> Result<(), String> {
        if !(16..=60).contains(&self.chunk_kib) {
            return Err("files.chunk_kib must be 16..=60".into());
        }
        if !(64..=65536).contains(&self.window_kib) || self.window_kib < self.chunk_kib {
            return Err("files.window_kib must be 64..=65536 and at least chunk_kib".into());
        }
        Ok(())
    }
}

/// USB redirection (C5): a USB device plugged into the viewer's machine
/// shows up in the guest (QEMU `usb-redir`, hot-plugged per device, the
/// usbredir protocol carried on the session's `usb` data channel).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct UsbSettings {
    /// Off: no session redirects USB devices, whatever the user's rights.
    pub enabled: bool,
    /// Devices one session may have in the guest at a time (1-16).
    pub max_devices: u32,
    /// Audit every attach and detach (vendor/product id and name).
    pub audit: bool,
}

impl Default for UsbSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_devices: 4,
            audit: true,
        }
    }
}

impl UsbSettings {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=16).contains(&self.max_devices) {
            return Err("usb.max_devices must be 1..=16".into());
        }
        Ok(())
    }
}

/// System containers with a desktop (C6). The node reaches the desktop
/// agent (horcrux-guest-agent in listen mode) inside an Incus or LXD
/// container through a `proxy` device it adds to the running container:
/// `listen=unix:<socket_dir>/<container>.sock` on the node,
/// `connect=unix:<agent_socket>` in the container, root-only (0600).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ContainerConsoleSettings {
    /// Off: containers have no Horcrux Console (the text console stays).
    pub enabled: bool,
    /// Node directory of the per-container sockets (created 0700).
    pub socket_dir: String,
    /// The agent's socket inside the container (its `listen` setting).
    pub agent_socket: String,
    /// Name of the proxy device the node adds to the container.
    pub device_name: String,
    /// Keep the proxy device after the last session ends (faster next
    /// open). Off (default): it is removed, so the container's own
    /// configuration carries no node path (a container that starts before
    /// the node's runtime directory exists would fail on a dangling one).
    pub keep_device: bool,
    /// Seconds the device stays after the last session or check, so the
    /// page's availability check and the session that follows share it.
    pub device_linger_secs: u32,
    /// How long a new session waits for the agent's answer (ms).
    pub agent_wait_ms: u32,
}

impl Default for ContainerConsoleSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            socket_dir: "/run/horcrux/hxct".into(),
            agent_socket: "/run/horcrux-console/agent.sock".into(),
            device_name: "horcrux-console".into(),
            keep_device: false,
            device_linger_secs: 30,
            agent_wait_ms: 5000,
        }
    }
}

impl ContainerConsoleSettings {
    pub fn validate(&self) -> Result<(), String> {
        let abs = |p: &str| p.starts_with('/') && !p.contains("..") && !p.contains(',');
        if !abs(&self.socket_dir) {
            return Err("containers.socket_dir must be an absolute path".into());
        }
        if !abs(&self.agent_socket) || self.agent_socket.ends_with('/') {
            return Err("containers.agent_socket must be an absolute socket path".into());
        }
        if self.device_name.is_empty()
            || self.device_name.len() > 64
            || !self
                .device_name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err("containers.device_name must be 1-64 letters, digits, '-' or '_'".into());
        }
        if self.device_linger_secs > 3600 {
            return Err("containers.device_linger_secs must be 0..=3600".into());
        }
        if !(500..=60000).contains(&self.agent_wait_ms) {
            return Err("containers.agent_wait_ms must be 500..=60000".into());
        }
        Ok(())
    }
}

/// A computer account name the Horcrux Console accepts for this computer's
/// desktop (POSIX portable: lower case, digits, `_`, `-`, `.`; no path
/// tricks; at most 32 characters).
pub fn valid_system_user(u: &str) -> bool {
    !u.is_empty()
        && u.len() <= 32
        && u.chars()
            .next()
            .map(|c| c.is_ascii_lowercase() || c == '_')
            .unwrap_or(false)
        && u.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-' | '.'))
}

/// The Horcrux host's own desktop (C6). The node finds the requesting
/// user's graphical session through logind (elogind on OpenRC) and talks to
/// the desktop agent the session runs (`horcrux-guest-agent --host-desktop`,
/// a systemd user unit / XDG autostart entry) on its socket under the
/// user's runtime directory. A session someone is logged in to is shown
/// only with its user's consent (the desktop's own portal dialog); with no
/// graphical session the node can start a headless login session for the
/// requesting user (a PAM session through logind, a virtual monitor sized
/// to the viewer's window).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct HostDesktopSettings {
    /// Off: this computer's desktop is not offered.
    pub enabled: bool,
    /// The agent's socket relative to the user's runtime directory
    /// (`/run/user/<uid>`), as the agent's `host_socket`.
    pub agent_socket: String,
    /// How long the node waits for the agent's answer (ms).
    pub agent_wait_ms: u32,
    /// How long a viewer waits for the desktop user's answer to the consent
    /// question before the session is refused (s).
    pub consent_wait_secs: u32,
    /// Start a headless login session for a user who has no graphical
    /// session (their own account only; never for another user's).
    pub headless: bool,
    /// Program that runs the headless desktop in the PAM session (as the
    /// user): starts the desktop's compositor headless and the agent;
    /// gets HORCRUX_AGENT_SOCKET, HORCRUX_WIDTH, HORCRUX_HEIGHT.
    pub headless_command: String,
    /// PAM service of the headless login session (its account and session
    /// stacks run: logind/elogind registers the session).
    pub headless_pam_service: String,
    /// The headless session's type for logind: `wayland` (GNOME, the
    /// desktop edition) or `x11` (Xvfb desktops such as Xfce).
    pub headless_session_type: String,
    /// A headless session nobody viewed for this long is logged out (s).
    pub headless_idle_secs: u32,
    /// How long a new headless session may take to answer (ms).
    pub headless_start_ms: u32,
    /// The headless agent's socket (relative to the runtime directory).
    pub headless_socket: String,
}

impl Default for HostDesktopSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            agent_socket: "horcrux-console/agent.sock".into(),
            agent_wait_ms: 5000,
            consent_wait_secs: 60,
            headless: true,
            headless_command: "/usr/libexec/horcrux/horcrux-desktop-headless".into(),
            headless_pam_service: "horcrux-desktop".into(),
            headless_session_type: "wayland".into(),
            headless_idle_secs: 600,
            headless_start_ms: 45000,
            headless_socket: "horcrux-console/headless.sock".into(),
        }
    }
}

impl HostDesktopSettings {
    pub fn validate(&self) -> Result<(), String> {
        let rel = |p: &str| {
            !p.is_empty()
                && !p.starts_with('/')
                && !p.ends_with('/')
                && !p.split('/').any(|c| c == ".." || c == "." || c.is_empty())
        };
        if !rel(&self.agent_socket) {
            return Err(
                "host_desktop.agent_socket must be a path under the runtime directory".into(),
            );
        }
        if !rel(&self.headless_socket) || self.headless_socket == self.agent_socket {
            return Err(
                "host_desktop.headless_socket must be a path under the runtime directory, not the agent's"
                    .into(),
            );
        }
        if !self.headless_command.starts_with('/') || self.headless_command.contains("..") {
            return Err("host_desktop.headless_command must be an absolute path".into());
        }
        if self.headless_pam_service.is_empty()
            || !self
                .headless_pam_service
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            || self.headless_pam_service.starts_with('.')
        {
            return Err("host_desktop.headless_pam_service must be a PAM service name".into());
        }
        if !matches!(self.headless_session_type.as_str(), "wayland" | "x11") {
            return Err("host_desktop.headless_session_type must be wayland or x11".into());
        }
        if !(500..=60000).contains(&self.agent_wait_ms) {
            return Err("host_desktop.agent_wait_ms must be 500..=60000".into());
        }
        if !(5..=600).contains(&self.consent_wait_secs) {
            return Err("host_desktop.consent_wait_secs must be 5..=600".into());
        }
        if !(60..=86400).contains(&self.headless_idle_secs) {
            return Err("host_desktop.headless_idle_secs must be 60..=86400".into());
        }
        if !(5000..=300000).contains(&self.headless_start_ms) {
            return Err("host_desktop.headless_start_ms must be 5000..=300000".into());
        }
        Ok(())
    }
}

/// The cluster console endpoint (docs/design/horcrux-console.md, C4).
///
/// Clients reach the cluster at one floating address (`vip`), held by one
/// online node of the majority partition at a time; whichever node takes
/// the request forwards the session to the node that runs the guest, and
/// the media goes straight to that node. A live session carries a resume
/// grant, renewed while it runs, with which the client re-establishes the
/// session after the guest's node failed or the guest moved.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ClusterConsoleSettings {
    /// Floating address with prefix (`192.0.2.10/24`); empty = no floating
    /// address. Every node of the cluster gets the same value
    /// (`PUT /api/cluster/console-endpoint` pushes it to all members).
    pub vip: String,
    /// Interface that carries the floating address; empty = the interface
    /// whose subnet contains it.
    pub vip_interface: String,
    /// DNS name of the floating address, shown to users and offered to
    /// clients as the endpoint; empty = the address itself.
    pub name: String,
    /// Gratuitous ARP announcements sent when a node takes the address
    /// (switches and clients learn the new holder at once).
    pub announce_count: u32,
    /// Seconds between checks of who holds the floating address.
    pub vip_check_secs: u32,
    /// How long a client may resume a session after losing it (s): covers
    /// the failure detection, fencing and restart of the guest elsewhere.
    pub resume_window_secs: u32,
    /// How often a live session renews its resume grant (s).
    pub grant_renew_secs: u32,
}

impl Default for ClusterConsoleSettings {
    fn default() -> Self {
        Self {
            vip: String::new(),
            vip_interface: String::new(),
            name: String::new(),
            announce_count: 3,
            vip_check_secs: 2,
            resume_window_secs: 600,
            grant_renew_secs: 60,
        }
    }
}

impl ClusterConsoleSettings {
    /// The floating address and its prefix length (None: no address set).
    pub fn vip_parsed(&self) -> Result<Option<(std::net::IpAddr, Option<u8>)>, String> {
        let v = self.vip.trim();
        if v.is_empty() {
            return Ok(None);
        }
        let (a, p) = match v.split_once('/') {
            Some((a, p)) => (
                a,
                Some(
                    p.parse::<u8>()
                        .map_err(|_| format!("cluster.vip {v:?}: bad prefix length"))?,
                ),
            ),
            None => (v, None),
        };
        let ip: std::net::IpAddr = a
            .parse()
            .map_err(|_| format!("cluster.vip {v:?} is not an IP address"))?;
        let max = if ip.is_ipv4() { 32 } else { 128 };
        if let Some(p) = p {
            if p == 0 || p > max {
                return Err(format!(
                    "cluster.vip {v:?}: prefix length must be 1..={max}"
                ));
            }
        }
        if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
            return Err(format!("cluster.vip {v:?} must be a unicast address"));
        }
        Ok(Some((ip, p)))
    }

    pub fn validate(&self) -> Result<(), String> {
        self.vip_parsed()?;
        if !self.vip_interface.is_empty()
            && (self.vip_interface.len() > 15
                || !self
                    .vip_interface
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-@".contains(c)))
        {
            return Err("cluster.vip_interface must be an interface name".into());
        }
        if self.name.len() > 253
            || !self
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        {
            return Err("cluster.name must be a DNS name".into());
        }
        if self.announce_count > 20 {
            return Err("cluster.announce_count must be at most 20".into());
        }
        if !(1..=60).contains(&self.vip_check_secs) {
            return Err("cluster.vip_check_secs must be 1..=60".into());
        }
        if !(30..=86_400).contains(&self.resume_window_secs) {
            return Err("cluster.resume_window_secs must be 30..=86400".into());
        }
        if !(5..=3600).contains(&self.grant_renew_secs)
            || self.grant_renew_secs * 2 > self.resume_window_secs
        {
            return Err(
                "cluster.grant_renew_secs must be 5..=3600 and at most half of resume_window_secs"
                    .into(),
            );
        }
        Ok(())
    }
}

impl Default for ConsoleSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            default_profile: ConsoleProfile::Desktop,
            prefer_classic: false,
            ticket_lifetime_secs: 60,
            max_sessions_per_guest: 4,
            codecs: vec!["h264".into(), "vp8".into()],
            encoder: EncoderPreference::Auto,
            vaapi_device: "/dev/dri/renderD128".into(),
            ffmpeg_path: "ffmpeg".into(),
            x264_preset: "ultrafast".into(),
            x264_in_process: true,
            x264_library: vec![
                "libx264.so.165".into(),
                "libx264.so.164".into(),
                "libx264.so".into(),
            ],
            udp_port_min: 61200,
            udp_port_max: 61299,
            candidate_addresses: Vec::new(),
            audio: true,
            max_width: 3840,
            max_height: 2160,
            session_idle_timeout_secs: 30,
            audit_sessions: true,
            guest_tools: true,
            input_via_guest_tools: true,
            guest_tools_port: "org.horcrux.console.0".into(),
            guest_tools_wait_ms: 1500,
            guest_tools_retry_secs: 5,
            guest_tools_iso: "/usr/share/horcrux/guest-tools/horcrux-guest-tools.iso".into(),
            guest_tools_auto_install: true,
            guest_tools_install_timeout_secs: 600,
            guest_tools_auto_install_retry_secs: 600,
            virtual_display: "auto".into(),
            clipboard_max_bytes: 1 << 20,
            paste_mode: "type".into(),
            paste_delay_ms: 20,
            paste_line_delay_ms: 50,
            paste_max_chars: 20000,
            paste_confirm_chars: 500,
            paste_unicode_keysyms: true,
            audio_bitrate_kbps: 128,
            wan: WanSettings::default(),
            mobile: MobileSettings::default(),
            shm_frames: true,
            shm_frames_dir: "/dev/shm".into(),
            shm_frames_size_mib: 128,
            shm_frames_slots: 3,
            local_socket: "/run/horcrux/console.sock".into(),
            audio_frame_ms: 10,
            cluster: ClusterConsoleSettings::default(),
            recording: RecordingSettings::default(),
            files: FileSettings::default(),
            usb: UsbSettings::default(),
            containers: ContainerConsoleSettings::default(),
            host_desktop: HostDesktopSettings::default(),
            desktop: desktop(),
            gaming: gaming(),
            console: console(),
        }
    }
}

/// What the classic console's Paste button may do.
pub const PASTE_MODES: [&str; 3] = ["type", "clipboard", "both"];

/// Values of [`ConsoleSettings::virtual_display`].
pub const VIRTUAL_DISPLAY_POLICIES: [&str; 3] = ["auto", "always", "never"];

/// Codecs the C1 encoder pipeline can produce.
pub const KNOWN_CODECS: [&str; 2] = ["h264", "vp8"];

impl ConsoleSettings {
    pub fn profile(&self, p: ConsoleProfile) -> &ProfileSettings {
        match p {
            ConsoleProfile::Desktop => &self.desktop,
            ConsoleProfile::Gaming => &self.gaming,
            ConsoleProfile::Console => &self.console,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(5..=3600).contains(&self.ticket_lifetime_secs) {
            return Err("ticket_lifetime_secs must be 5..=3600".into());
        }
        if !(1..=64).contains(&self.max_sessions_per_guest) {
            return Err("max_sessions_per_guest must be 1..=64".into());
        }
        if !PASTE_MODES.contains(&self.paste_mode.as_str()) {
            return Err(format!(
                "paste_mode must be one of {}",
                PASTE_MODES.join(", ")
            ));
        }
        if self.paste_delay_ms > 1000 || self.paste_line_delay_ms > 5000 {
            return Err(
                "paste_delay_ms must be at most 1000 and paste_line_delay_ms at most 5000".into(),
            );
        }
        if !(1..=1_000_000).contains(&self.paste_max_chars) {
            return Err("paste_max_chars must be 1..=1000000".into());
        }
        if self.codecs.is_empty() {
            return Err("codecs must name at least one codec".into());
        }
        for c in &self.codecs {
            if !KNOWN_CODECS.contains(&c.as_str()) {
                return Err(format!(
                    "unknown codec {c:?} (known: {})",
                    KNOWN_CODECS.join(", ")
                ));
            }
        }
        if self.udp_port_min == 0 || self.udp_port_min > self.udp_port_max {
            return Err("udp_port_min must be non-zero and not above udp_port_max".into());
        }
        for a in &self.candidate_addresses {
            if a.parse::<std::net::IpAddr>().is_err() {
                return Err(format!("candidate address {a:?} is not an IP address"));
            }
        }
        if self.ffmpeg_path.trim().is_empty() {
            return Err("ffmpeg_path must not be empty".into());
        }
        if self.x264_preset.trim().is_empty()
            || !self
                .x264_preset
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err("x264_preset must be a preset name such as ultrafast".into());
        }
        if self.x264_library.len() > 16
            || self
                .x264_library
                .iter()
                .any(|l| l.trim().is_empty() || l.len() > 4096 || l.contains('\0'))
        {
            return Err(
                "x264_library must list at most 16 non-empty library names or paths".into(),
            );
        }
        if !(64..=16384).contains(&self.max_width) || !(64..=16384).contains(&self.max_height) {
            return Err("max_width/max_height must be 64..=16384".into());
        }
        if !(5..=3600).contains(&self.session_idle_timeout_secs) {
            return Err("session_idle_timeout_secs must be 5..=3600".into());
        }
        if self.guest_tools_port.is_empty()
            || !self
                .guest_tools_port
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
        {
            return Err(
                "guest_tools_port must be a port name such as org.horcrux.console.0".into(),
            );
        }
        if self.guest_tools_wait_ms > 30_000 {
            return Err("guest_tools_wait_ms must be at most 30000".into());
        }
        if !(30..=7200).contains(&self.guest_tools_install_timeout_secs) {
            return Err("guest_tools_install_timeout_secs must be between 30 and 7200".into());
        }
        if self.guest_tools_auto_install_retry_secs > 86_400 {
            return Err("guest_tools_auto_install_retry_secs must be at most 86400".into());
        }
        if self.guest_tools_retry_secs > 3600 {
            return Err("guest_tools_retry_secs must be at most 3600".into());
        }
        if !VIRTUAL_DISPLAY_POLICIES.contains(&self.virtual_display.as_str()) {
            return Err(format!(
                "virtual_display must be one of {}",
                VIRTUAL_DISPLAY_POLICIES.join(", ")
            ));
        }
        if !(1..=64 * 1024 * 1024).contains(&self.clipboard_max_bytes) {
            return Err("clipboard_max_bytes must be 1..=67108864".into());
        }
        if !(6..=510).contains(&self.audio_bitrate_kbps) {
            return Err("audio_bitrate_kbps must be 6..=510".into());
        }
        self.wan.validate()?;
        self.mobile.validate()?;
        if (self.wan.relay_port_min..=self.wan.relay_port_max).contains(&self.udp_port_min)
            || (self.wan.relay_port_min..=self.wan.relay_port_max).contains(&self.udp_port_max)
            || (self.udp_port_min..=self.udp_port_max).contains(&self.wan.relay_port_min)
        {
            return Err(
                "wan.relay_port_min..relay_port_max must not overlap udp_port_min..udp_port_max"
                    .into(),
            );
        }
        if !(4..=1024).contains(&self.shm_frames_size_mib)
            || !self.shm_frames_size_mib.is_power_of_two()
        {
            return Err("shm_frames_size_mib must be a power of two in 4..=1024".into());
        }
        if !(2..=8).contains(&self.shm_frames_slots) {
            return Err("shm_frames_slots must be 2..=8".into());
        }
        if self.shm_frames && !self.shm_frames_dir.starts_with('/') {
            return Err("shm_frames_dir must be an absolute path".into());
        }
        if !self.local_socket.starts_with('/') {
            return Err("local_socket must be an absolute path".into());
        }
        if ![5, 10, 20, 40, 60].contains(&self.audio_frame_ms) {
            return Err("audio_frame_ms must be 5, 10, 20, 40 or 60".into());
        }
        self.cluster.validate()?;
        self.recording.validate()?;
        self.files.validate()?;
        self.usb.validate()?;
        self.containers.validate()?;
        self.host_desktop.validate()?;
        self.desktop.validate("desktop")?;
        self.gaming.validate("gaming")?;
        self.console.validate("console")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_round_trip() {
        let s = ConsoleSettings::default();
        s.validate().unwrap();
        let json = serde_json::to_string(&s).unwrap();
        let back: ConsoleSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(s, back);
        // A partial document keeps every other default.
        let partial: ConsoleSettings =
            serde_json::from_str(r#"{"ticket_lifetime_secs":30,"desktop":{"max_fps":20}}"#)
                .unwrap();
        assert_eq!(partial.ticket_lifetime_secs, 30);
        assert_eq!(partial.desktop.max_fps, 20);
        assert_eq!(partial.desktop.bitrate_kbps, 4000);
        assert_eq!(partial.codecs, vec!["h264", "vp8"]);
        assert!(partial.shm_frames && partial.shm_frames_size_mib == 128);
    }

    #[test]
    fn container_console_settings_are_checked() {
        let bad = |f: &dyn Fn(&mut ConsoleSettings)| {
            let mut s = ConsoleSettings::default();
            f(&mut s);
            s.validate().is_err()
        };
        let d = ConsoleSettings::default().containers;
        assert!(d.enabled && !d.keep_device);
        assert_eq!(d.agent_socket, "/run/horcrux-console/agent.sock");
        assert!(bad(&|s| s.containers.socket_dir = "hxct".into()));
        assert!(bad(&|s| s.containers.socket_dir = "/run/../etc".into()));
        // a comma would end the proxy device's listen= value
        assert!(bad(&|s| s.containers.socket_dir = "/run/a,b".into()));
        assert!(bad(&|s| s.containers.agent_socket = "/run/x/".into()));
        assert!(bad(&|s| s.containers.device_name = "a b".into()));
        assert!(bad(&|s| s.containers.device_name = String::new()));
        assert!(bad(&|s| s.containers.agent_wait_ms = 10));
        assert!(bad(&|s| s.containers.device_linger_secs = 7200));
        assert!(!bad(&|s| s.containers.device_name = "hx_console-1".into()));
        let old: ConsoleSettings = serde_json::from_str(r#"{"ticket_lifetime_secs":30}"#).unwrap();
        assert_eq!(old.containers, ContainerConsoleSettings::default());
    }

    #[test]
    fn host_desktop_settings_are_checked() {
        let bad = |f: &dyn Fn(&mut ConsoleSettings)| {
            let mut s = ConsoleSettings::default();
            f(&mut s);
            s.validate().is_err()
        };
        let d = ConsoleSettings::default().host_desktop;
        assert!(d.enabled && d.headless);
        assert_eq!(d.agent_socket, "horcrux-console/agent.sock");
        assert!(bad(&|s| s.host_desktop.agent_socket = "/run/x.sock".into()));
        assert!(bad(&|s| s.host_desktop.agent_socket = "../x.sock".into()));
        assert!(bad(
            &|s| s.host_desktop.headless_socket = s.host_desktop.agent_socket.clone()
        ));
        assert!(bad(
            &|s| s.host_desktop.headless_command = "horcrux-desktop-headless".into()
        ));
        assert!(bad(
            &|s| s.host_desktop.headless_pam_service = "../login".into()
        ));
        assert!(bad(&|s| s.host_desktop.headless_idle_secs = 5));
        assert!(bad(&|s| s.host_desktop.consent_wait_secs = 0));
        assert!(!bad(&|s| s.host_desktop.headless = false));
        let old: ConsoleSettings = serde_json::from_str(r#"{"ticket_lifetime_secs":30}"#).unwrap();
        assert_eq!(old.host_desktop, HostDesktopSettings::default());
    }

    #[test]
    fn cluster_endpoint_settings_are_checked() {
        let bad = |f: &dyn Fn(&mut ConsoleSettings)| {
            let mut s = ConsoleSettings::default();
            f(&mut s);
            s.validate().is_err()
        };
        let d = ConsoleSettings::default();
        assert!(d.cluster.vip_parsed().unwrap().is_none());
        assert!(!bad(&|s| s.cluster.vip = "192.0.2.10/24".into()));
        assert!(!bad(&|s| s.cluster.vip = "2001:db8::10/64".into()));
        assert!(!bad(&|s| s.cluster.vip = "192.0.2.10".into()));
        assert!(bad(&|s| s.cluster.vip = "192.0.2.10/33".into()));
        assert!(bad(&|s| s.cluster.vip = "192.0.2.10/0".into()));
        assert!(bad(&|s| s.cluster.vip = "127.0.0.1/8".into()));
        assert!(bad(&|s| s.cluster.vip = "console".into()));
        assert!(bad(&|s| s.cluster.vip_interface = "eth0; reboot".into()));
        assert!(bad(&|s| s.cluster.name = "a b".into()));
        assert!(bad(&|s| s.cluster.resume_window_secs = 10));
        assert!(bad(&|s| s.cluster.grant_renew_secs = 400));
        assert!(bad(&|s| s.cluster.vip_check_secs = 0));
        assert!(bad(&|s| s.recording.dir = "recordings".into()));
        assert!(bad(&|s| s.recording.dir = "/var/lib/../etc".into()));
        assert!(bad(&|s| s.recording.retention_days = 0));
        assert!(bad(&|s| s.recording.max_total_mib = 1));
        let mut s = ConsoleSettings::default();
        s.cluster.vip = "192.0.2.10/24".into();
        let (ip, p) = s.cluster.vip_parsed().unwrap().unwrap();
        assert_eq!((ip.to_string(), p), ("192.0.2.10".to_string(), Some(24)));
        // older settings documents get the defaults
        let old: ConsoleSettings = serde_json::from_str(r#"{"ticket_lifetime_secs":30}"#).unwrap();
        assert_eq!(old.cluster, ClusterConsoleSettings::default());
    }

    #[test]
    fn frame_ring_and_local_socket_settings_are_checked() {
        let bad = |f: &dyn Fn(&mut ConsoleSettings)| {
            let mut s = ConsoleSettings::default();
            f(&mut s);
            s.validate().is_err()
        };
        assert!(bad(&|s| s.shm_frames_size_mib = 100));
        assert!(bad(&|s| s.shm_frames_size_mib = 2));
        assert!(bad(&|s| s.shm_frames_slots = 1));
        assert!(bad(&|s| s.shm_frames_dir = "shm".into()));
        assert!(bad(&|s| s.local_socket = "console.sock".into()));
        assert!(bad(&|s| s.audio_frame_ms = 7));
        assert!(!bad(&|s| s.shm_frames_size_mib = 64));
    }

    #[test]
    fn display_poll_rate_is_checked_and_offered_in_millihertz() {
        let s = ConsoleSettings::default();
        assert_eq!(s.desktop.display_poll_mhz(), 120_000);
        assert_eq!(s.gaming.display_poll_mhz(), 240_000);
        assert_eq!(s.console.display_poll_mhz(), 60_000);
        // Older documents without the key keep the profile default.
        let partial: ConsoleSettings =
            serde_json::from_str(r#"{"desktop":{"max_fps":20}}"#).unwrap();
        assert_eq!(partial.desktop.display_poll_hz, 120);
        let mut off = s.clone();
        off.desktop.display_poll_hz = 0;
        off.validate().unwrap();
        assert_eq!(off.desktop.display_poll_mhz(), 0);
        let mut bad = s.clone();
        bad.console.display_poll_hz = ProfileSettings::MAX_DISPLAY_POLL_HZ + 1;
        assert!(bad.validate().is_err());
        assert_eq!((s.desktop.frame_burst, s.gaming.frame_burst), (2, 1));
        assert_eq!(partial.desktop.frame_burst, 2);
        for b in [0, 9] {
            let mut bad = s.clone();
            bad.desktop.frame_burst = b;
            assert!(bad.validate().is_err(), "frame_burst {b}");
        }
        assert!(s.desktop.settle_frame && s.console.settle_frame);
        assert!(
            partial.desktop.settle_frame,
            "an older settings file gets the default"
        );
    }

    #[test]
    fn validation_rejects_bad_values() {
        let bad = |f: &dyn Fn(&mut ConsoleSettings)| {
            let mut s = ConsoleSettings::default();
            f(&mut s);
            s.validate().is_err()
        };
        assert!(bad(&|s| s.codecs = vec!["mpeg2".into()]));
        assert!(bad(&|s| s.codecs.clear()));
        assert!(bad(&|s| s.udp_port_min = s.udp_port_max + 1));
        assert!(bad(&|s| s.udp_port_min = 0));
        assert!(bad(&|s| s.candidate_addresses = vec!["not-an-ip".into()]));
        assert!(bad(&|s| s.desktop.max_fps = 0));
        assert!(bad(&|s| s.gaming.bitrate_kbps = 60000));
        assert!(bad(&|s| s.x264_preset = "fast; rm -rf /".into()));
        assert!(bad(&|s| s.ticket_lifetime_secs = 1));
        assert!(bad(&|s| s.wan.relay_listen_address = "any".into()));
        assert!(bad(&|s| s.wan.relay_public_address = "evil host; x".into()));
        assert!(bad(&|s| s.wan.relay_port = 61310));
        assert!(bad(&|s| s.wan.relay_port_min = 61250));
        assert!(bad(&|s| s.wan.uplink_kbps = 10));
        assert!(bad(&|s| s.wan.relay_credential_lifetime_secs = 0));
    }

    #[test]
    fn wan_defaults_off_and_partial_documents_keep_defaults() {
        let s = ConsoleSettings::default();
        assert!(!s.wan.enabled && !s.wan.upnp && !s.wan.force_relay && s.wan.adaptive);
        let partial: ConsoleSettings =
            serde_json::from_str(r#"{"wan":{"enabled":true,"uplink_kbps":50000}}"#).unwrap();
        assert!(partial.wan.enabled);
        assert_eq!(partial.wan.uplink_kbps, 50000);
        assert_eq!(partial.wan.relay_port, 3478);
        partial.validate().unwrap();
    }

    #[test]
    fn mobile_defaults_validate_and_partial_documents_keep_defaults() {
        let s = ConsoleSettings::default();
        assert_eq!(s.mobile.touch_mode, TouchMode::Touch);
        assert_eq!(s.mobile.data_saver, AutoSwitch::Auto);
        let partial: ConsoleSettings = serde_json::from_str(
            r#"{"mobile":{"touch_mode":"trackpad","data_saver":"on","data_saver_max_kbps":1200}}"#,
        )
        .unwrap();
        assert_eq!(partial.mobile.touch_mode, TouchMode::Trackpad);
        assert_eq!(partial.mobile.data_saver, AutoSwitch::On);
        assert_eq!(partial.mobile.data_saver_max_kbps, 1200);
        assert_eq!(partial.mobile.tap_max_ms, 250);
        partial.validate().unwrap();
        let bad = |f: &dyn Fn(&mut ConsoleSettings)| {
            let mut s = ConsoleSettings::default();
            f(&mut s);
            s.validate().is_err()
        };
        assert!(bad(&|s| s.mobile.max_zoom_pct = 50));
        assert!(bad(&|s| s.mobile.data_saver_max_kbps = 10));
        assert!(bad(&|s| s.mobile.data_saver_max_fps = 0));
        assert!(bad(&|s| s.mobile.tap_max_ms = 5));
        assert!(bad(&|s| s.mobile.trackpad_speed_pct = 5000));
    }

    #[test]
    fn profiles_parse() {
        for p in ConsoleProfile::ALL {
            assert_eq!(ConsoleProfile::parse(p.name()), Some(p));
        }
        assert_eq!(ConsoleProfile::parse("tv"), None);
    }
}

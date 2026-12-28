//! The Horcrux Console client core (docs/design/horcrux-console.md
//! sections 3-5): everything a native client needs apart from decoding,
//! drawing and the platform's input devices. The desktop client
//! (horcrux-desktop) and the mobile apps (through horcrux-console-ffi)
//! use the same code, so the protocol exists once outside the browser.
//!
//! * [`net`]: TLS (node CA or a pinned certificate), login, the console
//!   status/ticket API, the API WebSocket for signalling, VM list.
//! * [`session`]: the WebRTC session (str0m, ICE-controlling against the
//!   ICE-lite node, direct UDP and/or the node's TURN relay) and its
//!   data channels; input in, video/audio/control out.
//! * [`touch`]: the web client's touch gesture model (tap, hold-drag,
//!   trackpad mode, two-finger scroll and right click, pinch zoom).
//! * [`files`]: file/drive transfer and the guest printer (C5).
//! * [`follow`]: dynamic resolution (the guest follows the window) and
//!   clipboard sync state machines for clients with a window and a clipboard.
//! * [`frame`], [`ask`]: the frame and label of a domain drawn by the client from the node's record, and the node's
//!   questions (clipboard and file copy only through the policy and an answer from the owner).
//! * [`keys`], [`pad`], [`link`]: text to key codes, the 16-byte gamepad
//!   state, `horcrux-console://` links.
pub mod addr;
pub mod ask;
pub mod files;
pub mod follow;
pub mod frame;
pub mod keys;
pub mod link;
pub mod net;
pub mod pad;
pub mod probe;
pub mod session;
pub mod sessions;
pub mod touch;
pub mod usb;

/// What a client connects to and how. Every value comes from the
/// client's own settings; nothing here has a built-in node or path.
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    /// `https://host:port` of the node.
    pub node: String,
    pub user: String,
    /// VM id for [`session::start`].
    pub vm: String,
    /// Console profile (`desktop`, `gaming`, `console`); empty = the node's
    /// default for the VM.
    pub profile: String,
    /// A PEM file with the node's CA (desktop setting `ca_file`).
    pub ca_file: String,
    /// The node's CA as PEM bytes (mobile apps keep it in app storage).
    pub ca_pem: Vec<u8>,
    /// SHA-256 of the node's certificate (hex, `:` allowed) when no CA is
    /// given; empty = refuse, and report the fingerprint seen.
    pub cert_sha256: String,
    /// How long ICE/DTLS may take before the session gives up.
    pub connect_timeout_ms: u64,
    /// Receive the guest's audio (Opus) as well as video.
    pub audio: bool,
    /// Negotiate microphone transport when the node grants microphone access.
    pub microphone: bool,
    /// Where print jobs of the guest's Horcrux printer are saved (C5);
    /// empty = a `horcrux-console-print` folder in the temporary directory.
    pub print_dir: String,
    /// Ask for a view-only session (watch without input, microphone or USB)
    /// even when the user may send input: shadowing.
    pub view_only: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            node: String::new(),
            user: String::new(),
            vm: String::new(),
            profile: String::new(),
            ca_file: String::new(),
            ca_pem: Vec::new(),
            cert_sha256: String::new(),
            connect_timeout_ms: 15_000,
            audio: false,
            microphone: false,
            print_dir: String::new(),
            view_only: false,
        }
    }
}

/// A VM the Horcrux Console can show now.
#[derive(Debug, Clone, PartialEq)]
pub struct VmEntry {
    pub id: String,
    pub name: String,
    /// The profile that fits the VM (`gaming`, `desktop` or `console`),
    /// see [`net::suggest_profile`].
    pub suggested: String,
}

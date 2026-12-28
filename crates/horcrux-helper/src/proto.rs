//! The wire format: one request per frame, `u32` big-endian length, then a JSON object.
//!
//! The parser is the first thing a taken-over API process reaches, so it is small, bounded and typed:
//! * a frame is at most [`MAX_FRAME`] bytes (the length is checked before a single byte of the body is read);
//! * the object is deserialised straight into [`Request`] with `deny_unknown_fields`: no free-form arguments, no
//!   operation that is not in [`Op`];
//! * every name, id and path is a validating newtype ([`VmId`], [`IfName`], [`AbsPath`]) that refuses what it cannot
//!   prove harmless *at parse time*; the checks against the root-owned policy come later, in `ops`.
//!
//! `parse_frame_body` and `read_frame` are the two entry points the fuzzer drives.
use serde::{Deserialize, Serialize};
use std::io::Read;

pub const VERSION: u32 = 1;
/// Largest frame, header excluded. A QEMU command line is a few KiB.
pub const MAX_FRAME: usize = 64 * 1024;
pub const MAX_ARGS: usize = 512;
pub const MAX_ARG_LEN: usize = 8 * 1024;
pub const MAX_PATH: usize = 4096;
pub const MAX_GRACE_MS: u32 = 600_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    /// Peer closed (or timed out) in the middle of a frame.
    Truncated,
    /// Length 0 or above [`MAX_FRAME`].
    BadLength(usize),
    /// Not a request of this protocol.
    Malformed(String),
    /// Right shape, but a value is refused.
    Refused(String),
    Io(String),
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtoError::Truncated => write!(f, "message cut off"),
            ProtoError::BadLength(n) => write!(f, "message length {n} not allowed"),
            ProtoError::Malformed(m) => write!(f, "malformed request: {m}"),
            ProtoError::Refused(m) => write!(f, "{m}"),
            ProtoError::Io(m) => write!(f, "i/o: {m}"),
        }
    }
}
impl std::error::Error for ProtoError {}

// ---------------------------------------------------------------------
// Validating newtypes
// ---------------------------------------------------------------------

/// A VM id: the rules of `horcrux_core::validation::validate_vm_id` (letters, digits, `-`, at most 64, no leading `-`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct VmId(String);

impl VmId {
    pub fn new(s: &str) -> Result<Self, ProtoError> {
        if s.is_empty()
            || s.len() > 64
            || s.starts_with('-')
            || !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err(ProtoError::Refused(format!("not a VM id: {:?}", clip(s))));
        }
        Ok(VmId(s.to_string()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl TryFrom<String> for VmId {
    type Error = ProtoError;
    fn try_from(s: String) -> Result<Self, ProtoError> {
        VmId::new(&s)
    }
}
impl From<VmId> for String {
    fn from(v: VmId) -> String {
        v.0
    }
}

/// A Linux interface name: what `horcrux_common::valid_ifname` accepts.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct IfName(String);

impl IfName {
    pub fn new(s: &str) -> Result<Self, ProtoError> {
        if !horcrux_common::valid_ifname(s) {
            return Err(ProtoError::Refused(format!(
                "not an interface name: {:?}",
                clip(s)
            )));
        }
        Ok(IfName(s.to_string()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl TryFrom<String> for IfName {
    type Error = ProtoError;
    fn try_from(s: String) -> Result<Self, ProtoError> {
        IfName::new(&s)
    }
}
impl From<IfName> for String {
    fn from(v: IfName) -> String {
        v.0
    }
}

/// An absolute, already normalised path: no `..`, no `.`, no empty component, no NUL or control character, not too long.
/// Whether it lies where the policy allows is decided later; symlinks are resolved (and refused) later too.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AbsPath(String);

impl AbsPath {
    pub fn new(s: &str) -> Result<Self, ProtoError> {
        if s.len() > MAX_PATH || !s.starts_with('/') || s.chars().any(|c| c.is_control()) {
            return Err(ProtoError::Refused(format!(
                "not an absolute path: {:?}",
                clip(s)
            )));
        }
        if s != "/" {
            for comp in s[1..].split('/') {
                if comp.is_empty() || comp == "." || comp == ".." {
                    return Err(ProtoError::Refused(format!(
                        "path is not normalised: {:?}",
                        clip(s)
                    )));
                }
            }
        }
        Ok(AbsPath(s.to_string()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub fn as_path(&self) -> &std::path::Path {
        std::path::Path::new(&self.0)
    }
}
impl TryFrom<String> for AbsPath {
    type Error = ProtoError;
    fn try_from(s: String) -> Result<Self, ProtoError> {
        AbsPath::new(&s)
    }
}
impl From<AbsPath> for String {
    fn from(v: AbsPath) -> String {
        v.0
    }
}

fn clip(s: &str) -> String {
    s.chars().take(80).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Ro,
    Rw,
}

// ---------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub v: u32,
    /// Echoed in the answer.
    pub id: u64,
    pub call: Op,
}

/// The operations, family by family. Adding one means adding a variant here, its checks in `ops`, a hostile test and a
/// line in docs/HORCRUX-PRIVILEGES.md.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Op {
    Ping {},
    // -- family 1: VM start --------------------------------------------------------------------------------
    /// Start QEMU for `vm_id` as the VM's own account: grants, sockets, log, seccomp, `setsid`. `binary` must be one of the
    /// policy's QEMU binaries; `args` is the final command line, checked token by token.
    VmLaunch {
        vm_id: VmId,
        binary: AbsPath,
        args: Vec<String>,
    },
    /// SIGTERM, then SIGKILL, the QEMU processes of an isolated VM (found by the account's uid and the pidfile argument).
    VmStop {
        vm_id: VmId,
        term_grace_ms: u32,
        kill_grace_ms: u32,
    },
    /// Remove every ACL entry the VM's account was given.
    VmRelease {
        vm_id: VmId,
    },
    /// A VM that is gone for good: release, forget its status, free its account.
    VmForget {
        vm_id: VmId,
    },
    /// Hot-plug: give the running VM's account access to one more path.
    VmGrant {
        vm_id: VmId,
        path: AbsPath,
        access: Access,
    },
    /// Give the running VM's account access to the USB device with these ids.
    VmGrantUsb {
        vm_id: VmId,
        vendor: u16,
        product: u16,
    },
    /// Create the tap of NIC `index` of `vm_id` (its name is derived, never given), owned by the VM's account, enslaved to an
    /// existing bridge.
    TapCreate {
        vm_id: VmId,
        index: u8,
        bridge: IfName,
        vlan: Option<u16>,
        rate_mbps: Option<u32>,
    },
    /// Remove every tap of the VM.
    TapRemoveAll {
        vm_id: VmId,
    },
}

impl Op {
    pub fn name(&self) -> &'static str {
        match self {
            Op::Ping {} => "ping",
            Op::VmLaunch { .. } => "vm_launch",
            Op::VmStop { .. } => "vm_stop",
            Op::VmRelease { .. } => "vm_release",
            Op::VmForget { .. } => "vm_forget",
            Op::VmGrant { .. } => "vm_grant",
            Op::VmGrantUsb { .. } => "vm_grant_usb",
            Op::TapCreate { .. } => "tap_create",
            Op::TapRemoveAll { .. } => "tap_remove_all",
        }
    }
    /// The VM this operation is about, if any (the server serialises operations per VM).
    pub fn vm(&self) -> Option<&VmId> {
        match self {
            Op::Ping {} => None,
            Op::VmLaunch { vm_id, .. }
            | Op::VmStop { vm_id, .. }
            | Op::VmRelease { vm_id }
            | Op::VmForget { vm_id }
            | Op::VmGrant { vm_id, .. }
            | Op::VmGrantUsb { vm_id, .. }
            | Op::TapCreate { vm_id, .. }
            | Op::TapRemoveAll { vm_id } => Some(vm_id),
        }
    }
}

/// Bounds that serde cannot express.
fn bound(r: Request) -> Result<Request, ProtoError> {
    if r.v != VERSION {
        return Err(ProtoError::Refused(format!(
            "protocol version {} is not supported",
            r.v
        )));
    }
    match &r.call {
        Op::VmLaunch { args, .. } => {
            if args.is_empty() || args.len() > MAX_ARGS {
                return Err(ProtoError::Refused(
                    "number of arguments out of range".into(),
                ));
            }
            let mut total = 0usize;
            for a in args {
                total += a.len();
                if a.len() > MAX_ARG_LEN || a.contains('\0') {
                    return Err(ProtoError::Refused(
                        "an argument is too long or holds NUL".into(),
                    ));
                }
            }
            if total > MAX_FRAME {
                return Err(ProtoError::Refused("arguments too long".into()));
            }
        }
        Op::VmStop {
            term_grace_ms,
            kill_grace_ms,
            ..
        } if *term_grace_ms > MAX_GRACE_MS || *kill_grace_ms > MAX_GRACE_MS => {
            return Err(ProtoError::Refused("grace period out of range".into()));
        }
        Op::TapCreate {
            index,
            vlan,
            rate_mbps,
            ..
        } => {
            if *index as usize >= horcrux_common::MAX_VM_NICS {
                return Err(ProtoError::Refused("NIC index out of range".into()));
            }
            if vlan.is_some_and(|v| !(1..=4094).contains(&v)) {
                return Err(ProtoError::Refused("VLAN tag must be 1-4094".into()));
            }
            if rate_mbps.is_some_and(|m| m == 0 || m > 1_000_000) {
                return Err(ProtoError::Refused("rate out of range".into()));
            }
        }
        _ => {}
    }
    Ok(r)
}

/// Parse the body of one frame (fuzz entry point). Never panics, never allocates more than the body.
pub fn parse_frame_body(body: &[u8]) -> Result<Request, ProtoError> {
    if body.is_empty() || body.len() > MAX_FRAME {
        return Err(ProtoError::BadLength(body.len()));
    }
    let r: Request = serde_json::from_slice(body)
        .map_err(|e| ProtoError::Malformed(e.to_string().chars().take(200).collect()))?;
    bound(r)
}

/// Read one frame from a stream (fuzz entry point). `Ok(None)` = clean end before a new frame.
pub fn read_frame<R: Read>(r: &mut R) -> Result<Option<Request>, ProtoError> {
    let mut hdr = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match r.read(&mut hdr[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(ProtoError::Truncated),
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err(if got == 0 {
                    ProtoError::Io("timeout".into())
                } else {
                    ProtoError::Truncated
                })
            }
            Err(e) => return Err(ProtoError::Io(e.to_string())),
        }
    }
    let len = u32::from_be_bytes(hdr) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(ProtoError::BadLength(len));
    }
    let mut body = vec![0u8; len];
    let mut got = 0;
    while got < len {
        match r.read(&mut body[got..]) {
            Ok(0) => return Err(ProtoError::Truncated),
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err(ProtoError::Truncated)
            }
            Err(e) => return Err(ProtoError::Io(e.to_string())),
        }
    }
    parse_frame_body(&body).map(Some)
}

pub fn write_frame<W: std::io::Write, T: Serialize>(w: &mut W, v: &T) -> std::io::Result<()> {
    let body = serde_json::to_vec(v).map_err(std::io::Error::other)?;
    if body.len() > MAX_FRAME {
        return Err(std::io::Error::other("frame too large"));
    }
    w.write_all(&(body.len() as u32).to_be_bytes())?;
    w.write_all(&body)?;
    w.flush()
}

// ---------------------------------------------------------------------
// Answers
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    Ok,
    /// The caller is not allowed to talk to the helper at all.
    Denied,
    /// The request is well formed, but the policy refuses it (path outside the allow list, foreign VM, ...).
    Refused,
    /// The request is fine, but this VM cannot run unprivileged (`isolation::scan` blocker): never retried as root.
    NeedsRoot,
    /// Could not parse the frame.
    Malformed,
    /// The operation was tried and failed.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub id: u64,
    pub code: Code,
    #[serde(default)]
    pub message: String,
    /// Operation result (e.g. the account of a launched VM).
    #[serde(default)]
    pub data: serde_json::Value,
}

impl Reply {
    pub fn ok(id: u64, data: serde_json::Value) -> Reply {
        Reply {
            id,
            code: Code::Ok,
            message: String::new(),
            data,
        }
    }
    pub fn err(id: u64, code: Code, message: impl Into<String>) -> Reply {
        Reply {
            id,
            code,
            message: message.into(),
            data: serde_json::Value::Null,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(v: serde_json::Value) -> Result<Request, ProtoError> {
        parse_frame_body(v.to_string().as_bytes())
    }

    #[test]
    fn a_good_request_parses() {
        let r = req(serde_json::json!({"v":1,"id":7,"call":{"op":"vm_release","vm_id":"vm-1"}}))
            .unwrap();
        assert_eq!(r.call.name(), "vm_release");
        assert_eq!(r.call.vm().unwrap().as_str(), "vm-1");
    }

    #[test]
    fn names_and_paths_are_refused_at_parse_time() {
        for bad in [
            "",
            "-x",
            "a/b",
            "../x",
            "a b",
            "a\0b",
            &"a".repeat(65),
            "vm_1",
            "vm.1",
        ] {
            assert!(VmId::new(bad).is_err(), "{bad:?}");
        }
        for bad in [
            "", "rel/p", "/a/../b", "/a/./b", "/a//b", "/a/", "/a\nb", "/a\0b",
        ] {
            assert!(AbsPath::new(bad).is_err(), "{bad:?}");
        }
        assert!(AbsPath::new("/var/lib/horcrux/vms/a.qcow2").is_ok());
        assert!(IfName::new("vmbr0").is_ok());
        for bad in ["", "a/b", "a b", "0123456789abcdef", "..", "."] {
            assert!(IfName::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn unknown_operations_fields_and_versions_are_malformed() {
        assert!(req(serde_json::json!({"v":1,"id":1,"call":{"op":"run","argv":["id"]}})).is_err());
        assert!(req(
            serde_json::json!({"v":1,"id":1,"call":{"op":"vm_release","vm_id":"a","extra":1}})
        )
        .is_err());
        assert!(req(serde_json::json!({"v":1,"id":1,"extra":1,"call":{"op":"ping"}})).is_err());
        assert!(req(serde_json::json!({"v":2,"id":1,"call":{"op":"ping"}})).is_err());
        assert!(req(serde_json::json!({"v":1,"call":{"op":"ping"}})).is_err());
        assert!(parse_frame_body(b"").is_err());
        assert!(parse_frame_body(b"[]").is_err());
        assert!(parse_frame_body(b"{").is_err());
    }

    #[test]
    fn bounds_hold() {
        let launch = |args: Vec<String>| {
            req(
                serde_json::json!({"v":1,"id":1,"call":{"op":"vm_launch","vm_id":"a","binary":"/usr/bin/qemu-system-x86_64","args":args}}),
            )
        };
        assert!(launch(vec![]).is_err());
        assert!(launch(vec!["-m".into(); MAX_ARGS + 1]).is_err());
        assert!(launch(vec!["x".repeat(MAX_ARG_LEN + 1)]).is_err());
        assert!(launch(vec!["a\0b".into()]).is_err());
        assert!(launch(vec!["-m".into(), "512".into()]).is_ok());
        let tap = |i: u32, v: Option<u32>, r: Option<u64>| {
            req(
                serde_json::json!({"v":1,"id":1,"call":{"op":"tap_create","vm_id":"a","index":i,"bridge":"vmbr0","vlan":v,"rate_mbps":r}}),
            )
        };
        assert!(tap(0, None, None).is_ok());
        assert!(tap(8, None, None).is_err());
        assert!(tap(0, Some(0), None).is_err());
        assert!(tap(0, Some(4095), None).is_err());
        assert!(tap(0, None, Some(0)).is_err());
    }

    #[test]
    fn frames_are_bounded_and_cut_off_ones_are_refused() {
        // too long: refused from the header alone
        let mut hdr: &[u8] = &((MAX_FRAME as u32 + 1).to_be_bytes());
        assert_eq!(
            read_frame(&mut hdr),
            Err(ProtoError::BadLength(MAX_FRAME + 1))
        );
        let mut hdr: &[u8] = &0u32.to_be_bytes();
        assert_eq!(read_frame(&mut hdr), Err(ProtoError::BadLength(0)));
        let mut huge: &[u8] = &u32::MAX.to_be_bytes();
        assert!(matches!(
            read_frame(&mut huge),
            Err(ProtoError::BadLength(_))
        ));
        // cut off in the header, in the body
        let mut c: &[u8] = &[0, 0];
        assert_eq!(read_frame(&mut c), Err(ProtoError::Truncated));
        let mut c: &[u8] = &[0, 0, 0, 10, b'{'];
        assert_eq!(read_frame(&mut c), Err(ProtoError::Truncated));
        // clean end
        let mut e: &[u8] = &[];
        assert_eq!(read_frame(&mut e), Ok(None));
        // round trip
        let body = br#"{"v":1,"id":3,"call":{"op":"ping"}}"#;
        let mut buf = (body.len() as u32).to_be_bytes().to_vec();
        buf.extend_from_slice(body);
        let mut s: &[u8] = &buf;
        assert_eq!(read_frame(&mut s).unwrap().unwrap().id, 3);
    }

    #[test]
    fn deeply_nested_json_does_not_crash() {
        let mut s = String::from(r#"{"v":1,"id":1,"call":"#);
        s.push_str(&"[".repeat(5000));
        assert!(parse_frame_body(s.as_bytes()).is_err());
    }
}

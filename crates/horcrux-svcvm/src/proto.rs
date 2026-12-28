//! The conversation with the USB VM's agent over vsock 4300: JSON lines, the host asks, the VM answers. The VM is UNTRUSTED: every answer is
//! size-capped before it is parsed, every field is validated against a strict alphabet, a report with too many devices or any bad entry is dropped
//! WHOLE (no half-trusted list), and nothing the VM sends is ever used as a path, a command or a domain name.

use crate::usb::{Device, Iface};
use serde_json::Value;

/// hard cap on one answer line (32 devices of about 300 bytes each fit)
pub const MAX_LINE: usize = 16 * 1024;
const MAX_IFACES: usize = 16;

pub fn list_request() -> String {
    r#"{"op":"list"}"#.into()
}
pub fn ping_request() -> String {
    r#"{"op":"ping"}"#.into()
}
/// `ifaces`: only these interface numbers get authorized (composite device); `None` = all of them
pub fn authorize_request(path: &str, ifaces: Option<&[u8]>) -> Result<String, String> {
    if !valid_path(path) {
        return Err("bad port path".into());
    }
    Ok(match ifaces {
        None => format!(r#"{{"op":"authorize","path":"{path}"}}"#),
        Some(i) => format!(
            r#"{{"op":"authorize","path":"{path}","ifaces":[{}]}}"#,
            i.iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join(",")
        ),
    })
}
pub fn deauthorize_request(path: &str) -> Result<String, String> {
    if !valid_path(path) {
        return Err("bad port path".into());
    }
    Ok(format!(r#"{{"op":"deauthorize","path":"{path}"}}"#))
}

/// sysfs names of USB devices: `1-1`, `1-1.2`, `2-3.4.1`
pub fn valid_path(p: &str) -> bool {
    let b = p.as_bytes();
    !b.is_empty()
        && b.len() <= 24
        && b[0].is_ascii_digit()
        && p.contains('-')
        && b.iter()
            .all(|c| c.is_ascii_digit() || *c == b'-' || *c == b'.')
        && !p.starts_with('-')
        && !p.ends_with(['-', '.'])
        && !p.contains("..")
        && p.matches('-').count() == 1
}
fn hex4(s: &str) -> bool {
    s.len() == 4
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
/// Free text from the VM (serial, product): printable ASCII only, anything else becomes `_`, cut at `max`. Never contains `@` or `:` (they delimit the key).
pub fn sanitize(s: &str, max: usize) -> String {
    s.chars()
        .take(max)
        .map(|c| {
            if c.is_ascii_alphanumeric() || " ._-+/()".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn parse_list(line: &str, max_devices: usize) -> Result<Vec<Device>, String> {
    if line.len() > MAX_LINE {
        return Err("answer too long".into());
    }
    let v: Value = serde_json::from_str(line).map_err(|e| format!("not JSON: {e}"))?;
    if v.get("ok") != Some(&Value::Bool(true)) {
        return Err("the agent did not say ok".into());
    }
    let arr = v
        .get("devices")
        .and_then(|d| d.as_array())
        .ok_or("no device list")?;
    if arr.len() > max_devices {
        return Err(format!(
            "{} devices reported, the limit is {max_devices}: the whole report is dropped",
            arr.len()
        ));
    }
    let mut out: Vec<Device> = Vec::new();
    for d in arr {
        let s = |k: &str| {
            d.get(k)
                .and_then(|x| x.as_str())
                .ok_or(format!("missing {k}"))
        };
        let path = s("path")?;
        let (vid, pid) = (s("vid")?, s("pid")?);
        if !valid_path(path) || !hex4(vid) || !hex4(pid) {
            return Err(format!("bad identity {path:?} {vid:?} {pid:?}"));
        }
        let serial = sanitize(d.get("serial").and_then(|x| x.as_str()).unwrap_or(""), 64);
        let product = sanitize(d.get("product").and_then(|x| x.as_str()).unwrap_or(""), 64);
        let ifs = d
            .get("ifaces")
            .and_then(|x| x.as_array())
            .ok_or("missing ifaces")?;
        if ifs.len() > MAX_IFACES {
            return Err("too many interfaces".into());
        }
        let mut ifaces = Vec::new();
        for i in ifs {
            let t = i
                .as_array()
                .filter(|t| t.len() == 3)
                .ok_or("bad interface")?;
            let n = |x: &Value| {
                x.as_u64()
                    .filter(|n| *n <= 255)
                    .map(|n| n as u8)
                    .ok_or("bad interface number")
            };
            ifaces.push(Iface {
                class: n(&t[0])?,
                sub: n(&t[1])?,
                proto: n(&t[2])?,
            });
        }
        if out.iter().any(|o| o.path == path) {
            return Err(format!("port {path} reported twice"));
        }
        out.push(Device {
            path: path.into(),
            vid: vid.into(),
            pid: pid.into(),
            serial,
            product,
            ifaces,
        });
    }
    Ok(out)
}

pub fn ack_ok(line: &str) -> bool {
    serde_json::from_str::<Value>(line)
        .ok()
        .map(|v| v.get("ok") == Some(&Value::Bool(true)))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"{"ok":true,"devices":[{"path":"1-1","vid":"0627","pid":"0001","serial":"KBDA","product":"QEMU USB Keyboard","ifaces":[[3,1,1]]},{"path":"1-2.3","vid":"46f4","pid":"0001","serial":"S1","product":"QEMU HARDDISK","ifaces":[[8,6,80]]}]}"#;

    #[test]
    fn a_good_report_parses() {
        let d = parse_list(GOOD, 32).unwrap();
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].key(), "0627:0001:KBDA@1-1");
        assert_eq!(d[1].ifaces[0].proto, 80);
    }
    #[test]
    fn a_lying_or_hostile_report_is_dropped_whole() {
        for (bad, why) in [
            ("{nope", "not json"),
            (r#"{"ok":false,"devices":[]}"#, "not ok"),
            (r#"{"ok":true}"#, "no list"),
            (
                r#"{"ok":true,"devices":[{"path":"../etc","vid":"0627","pid":"0001","ifaces":[[3,1,1]]}]}"#,
                "path traversal",
            ),
            (
                r#"{"ok":true,"devices":[{"path":"1-1","vid":"ZZZZ","pid":"0001","ifaces":[[3,1,1]]}]}"#,
                "bad vid",
            ),
            (
                r#"{"ok":true,"devices":[{"path":"1-1","vid":"0627","pid":"0001","ifaces":[[3,1,300]]}]}"#,
                "byte overflow",
            ),
            (
                r#"{"ok":true,"devices":[{"path":"1-1","vid":"0627","pid":"0001","ifaces":[[3,1]]}]}"#,
                "short triple",
            ),
            (
                r#"{"ok":true,"devices":[{"path":"1-1","vid":"0627","pid":"0001","ifaces":[]},{"path":"1-1","vid":"0627","pid":"0002","ifaces":[]}]}"#,
                "duplicate port",
            ),
        ] {
            assert!(parse_list(bad, 32).is_err(), "{why}");
        }
    }
    #[test]
    fn too_many_devices_and_too_long_lines_are_refused() {
        let one = r#"{"path":"1-1","vid":"0627","pid":"0001","ifaces":[[3,1,1]]}"#;
        let many = format!(r#"{{"ok":true,"devices":[{}]}}"#, vec![one; 33].join(","));
        assert!(parse_list(&many, 32).unwrap_err().contains("limit"));
        assert!(parse_list(&"x".repeat(MAX_LINE + 1), 32).is_err());
    }
    #[test]
    fn free_text_cannot_break_the_key_or_the_log() {
        let l = r#"{"ok":true,"devices":[{"path":"1-1","vid":"0627","pid":"0001","serial":"a@b:c\n\u0000\"x","product":"<script>","ifaces":[[3,1,1]]}]}"#;
        let d = &parse_list(l, 32).unwrap()[0];
        assert!(!d.serial.contains(['@', ':', '\n', '"']));
        assert!(!d.product.contains(['<', '>']));
        assert_eq!(d.key().matches('@').count(), 1);
    }
    #[test]
    fn requests_only_carry_validated_paths() {
        assert!(authorize_request("1-1.2", None).unwrap().contains("1-1.2"));
        assert_eq!(
            authorize_request("1-1", Some(&[0, 2])).unwrap(),
            r#"{"op":"authorize","path":"1-1","ifaces":[0,2]}"#
        );
        for bad in [
            "", "1", "1-", "-1", "1-1;rm", "1-1\"", "a-b", "1--1", "1-1.", "1-1-2",
        ] {
            assert!(authorize_request(bad, None).is_err(), "{bad}");
            assert!(deauthorize_request(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn acks() {
        assert!(ack_ok(r#"{"ok":true}"#));
        assert!(!ack_ok(r#"{"ok":false}"#) && !ack_ok("garbage") && !ack_ok(r#"{"ok":"true"}"#));
    }
}

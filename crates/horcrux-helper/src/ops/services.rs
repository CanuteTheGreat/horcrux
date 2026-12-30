//! Fixed init operations. The daemon selects the init system and program.
use super::{own, Ctx, OpError, OpResult};
use crate::proto::{ClusterVerb, IpmiVerb, PowerAction, ServiceUnit, ServiceVerb};
use std::path::Path;

pub fn control(ctx: &Ctx, unit: ServiceUnit, verb: ServiceVerb) -> OpResult {
    if ctx.enforce && !ctx.policy.services.contains(&unit) {
        return Err(OpError::refused("unit absent from services policy"));
    }
    let name = unit.as_str();
    let action = verb.as_str();
    let (tool, args) = if unit == ServiceUnit::Corosync && verb == ServiceVerb::Reload {
        ("corosync-cfgtool", vec!["-R"])
    } else if !Path::new("/run/systemd/system").exists()
        && (Path::new("/sbin/rc-service").exists() || Path::new("/usr/sbin/rc-service").exists())
    {
        ("rc-service", vec![name, action])
    } else if verb == ServiceVerb::Status {
        ("systemctl", vec!["is-active", name])
    } else {
        ("systemctl", vec![action, name])
    };
    Ok(own::run_raw(&own::san_tool(ctx, tool), &args, 120)?.json())
}

pub fn power(ctx: &Ctx, action: PowerAction) -> OpResult {
    if ctx.enforce && !ctx.policy.allow_reboot {
        return Err(OpError::refused("allow_reboot is off"));
    }
    match action {
        PowerAction::Reboot => Ok(own::run_raw(&own::san_tool(ctx, "reboot"), &[], 10)?.json()),
    }
}

pub fn cluster(ctx: &Ctx, verb: ClusterVerb) -> OpResult {
    let arg = match verb {
        ClusterVerb::Quorum => "-s",
        ClusterVerb::Version => "-V",
    };
    Ok(own::run_raw(&own::san_tool(ctx, "corosync-quorumtool"), &[arg], 10)?.json())
}

pub fn ipmi(ctx: &Ctx, verb: IpmiVerb) -> OpResult {
    match verb {
        IpmiVerb::Sensors => Ok(own::run_raw(
            &own::san_tool(ctx, "ipmitool"),
            &["-I", "open", "sensor", "list"],
            30,
        )?
        .json()),
    }
}

pub fn kernel_log(ctx: &Ctx, lines: u16) -> OpResult {
    if !(1..=20000).contains(&lines) {
        return Err(OpError::refused("kernel log line limit"));
    }
    let count = lines.to_string();
    let journal = own::run_capture(
        &own::san_tool(ctx, "journalctl"),
        &["-k", "--no-pager", "-o", "short-iso", "-n", &count],
        15,
        true,
    );
    let mut out = match journal {
        Ok(v) if v.ok => v,
        _ => own::run_capture(
            &own::san_tool(ctx, "dmesg"),
            &["--time-format", "iso"],
            15,
            true,
        )?,
    };
    let skip = out
        .stdout
        .lines()
        .count()
        .saturating_sub(usize::from(lines));
    out.stdout = out.stdout.lines().skip(skip).collect::<Vec<_>>().join("\n");
    Ok(out.json())
}

/// Return only Horcrux firewall records. Bound each line and the JSON-escaped
/// total independently and keep reading after the reply buffer fills.
pub(super) fn firewall_tail(input: impl std::io::Read) -> Vec<u8> {
    use std::io::{BufRead, BufReader, Read};
    let mut input = BufReader::new(input);
    let mut records = std::collections::VecDeque::new();
    let mut size = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.by_ref().take(8192).read_until(b'\n', &mut line) {
            Err(_) | Ok(0) => break,
            _ => {}
        }
        if line.len() == 8192 && !line.ends_with(b"\n") {
            if input.skip_until(b'\n').is_err() {
                break;
            }
            continue;
        }
        let text = String::from_utf8_lossy(&line);
        if !text.contains("hx-fw: ") {
            continue;
        }
        let bytes = serde_json::to_string(&text).expect("string").len();
        size += bytes;
        records.push_back((bytes, text.into_owned()));
        while size > own::MAX_OUT {
            size -= records.pop_front().expect("nonempty").0;
        }
    }
    records
        .into_iter()
        .flat_map(|(_, line)| line.into_bytes())
        .collect()
}

pub fn membership(ctx: &Ctx, group: &str, user: &str, add: bool) -> OpResult {
    let valid = |s: &str| {
        s.len() <= 32
            && s.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
            && s.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
    };
    if !valid(group)
        || !group.starts_with("horcrux-")
        || group == "horcrux-"
        || !valid(user)
        || user == "root"
    {
        return Err(OpError::refused("invalid Horcrux role group or user"));
    }
    own::run(
        &own::san_tool(ctx, "gpasswd"),
        &[if add { "-a" } else { "-d" }, user, group],
    )?;
    Ok(serde_json::json!({}))
}

#[cfg(test)]
mod tests {
    #[test]
    fn newest_firewall_event_survives_large_log() {
        let log = format!(
            "{}{}private message\nhx-fw: last\n",
            "hx-fw: old\n".repeat(100000),
            "x".repeat(20000)
        );
        let out = String::from_utf8(super::firewall_tail(log.as_bytes())).unwrap();
        assert!(out.ends_with("hx-fw: last\n"));
        assert!(!out.contains("private"));
        assert!(serde_json::to_string(&out).unwrap().len() <= super::own::MAX_OUT);
    }
}

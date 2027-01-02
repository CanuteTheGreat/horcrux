//! Docker and Podman through the Docker compatible API (`/containers/...`, both engines serve it on their unix socket).
use super::http::{enc, Api};
use super::{Ctx, OpError, OpResult};
use crate::proto::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// The answer of log and exec calls keeps this much text.
const TEXT_CAP: usize = 24 * 1024;
/// A list answer is cut at this many bytes of JSON (a frame carries 64 KiB).
const LIST_CAP: usize = 44 * 1024;

pub fn run(ctx: &Ctx, api: &Api, kind: EngineKind, call: &EngineCall) -> OpResult {
    match call {
        EngineCall::Version {} => version(api, kind),
        EngineCall::List { all } => list(ctx, api, *all),
        EngineCall::Inspect { name } => {
            let v = target(ctx, api, name, false)?;
            to(&info(ctx, &v))
        }
        EngineCall::Create { spec } => create(ctx, api, spec),
        EngineCall::Start { name } => {
            let v = target(ctx, api, name, true)?;
            state_call(api, &v, "start", "")
        }
        EngineCall::Stop {
            name, timeout_secs, ..
        } => {
            let v = target(ctx, api, name, false)?;
            state_call(
                api,
                &v,
                "stop",
                &format!("?t={}", timeout_secs.unwrap_or(10)),
            )
        }
        EngineCall::Restart { name, timeout_secs } => {
            let v = target(ctx, api, name, true)?;
            state_call(
                api,
                &v,
                "restart",
                &format!("?t={}", timeout_secs.unwrap_or(10)),
            )
        }
        EngineCall::Pause { name } => {
            let v = target(ctx, api, name, false)?;
            state_call(api, &v, "pause", "")
        }
        EngineCall::Unpause { name } => {
            let v = target(ctx, api, name, false)?;
            state_call(api, &v, "unpause", "")
        }
        EngineCall::Remove {
            name,
            force,
            volumes,
        } => {
            let v = target(ctx, api, name, false)?;
            let id = id_of(&v);
            let (code, data) = api.raw(
                "DELETE",
                &format!(
                    "/containers/{id}?force={}&v={}",
                    *force as u8, *volumes as u8
                ),
                None,
                120,
            )?;
            if !(200..300).contains(&code) {
                return Err(api.error(code, &data));
            }
            Ok(json!({}))
        }
        EngineCall::Logs {
            name,
            tail,
            since,
            timestamps,
        } => logs(ctx, api, name, *tail, *since, *timestamps),
        EngineCall::Exec {
            name,
            argv,
            timeout_secs,
        } => exec(ctx, api, name, argv, timeout_secs.unwrap_or(30)),
        EngineCall::Stats { name } => {
            let v = target(ctx, api, name, false)?;
            stats(api, &id_of(&v))
        }
        EngineCall::Commit { name, image } => {
            let v = target(ctx, api, name, false)?;
            let (repo, tag) = split_tag(image.as_str());
            let j = api.json(
                "POST",
                &format!(
                    "/commit?container={}&repo={}&tag={}&pause=true",
                    id_of(&v),
                    enc(repo, true),
                    enc(tag, false)
                ),
                None,
                300,
            )?;
            to(&Created {
                id: short(j["Id"].as_str().unwrap_or("")),
            })
        }
        EngineCall::NicNames { name, ct_id } => {
            let v = target(ctx, api, name, false)?;
            nic_names(ctx, &v, ct_id.as_str())
        }
        EngineCall::Copy { .. }
        | EngineCall::InstanceStateful { .. }
        | EngineCall::InstanceHostName { .. } => Err(OpError::failed(format!(
            "{}: this call is for Incus and LXD",
            kind.name()
        ))),
        EngineCall::ImageList {} => images(api),
        EngineCall::ImagePull { image } => pull(api, image),
        EngineCall::ImageRemove { image, force } => {
            let (code, data) = api.raw(
                "DELETE",
                &format!(
                    "/images/{}?force={}",
                    enc(image.as_str(), true),
                    *force as u8
                ),
                None,
                120,
            )?;
            if !(200..300).contains(&code) {
                return Err(api.error(code, &data));
            }
            Ok(json!({}))
        }
        EngineCall::ImageTag { image, target } => {
            let (repo, tag) = split_tag(target.as_str());
            let (code, data) = api.raw(
                "POST",
                &format!(
                    "/images/{}/tag?repo={}&tag={}",
                    enc(image.as_str(), true),
                    enc(repo, true),
                    enc(tag, false)
                ),
                None,
                60,
            )?;
            if !(200..300).contains(&code) {
                return Err(api.error(code, &data));
            }
            Ok(json!({}))
        }
        EngineCall::ImageInspect { image } => {
            let v = api.json(
                "GET",
                &format!("/images/{}/json", enc(image.as_str(), true)),
                None,
                30,
            )?;
            Ok(image_facts(&v))
        }
        EngineCall::VolumeInspect { name } => {
            let v = api.json(
                "GET",
                &format!("/volumes/{}", enc(name.as_str(), false)),
                None,
                30,
            )?;
            Ok(json!({
                "Name": v["Name"], "Driver": v["Driver"], "Mountpoint": v["Mountpoint"],
                "Scope": v["Scope"], "CreatedAt": v["CreatedAt"], "Labels": v["Labels"],
            }))
        }
        EngineCall::NetworkList {} => networks(api),
        EngineCall::NetworkInspect { name } => {
            let v = api.json(
                "GET",
                &format!("/networks/{}", enc(name.as_str(), false)),
                None,
                30,
            )?;
            to(&network_of(&v))
        }
        EngineCall::NetworkCreate { spec } => network_create(api, spec),
        EngineCall::NetworkRemove { name } => {
            let n = managed_network(ctx, api, name)?;
            api.json("DELETE", &format!("/networks/{}", id_of(&n)), None, 60)?;
            Ok(json!({}))
        }
        EngineCall::NetworkConnect {
            network,
            container,
            aliases,
        } => {
            let n = managed_network(ctx, api, network)?;
            let c = target(ctx, api, container, false)?;
            let mut ep = json!({});
            if !aliases.is_empty() {
                ep["Aliases"] = json!(aliases.iter().map(|a| a.as_str()).collect::<Vec<_>>());
            }
            api.json(
                "POST",
                &format!("/networks/{}/connect", id_of(&n)),
                Some(&json!({"Container": id_of(&c), "EndpointConfig": ep})),
                60,
            )?;
            Ok(json!({}))
        }
        EngineCall::NetworkDisconnect {
            network,
            container,
            force,
        } => {
            let n = managed_network(ctx, api, network)?;
            let c = target(ctx, api, container, false)?;
            api.json(
                "POST",
                &format!("/networks/{}/disconnect", id_of(&n)),
                Some(&json!({"Container": id_of(&c), "Force": force})),
                60,
            )?;
            Ok(json!({}))
        }
        EngineCall::VolumeList {} => volumes(api),
        EngineCall::VolumeCreate { name } => {
            let j = api.json(
                "POST",
                "/volumes/create",
                Some(&json!({"Name": name.as_str(), "Labels": {MANAGED_LABEL: "1"}})),
                60,
            )?;
            to(&volume_of(&j))
        }
        EngineCall::VolumeRemove { name } => {
            let v = api.json(
                "GET",
                &format!("/volumes/{}", enc(name.as_str(), false)),
                None,
                30,
            )?;
            if ctx.enforce && !labelled(&v["Labels"], false) {
                return Err(OpError::refused(format!(
                    "volume {} is not managed by Horcrux (label {MANAGED_LABEL}=1)",
                    name.as_str()
                )));
            }
            api.json(
                "DELETE",
                &format!("/volumes/{}", enc(name.as_str(), false)),
                None,
                60,
            )?;
            Ok(json!({}))
        }
        EngineCall::Events { since } => events(api, *since),
    }
}

fn to<T: serde::Serialize>(v: &T) -> OpResult {
    serde_json::to_value(v).map_err(|e| OpError::failed(e.to_string()))
}

fn short(id: &str) -> String {
    id.trim_start_matches("sha256:").chars().take(12).collect()
}

fn id_of(v: &Value) -> String {
    // the full id found by the check: the request then cannot be redirected by a rename between check and use
    let id = v["Id"]
        .as_str()
        .or_else(|| v["Name"].as_str())
        .unwrap_or("");
    id.to_string()
}

/// `repo:tag` -> (repo, tag): the tag starts after the last `:` that comes after the last `/`; default `latest`.
fn split_tag(s: &str) -> (&str, &str) {
    let after_slash = s.rfind('/').map_or(0, |i| i + 1);
    match s[after_slash..].rfind(':') {
        Some(i) if !s.contains('@') => (&s[..after_slash + i], &s[after_slash + i + 1..]),
        _ => (s, "latest"),
    }
}

/// The managed mark on a label map (`Labels` of an inspect or a list entry).
fn labelled(labels: &Value, legacy_ok: bool) -> bool {
    labels[MANAGED_LABEL].as_str() == Some("1") || (legacy_ok && labels[LEGACY_LABEL].is_string())
}

fn is_managed(ctx: &Ctx, labels: &Value) -> bool {
    labelled(labels, ctx.policy.engine.legacy_label)
}

fn version(api: &Api, kind: EngineKind) -> OpResult {
    let v = api.json("GET", "/version", None, 15)?;
    to(&EngineVersion {
        engine: kind.name().to_string(),
        version: v["Version"].as_str().unwrap_or("").to_string(),
        api: v["ApiVersion"].as_str().unwrap_or("").to_string(),
    })
}

fn summary(ctx: &Ctx, c: &Value) -> Option<ContainerSummary> {
    let id = c["Id"].as_str()?;
    let name = c["Names"]
        .as_array()
        .and_then(|n| n.first())
        .and_then(|n| n.as_str())
        .unwrap_or("")
        .trim_start_matches('/')
        .to_string();
    let mut host_ports: Vec<u16> = c["Ports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| u16::try_from(p["PublicPort"].as_u64()?).ok())
        .collect();
    host_ports.dedup();
    Some(ContainerSummary {
        id: short(id),
        name,
        state: c["State"].as_str().unwrap_or("").to_string(),
        image: c["Image"].as_str().unwrap_or("").to_string(),
        created: c["Created"].as_i64().unwrap_or(0),
        managed: is_managed(ctx, &c["Labels"]),
        horcrux_id: c["Labels"][LEGACY_LABEL].as_str().map(str::to_string),
        host_ports,
    })
}

fn list(ctx: &Ctx, api: &Api, all: bool) -> OpResult {
    let v = api.json(
        "GET",
        if all {
            "/containers/json?all=1"
        } else {
            "/containers/json"
        },
        None,
        60,
    )?;
    let mut out = ContainerList::default();
    let mut size = 0;
    for c in v.as_array().into_iter().flatten() {
        let Some(s) = summary(ctx, c) else { continue };
        size += serde_json::to_string(&s).map(|t| t.len()).unwrap_or(0) + 1;
        if size > LIST_CAP {
            out.truncated = true;
            break;
        }
        out.containers.push(s);
    }
    to(&out)
}

fn info(ctx: &Ctx, v: &Value) -> ContainerInfo {
    let st = &v["State"];
    let nets = v["NetworkSettings"]["Networks"].as_object();
    let ip = nets
        .into_iter()
        .flat_map(|m| m.values())
        .filter_map(|n| n["IPAddress"].as_str())
        .find(|a| !a.is_empty())
        .or_else(|| {
            v["NetworkSettings"]["IPAddress"]
                .as_str()
                .filter(|a| !a.is_empty())
        })
        .map(str::to_string);
    let created = v["Created"]
        .as_str()
        .and_then(|t| t.get(..19))
        .map(parse_time)
        .unwrap_or(0);
    let mounts: Vec<MountFact> = v["Mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .take(64)
        .map(|m| MountFact {
            kind: m["Type"].as_str().unwrap_or("").to_string(),
            name: m["Name"].as_str().unwrap_or("").to_string(),
            source: m["Source"].as_str().unwrap_or("").to_string(),
            destination: m["Destination"].as_str().unwrap_or("").to_string(),
        })
        .collect();
    ContainerInfo {
        full_id: v["Id"].as_str().unwrap_or("").to_string(),
        mounts,
        id: short(v["Id"].as_str().unwrap_or("")),
        name: v["Name"]
            .as_str()
            .unwrap_or("")
            .trim_start_matches('/')
            .to_string(),
        state: st["Status"].as_str().unwrap_or("").to_string(),
        running: st["Running"].as_bool().unwrap_or(false),
        paused: st["Paused"].as_bool().unwrap_or(false),
        pid: st["Pid"].as_u64().unwrap_or(0) as u32,
        exit_code: st["ExitCode"].as_i64().unwrap_or(0),
        image: v["Config"]["Image"].as_str().unwrap_or("").to_string(),
        created,
        managed: is_managed(ctx, &v["Config"]["Labels"]),
        horcrux_id: v["Config"]["Labels"][LEGACY_LABEL]
            .as_str()
            .map(str::to_string),
        ip,
        networks: nets.into_iter().flat_map(|m| m.keys().cloned()).collect(),
        started_at: st["StartedAt"].as_str().map(str::to_string),
    }
}

/// `2026-01-02T03:04:05` (UTC) -> Unix seconds, 0 on a shape that is not that.
pub(super) fn parse_time(t: &str) -> i64 {
    let p = |a: usize, b: usize| t.get(a..b).and_then(|s| s.parse::<i64>().ok());
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(s)) =
        (p(0, 4), p(5, 7), p(8, 10), p(11, 13), p(14, 16), p(17, 19))
    else {
        return 0;
    };
    // days from civil (Howard Hinnant)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + h * 3600 + mi * 60 + s
}

/// The inspect of the container `name` after the policy's checks: managed, and (for the calls that run its code) audited.
fn target(ctx: &Ctx, api: &Api, name: &EngineName, audit: bool) -> Result<Value, OpError> {
    let v = api.json(
        "GET",
        &format!("/containers/{}/json", enc(name.as_str(), false)),
        None,
        30,
    )?;
    if ctx.enforce {
        if !is_managed(ctx, &v["Config"]["Labels"]) {
            return Err(OpError::refused(format!(
                "container {} is not managed by Horcrux (label {MANAGED_LABEL}=1)",
                name.as_str()
            )));
        }
        if audit {
            audit_container(ctx, &v)?;
        }
    }
    Ok(v)
}

/// What a container's stored configuration may not contain, whoever made it. Refuses with the reason.
pub(super) fn audit_container(ctx: &Ctx, v: &Value) -> Result<(), OpError> {
    let h = &v["HostConfig"];
    let no = |why: String| {
        Err(OpError::refused(format!(
            "container configuration refused: {why}"
        )))
    };
    if h["Privileged"].as_bool() == Some(true) {
        return no("privileged".into());
    }
    for (key, what) in [
        ("PidMode", "PID"),
        ("IpcMode", "IPC"),
        ("UTSMode", "UTS"),
        ("UsernsMode", "user"),
        ("CgroupnsMode", "cgroup"),
    ] {
        let m = h[key].as_str().unwrap_or("");
        if m == "host"
            || m.starts_with("container:")
            || m.starts_with("ns:")
            || m.starts_with("service:")
        {
            return no(format!("{what} namespace {m}"));
        }
    }
    let nm = h["NetworkMode"].as_str().unwrap_or("");
    if nm == "host"
        || nm.starts_with("container:")
        || nm.starts_with("ns:")
        || nm.starts_with("service:")
    {
        return no(format!("network mode {nm}"));
    }
    if h["CapAdd"].as_array().is_some_and(|a| !a.is_empty()) {
        return no("added capabilities".into());
    }
    if h["Devices"].as_array().is_some_and(|a| !a.is_empty())
        || h["DeviceCgroupRules"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
        || h["DeviceRequests"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    {
        return no("host devices".into());
    }
    for o in h["SecurityOpt"].as_array().into_iter().flatten() {
        let o = o.as_str().unwrap_or("");
        if o.contains("unconfined")
            || o.contains("label=disable")
            || o.contains("label:disable")
            || o.starts_with("systempaths")
        {
            return no(format!("security option {o}"));
        }
    }
    if h["VolumesFrom"].as_array().is_some_and(|a| !a.is_empty()) {
        return no("volumes from another container".into());
    }
    if h["Sysctls"].as_object().is_some_and(|m| !m.is_empty()) {
        return no("sysctls".into());
    }
    if !h["CgroupParent"].as_str().unwrap_or("").is_empty() {
        return no("cgroup parent".into());
    }
    let rt = h["Runtime"].as_str().unwrap_or("");
    if !matches!(
        rt,
        "" | "oci" | "runc" | "crun" | "runsc" | "kata" | "youki"
    ) {
        return no(format!("runtime {rt}"));
    }
    for m in v["Mounts"].as_array().into_iter().flatten() {
        match m["Type"].as_str().unwrap_or("") {
            "bind" => {
                let src = m["Source"].as_str().unwrap_or("");
                bind_allowed(ctx, Path::new(src)).map_err(|e| {
                    OpError::refused(format!("container configuration refused: {}", e.msg))
                })?;
            }
            "volume" | "tmpfs" => {}
            other => return no(format!("mount type {other}")),
        }
    }
    // Binds that the engine lists under HostConfig only (a container that was never started has no Mounts yet)
    for b in h["Binds"].as_array().into_iter().flatten() {
        let b = b.as_str().unwrap_or("");
        let src = b.split(':').next().unwrap_or("");
        if src.starts_with('/') {
            bind_allowed(ctx, Path::new(src)).map_err(|e| {
                OpError::refused(format!("container configuration refused: {}", e.msg))
            })?;
        }
    }
    for m in h["Mounts"].as_array().into_iter().flatten() {
        if m["Type"].as_str() == Some("bind") {
            bind_allowed(ctx, Path::new(m["Source"].as_str().unwrap_or(""))).map_err(|e| {
                OpError::refused(format!("container configuration refused: {}", e.msg))
            })?;
        }
    }
    Ok(())
}

/// A host directory a container may mount: below a policy bind root after every symlink is resolved, and not a socket. A path that
/// does not exist yet is judged by its nearest existing ancestor (the engine creates the missing part as root below it).
pub(super) fn bind_allowed(ctx: &Ctx, src: &Path) -> Result<(), OpError> {
    use std::os::unix::fs::FileTypeExt;
    let deny = |why: &str| {
        Err(OpError::refused(format!(
            "bind mount {}: {why}",
            src.display()
        )))
    };
    if !src.is_absolute()
        || src.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return deny("not a normalised absolute path");
    }
    let mut existing = src.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = vec![];
    while std::fs::symlink_metadata(&existing).is_err() {
        match (
            existing.file_name().map(|n| n.to_owned()),
            existing.parent(),
        ) {
            (Some(n), Some(p)) => {
                rest.push(n);
                existing = p.to_path_buf();
            }
            _ => return deny("no such directory"),
        }
    }
    let mut real: PathBuf = std::fs::canonicalize(&existing)
        .map_err(|e| OpError::refused(format!("bind mount {}: {e}", src.display())))?;
    for n in rest.into_iter().rev() {
        real.push(n);
    }
    if std::fs::metadata(&real).is_ok_and(|m| m.file_type().is_socket()) {
        return deny("a socket");
    }
    let under = ctx.policy.engine.bind_roots.iter().any(|r| {
        let r = std::fs::canonicalize(r).unwrap_or_else(|_| r.clone());
        r != Path::new("/") && real.starts_with(&r)
    });
    if !under {
        return deny("outside the engine bind roots of the policy");
    }
    Ok(())
}

fn create(ctx: &Ctx, api: &Api, spec: &ContainerSpec) -> OpResult {
    let mut binds = vec![];
    let mut ports = serde_json::Map::new();
    let mut exposed = serde_json::Map::new();
    for m in &spec.mounts {
        match m {
            EngineMount::Volume { name, target, ro } => {
                binds.push(bind_string(name.as_str(), target.as_str(), *ro)?)
            }
            EngineMount::Bind { source, target, ro } => {
                if ctx.enforce {
                    bind_allowed(ctx, source.as_path())?;
                }
                binds.push(bind_string(source.as_str(), target.as_str(), *ro)?)
            }
        }
    }
    for p in &spec.ports {
        let key = format!("{}/{}", p.container_port, p.proto.as_str());
        exposed.insert(key.clone(), json!({}));
        let entry = json!({
            "HostIp": p.host_ip.clone().unwrap_or_default(),
            "HostPort": p.host_port.map(|h| h.to_string()).unwrap_or_default(),
        });
        match ports.get_mut(&key).and_then(|v| v.as_array_mut()) {
            Some(a) => a.push(entry),
            None => {
                ports.insert(key, json!([entry]));
            }
        }
    }
    let mut labels = serde_json::Map::new();
    for l in &spec.labels {
        labels.insert(l.key.as_str().to_string(), json!(l.value));
    }
    labels.insert(MANAGED_LABEL.to_string(), json!("1"));
    // the namespaces are pinned, not left to the engine's own defaults: a containers.conf of the host (the Podman image's default
    // file sets `netns`, `ipcns`, `utsns` and `cgroupns` to host) must not decide what a container of Horcrux shares with the host
    // Docker has no word for it (empty = own namespace); Podman reads the empty word as "the containers.conf decides"
    let private = if api.kind == EngineKind::Podman {
        "private"
    } else {
        ""
    };
    let mut host = json!({"IpcMode": "private", "CgroupnsMode": "private", "NetworkMode": "bridge", "UTSMode": private, "PidMode": private});
    if spec.memory_mb > 0 {
        host["Memory"] = json!(u64::from(spec.memory_mb) * 1024 * 1024);
    }
    if spec.cpus > 0 {
        host["NanoCpus"] = json!(u64::from(spec.cpus) * 1_000_000_000);
    }
    if !binds.is_empty() {
        host["Binds"] = json!(binds);
    }
    if !ports.is_empty() {
        host["PortBindings"] = Value::Object(ports);
    }
    let mut body = json!({
        "Image": spec.image.as_str(),
        "Labels": labels,
        "HostConfig": host,
    });
    if !spec.env.is_empty() {
        body["Env"] = json!(spec.env.iter().map(|e| e.as_str()).collect::<Vec<_>>());
    }
    if !spec.command.is_empty() {
        body["Cmd"] = json!(spec.command.iter().map(|c| c.as_str()).collect::<Vec<_>>());
    }
    if !exposed.is_empty() {
        body["ExposedPorts"] = Value::Object(exposed);
    }
    if let Some(n) = &spec.network {
        if n.as_str() == "host" {
            return Err(OpError::refused("the host network is never used"));
        }
        // a network of Horcrux's own, or the engine's default bridge
        if ctx.enforce && !matches!(n.as_str(), "bridge" | "default") {
            managed_network(ctx, api, n)?;
        }
        body["HostConfig"]["NetworkMode"] = json!(n.as_str());
        let mut ep = json!({});
        if !spec.aliases.is_empty() {
            ep["Aliases"] = json!(spec.aliases.iter().map(|a| a.as_str()).collect::<Vec<_>>());
        }
        body["NetworkingConfig"] = json!({"EndpointsConfig": {n.as_str(): ep}});
    }
    let v = api.json(
        "POST",
        &format!("/containers/create?name={}", enc(spec.name.as_str(), false)),
        Some(&body),
        300,
    )?;
    to(&Created {
        id: short(v["Id"].as_str().unwrap_or("")),
    })
}

fn bind_string(src: &str, dst: &str, ro: bool) -> Result<String, OpError> {
    // the engine splits this on ':'
    if src.contains(':') || dst.contains(':') {
        return Err(OpError::refused("a mount path may not contain ':'"));
    }
    Ok(format!("{src}:{dst}{}", if ro { ":ro" } else { "" }))
}

fn state_call(api: &Api, v: &Value, verb: &str, query: &str) -> OpResult {
    let id = id_of(v);
    let secs = 60
        + if verb == "stop" || verb == "restart" {
            660
        } else {
            0
        };
    let (code, data) = api.raw(
        "POST",
        &format!("/containers/{id}/{verb}{query}"),
        None,
        secs,
    )?;
    match code {
        200..=299 => Ok(json!({"changed": true})),
        // already started / already stopped
        304 => Ok(json!({"changed": false})),
        _ => Err(api.error(code, &data)),
    }
}

/// The frames of a multiplexed stream (`docker logs`, `docker exec` without a terminal): 8 byte header (stream, 0, 0, 0, length).
/// Returns (stream, bytes) in order; a stream that is not framed (a terminal container) comes back as one stdout piece.
fn frames(raw: &[u8], tty: bool) -> Vec<(u8, Vec<u8>)> {
    if tty {
        return vec![(1, raw.to_vec())];
    }
    let mut out = vec![];
    let mut i = 0;
    while i + 8 <= raw.len() {
        let kind = raw[i];
        if kind > 2 || raw[i + 1..i + 4] != [0, 0, 0] {
            // not framed after all: keep the rest as it is
            out.push((1, raw[i..].to_vec()));
            return out;
        }
        let n = u32::from_be_bytes([raw[i + 4], raw[i + 5], raw[i + 6], raw[i + 7]]) as usize;
        let end = (i + 8 + n).min(raw.len());
        out.push((kind, raw[i + 8..end].to_vec()));
        i = end;
    }
    out
}

fn logs(
    ctx: &Ctx,
    api: &Api,
    name: &EngineName,
    tail: Option<u32>,
    since: Option<u64>,
    timestamps: bool,
) -> OpResult {
    let v = target(ctx, api, name, false)?;
    let tty = v["Config"]["Tty"].as_bool().unwrap_or(false);
    let mut q = format!(
        "/containers/{}/logs?stdout=1&stderr=1&tail={}&timestamps={}",
        id_of(&v),
        tail.unwrap_or(200),
        timestamps as u8
    );
    if let Some(s) = since {
        q.push_str(&format!("&since={s}"));
    }
    let (code, data) = api.raw("GET", &q, None, 60)?;
    if !(200..300).contains(&code) {
        return Err(api.error(code, &data));
    }
    let mut all = Vec::new();
    for (_, b) in frames(&data, tty) {
        all.extend_from_slice(&b);
    }
    let truncated = all.len() > TEXT_CAP;
    if truncated {
        // the end is what a reader wants
        all = all[all.len() - TEXT_CAP..].to_vec();
    }
    to(&LogText {
        text: String::from_utf8_lossy(&all).into_owned(),
        truncated,
    })
}

fn exec(ctx: &Ctx, api: &Api, name: &EngineName, argv: &[CmdArg], secs: u32) -> OpResult {
    let v = target(ctx, api, name, true)?;
    let id = id_of(&v);
    let cmd: Vec<&str> = argv.iter().map(|a| a.as_str()).collect();
    let created = api.json(
        "POST",
        &format!("/containers/{id}/exec"),
        Some(&json!({"AttachStdout": true, "AttachStderr": true, "Tty": false, "Privileged": false, "Cmd": cmd})),
        30,
    )?;
    let eid = created["Id"].as_str().unwrap_or("");
    if eid.is_empty() || !eid.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(OpError::failed("the engine gave no exec id"));
    }
    let (code, data) = api.raw(
        "POST",
        &format!("/exec/{eid}/start"),
        Some(&json!({"Detach": false, "Tty": false})),
        u64::from(secs),
    )?;
    if !(200..300).contains(&code) {
        return Err(api.error(code, &data));
    }
    let (mut out, mut err) = (Vec::new(), Vec::new());
    for (k, b) in frames(&data, false) {
        if k == 2 {
            err.extend_from_slice(&b);
        } else {
            out.extend_from_slice(&b);
        }
    }
    let insp = api.json("GET", &format!("/exec/{eid}/json"), None, 15)?;
    let truncated = out.len() > TEXT_CAP || err.len() > TEXT_CAP;
    out.truncate(TEXT_CAP);
    err.truncate(TEXT_CAP);
    to(&ExecResult {
        exit_code: insp["ExitCode"].as_i64().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out).into_owned(),
        stderr: String::from_utf8_lossy(&err).into_owned(),
        truncated,
    })
}

fn stats(api: &Api, id: &str) -> OpResult {
    let s = api.json(
        "GET",
        &format!("/containers/{id}/stats?stream=false&one-shot=true"),
        None,
        30,
    )?;
    let cpu_delta = s["cpu_stats"]["cpu_usage"]["total_usage"]
        .as_f64()
        .unwrap_or(0.0)
        - s["precpu_stats"]["cpu_usage"]["total_usage"]
            .as_f64()
            .unwrap_or(0.0);
    let sys_delta = s["cpu_stats"]["system_cpu_usage"].as_f64().unwrap_or(0.0)
        - s["precpu_stats"]["system_cpu_usage"]
            .as_f64()
            .unwrap_or(0.0);
    let ncpu = s["cpu_stats"]["online_cpus"].as_f64().unwrap_or(1.0);
    let cpu_percent = if sys_delta > 0.0 && cpu_delta > 0.0 {
        cpu_delta / sys_delta * ncpu * 100.0
    } else {
        0.0
    };
    let (mut rx, mut tx) = (0u64, 0u64);
    for n in s["networks"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
    {
        rx += n["rx_bytes"].as_u64().unwrap_or(0);
        tx += n["tx_bytes"].as_u64().unwrap_or(0);
    }
    let (mut br, mut bw) = (0u64, 0u64);
    for e in s["blkio_stats"]["io_service_bytes_recursive"]
        .as_array()
        .into_iter()
        .flatten()
    {
        match e["op"].as_str().map(str::to_ascii_lowercase).as_deref() {
            Some("read") => br += e["value"].as_u64().unwrap_or(0),
            Some("write") => bw += e["value"].as_u64().unwrap_or(0),
            _ => {}
        }
    }
    to(&ContainerStats {
        cpu_percent,
        memory_usage: s["memory_stats"]["usage"].as_u64().unwrap_or(0),
        memory_limit: s["memory_stats"]["limit"].as_u64().unwrap_or(0),
        net_rx: rx,
        net_tx: tx,
        block_read: br,
        block_write: bw,
        pids: s["pids_stats"]["current"].as_u64().unwrap_or(0),
    })
}

/// The facts of an image a caller may ask for: a fixed subset, so the answer is bounded and typed (no layer lists, no history).
fn image_facts(v: &Value) -> Value {
    let c = &v["Config"];
    json!({
        "Id": v["Id"], "RepoTags": v["RepoTags"], "RepoDigests": v["RepoDigests"],
        "Created": v["Created"], "Size": v["Size"], "Architecture": v["Architecture"], "Os": v["Os"],
        "Config": {
            "Labels": c["Labels"], "Env": c["Env"], "Cmd": c["Cmd"], "Entrypoint": c["Entrypoint"],
            "ExposedPorts": c["ExposedPorts"], "User": c["User"], "WorkingDir": c["WorkingDir"],
        },
    })
}

fn images(api: &Api) -> OpResult {
    let v = api.json("GET", "/images/json", None, 60)?;
    let mut list: Vec<ImageSummary> = vec![];
    let mut size = 0;
    for i in v.as_array().into_iter().flatten() {
        let tags: Vec<String> = i["RepoTags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_str().map(str::to_string))
            .collect();
        let s = ImageSummary {
            id: short(i["Id"].as_str().unwrap_or("")),
            tags,
            size: i["Size"].as_u64().unwrap_or(0),
            created: i["Created"].as_i64().unwrap_or(0),
        };
        size += serde_json::to_string(&s).map(|t| t.len()).unwrap_or(0) + 1;
        if size > LIST_CAP {
            break;
        }
        list.push(s);
    }
    Ok(json!({"images": list}))
}

fn pull(api: &Api, image: &ImageRef) -> OpResult {
    let (code, data) = api.raw(
        "POST",
        &format!("/images/create?fromImage={}", enc(image.as_str(), true)),
        None,
        900,
    )?;
    if !(200..300).contains(&code) {
        return Err(api.error(code, &data));
    }
    // progress lines (Docker) or one object (Podman); an error comes as a line of its own, with a 200
    for line in String::from_utf8_lossy(&data).lines() {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if let Some(e) = v["error"]
                .as_str()
                .or_else(|| v["errorDetail"]["message"].as_str())
            {
                return Err(OpError::failed(format!("pull {}: {e}", image.as_str())));
            }
        }
    }
    Ok(json!({}))
}

fn network_of(n: &Value) -> NetworkSummary {
    NetworkSummary {
        id: short(n["Id"].as_str().unwrap_or("")),
        name: n["Name"].as_str().unwrap_or("").to_string(),
        driver: n["Driver"].as_str().unwrap_or("").to_string(),
        managed: labelled(&n["Labels"], false),
        internal: n["Internal"].as_bool().unwrap_or(false),
        subnets: n["IPAM"]["Config"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["Subnet"].as_str().map(str::to_string))
            .collect(),
        containers: n["Containers"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
            .filter_map(|c| c["Name"].as_str().map(str::to_string))
            .collect(),
    }
}

fn networks(api: &Api) -> OpResult {
    let v = api.json("GET", "/networks", None, 30)?;
    let list: Vec<NetworkSummary> = v.as_array().into_iter().flatten().map(network_of).collect();
    Ok(json!({"networks": list}))
}

fn managed_network(ctx: &Ctx, api: &Api, name: &EngineName) -> Result<Value, OpError> {
    let n = api.json(
        "GET",
        &format!("/networks/{}", enc(name.as_str(), false)),
        None,
        30,
    )?;
    if ctx.enforce && !labelled(&n["Labels"], false) {
        return Err(OpError::refused(format!(
            "network {} is not managed by Horcrux (label {MANAGED_LABEL}=1)",
            name.as_str()
        )));
    }
    if n["Driver"].as_str() == Some("host") || n["Name"].as_str() == Some("host") {
        return Err(OpError::refused("the host network is never used"));
    }
    Ok(n)
}

fn network_create(api: &Api, spec: &NetworkSpec) -> OpResult {
    let mut labels = serde_json::Map::new();
    for l in &spec.labels {
        labels.insert(l.key.as_str().to_string(), json!(l.value));
    }
    labels.insert(MANAGED_LABEL.to_string(), json!("1"));
    let mut body = json!({
        "Name": spec.name.as_str(),
        "Driver": "bridge",
        "Internal": spec.internal,
        "Labels": labels,
        "CheckDuplicate": true,
    });
    if spec.subnet.is_some() || spec.gateway.is_some() {
        let mut c = json!({});
        if let Some(s) = &spec.subnet {
            c["Subnet"] = json!(s);
        }
        if let Some(g) = &spec.gateway {
            c["Gateway"] = json!(g);
        }
        body["IPAM"] = json!({"Driver": "default", "Config": [c]});
    }
    let v = api.json("POST", "/networks/create", Some(&body), 60)?;
    to(&Created {
        id: short(v["Id"].as_str().unwrap_or("")),
    })
}

fn volume_of(v: &Value) -> VolumeSummary {
    VolumeSummary {
        name: v["Name"].as_str().unwrap_or("").to_string(),
        driver: v["Driver"].as_str().unwrap_or("").to_string(),
        mountpoint: v["Mountpoint"].as_str().unwrap_or("").to_string(),
        managed: labelled(&v["Labels"], false),
    }
}

fn volumes(api: &Api) -> OpResult {
    let v = api.json("GET", "/volumes", None, 30)?;
    let list: Vec<VolumeSummary> = v["Volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(volume_of)
        .collect();
    Ok(json!({"volumes": list}))
}

fn events(api: &Api, since: u64) -> OpResult {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let since = since.clamp(now.saturating_sub(300), now);
    let (code, data) = api.raw(
        "GET",
        &format!("/events?since={since}&until={now}"),
        None,
        60,
    )?;
    if !(200..300).contains(&code) {
        return Err(api.error(code, &data));
    }
    let mut list: Vec<EngineEvent> = vec![];
    for line in String::from_utf8_lossy(&data).lines() {
        let Ok(e) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        list.push(EngineEvent {
            time: e["time"].as_i64().unwrap_or(0),
            kind: e["Type"].as_str().unwrap_or("").to_string(),
            action: e["Action"]
                .as_str()
                .or_else(|| e["status"].as_str())
                .unwrap_or("")
                .to_string(),
            id: short(
                e["Actor"]["ID"]
                    .as_str()
                    .or_else(|| e["id"].as_str())
                    .unwrap_or(""),
            ),
            name: e["Actor"]["Attributes"]["name"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        });
        if list.len() >= 200 {
            break;
        }
    }
    Ok(json!({"events": list}))
}

/// The host side of a container's veth pairs under their stable names. The interfaces of the container are read from its own
/// `/sys` (`/proc/PID/root/sys/class/net/*/iflink` is the host peer's index); only a port the runtime named `veth*` is renamed.
fn nic_names(ctx: &Ctx, v: &Value, ct_id: &str) -> OpResult {
    use super::super::own;
    let pid = v["State"]["Pid"].as_u64().unwrap_or(0);
    if pid == 0 {
        return Ok(json!({"named": []}));
    }
    let root = &ctx.store.root;
    let netdir = root.join(format!("proc/{pid}/root/sys/class/net"));
    let mut peers: Vec<(String, u32)> = vec![];
    for e in std::fs::read_dir(&netdir)
        .map_err(|e| OpError::failed(format!("interfaces of the container: {e}")))?
        .flatten()
    {
        let n = e.file_name().to_string_lossy().into_owned();
        if let Ok(i) = std::fs::read_to_string(e.path().join("iflink")) {
            let own_idx = std::fs::read_to_string(e.path().join("ifindex"))
                .ok()
                .and_then(|x| x.trim().parse::<u32>().ok());
            if let Ok(p) = i.trim().parse::<u32>() {
                // a veth's peer has another index than itself (`lo` and dummy ports point at themselves)
                if Some(p) != own_idx {
                    peers.push((n, p));
                }
            }
        }
    }
    peers.sort();
    let host_net = root.join("sys/class/net");
    let host_name_of = |idx: u32| -> Option<String> {
        std::fs::read_dir(&host_net).ok()?.flatten().find_map(|e| {
            let i = std::fs::read_to_string(e.path().join("ifindex")).ok()?;
            (i.trim().parse::<u32>().ok() == Some(idx))
                .then(|| e.file_name().to_string_lossy().into_owned())
        })
    };
    let mut named = vec![];
    for (n, (_, peer)) in peers.into_iter().enumerate() {
        let want = horcrux_common::ct_veth_name(ct_id, n);
        let Some(cur) = host_name_of(peer) else {
            continue;
        };
        if cur == want {
            named.push(want);
            continue;
        }
        if !cur.starts_with("veth") {
            // not a port the runtime made: never renamed
            continue;
        }
        let ip = own::san_tool(ctx, "ip");
        own::run(&ip, &["link", "set", "dev", &cur, "down"])?;
        own::run(&ip, &["link", "set", "dev", &cur, "name", &want])?;
        own::run(&ip, &["link", "set", "dev", &want, "up"])?;
        named.push(want);
    }
    Ok(json!({"named": named}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_split_after_the_last_slash() {
        assert_eq!(split_tag("nginx:1.27"), ("nginx", "1.27"));
        assert_eq!(split_tag("nginx"), ("nginx", "latest"));
        assert_eq!(split_tag("reg:5000/ns/app"), ("reg:5000/ns/app", "latest"));
        assert_eq!(split_tag("reg:5000/ns/app:2"), ("reg:5000/ns/app", "2"));
    }

    #[test]
    fn time_parse() {
        assert_eq!(parse_time("1970-01-01T00:00:00"), 0);
        assert_eq!(parse_time("2026-01-02T03:04:05"), 1_767_323_045);
        assert_eq!(parse_time("garbage"), 0);
    }

    #[test]
    fn frames_demux() {
        let mut raw = vec![1, 0, 0, 0, 0, 0, 0, 2];
        raw.extend_from_slice(b"hi");
        raw.extend_from_slice(&[2, 0, 0, 0, 0, 0, 0, 3]);
        raw.extend_from_slice(b"err");
        let f = frames(&raw, false);
        assert_eq!(f, vec![(1, b"hi".to_vec()), (2, b"err".to_vec())]);
        assert_eq!(
            frames(b"plain text", false),
            vec![(1, b"plain text".to_vec())]
        );
        assert_eq!(frames(b"tty out", true), vec![(1, b"tty out".to_vec())]);
    }
}

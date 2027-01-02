//! Incus and LXD through their REST API on the unix socket (`/1.0/instances/...`). Both serve the same calls.
//!
//! An instance is "managed" when its config has `user.horcrux.managed=1`. The calls that only change its run state (start, stop,
//! freeze, unfreeze, `migration.stateful`) also accept an instance the policy lists in `engine.instances` (an administrator's own
//! instance that Horcrux migrates); exec and copy need the mark. Creation takes only an image and the two limits: no profiles, no
//! devices, no `security.*`, no `raw.*`. Before an exec the instance's stored configuration is audited.
use super::http::{enc, Api};
use super::{Ctx, OpError, OpResult};
use crate::policy::glob_match;
use crate::proto::*;
use serde_json::{json, Value};

const LOG_CAP: usize = 24 * 1024;
const LIST_CAP: usize = 44 * 1024;
const MANAGED_KEY: &str = "user.horcrux.managed";
const ID_KEY: &str = "user.horcrux.id";

pub fn run(ctx: &Ctx, api: &Api, kind: EngineKind, call: &EngineCall) -> OpResult {
    match call {
        EngineCall::Version {} => {
            let v = api.json("GET", "/1.0", None, 15)?;
            let env = &v["metadata"]["environment"];
            serde_json::to_value(EngineVersion {
                engine: kind.name().to_string(),
                version: env["server_version"].as_str().unwrap_or("").to_string(),
                api: v["metadata"]["api_version"]
                    .as_str()
                    .unwrap_or("")
                    .to_string(),
            })
            .map_err(|e| OpError::failed(e.to_string()))
        }
        EngineCall::List { .. } => list(ctx, api),
        EngineCall::Inspect { name } => {
            let i = instance(ctx, api, name, Need::Any)?;
            let st = api.json(
                "GET",
                &format!("/1.0/instances/{}/state", enc(name.as_str(), false)),
                None,
                30,
            )?;
            serde_json::to_value(info(&i, &st["metadata"]))
                .map_err(|e| OpError::failed(e.to_string()))
        }
        EngineCall::Create { spec } => create(api, spec),
        EngineCall::Start { name } => {
            instance(ctx, api, name, Need::State)?;
            state(api, name, json!({"action": "start", "timeout": 60}))
        }
        EngineCall::Stop {
            name,
            timeout_secs,
            force,
            stateful,
        } => {
            instance(ctx, api, name, Need::State)?;
            state(
                api,
                name,
                json!({"action": "stop", "timeout": timeout_secs.unwrap_or(30), "force": force, "stateful": stateful}),
            )
        }
        EngineCall::Restart { name, timeout_secs } => {
            instance(ctx, api, name, Need::State)?;
            state(
                api,
                name,
                json!({"action": "restart", "timeout": timeout_secs.unwrap_or(30), "force": true}),
            )
        }
        EngineCall::Pause { name } => {
            instance(ctx, api, name, Need::State)?;
            state(api, name, json!({"action": "freeze", "timeout": 30}))
        }
        EngineCall::Unpause { name } => {
            instance(ctx, api, name, Need::State)?;
            state(api, name, json!({"action": "unfreeze", "timeout": 30}))
        }
        EngineCall::Remove { name, .. } => {
            instance(ctx, api, name, Need::Mark)?;
            wait(
                api,
                "DELETE",
                &format!("/1.0/instances/{}", enc(name.as_str(), false)),
                None,
                300,
            )?;
            Ok(json!({}))
        }
        EngineCall::InstanceStateful { name, on } => {
            instance(ctx, api, name, Need::State)?;
            api.json(
                "PATCH",
                &format!("/1.0/instances/{}", enc(name.as_str(), false)),
                Some(
                    &json!({"config": {"migration.stateful": if *on { "true" } else { "false" }}}),
                ),
                30,
            )?;
            Ok(json!({}))
        }
        EngineCall::Copy {
            name,
            target,
            instance_only,
        } => {
            instance(ctx, api, name, Need::Mark)?;
            wait(
                api,
                "POST",
                "/1.0/instances",
                Some(&json!({
                    "name": target.as_str(),
                    "source": {"type": "copy", "source": name.as_str(), "instance_only": instance_only},
                    "config": {MANAGED_KEY: "1"},
                })),
                600,
            )?;
            serde_json::to_value(Created {
                id: target.as_str().to_string(),
            })
            .map_err(|e| OpError::failed(e.to_string()))
        }
        EngineCall::Logs { name, .. } => {
            instance(ctx, api, name, Need::Mark)?;
            let (code, data) = api.raw(
                "GET",
                &format!("/1.0/instances/{}/console", enc(name.as_str(), false)),
                None,
                30,
            )?;
            if !(200..300).contains(&code) {
                return Err(api.error(code, &data));
            }
            let truncated = data.len() > LOG_CAP;
            let tail = &data[data.len().saturating_sub(LOG_CAP)..];
            serde_json::to_value(LogText {
                text: String::from_utf8_lossy(tail).into_owned(),
                truncated,
            })
            .map_err(|e| OpError::failed(e.to_string()))
        }
        EngineCall::Exec {
            name,
            argv,
            timeout_secs,
        } => exec(ctx, api, name, argv, timeout_secs.unwrap_or(30)),
        EngineCall::Stats { name } => {
            instance(ctx, api, name, Need::Mark)?;
            let st = api.json(
                "GET",
                &format!("/1.0/instances/{}/state", enc(name.as_str(), false)),
                None,
                30,
            )?;
            let m = &st["metadata"];
            let (mut rx, mut tx) = (0u64, 0u64);
            for n in m["network"]
                .as_object()
                .into_iter()
                .flat_map(|o| o.values())
            {
                rx += n["counters"]["bytes_received"].as_u64().unwrap_or(0);
                tx += n["counters"]["bytes_sent"].as_u64().unwrap_or(0);
            }
            serde_json::to_value(ContainerStats {
                // the API reports CPU time in nanoseconds, not a rate
                cpu_percent: 0.0,
                memory_usage: m["memory"]["usage"].as_u64().unwrap_or(0),
                memory_limit: m["memory"]["usage_peak"].as_u64().unwrap_or(0),
                net_rx: rx,
                net_tx: tx,
                block_read: 0,
                block_write: 0,
                pids: m["processes"].as_u64().unwrap_or(0),
            })
            .map_err(|e| OpError::failed(e.to_string()))
        }
        EngineCall::InstanceHostName { name, host_name } => {
            let i = instance(ctx, api, name, Need::State)?;
            // a device of the instance itself is changed; one that comes from a profile is overridden with the same settings
            let body = if i["devices"]["eth0"].is_object() {
                json!({"devices": {"eth0": {"host_name": host_name.as_str()}}})
            } else if let Some(mut d) = i["expanded_devices"]["eth0"].as_object().cloned() {
                d.insert("host_name".into(), json!(host_name.as_str()));
                json!({"devices": {"eth0": d}})
            } else {
                return Ok(json!({"named": false}));
            };
            api.json(
                "PATCH",
                &format!("/1.0/instances/{}", enc(name.as_str(), false)),
                Some(&body),
                30,
            )?;
            Ok(json!({"named": true}))
        }
        other => Err(OpError::failed(format!(
            "{}: {} is not an operation of this engine",
            kind.name(),
            other.name()
        ))),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    /// Any instance may be looked at.
    Any,
    /// The mark, or an instance the policy adopts.
    State,
    /// The mark.
    Mark,
}

fn marked(i: &Value) -> bool {
    i["config"][MANAGED_KEY].as_str() == Some("1")
}

fn instance(ctx: &Ctx, api: &Api, name: &EngineName, need: Need) -> Result<Value, OpError> {
    let v = api.json(
        "GET",
        &format!("/1.0/instances/{}", enc(name.as_str(), false)),
        None,
        30,
    )?;
    let i = v["metadata"].clone();
    if ctx.enforce && need != Need::Any {
        let adopted = ctx
            .policy
            .engine
            .instances
            .iter()
            .any(|p| glob_match(p, name.as_str()));
        if !(marked(&i) || (need == Need::State && adopted)) {
            return Err(OpError::refused(format!(
                "instance {} is not managed by Horcrux (config {MANAGED_KEY}=1)",
                name.as_str()
            )));
        }
    }
    Ok(i)
}

fn status_of(i: &Value) -> String {
    match i["status"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "running" => "running".into(),
        "stopped" => "stopped".into(),
        "frozen" => "paused".into(),
        other => other.to_string(),
    }
}

fn created_of(i: &Value) -> i64 {
    i["created_at"]
        .as_str()
        .map(super::oci::parse_time)
        .unwrap_or(0)
}

fn info(i: &Value, st: &Value) -> ContainerInfo {
    let state = status_of(i);
    let ip = st["network"]
        .as_object()
        .into_iter()
        .flat_map(|o| o.iter())
        .filter(|(k, _)| k.as_str() != "lo")
        .flat_map(|(_, n)| n["addresses"].as_array().into_iter().flatten())
        .filter(|a| a["family"].as_str() == Some("inet"))
        .find_map(|a| a["address"].as_str().map(str::to_string));
    ContainerInfo {
        id: i["name"].as_str().unwrap_or("").to_string(),
        name: i["name"].as_str().unwrap_or("").to_string(),
        running: state == "running",
        paused: state == "paused",
        state,
        pid: st["pid"].as_u64().unwrap_or(0) as u32,
        exit_code: 0,
        image: i["config"]["image.description"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        created: created_of(i),
        managed: marked(i),
        horcrux_id: i["config"][ID_KEY].as_str().map(str::to_string),
        ip,
        networks: vec![],
        started_at: i["last_used_at"].as_str().map(str::to_string),
        ..Default::default()
    }
}

fn list(_ctx: &Ctx, api: &Api) -> OpResult {
    let v = api.json("GET", "/1.0/instances?recursion=1", None, 60)?;
    let mut out = ContainerList::default();
    let mut size = 0;
    for i in v["metadata"].as_array().into_iter().flatten() {
        let s = ContainerSummary {
            id: i["name"].as_str().unwrap_or("").to_string(),
            name: i["name"].as_str().unwrap_or("").to_string(),
            state: status_of(i),
            image: i["config"]["image.description"]
                .as_str()
                .unwrap_or("")
                .to_string(),
            created: created_of(i),
            managed: marked(i),
            horcrux_id: i["config"][ID_KEY].as_str().map(str::to_string),
            host_ports: vec![],
        };
        size += serde_json::to_string(&s).map(|t| t.len()).unwrap_or(0) + 1;
        if size > LIST_CAP {
            out.truncated = true;
            break;
        }
        out.containers.push(s);
    }
    serde_json::to_value(out).map_err(|e| OpError::failed(e.to_string()))
}

/// `remote:alias` -> the image source object. Only the two well known remotes; a local alias or fingerprint has no remote.
fn image_source(image: &str) -> Result<Value, OpError> {
    match image.split_once(':') {
        Some(("images", alias)) => Ok(
            json!({"type": "image", "mode": "pull", "protocol": "simplestreams",
            "server": "https://images.linuxcontainers.org", "alias": alias}),
        ),
        Some(("ubuntu", alias)) => Ok(
            json!({"type": "image", "mode": "pull", "protocol": "simplestreams",
            "server": "https://cloud-images.ubuntu.com/releases", "alias": alias}),
        ),
        Some((remote, _)) => Err(OpError::refused(format!(
            "image remote {remote:?} is not one of images, ubuntu"
        ))),
        None => Ok(json!({"type": "image", "alias": image})),
    }
}

fn create(api: &Api, spec: &ContainerSpec) -> OpResult {
    if !spec.env.is_empty()
        || !spec.ports.is_empty()
        || !spec.mounts.is_empty()
        || spec.network.is_some()
        || !spec.aliases.is_empty()
        || !spec.command.is_empty()
    {
        return Err(OpError::refused(
            "environment, ports, mounts, network and command are not settings of an Incus or LXD instance",
        ));
    }
    let mut config = serde_json::Map::new();
    config.insert(MANAGED_KEY.into(), json!("1"));
    if spec.cpus > 0 {
        config.insert("limits.cpu".into(), json!(spec.cpus.to_string()));
    }
    if spec.memory_mb > 0 {
        config.insert(
            "limits.memory".into(),
            json!(format!("{}MiB", spec.memory_mb)),
        );
    }
    for l in &spec.labels {
        if l.key.as_str() == LEGACY_LABEL {
            config.insert(ID_KEY.into(), json!(l.value));
        }
    }
    wait(
        api,
        "POST",
        "/1.0/instances",
        Some(&json!({
            "name": spec.name.as_str(),
            "type": "container",
            "source": image_source(spec.image.as_str())?,
            "config": config,
        })),
        1800,
    )?;
    serde_json::to_value(Created {
        id: spec.name.as_str().to_string(),
    })
    .map_err(|e| OpError::failed(e.to_string()))
}

fn state(api: &Api, name: &EngineName, body: Value) -> OpResult {
    wait(
        api,
        "PUT",
        &format!("/1.0/instances/{}/state", enc(name.as_str(), false)),
        Some(&body),
        u64::from(body["timeout"].as_u64().unwrap_or(60) as u32) + 60,
    )?;
    Ok(json!({"changed": true}))
}

/// Send a request that starts an operation, then wait for it. Returns the finished operation's metadata.
fn wait(
    api: &Api,
    method: &str,
    path: &str,
    body: Option<&Value>,
    secs: u64,
) -> Result<Value, OpError> {
    let (code, data) = api.raw(method, path, body, 60)?;
    let v: Value = serde_json::from_slice(&data).unwrap_or(Value::Null);
    if !(200..300).contains(&code) || v["type"].as_str() == Some("error") {
        return Err(api.error(if code < 300 { 500 } else { code }, &data));
    }
    if v["type"].as_str() != Some("async") {
        return Ok(v["metadata"].clone());
    }
    let op = v["operation"].as_str().unwrap_or("");
    let id = op.strip_prefix("/1.0/operations/").unwrap_or("");
    if id.is_empty() || !id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
        return Err(OpError::failed(
            "the engine gave an operation path of a shape the helper does not follow",
        ));
    }
    let w = api.json(
        "GET",
        &format!("/1.0/operations/{id}/wait?timeout={secs}"),
        None,
        secs + 15,
    )?;
    let m = &w["metadata"];
    let status = m["status_code"].as_u64().unwrap_or(0);
    if status == 200 {
        Ok(m["metadata"].clone())
    } else {
        let e = m["err"].as_str().unwrap_or("operation did not finish");
        Err(OpError::failed(format!("{}: {e}", api.kind.name())))
    }
}

/// What an instance's stored configuration may not contain before its code is run through the helper.
fn audit(ctx: &Ctx, i: &Value) -> Result<(), OpError> {
    let c = &i["config"];
    let no = |why: &str| {
        Err(OpError::refused(format!(
            "instance configuration refused: {why}"
        )))
    };
    if c["security.privileged"].as_str() == Some("true") {
        return no("privileged");
    }
    if let Some(o) = c.as_object() {
        if o.keys().any(|k| k.starts_with("raw.")) {
            return no("raw configuration");
        }
    }
    for d in i["expanded_devices"]
        .as_object()
        .into_iter()
        .flat_map(|o| o.values())
    {
        match d["type"].as_str().unwrap_or("") {
            "disk" => {
                // the root disk and volumes of a storage pool have no host path
                if let Some(src) = d["source"].as_str().filter(|s| s.starts_with('/')) {
                    super::oci::bind_allowed(ctx, std::path::Path::new(src)).map_err(|e| {
                        OpError::refused(format!("instance configuration refused: {}", e.msg))
                    })?;
                }
            }
            "nic" | "none" | "proxy" => {}
            other => return no(&format!("device type {other}")),
        }
    }
    Ok(())
}

fn exec(ctx: &Ctx, api: &Api, name: &EngineName, argv: &[CmdArg], secs: u32) -> OpResult {
    let i = instance(ctx, api, name, Need::Mark)?;
    if ctx.enforce {
        audit(ctx, &i)?;
    }
    let cmd: Vec<&str> = argv.iter().map(|a| a.as_str()).collect();
    let meta = wait(
        api,
        "POST",
        &format!("/1.0/instances/{}/exec", enc(name.as_str(), false)),
        Some(&json!({
            "command": cmd,
            "wait-for-websocket": false,
            "interactive": false,
            "record-output": true,
        })),
        u64::from(secs),
    )?;
    let fetch = |key: &str| -> (String, bool) {
        let Some(p) = meta["output"][key].as_str() else {
            return (String::new(), false);
        };
        // only a log file of this instance
        let want = format!("/1.0/instances/{}/logs/exec-output/", name.as_str());
        if !p.starts_with(&want) || p[want.len()..].contains(['/', '?', '#', ' ']) {
            return (String::new(), false);
        }
        let (code, data) = api.raw("GET", p, None, 30).unwrap_or((0, vec![]));
        let _ = api.raw("DELETE", p, None, 15);
        if code != 200 {
            return (String::new(), false);
        }
        let t = data.len() > LOG_CAP;
        (
            String::from_utf8_lossy(&data[..data.len().min(LOG_CAP)]).into_owned(),
            t,
        )
    };
    let (stdout, t1) = fetch("1");
    let (stderr, t2) = fetch("2");
    serde_json::to_value(ExecResult {
        exit_code: meta["return"].as_i64().unwrap_or(-1),
        stdout,
        stderr,
        truncated: t1 || t2,
    })
    .map_err(|e| OpError::failed(e.to_string()))
}

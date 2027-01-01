//! Fixed container requests (the command lines the monitoring and guest-state code used to start), answered as typed calls.
use std::path::Path;
use std::process::Output;

/// One fixed request to a container runtime: `(program, args)` of the command line client, answered like it, but **no command is
/// started**. Docker, Podman, Incus and LXD are asked through the helper's engine operation (the helper owns their sockets, and the
/// API account is in neither the `docker` nor the `incus-admin` group, which are root), `lxc-ls` is a directory read and the PID of an
/// LXC container is the helper's `lxc_init_pid`. The state changes of Incus and LXD (`start`, `stop`, `migration.stateful`) are typed
/// calls too: the helper does them for instances that carry `user.horcrux.managed=1` or that the policy's `engine.instances` names.
pub async fn request(program: &str, args: &[&str]) -> std::io::Result<Output> {
    let name = |s: &str| {
        !s.is_empty()
            && s.len() <= 255
            && !s.starts_with('-')
            && !matches!(s, "." | "..")
            && !s.contains(['/', ':', '\0'])
    };
    let allowed = match (program, args) {
        ("docker" | "podman", ["ps", "--format", "{{.ID}}"]) | ("lxc-ls", []) => true,
        ("docker" | "podman", ["inspect", "-f", "{{.State.Pid}}", id]) => name(id),
        ("lxc-info", ["-n", id, "-p", "-H"] | ["-P", _, "-n", id, "-p", "-H"]) => name(id),
        ("incus" | "lxc", ["query", path]) => path
            .strip_prefix("/1.0/instances/")
            .and_then(|s| s.strip_suffix("/state"))
            .is_some_and(name),
        (
            "incus" | "lxc",
            ["config", "set", id, "migration.stateful=true"]
            | ["stop", id, "--stateful"]
            | ["start", id]
            | ["start", "--stateless", id]
            | ["stop", "--force", id],
        ) => name(id),
        _ => false,
    };
    if !allowed {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "unsupported runtime request",
        ));
    }
    let (program, owned): (String, Vec<String>) = (
        program.to_string(),
        args.iter().map(|a| a.to_string()).collect(),
    );
    tokio::task::spawn_blocking(move || {
        let a: Vec<&str> = owned.iter().map(String::as_str).collect();
        Engine::of(&program, &a).run()
    })
    .await
    .map_err(std::io::Error::other)?
}

/// What the fixed requests mean: calls of the helper's engine operation (or, for LXC, a directory read and `lxc_init_pid`). No
/// command is started, and the API account holds no engine socket: Docker, Podman, Incus and LXD answer the helper.
enum Engine {
    /// `docker|podman ps` (running containers; the short ids)
    Ids(EngineKind),
    /// `docker|podman inspect -f {{.State.Pid}} NAME`
    Pid(EngineKind, String),
    /// `lxc-ls`
    LxcLs,
    /// `lxc-info [-P PATH] -n NAME -p -H`
    LxcPid(String, Option<String>),
    /// `incus|lxc query /1.0/instances/NAME/state`
    State(EngineKind, String),
    /// `incus|lxc start [--stateless] NAME`
    Start(EngineKind, String),
    /// `incus|lxc stop [--force | --stateful] NAME`
    Stop(EngineKind, String, bool, bool),
    /// `incus|lxc config set NAME migration.stateful=true`
    Stateful(EngineKind, String),
}

use horcrux_helper::proto::{EngineCall, EngineKind, EngineName, Op};

fn kind(program: &str) -> EngineKind {
    match program {
        "docker" => EngineKind::Docker,
        "podman" => EngineKind::Podman,
        "incus" => EngineKind::Incus,
        _ => EngineKind::Lxd,
    }
}

impl Engine {
    fn of(program: &str, args: &[&str]) -> Engine {
        let k = kind(program);
        let id = |s: &&str| (*s).to_string();
        match (program, args) {
            ("docker" | "podman", ["ps", ..]) => Engine::Ids(k),
            ("docker" | "podman", ["inspect", _, _, n]) => Engine::Pid(k, id(n)),
            ("lxc-ls", []) => Engine::LxcLs,
            ("lxc-info", ["-n", n, ..]) => Engine::LxcPid(id(n), None),
            ("lxc-info", ["-P", path, "-n", n, ..]) => {
                Engine::LxcPid(id(n), Some((*path).to_string()))
            }
            ("incus" | "lxc", ["query", path]) => Engine::State(
                k,
                path.strip_prefix("/1.0/instances/")
                    .and_then(|s| s.strip_suffix("/state"))
                    .unwrap_or_default()
                    .to_string(),
            ),
            ("incus" | "lxc", ["start", ..]) => Engine::Start(k, id(args.last().unwrap_or(&""))),
            ("incus" | "lxc", ["stop", "--force", n]) => Engine::Stop(k, id(n), true, false),
            ("incus" | "lxc", ["stop", n, "--stateful"]) => Engine::Stop(k, id(n), false, true),
            ("incus" | "lxc", ["config", "set", n, _]) => Engine::Stateful(k, id(n)),
            _ => Engine::LxcLs,
        }
    }

    fn call(k: EngineKind, c: EngineCall) -> std::io::Result<serde_json::Value> {
        horcrux_helper::client::backend()
            .call(Op::Engine { engine: k, call: c })
            .map_err(|e| {
                // no runtime, or no access: the way a missing or refused client ends
                if e.message.contains("socket on this host") {
                    std::io::Error::new(std::io::ErrorKind::NotFound, e.message)
                } else {
                    std::io::Error::other(e.message)
                }
            })
    }

    fn name(n: &str) -> std::io::Result<EngineName> {
        EngineName::new(n)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string()))
    }

    fn run(self) -> std::io::Result<Output> {
        let text = match self {
            Engine::Ids(k) => Self::call(k, EngineCall::List { all: false }).map(|v| {
                v["containers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["id"].as_str())
                    .map(|i| format!("{i}\n"))
                    .collect::<String>()
            }),
            Engine::Pid(k, n) => Self::call(
                k,
                EngineCall::Inspect {
                    name: Self::name(&n)?,
                },
            )
            .map(|v| format!("{}\n", v["pid"].as_u64().unwrap_or(0))),
            Engine::LxcLs => horcrux_common::runtime_socket::lxc_containers(Path::new("/"))
                .map(|v| v.into_iter().map(|n| format!("{n}\n")).collect::<String>()),
            Engine::LxcPid(id, path) => lxc_init_pid(&id, path.as_deref()),
            Engine::State(k, n) => Self::call(
                k,
                EngineCall::Inspect {
                    name: Self::name(&n)?,
                },
            )
            .map(|v| {
                let status = match v["state"].as_str().unwrap_or("") {
                    "running" => "Running",
                    "paused" => "Frozen",
                    "stopped" => "Stopped",
                    other => other,
                };
                serde_json::json!({"status": status, "pid": v["pid"]}).to_string()
            }),
            Engine::Start(k, n) => Self::call(
                k,
                EngineCall::Start {
                    name: Self::name(&n)?,
                },
            )
            .map(|_| String::new()),
            Engine::Stop(k, n, force, stateful) => Self::call(
                k,
                EngineCall::Stop {
                    name: Self::name(&n)?,
                    timeout_secs: None,
                    force,
                    stateful,
                },
            )
            .map(|_| String::new()),
            Engine::Stateful(k, n) => Self::call(
                k,
                EngineCall::InstanceStateful {
                    name: Self::name(&n)?,
                    on: true,
                },
            )
            .map(|_| String::new()),
        };
        Ok(match text {
            Ok(t) => finished(0, t, String::new()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(e),
            Err(e) => finished(1, String::new(), e.to_string()),
        })
    }
}

/// The PID of an LXC container's init process: a typed read of the helper (a privileged container's monitor answers root only).
fn lxc_init_pid(id: &str, path: Option<&str>) -> std::io::Result<String> {
    use horcrux_helper::proto::{AbsPath, ContainerName, Op};
    let bad = |e: horcrux_helper::proto::ProtoError| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string())
    };
    let op = Op::LxcInitPid {
        name: ContainerName::new(id).map_err(bad)?,
        lxc_path: path.map(AbsPath::new).transpose().map_err(bad)?,
    };
    let v = horcrux_helper::client::backend()
        .call(op)
        .map_err(std::io::Error::other)?;
    Ok(format!(
        "{}\n",
        v["text"].as_str().unwrap_or_default().trim()
    ))
}

fn finished(code: i32, out: String, err: String) -> Output {
    use std::os::unix::process::ExitStatusExt;
    Output {
        status: std::process::ExitStatus::from_raw(code << 8),
        stdout: out.into_bytes(),
        stderr: err.into_bytes(),
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn rejects_unlisted_programs_and_runtime_options() {
        for (bin, args) in [
            ("sh", vec!["start", "a"]),
            ("docker", vec!["run", "x"]),
            ("incus", vec!["start", "--help"]),
            ("lxc", vec!["query", "/1.0/instances/../other/state"]),
            ("lxc-info", vec!["-n", "a/b", "-p", "-H"]),
            ("docker", vec!["inspect", "-f", "{{.State.Pid}}", "../x"]),
        ] {
            assert_eq!(
                super::request(bin, &args).await.unwrap_err().kind(),
                std::io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn every_request_is_a_call_of_the_engine_operation_not_a_command() {
        use super::Engine;
        assert!(matches!(
            Engine::of("docker", &["ps", "--format", "{{.ID}}"]),
            Engine::Ids(_)
        ));
        assert!(
            matches!(Engine::of("podman", &["inspect", "-f", "{{.State.Pid}}", "web"]), Engine::Pid(_, n) if n == "web")
        );
        assert!(matches!(Engine::of("lxc-ls", &[]), Engine::LxcLs));
        assert!(
            matches!(Engine::of("incus", &["query", "/1.0/instances/c1/state"]), Engine::State(_, n) if n == "c1")
        );
        assert!(
            matches!(Engine::of("incus", &["start", "--stateless", "c1"]), Engine::Start(_, n) if n == "c1")
        );
        assert!(matches!(
            Engine::of("lxc", &["stop", "--force", "c1"]),
            Engine::Stop(_, _, true, false)
        ));
        assert!(matches!(
            Engine::of("incus", &["stop", "c1", "--stateful"]),
            Engine::Stop(_, _, false, true)
        ));
        assert!(matches!(
            Engine::of("incus", &["config", "set", "c1", "migration.stateful=true"]),
            Engine::Stateful(..)
        ));
    }
}

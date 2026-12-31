//! Fixed container client invocations. All run under the API identity, never in helperd.
use std::path::Path;
use std::process::{Output, Stdio};

/// One fixed request to a container runtime: `(program, args)` of the command line client, answered like it.
///
/// The reads (`ps`, `inspect` for a PID, `lxc-ls`, `lxc-info -p`, `incus|lxc query /1.0/instances/NAME/state`) are not commands at
/// all: Docker, Podman, Incus and LXD are asked over their own socket (`horcrux_common::runtime_socket`), `lxc-ls` is a directory
/// read and the PID of an LXC container is the helper's `lxc_init_pid`. Only the state changes of Incus and LXD (`start`, `stop`,
/// `config set migration.stateful`) still start the client: they are not reads and no typed operation exists for them.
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
    if let Some(read) = Read::of(program, args) {
        return tokio::task::spawn_blocking(move || read.run())
            .await
            .map_err(std::io::Error::other)?;
    }
    tokio::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
}

/// The requests that are answered without a command.
enum Read {
    /// `docker|podman ps` (running containers; the short ids)
    Ids(Engine),
    /// `docker|podman inspect -f {{.State.Pid}} NAME`
    Pid(Engine, String),
    /// `lxc-ls`
    LxcLs,
    /// `lxc-info [-P PATH] -n NAME -p -H`
    LxcPid(String, Option<String>),
    /// `incus|lxc query /1.0/instances/NAME/state`
    State(Engine, String),
}

use horcrux_common::runtime_socket::{self as sock, Engine};

fn engine(program: &str) -> Engine {
    match program {
        "docker" => Engine::Docker,
        "podman" => Engine::Podman,
        "incus" => Engine::Incus,
        _ => Engine::Lxd,
    }
}

impl Read {
    fn of(program: &str, args: &[&str]) -> Option<Read> {
        Some(match (program, args) {
            ("docker" | "podman", ["ps", ..]) => Read::Ids(engine(program)),
            ("docker" | "podman", ["inspect", _, _, id]) => {
                Read::Pid(engine(program), (*id).to_string())
            }
            ("lxc-ls", []) => Read::LxcLs,
            ("lxc-info", ["-n", id, ..]) => Read::LxcPid((*id).to_string(), None),
            ("lxc-info", ["-P", path, "-n", id, ..]) => {
                Read::LxcPid((*id).to_string(), Some((*path).to_string()))
            }
            ("incus" | "lxc", ["query", path]) => Read::State(
                engine(program),
                path.strip_prefix("/1.0/instances/")?
                    .strip_suffix("/state")?
                    .to_string(),
            ),
            _ => return None,
        })
    }

    fn run(self) -> std::io::Result<Output> {
        let socket = |e: Engine| {
            sock::socket_of(e).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("no {} socket on this host", e.name()),
                )
            })
        };
        let text = match self {
            Read::Ids(e) => sock::containers(&socket(e)?, false).map(|c| {
                c.into_iter()
                    .map(|c| format!("{}\n", c.id))
                    .collect::<String>()
            }),
            Read::Pid(e, id) => sock::container_pid(&socket(e)?, &id).map(|p| format!("{p}\n")),
            Read::LxcLs => sock::lxc_containers(Path::new("/"))
                .map(|v| v.into_iter().map(|n| format!("{n}\n")).collect::<String>()),
            Read::LxcPid(id, path) => lxc_init_pid(&id, path.as_deref()),
            Read::State(e, id) => sock::instance_state(&socket(e)?, &id).map(|v| v.to_string()),
        };
        Ok(match text {
            Ok(t) => finished(0, t, String::new()),
            // no runtime, no socket access: the way a missing or refused client ends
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
    fn only_the_reads_are_answered_without_a_command() {
        use super::Read;
        let some = |p: &str, a: &[&str]| Read::of(p, a).is_some();
        assert!(some("docker", &["ps", "--format", "{{.ID}}"]));
        assert!(some("podman", &["inspect", "-f", "{{.State.Pid}}", "web"]));
        assert!(some("lxc-ls", &[]));
        assert!(some(
            "lxc-info",
            &["-P", "/var/lib/lxc", "-n", "c1", "-p", "-H"]
        ));
        assert!(some("incus", &["query", "/1.0/instances/c1/state"]));
        for (p, a) in [
            ("incus", vec!["start", "c1"]),
            ("lxc", vec!["stop", "--force", "c1"]),
            (
                "incus",
                vec!["config", "set", "c1", "migration.stateful=true"],
            ),
            ("incus", vec!["stop", "c1", "--stateful"]),
        ] {
            assert!(!some(p, &a), "{p} {a:?} changes state and stays a command");
        }
    }

    #[tokio::test]
    async fn docker_ps_and_inspect_are_asked_over_the_socket() {
        use std::io::{Read, Write};
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("docker.sock");
        let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let h = std::thread::spawn(move || {
            let mut seen = vec![];
            for _ in 0..2 {
                let (mut s, _) = l.accept().unwrap();
                let mut b = [0u8; 2048];
                let n = s.read(&mut b).unwrap();
                let line = String::from_utf8_lossy(&b[..n])
                    .lines()
                    .next()
                    .unwrap()
                    .to_string();
                let body = if line.contains("/json?") || line.starts_with("GET /containers/json ") {
                    r#"[{"Id":"abcdef0123456789","Names":["/a"],"State":"running","Ports":[]}]"#
                } else {
                    r#"{"State":{"Pid":99}}"#
                };
                s.write_all(format!("HTTP/1.0 200 OK\r\n\r\n{body}").as_bytes())
                    .unwrap();
                seen.push(line);
            }
            seen
        });
        std::env::set_var("DOCKER_HOST", format!("unix://{}", path.display()));
        let o = super::request("docker", &["ps", "--format", "{{.ID}}"])
            .await
            .unwrap();
        assert!(o.status.success());
        assert_eq!(String::from_utf8_lossy(&o.stdout), "abcdef012345\n");
        let o = super::request("docker", &["inspect", "-f", "{{.State.Pid}}", "a"])
            .await
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout), "99\n");
        assert_eq!(
            h.join().unwrap(),
            [
                "GET /containers/json HTTP/1.0",
                "GET /containers/a/json HTTP/1.0"
            ]
        );
    }
}

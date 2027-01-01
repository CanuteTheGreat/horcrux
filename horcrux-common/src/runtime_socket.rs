//! Reads from a container runtime's own API socket (Docker, Podman, Incus, LXD), with `std::os::unix::net::UnixStream` and no
//! child process: the same answers `docker ps`, `docker inspect`, `docker images` and `incus query` print, for the account that is
//! allowed to open the socket (the socket's group decides, exactly as for the command line client).
//!
//! `get` reads. [`request`] is the general call (POST, PUT, PATCH, DELETE with a JSON body) that only the privileged helper's engine
//! operations use: an API account that is not root never holds an engine socket, so it never calls it (see docs/HORCRUX-PRIVILEGES.md).
use serde_json::Value;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// An answer is cut here: a runtime that sends more is not a runtime.
const MAX_BODY: u64 = 16 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Docker,
    Podman,
    Incus,
    Lxd,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Engine::Docker => "docker",
            Engine::Podman => "podman",
            Engine::Incus => "incus",
            Engine::Lxd => "lxd",
        }
    }
}

/// The sockets an engine listens on, in the order they are tried. `env` and `euid` are parameters so a test needs neither.
pub fn socket_candidates(
    e: Engine,
    env: &dyn Fn(&str) -> Option<String>,
    euid: u32,
) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = vec![];
    let unix = |s: String| s.strip_prefix("unix://").map(PathBuf::from);
    match e {
        Engine::Docker => {
            // the docker CLI used only DOCKER_HOST when it was set (a value that is not a unix socket: no local engine at all)
            if let Some(h) = env("DOCKER_HOST").filter(|h| !h.is_empty()) {
                return unix(h).into_iter().collect();
            }
            v.push("/var/run/docker.sock".into());
        }
        Engine::Podman => {
            if let Some(h) = env("CONTAINER_HOST").filter(|h| !h.is_empty()) {
                return unix(h).into_iter().collect();
            }
            if let Some(d) = env("XDG_RUNTIME_DIR").filter(|d| d.starts_with('/')) {
                v.push(Path::new(&d).join("podman/podman.sock"));
            }
            v.push("/run/podman/podman.sock".into());
            v.push(format!("/run/user/{euid}/podman/podman.sock").into());
        }
        Engine::Incus => {
            v.extend(
                env("INCUS_SOCKET")
                    .filter(|s| s.starts_with('/'))
                    .map(PathBuf::from),
            );
            v.push("/var/lib/incus/unix.socket".into());
            v.push("/run/incus/unix.socket".into());
        }
        Engine::Lxd => {
            v.extend(
                env("LXD_SOCKET")
                    .filter(|s| s.starts_with('/'))
                    .map(PathBuf::from),
            );
            v.push("/var/lib/lxd/unix.socket".into());
            v.push("/var/snap/lxd/common/lxd/unix.socket".into());
        }
    }
    v
}

/// The first existing socket of an engine on this host.
pub fn socket_of(e: Engine) -> Option<PathBuf> {
    use std::os::unix::fs::FileTypeExt;
    let euid = nix::unistd::geteuid().as_raw();
    socket_candidates(e, &|k| std::env::var(k).ok(), euid)
        .into_iter()
        .find(|p| std::fs::metadata(p).is_ok_and(|m| m.file_type().is_socket()))
}

/// A name or id as the runtimes accept it (`[A-Za-z0-9][A-Za-z0-9_.-]*`), which is also safe inside a request path.
pub fn plain_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn bad(msg: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg.into())
}

/// `GET PATH` on a unix socket: (status code, body). HTTP/1.0, so the runtime answers without chunking and closes the connection.
pub fn get(socket: &Path, path: &str, timeout: Duration) -> std::io::Result<(u16, Vec<u8>)> {
    if !path.starts_with('/')
        || path
            .bytes()
            .any(|b| b <= b' ' || b == 0x7f || b == b'#' || b >= 0x80)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid request path",
        ));
    }
    let mut s = UnixStream::connect(socket)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    s.write_all(
        format!("GET {path} HTTP/1.0\r\nHost: localhost\r\nAccept: application/json\r\nUser-Agent: horcrux\r\n\r\n")
            .as_bytes(),
    )?;
    let mut raw = Vec::new();
    s.take(MAX_BODY).read_to_end(&mut raw)?;
    parse_response(&raw)
}

/// One request on a runtime's unix socket with an optional JSON body: (status code, body). HTTP/1.1 with `Connection: close`, so the
/// answer ends at the end of the stream; a chunked answer is decoded. An answer above `limit` bytes is an error, not a short read.
pub fn request(
    socket: &Path,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout: Duration,
    limit: u64,
) -> std::io::Result<(u16, Vec<u8>)> {
    if !matches!(method, "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid request method",
        ));
    }
    if !path.starts_with('/')
        || path
            .bytes()
            .any(|b| b <= b' ' || b == 0x7f || b == b'#' || b >= 0x80)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid request path",
        ));
    }
    let mut s = UnixStream::connect(socket)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAccept: application/json\r\nUser-Agent: horcrux\r\n"
    );
    match body {
        Some(b) => head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            b.len()
        )),
        None if method != "GET" => head.push_str("Content-Length: 0\r\n\r\n"),
        None => head.push_str("\r\n"),
    }
    s.write_all(head.as_bytes())?;
    if let Some(b) = body {
        s.write_all(b)?;
    }
    let mut raw = Vec::new();
    let n = s.take(limit + 1).read_to_end(&mut raw)?;
    if n as u64 > limit {
        return Err(bad("the runtime's answer is larger than the limit"));
    }
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> std::io::Result<(u16, Vec<u8>)> {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| bad("no HTTP header in the answer"))?;
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let body = &raw[end + 4..];
    let mut lines = head.lines();
    let status = lines
        .next()
        .filter(|l| l.starts_with("HTTP/"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or_else(|| bad("no HTTP status line"))?;
    let chunked = lines.any(|l| {
        l.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.trim().eq_ignore_ascii_case("chunked")
        })
    });
    if !chunked {
        return Ok((status, body.to_vec()));
    }
    let mut out = Vec::new();
    let mut rest = body;
    loop {
        let eol = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| bad("truncated chunk header"))?;
        let size = std::str::from_utf8(&rest[..eol])
            .ok()
            .and_then(|h| usize::from_str_radix(h.split(';').next()?.trim(), 16).ok())
            .ok_or_else(|| bad("bad chunk size"))?;
        rest = &rest[eol + 2..];
        if size == 0 {
            break;
        }
        if rest.len() < size + 2 {
            return Err(bad("truncated chunk"));
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
    Ok((status, out))
}

fn get_json(socket: &Path, path: &str) -> std::io::Result<Value> {
    let (code, body) = get(socket, path, Duration::from_secs(30))?;
    if code != 200 {
        return Err(std::io::Error::other(format!(
            "{path}: HTTP {code}: {}",
            String::from_utf8_lossy(&body).trim()
        )));
    }
    serde_json::from_slice(&body).map_err(|e| bad(format!("{path}: {e}")))
}

/// One container of `docker ps -a` / `podman ps -a`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    /// The 12 character id the command line prints.
    pub id: String,
    pub name: String,
    /// `running`, `exited`, `created`, ...
    pub state: String,
    /// Ports published on the host.
    pub host_ports: Vec<u16>,
}

/// `GET /containers/json?all=1` (the compatible API, which Docker and Podman both serve).
pub fn containers(socket: &Path, all: bool) -> std::io::Result<Vec<Container>> {
    let v = get_json(
        socket,
        if all {
            "/containers/json?all=1"
        } else {
            "/containers/json"
        },
    )?;
    Ok(containers_from_json(&v))
}

pub fn containers_from_json(v: &Value) -> Vec<Container> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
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
            Some(Container {
                id: id.chars().take(12).collect(),
                name,
                state: c["State"].as_str().unwrap_or("").to_string(),
                host_ports,
            })
        })
        .collect()
}

/// `GET /containers/NAME/json`: the PID of the container's init process (`State.Pid`; 0 when it is not running).
pub fn container_pid(socket: &Path, name: &str) -> std::io::Result<u32> {
    if !plain_name(name) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid container name",
        ));
    }
    let v = get_json(socket, &format!("/containers/{name}/json"))?;
    Ok(v["State"]["Pid"].as_u64().unwrap_or(0) as u32)
}

/// `GET /images/json`: `(REPOSITORY:TAG, 12 character id)` rows, one per tag (`<none>:<none>` for an untagged image).
pub fn images(socket: &Path) -> std::io::Result<Vec<(String, String)>> {
    Ok(images_from_json(&get_json(socket, "/images/json")?))
}

pub fn images_from_json(v: &Value) -> Vec<(String, String)> {
    let mut out = vec![];
    for i in v.as_array().into_iter().flatten() {
        let Some(id) = i["Id"].as_str() else { continue };
        let short: String = id.trim_start_matches("sha256:").chars().take(12).collect();
        let tags: Vec<&str> = i["RepoTags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_str())
            .collect();
        if tags.is_empty() {
            out.push(("<none>:<none>".to_string(), short.clone()));
        }
        for t in tags {
            out.push((t.to_string(), short.clone()));
        }
    }
    out
}

/// `GET /1.0/instances/NAME/state`: the metadata object of the answer (what `incus query` prints).
pub fn instance_state(socket: &Path, name: &str) -> std::io::Result<Value> {
    if !plain_name(name) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid instance name",
        ));
    }
    let v = get_json(socket, &format!("/1.0/instances/{name}/state"))?;
    Ok(v["metadata"].clone())
}

/// `lxc-ls`: the containers below an LXC path (a directory with a `config` file each), sorted. `lxc.lxcpath` of
/// `etc/lxc/lxc.conf` below `root` names another directory; the default is `var/lib/lxc`.
pub fn lxc_containers(root: &Path) -> std::io::Result<Vec<String>> {
    let conf = std::fs::read_to_string(root.join("etc/lxc/lxc.conf")).unwrap_or_default();
    let path = conf
        .lines()
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == "lxc.lxcpath")
        .map(|(_, v)| v.trim().to_string())
        .filter(|p| p.starts_with('/'))
        .map(|p| root.join(p.trim_start_matches('/')))
        .unwrap_or_else(|| root.join("var/lib/lxc"));
    let mut v: Vec<String> = std::fs::read_dir(path)?
        .flatten()
        .filter(|e| e.path().join("config").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// A runtime that answers each connection with `reply(request line)`.
    fn serve(
        dir: &Path,
        reply: impl Fn(&str) -> Vec<u8> + Send + 'static,
        n: usize,
    ) -> (PathBuf, std::thread::JoinHandle<Vec<String>>) {
        let sock = dir.join("rt.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let h = std::thread::spawn(move || {
            let mut seen = vec![];
            for _ in 0..n {
                let (mut s, _) = l.accept().unwrap();
                let mut buf = [0u8; 4096];
                let k = s.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..k]).into_owned();
                let line = req.lines().next().unwrap_or("").to_string();
                s.write_all(&reply(&line)).unwrap();
                seen.push(line);
            }
            seen
        });
        (sock, h)
    }

    fn http(code: u16, body: &str) -> Vec<u8> {
        format!("HTTP/1.0 {code} X\r\nContent-Type: application/json\r\n\r\n{body}").into_bytes()
    }

    #[test]
    fn docker_ps_a_over_the_socket() {
        let d = tempfile::tempdir().unwrap();
        let body = r#"[{"Id":"0123456789abcdef0123","Names":["/web"],"State":"running","Ports":[{"IP":"0.0.0.0","PrivatePort":80,"PublicPort":8080,"Type":"tcp"},{"PrivatePort":53,"Type":"udp"}]},
                       {"Id":"fedcba98765432100000","Names":["/db"],"State":"exited","Ports":[]}]"#;
        let (sock, h) = serve(d.path(), move |_| http(200, body), 2);
        let c = containers(&sock, true).unwrap();
        assert_eq!(
            c,
            [
                Container {
                    id: "0123456789ab".into(),
                    name: "web".into(),
                    state: "running".into(),
                    host_ports: vec![8080]
                },
                Container {
                    id: "fedcba987654".into(),
                    name: "db".into(),
                    state: "exited".into(),
                    host_ports: vec![]
                },
            ]
        );
        containers(&sock, false).unwrap();
        assert_eq!(
            h.join().unwrap(),
            [
                "GET /containers/json?all=1 HTTP/1.0",
                "GET /containers/json HTTP/1.0"
            ]
        );
    }

    #[test]
    fn pid_images_and_instance_state() {
        let d = tempfile::tempdir().unwrap();
        let (sock, h) = serve(
            d.path(),
            |line| {
                if line.contains("/containers/web/json") {
                    http(200, r#"{"State":{"Pid":4242}}"#)
                } else if line.contains("/images/json") {
                    http(
                        200,
                        r#"[{"Id":"sha256:aaaaaaaaaaaabbbb","RepoTags":["nginx:1","nginx:latest"]},{"Id":"sha256:cccccccccccc1111","RepoTags":null}]"#,
                    )
                } else if line.contains("/1.0/instances/c1/state") {
                    http(
                        200,
                        r#"{"type":"sync","metadata":{"status":"Running","pid":777}}"#,
                    )
                } else {
                    http(404, r#"{"message":"no such"}"#)
                }
            },
            4,
        );
        assert_eq!(container_pid(&sock, "web").unwrap(), 4242);
        assert_eq!(
            images(&sock).unwrap(),
            [
                ("nginx:1".to_string(), "aaaaaaaaaaaa".to_string()),
                ("nginx:latest".to_string(), "aaaaaaaaaaaa".to_string()),
                ("<none>:<none>".to_string(), "cccccccccccc".to_string()),
            ]
        );
        assert_eq!(instance_state(&sock, "c1").unwrap()["pid"], 777);
        let e = container_pid(&sock, "gone").unwrap_err();
        assert!(e.to_string().contains("HTTP 404"), "{e}");
        h.join().unwrap();
    }

    #[test]
    fn names_that_could_change_the_request_are_refused_before_a_connection() {
        let nowhere = Path::new("/nonexistent/sock");
        for n in [
            "", "-x", "a b", "a/b", "../x", "a?b", "a\r\nb", "a#b", "a%2f", "..",
        ] {
            let e = container_pid(nowhere, n).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{n:?}");
            let e = instance_state(nowhere, n).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{n:?}");
        }
        for p in ["no-slash", "/a b", "/a\r\nHost: x", "/a#b", "/\u{e9}"] {
            let e = get(nowhere, p, Duration::from_secs(1)).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{p:?}");
        }
        // a missing socket is an ordinary error
        assert_eq!(
            containers(nowhere, true).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }

    #[test]
    fn a_chunked_answer_is_decoded_and_junk_is_an_error() {
        let ok = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6;x=y\r\n world\r\n0\r\n\r\n";
        assert_eq!(parse_response(ok).unwrap(), (200, b"hello world".to_vec()));
        assert!(parse_response(b"garbage").is_err());
        assert!(
            parse_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n").is_err()
        );
        assert!(parse_response(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n9\r\nshort\r\n"
        )
        .is_err());
        assert!(parse_response(b"nonsense 200\r\n\r\n").is_err());
    }

    #[test]
    fn socket_candidates_follow_the_environment() {
        let env = |k: &str| match k {
            "DOCKER_HOST" => Some("unix:///x/d.sock".to_string()),
            "XDG_RUNTIME_DIR" => Some("/run/user/1000".to_string()),
            "INCUS_SOCKET" => Some("relative".to_string()),
            _ => None,
        };
        // DOCKER_HOST set: that socket only (no fallback to the host's own), as the docker CLI did; a tcp host: no local socket
        assert_eq!(
            socket_candidates(Engine::Docker, &env, 1000),
            [Path::new("/x/d.sock")]
        );
        let tcp = |k: &str| (k == "DOCKER_HOST").then(|| "tcp://10.0.0.1:2375".to_string());
        assert!(socket_candidates(Engine::Docker, &tcp, 1000).is_empty());
        assert_eq!(
            socket_candidates(Engine::Docker, &|_| None, 1000),
            [Path::new("/var/run/docker.sock")]
        );
        assert_eq!(
            socket_candidates(Engine::Podman, &env, 1000),
            [
                Path::new("/run/user/1000/podman/podman.sock"),
                Path::new("/run/podman/podman.sock"),
                Path::new("/run/user/1000/podman/podman.sock"),
            ]
        );
        assert_eq!(
            socket_candidates(Engine::Incus, &env, 0)[0],
            Path::new("/var/lib/incus/unix.socket")
        );
        assert_eq!(
            socket_candidates(Engine::Lxd, &|_| None, 0)[0],
            Path::new("/var/lib/lxd/unix.socket")
        );
    }

    #[test]
    fn lxc_ls_is_a_directory_read() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().join("var/lib/lxc");
        for (n, cfg) in [("b", true), ("a", true), ("not-a-container", false)] {
            std::fs::create_dir_all(base.join(n)).unwrap();
            if cfg {
                std::fs::write(base.join(n).join("config"), "").unwrap();
            }
        }
        assert_eq!(lxc_containers(d.path()).unwrap(), ["a", "b"]);
        std::fs::create_dir_all(d.path().join("etc/lxc")).unwrap();
        std::fs::create_dir_all(d.path().join("srv/lxc/z")).unwrap();
        std::fs::write(d.path().join("srv/lxc/z/config"), "").unwrap();
        std::fs::write(
            d.path().join("etc/lxc/lxc.conf"),
            "lxc.lxcpath = /srv/lxc\n",
        )
        .unwrap();
        assert_eq!(lxc_containers(d.path()).unwrap(), ["z"]);
        assert!(lxc_containers(Path::new("/nonexistent-root")).is_err());
    }
}

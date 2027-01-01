//! Stateful stop for containers ("save state", the container half of
//! Hyper-V-style save/resume): the running processes are checkpointed with
//! CRIU, the container stops, and a later resume restores them exactly where
//! they were (same PIDs, memory, open sockets).
//!
//! How each runtime does it:
//!
//! | runtime | save | resume | state lives |
//! |---|---|---|---|
//! | LXC | `lxc-checkpoint -s` | `lxc-checkpoint -r` | the state directory |
//! | Incus | `incus stop --stateful` | `incus start` | in the instance |
//! | LXD | `lxc stop --stateful` | `lxc start` | in the instance |
//! | Docker | `docker checkpoint create` | `docker start --checkpoint` | the state directory |
//! | Podman | `podman container checkpoint` | `podman container restore` | in Podman's storage |
//!
//! All of them need CRIU (and, for Docker, its experimental checkpoint
//! support) on the node. [`criu_status`] and [`support`] probe that, so the
//! UI can say per guest whether state can be saved and, when it can't, why;
//! the caller then falls back to a clean shutdown.
use super::ContainerManager;
use horcrux_common::{ContainerRuntime, ContainerStatus, Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::process::Command;

/// Name of the Docker checkpoint Horcrux creates.
pub const DOCKER_CHECKPOINT: &str = "horcrux-save";

/// CRIU on this node.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CriuStatus {
    /// `criu check` passed: the binary exists and the kernel supports it.
    pub available: bool,
    pub version: Option<String>,
    /// Why it is not available (shown to the user).
    pub error: Option<String>,
}

/// Whether a runtime can save a container's state right now.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Support {
    pub supported: bool,
    /// What does the work, e.g. `incus stop --stateful`.
    pub mechanism: String,
    /// Why not (shown next to the guest), when unsupported.
    pub reason: Option<String>,
}

/// What a successful save reports.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerSaveOutcome {
    /// Size of the saved state, when it is a file/directory Horcrux can see.
    pub size_bytes: Option<u64>,
    pub mechanism: String,
}

static CRIU_CACHE: Mutex<Option<(Instant, CriuStatus)>> = Mutex::new(None);

/// Probe CRIU (`criu --version`, `criu check`). Cached for 30 s: `criu
/// check` forks test processes and every guest row asks.
pub async fn criu_status() -> CriuStatus {
    if let Some((at, s)) = CRIU_CACHE.lock().unwrap().as_ref() {
        if at.elapsed() < Duration::from_secs(30) {
            return s.clone();
        }
    }
    let s = probe_criu().await;
    *CRIU_CACHE.lock().unwrap() = Some((Instant::now(), s.clone()));
    s
}

/// Forget the cached CRIU probe (after installing CRIU, and in tests).
pub fn forget_criu_probe() {
    *CRIU_CACHE.lock().unwrap() = None;
}

async fn probe_criu() -> CriuStatus {
    let bin = std::env::var("HORCRUX_CRIU_BIN").unwrap_or_else(|_| "criu".into());
    let ver = Command::new(&bin).arg("--version").output().await;
    let ver = match ver {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .find_map(|l| l.strip_prefix("Version:"))
            .map(|v| v.trim().to_string()),
        _ => {
            return CriuStatus {
                available: false,
                version: None,
                error: Some(format!(
                    "CRIU ({bin}) is not installed on this node; install it (Gentoo: \
                     `emerge sys-process/criu`) to save container state"
                )),
            }
        }
    };
    match Command::new(&bin).arg("check").output().await {
        Ok(o) if o.status.success() => CriuStatus {
            available: true,
            version: ver,
            error: None,
        },
        Ok(o) => {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&o.stderr),
                String::from_utf8_lossy(&o.stdout)
            );
            let detail: Vec<&str> = text
                .lines()
                .filter(|l| l.contains("Error") || l.contains("error") || l.contains("Warn"))
                .take(3)
                .collect();
            CriuStatus {
                available: false,
                version: ver,
                error: Some(format!(
                    "CRIU is installed but `criu check` fails on this host (the kernel or \
                     container environment lacks checkpoint/restore support): {}",
                    if detail.is_empty() {
                        text.trim()
                            .lines()
                            .last()
                            .unwrap_or("no output")
                            .to_string()
                    } else {
                        detail.join("; ")
                    }
                )),
            }
        }
        Err(e) => CriuStatus {
            available: false,
            version: ver,
            error: Some(format!("cannot run `criu check`: {e}")),
        },
    }
}

pub(super) async fn have(bin: &str) -> bool {
    Command::new(bin)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Is the CLI of `runtime` installed on this node?
pub async fn runtime_present(runtime: &ContainerRuntime) -> bool {
    match runtime {
        // lxc-checkpoint has no --version in every release; any exit means
        // the binary ran.
        ContainerRuntime::Lxc => Command::new("lxc-checkpoint")
            .arg("--help")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok(),
        ContainerRuntime::Incus => have("incus").await,
        ContainerRuntime::Lxd => have("lxc").await,
        ContainerRuntime::Docker => have("docker").await,
        ContainerRuntime::Podman => have("podman").await,
    }
}

/// Can a container of `runtime` be saved on this node right now?
pub async fn support(runtime: &ContainerRuntime) -> Support {
    let (mechanism, cli) = match runtime {
        ContainerRuntime::Lxc => ("lxc-checkpoint", "lxc-checkpoint"),
        ContainerRuntime::Incus => ("incus stop --stateful", "incus"),
        ContainerRuntime::Lxd => ("lxc stop --stateful", "lxc"),
        ContainerRuntime::Docker => ("docker checkpoint", "docker"),
        ContainerRuntime::Podman => ("podman container checkpoint", "podman"),
    };
    let no = |reason: String| Support {
        supported: false,
        mechanism: mechanism.to_string(),
        reason: Some(reason),
    };
    let present = runtime_present(runtime).await;
    if !present {
        return no(format!("`{cli}` is not installed on this node"));
    }
    let criu = criu_status().await;
    if !criu.available {
        return no(criu.error.unwrap_or_else(|| "CRIU is unavailable".into()));
    }
    if matches!(runtime, ContainerRuntime::Docker) {
        // Docker's checkpoint support is experimental and off by default.
        let out = Command::new("docker")
            .args(["checkpoint", "ls", "horcrux-probe-nonexistent"])
            .output()
            .await;
        if let Ok(o) = out {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&o.stderr),
                String::from_utf8_lossy(&o.stdout)
            );
            let low = text.to_lowercase();
            if !o.status.success()
                && !low.contains("no such container")
                && (low.contains("experimental") || low.contains("unknown command"))
            {
                return no(
                    "Docker's checkpoint/restore is an experimental feature and is \
                     switched off on this node: set \"experimental\": true in \
                     /etc/docker/daemon.json and restart Docker"
                        .into(),
                );
            }
        }
    }
    Support {
        supported: true,
        mechanism: mechanism.to_string(),
        reason: None,
    }
}

/// Incus/LXD instances can only be checkpointed when they are privileged
/// (CRIU cannot restore a user-namespaced container: "Can't open file root on
/// restore: Permission denied") and have no console (`lxc.console.path =
/// none`; otherwise the restore refuses: "lxc.console.path configured on
/// source host but not target"). Returns what to change when they are not.
pub async fn instance_blocker(runtime: &ContainerRuntime, name: &str) -> Option<String> {
    let cli = match runtime {
        ContainerRuntime::Incus => "incus",
        ContainerRuntime::Lxd => "lxc",
        ContainerRuntime::Lxc => return lxc_blocker(name),
        _ => return None,
    };
    let get = |key: &'static str| async move {
        Command::new(cli)
            .args(["config", "get", name, key, "--expanded"])
            .output()
            .await
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    };
    let privileged = get("security.privileged").await == "true";
    let raw = get("raw.lxc").await;
    let no_console = raw
        .lines()
        .any(|l| l.replace(' ', "") == "lxc.console.path=none");
    if privileged && no_console {
        return None;
    }
    Some(format!(
        "{cli} can only save state of privileged instances without a console (CRIU cannot \
         restore user-namespaced containers or ones with a console): run `{cli} config set \
         {name} security.privileged=true raw.lxc=\"lxc.console.path = none\"` and restart the \
         instance"
    ))
}

/// LXC containers can only be checkpointed when privileged, with no console
/// and no ttys (see `LxcFeatures::checkpoint`). Reads the container's config.
fn lxc_blocker(name: &str) -> Option<String> {
    let path = std::env::var("HORCRUX_LXC_PATH").unwrap_or_else(|_| "/var/lib/lxc".into());
    let text = std::fs::read_to_string(Path::new(&path).join(name).join("config")).ok()?;
    let has = |l: &str| text.lines().any(|x| x.replace(' ', "") == l);
    let userns = text
        .lines()
        .any(|x| x.trim_start().starts_with("lxc.idmap"));
    if userns {
        return Some(format!(
            "CRIU cannot checkpoint a user-namespaced (unprivileged) LXC container: create \
             {name} with `unprivileged: false` and the `checkpoint` feature"
        ));
    }
    let pid1 = std::fs::read_to_string("/proc/1/cgroup").unwrap_or_default();
    if let Some(why) = cgroup_escape_blocker(Path::new("/sys/fs/cgroup"), &pid1) {
        return Some(why);
    }
    if !(has("lxc.console.path=none") && has("lxc.tty.max=0")) {
        return Some(format!(
            "LXC container {name} has a console/ttys, which CRIU cannot checkpoint: turn on the \
             container's `checkpoint` feature (Configure -> checkpointable) and restart it"
        ));
    }
    None
}

/// lxc-checkpoint (dump AND restore) first moves CRIU into LXC's base cgroup
/// (`cgfsng_criu_escape`): the cgroup of PID 1 with a trailing `/init.scope`
/// dropped. On a host that is the real root cgroup (systemd) or `/openrc`
/// (OpenRC's `cgroups` service moves PID 1 there); neither has controllers
/// enabled for its children, so the move works. On a node inside a container
/// (Horcrux nested in Docker/LXC/Incus, CI) the base is the namespace root, a
/// child cgroup with controllers enabled for its children, and the kernel's
/// no-internal-processes rule refuses the move (EBUSY, "Failed to escape to
/// cgroup"). Returns that base when it is such a cgroup. Only the real root
/// cgroup has no `cgroup.type` file.
fn escape_base_conflict(cgroup_mount: &Path, pid1_cgroup: &str) -> Option<String> {
    let base = pid1_cgroup
        .lines()
        .find_map(|l| l.strip_prefix("0::"))?
        .trim();
    let base = base.strip_suffix("/init.scope").unwrap_or(base);
    let dir = cgroup_mount.join(base.trim_start_matches('/'));
    if !dir.join("cgroup.type").exists() {
        return None;
    }
    let sub = std::fs::read_to_string(dir.join("cgroup.subtree_control")).unwrap_or_default();
    if sub.trim().is_empty() {
        return None;
    }
    Some(if base.is_empty() {
        "/".into()
    } else {
        base.into()
    })
}

/// How `lxc-checkpoint` has to be run on this node.
#[derive(Debug, Clone, PartialEq)]
enum CheckpointCgroup {
    /// LXC's own base cgroup works (systemd hosts).
    Default,
    /// LXC's base cgroup is unusable (OpenRC host, node nested in a
    /// container; see `spawn_needed`): the container was started from its own
    /// fresh cgroup with `lxc.cgroup.relative = 1`, and `lxc-checkpoint` runs
    /// from one the same way. A restore must use the SAME cgroup the start
    /// used: CRIU recreates the cgroups recorded in the dump, and LXC finds
    /// the restored container (lxc-attach, limits, stop) only below its own
    /// base.
    Relative,
    /// Cannot work, with the reason to show.
    Blocked(String),
}

/// `mode` is `HORCRUX_LXC_SPAWN_CGROUP` (`0` forbids the fresh-cgroup mode, `1`
/// forces it).
fn checkpoint_cgroup_plan(
    cgroup_mount: &Path,
    pid1_cgroup: &str,
    mode: Option<&str>,
) -> CheckpointCgroup {
    if super::spawn_cgroup::spawn_needed(cgroup_mount, pid1_cgroup, mode) {
        return CheckpointCgroup::Relative;
    }
    let Some(base) = escape_base_conflict(cgroup_mount, pid1_cgroup) else {
        return CheckpointCgroup::Default;
    };
    let can_relative = cgroup_mount.join("cgroup.controllers").exists();
    CheckpointCgroup::Blocked(format!(
        "LXC moves CRIU into its base cgroup {base} before every checkpoint and restore, and \
         the kernel refuses that for a non-root cgroup with controllers enabled for its \
         children{}",
        if can_relative {
            ": unset HORCRUX_LXC_SPAWN_CGROUP=0 so Horcrux runs LXC from its own cgroup, or run \
             Horcrux on the host itself (or in a VM)"
        } else {
            " and this node has no unified cgroup mount to make its own: run Horcrux on the \
             host itself (or in a VM) to save LXC container state"
        }
    ))
}

fn checkpoint_cgroup_now() -> CheckpointCgroup {
    let pid1 = std::fs::read_to_string("/proc/1/cgroup").unwrap_or_default();
    let mode = std::env::var("HORCRUX_LXC_SPAWN_CGROUP").ok();
    checkpoint_cgroup_plan(Path::new("/sys/fs/cgroup"), &pid1, mode.as_deref())
}

/// The verdict `instance_blocker` shows: only when no way around the base
/// cgroup exists.
fn cgroup_escape_blocker(cgroup_mount: &Path, pid1_cgroup: &str) -> Option<String> {
    let mode = std::env::var("HORCRUX_LXC_SPAWN_CGROUP").ok();
    match checkpoint_cgroup_plan(cgroup_mount, pid1_cgroup, mode.as_deref()) {
        CheckpointCgroup::Blocked(why) => Some(why),
        _ => None,
    }
}

const RELATIVE_KEY: &str = "lxc.cgroup.relative";

/// `lxc-checkpoint`'s command line, run from the fresh cgroup `cgroup_name`
/// (below `horcrux.lxc`) when the node needs [`CheckpointCgroup::Relative`]
/// (returns the cgroup so the caller can remove it afterwards). A dump uses
/// `<name>.ck` (the running container owns `<name>`); a restore uses `<name>`,
/// where the start put the container, because a restore recreates the
/// recorded cgroups.
fn checkpoint_command(cgroup_name: &str) -> (Command, Option<PathBuf>) {
    if checkpoint_cgroup_now() == CheckpointCgroup::Relative {
        let pid1 = std::fs::read_to_string("/proc/1/cgroup").unwrap_or_default();
        if let Some(cg) = super::spawn_cgroup::lxc_spawn_cgroup_in(
            Path::new("/sys/fs/cgroup"),
            &pid1,
            cgroup_name,
            Some("1"),
        ) {
            let mut c = Command::new("sh");
            c.arg("-c")
                .arg(r#"echo $$ > "$0/cgroup.procs" && exec "$@""#)
                .arg(&cg)
                .arg("lxc-checkpoint");
            return (c, Some(cg));
        }
    }
    (Command::new("lxc-checkpoint"), None)
}

/// Wait (up to 20 s) until LXC reports the init pid of container `name`.
async fn wait_lxc_init_pid(lxcpath: &Path, name: &str) -> Result<()> {
    for _ in 0..80 {
        let out = Command::new("lxc-info")
            .arg("-P")
            .arg(lxcpath)
            .args(["-n", name, "-p", "-H"])
            .output()
            .await;
        if let Ok(o) = out {
            if String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<u32>()
                .is_ok()
            {
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Err(Error::System(format!(
        "container {name} was restored but LXC does not report its init process"
    )))
}

/// Whether container `name`'s spawn cgroup is gone (tries to remove it).
fn lxc_cgroup_gone(name: &str) -> bool {
    if checkpoint_cgroup_now() != CheckpointCgroup::Relative {
        return true;
    }
    let root = Path::new("/sys/fs/cgroup");
    super::spawn_cgroup::remove_spawn_cgroup(root, name);
    !root.join("horcrux.lxc").join(name).exists()
}

fn drop_checkpoint_cgroup(cg: Option<PathBuf>) {
    if let Some(cg) = cg {
        super::spawn_cgroup::remove_empty_tree(&cg);
    }
}

/// `config` with `lxc.cgroup.relative = 1` (replacing any other value).
fn with_relative_key(config: &str) -> String {
    let mut out: Vec<&str> = config
        .lines()
        .filter(|l| l.split('=').next().map(str::trim) != Some(RELATIVE_KEY))
        .collect();
    let line = format!("{RELATIVE_KEY} = 1");
    out.push(&line);
    out.join("\n") + "\n"
}

/// Serialises the temporary config edit of [`DumpConfigGuard`].
static CONFIG_EDIT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// `lxc-checkpoint -s` reads `lxc.cgroup.relative` only from the container's
/// config file (it has no option for it), so a relative-mode dump adds the
/// key for the duration of the dump and puts the file back as it was.
struct DumpConfigGuard {
    path: PathBuf,
    original: String,
    _lock: tokio::sync::MutexGuard<'static, ()>,
}

impl DumpConfigGuard {
    async fn new(config: &Path) -> Result<Self> {
        let lock = CONFIG_EDIT.lock().await;
        let original = std::fs::read_to_string(config)
            .map_err(|e| Error::System(format!("{}: {e}", config.display())))?;
        std::fs::write(config, with_relative_key(&original))
            .map_err(|e| Error::System(format!("{}: {e}", config.display())))?;
        Ok(Self {
            path: config.to_path_buf(),
            original,
            _lock: lock,
        })
    }
}

impl Drop for DumpConfigGuard {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.path, &self.original);
    }
}

/// Run `cmd` for at most `timeout` with stdout/stderr going to files, not
/// pipes: what it starts (a restored container) keeps those descriptors, and
/// a pipe would never reach EOF while the container runs. `watch` is a log
/// file and a line that means the run has failed: `lxc-checkpoint --restore`
/// never exits after a CRIU failure, so the log is polled instead of waiting
/// out the timeout.
async fn run_detached(
    cmd: &mut Command,
    what: &str,
    timeout: Duration,
    watch: Option<(PathBuf, &str)>,
) -> Result<String> {
    let dir = horcrux_private_tmp::scratch_dir()
        .map_err(|e| Error::System(format!("scratch folder for {what}: {e}")))?;
    run_detached_in(&dir, cmd, what, timeout, watch).await
}

/// `run_detached` with the scratch folder given (it is checked: a real folder of ours, no access for others).
async fn run_detached_in(
    dir: &Path,
    cmd: &mut Command,
    what: &str,
    timeout: Duration,
    watch: Option<(PathBuf, &str)>,
) -> Result<String> {
    horcrux_private_tmp::ensure_private_dir(dir)
        .map_err(|e| Error::System(format!("scratch folder for {what}: {e}")))?;
    // the two files are made new (O_EXCL, no link followed, 0600) in our own scratch folder, with a name nobody can
    // predict or share: see horcrux-private-tmp. Whatever leaves this function, the files go with it.
    let scratch_err = |e: std::io::Error| Error::System(format!("scratch file for {what}: {e}"));
    let (out_f, out_p) =
        horcrux_private_tmp::create_file_in(dir, "hx-run", ".out").map_err(scratch_err)?;
    let _out_guard = horcrux_private_tmp::TempPath(out_p.clone());
    let (err_f, err_p) =
        horcrux_private_tmp::create_file_in(dir, "hx-run", ".err").map_err(scratch_err)?;
    let _err_guard = horcrux_private_tmp::TempPath(err_p.clone());
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(out_f)
        .stderr(err_f)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| Error::System(format!("failed to run {what}: {e}")))?;
    let deadline = Instant::now() + timeout;
    let mut failure: Option<String> = None;
    let status = loop {
        match tokio::time::timeout(Duration::from_secs(1), child.wait()).await {
            Ok(r) => break r.ok(),
            Err(_) => {
                if let Some((log, marker)) = &watch {
                    if let Ok(t) = std::fs::read_to_string(log) {
                        if t.contains(marker) {
                            failure = Some("CRIU reported a failed restore".to_string());
                        }
                    }
                }
                if failure.is_some() || Instant::now() > deadline {
                    let _ = child.kill().await;
                    break None;
                }
            }
        }
    };
    let out = std::fs::read_to_string(&out_p).unwrap_or_default();
    let err = std::fs::read_to_string(&err_p).unwrap_or_default();
    match status {
        None => {
            let msg =
                failure.unwrap_or_else(|| format!("did not finish within {} s", timeout.as_secs()));
            Err(Error::System(format!(
                "{what} failed: {msg} {}",
                err.trim()
            )))
        }
        Some(st) if !st.success() => {
            let msg = if err.trim().is_empty() {
                out.trim()
            } else {
                err.trim()
            };
            Err(Error::System(format!("{what} failed: {msg}")))
        }
        Some(_) => Ok(out),
    }
}

/// Total size of the files below `p`.
pub fn dir_size(p: &Path) -> u64 {
    let Ok(md) = std::fs::symlink_metadata(p) else {
        return 0;
    };
    if md.is_file() {
        return md.len();
    }
    if !md.is_dir() {
        return 0;
    }
    std::fs::read_dir(p)
        .map(|rd| rd.flatten().map(|e| dir_size(&e.path())).sum())
        .unwrap_or(0)
}

/// Run `cmd` for at most `timeout`; Ok(stdout) or an error with its output.
pub(super) async fn run(cmd: &mut Command, what: &str, timeout: Duration) -> Result<String> {
    let child = cmd.stdin(Stdio::null()).kill_on_drop(true).output();
    let out = tokio::time::timeout(timeout, child)
        .await
        .map_err(|_| {
            Error::System(format!(
                "{what} did not finish within {} s",
                timeout.as_secs()
            ))
        })?
        .map_err(|e| Error::System(format!("failed to run {what}: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let msg = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        return Err(Error::System(format!("{what} failed: {msg}")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// CRIU's own dump/restore log in `dir` (LXC and Docker leave it there),
/// reduced to its error lines.
fn criu_log_errors(dir: &Path, names: &[&str]) -> String {
    for n in names {
        if let Ok(t) = std::fs::read_to_string(dir.join(n)) {
            let errs: Vec<&str> = t.lines().filter(|l| l.contains("Error")).take(4).collect();
            if !errs.is_empty() {
                return format!(" (CRIU: {})", errs.join("; "));
            }
        }
    }
    String::new()
}

/// Whether `dir` holds a finished CRIU dump (inventory + a clean dump.log).
fn docker_dump_complete(dir: &Path) -> bool {
    dir.join("inventory.img").is_file()
        && std::fs::read_to_string(dir.join("dump.log"))
            .map(|t| t.contains("Dumping finished successfully") && !t.contains("Error ("))
            .unwrap_or(false)
}

/// Small, unlabelled blobs in Docker's containerd content store (`ctr -n moby
/// content ls`): the kind a checkpoint leaves behind (its container spec).
/// Empty when `ctr` or the socket is missing.
async fn docker_small_blobs() -> std::collections::HashSet<String> {
    let out = run(
        Command::new("ctr").args(["-n", "moby", "content", "ls"]),
        "ctr content ls",
        Duration::from_secs(30),
    )
    .await
    .unwrap_or_default();
    // columns: DIGEST SIZE AGE LABELS ("-" when none)
    out.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let (d, size, labels) = (f.first()?, f.get(1)?, f.last()?);
            let small = size.strip_suffix("KiB").map_or(!size.ends_with("iB"), |v| {
                v.parse::<f64>().is_ok_and(|v| v < 64.0)
            });
            (d.starts_with("sha256:") && small && *labels == "-").then(|| d.to_string())
        })
        .collect()
}

/// containerd keeps the blobs of a finished checkpoint until its garbage
/// collector runs, and the next checkpoint of the same container (same spec,
/// so the same digest) then fails with "content sha256:...: already exists"
/// after CRIU already dumped and stopped it - the state is lost. Remove the
/// blobs this checkpoint created (Docker deletes its own reference to them
/// right after create) so the next save starts clean. Best effort.
async fn docker_drop_new_blobs(before: &std::collections::HashSet<String>) {
    for d in docker_small_blobs().await.difference(before) {
        let _ = run(
            Command::new("ctr").args(["-n", "moby", "content", "rm", d]),
            "ctr content rm",
            Duration::from_secs(30),
        )
        .await;
    }
}

async fn docker_running(name: &str) -> bool {
    run(
        Command::new("docker").args(["inspect", "-f", "{{.State.Running}}", name]),
        "docker inspect",
        Duration::from_secs(30),
    )
    .await
    .map(|s| s.trim() == "true")
    .unwrap_or(true)
}

/// Pause between two tries of a dump that met a passing state.
const TRANSIENT_DUMP_PAUSE: Duration = Duration::from_millis(1500);
/// Tries at most (the first one included).
const TRANSIENT_DUMP_TRIES: u32 = 5;

/// CRIU refuses a dump while a socket still holds unread data or unsent
/// bytes, or while a task is blocked in kernel I/O; all of these pass by
/// themselves within moments. Returns what the user and the log are told
/// the reason is, or None when the error is not a passing one.
pub(crate) fn transient_dump_reason(msg: &str) -> Option<&'static str> {
    let m = msg.to_lowercase();
    if m.contains("socket has data to read") || m.contains("has data to read") {
        Some("a socket of the container holds unread data")
    } else if m.contains("unsent data") {
        Some("a socket of the container holds unsent data")
    } else if m.contains("timeout reached")
        && m.contains("unseizable non-zombie")
        && m.contains("found, state d,")
    {
        // CRIU cannot seize a task blocked in kernel I/O. A generic
        // timeout or a different ptrace failure must still fail immediately.
        Some("a task of the container is blocked in kernel I/O and cannot be stopped for the dump")
    } else {
        None
    }
}

pub(crate) fn is_transient_dump_error(msg: &str) -> bool {
    transient_dump_reason(msg).is_some()
}

/// Run `attempt` again while it fails with a passing state, as long as the
/// container is still running (a dump that stopped it cannot be repeated) and
/// the whole `budget` is not used up. Each try gets the time that is left.
/// Any other error, or the last transient one, is returned with the tries
/// named, so the caller can tell the user what happened.
pub(crate) async fn retry_transient_dump<T, F, Fut, R, RFut>(
    budget: Duration,
    pause: Duration,
    mut attempt: F,
    mut still_running: R,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
    R: FnMut() -> RFut,
    RFut: std::future::Future<Output = bool>,
{
    let start = Instant::now();
    let mut tries = 0u32;
    loop {
        tries += 1;
        let left = budget.saturating_sub(start.elapsed());
        let r = match tokio::time::timeout(left, attempt()).await {
            Ok(r) => r,
            Err(_) => {
                return Err(Error::System(format!(
                    "the container save did not finish within {} s",
                    budget.as_secs()
                )))
            }
        };
        let e = match r {
            Ok(v) => return Ok(v),
            Err(e) => e,
        };
        let msg = e.to_string();
        let Some(reason) = transient_dump_reason(&msg) else {
            return Err(e);
        };
        let last = tries >= TRANSIENT_DUMP_TRIES || start.elapsed() + pause >= budget;
        let running = still_running().await;
        if last || !running {
            let state = if running {
                "the container was not stopped by the failed save and keeps running"
            } else {
                "the container is no longer running, so the save is not repeated"
            };
            return Err(Error::System(format!(
                "{msg} (the save failed because {reason}; tried {tries} time(s) within {} s and it did not clear; {state})",
                budget.as_secs()
            )));
        }
        tracing::warn!("container dump failed because {reason} (try {tries}); trying again: {msg}");
        tokio::time::sleep(pause).await;
    }
}

/// Is the container still running after a failed dump? (CRIU resumes the processes of a failed dump, so normally yes; a retry is only
/// worth it then. A probe that fails answers no: the save is not repeated on a guess.)
async fn container_still_running(c: &super::Container) -> bool {
    let name = c.name.clone();
    let inspect = ["inspect", "-f", "{{.State.Running}}", name.as_str()].map(String::from);
    let (prog, args): (&str, Vec<String>) = match c.runtime {
        ContainerRuntime::Docker => ("docker", inspect.to_vec()),
        ContainerRuntime::Podman => ("podman", inspect.to_vec()),
        ContainerRuntime::Incus => ("incus", incus_list_args(&name)),
        ContainerRuntime::Lxd => ("lxc", incus_list_args(&name)),
        ContainerRuntime::Lxc => (
            "lxc-info",
            ["-n", name.as_str(), "-sH"].map(String::from).to_vec(),
        ),
    };
    run(
        Command::new(prog).args(&args),
        "state probe",
        Duration::from_secs(20),
    )
    .await
    .map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "running"))
    .unwrap_or(false)
}

fn incus_list_args(name: &str) -> Vec<String> {
    let pattern = format!("^{name}$");
    ["list", pattern.as_str(), "-c", "s", "-f", "csv"]
        .map(String::from)
        .to_vec()
}

impl ContainerManager {
    pub(super) async fn stored(&self, id: &str) -> Result<super::Container> {
        self.containers
            .read()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| Error::ContainerNotFound(id.to_string()))
    }

    /// Whether container `id` can be saved right now and why not.
    pub async fn state_support(&self, id: &str) -> Result<Support> {
        let c = self.stored(id).await?;
        let mut sup = support(&c.runtime).await;
        if sup.supported {
            if let Some(why) = instance_blocker(&c.runtime, &c.name).await {
                sup.supported = false;
                sup.reason = Some(why);
            }
        }
        Ok(sup)
    }

    #[cfg(feature = "lxc")]
    pub(super) fn lxc_name_and_path(&self, c: &super::Container) -> (String, PathBuf) {
        (
            self.lxc_manager.resolve_name(&c.id),
            self.lxc_manager.lxc_path().to_path_buf(),
        )
    }

    #[cfg(not(feature = "lxc"))]
    pub(super) fn lxc_name_and_path(&self, c: &super::Container) -> (String, PathBuf) {
        (c.name.clone(), PathBuf::from("/var/lib/lxc"))
    }

    /// Checkpoint the running container `id` and stop it. `dir` is where
    /// runtimes that keep the state in a directory (LXC, Docker) put it;
    /// Incus/LXD/Podman keep it themselves. On failure the container is left
    /// as it was as far as the runtime allows (CRIU resumes the processes of
    /// a failed dump); the caller decides what to do next.
    ///
    /// A socket with unread data (CRIU: "netlink: The socket has data to
    /// read") is a passing state: the dump is tried again a few times inside
    /// `timeout`, which is the budget of the whole save, not of one try. The
    /// final error names the number of tries.
    pub async fn save_container_state(
        &self,
        id: &str,
        dir: &Path,
        timeout: Duration,
    ) -> Result<ContainerSaveOutcome> {
        let c = self.stored(id).await?;
        let c2 = c.clone();
        retry_transient_dump(
            timeout,
            TRANSIENT_DUMP_PAUSE,
            || self.save_container_state_once(id, dir),
            || async { container_still_running(&c2).await },
        )
        .await
    }

    async fn save_container_state_once(
        &self,
        id: &str,
        dir: &Path,
    ) -> Result<ContainerSaveOutcome> {
        // The per-try time limit is applied by the retry wrapper.
        let timeout = Duration::from_secs(86400);
        let c = self.stored(id).await?;
        let mut sup = support(&c.runtime).await;
        if sup.supported {
            if let Some(why) = instance_blocker(&c.runtime, &c.name).await {
                sup.supported = false;
                sup.reason = Some(why);
            }
        }
        if !sup.supported {
            return Err(Error::Validation(sup.reason.unwrap_or_default()));
        }
        let mechanism = sup.mechanism;
        let size_bytes = match c.runtime {
            ContainerRuntime::Lxc => {
                let (name, lxcpath) = self.lxc_name_and_path(&c);
                prepare_dir(dir).await?;
                keep_apparmor_profile(&lxcpath, &name, dir);
                let (mut cmd, ck_cgroup) = checkpoint_command(&format!("{name}.ck"));
                let _cfg = if ck_cgroup.is_some() {
                    Some(DumpConfigGuard::new(&lxcpath.join(&name).join("config")).await?)
                } else {
                    None
                };
                let r = run(
                    cmd.arg("--lxcpath")
                        .arg(&lxcpath)
                        .arg("-n")
                        .arg(&name)
                        .arg("-D")
                        .arg(dir)
                        .args(["-s", "-v"]),
                    "lxc-checkpoint",
                    timeout,
                )
                .await;
                drop(_cfg);
                drop_checkpoint_cgroup(ck_cgroup);
                // A container that was itself restored by lxc-checkpoint has
                // no cgroup information in LXC's command handler, and
                // lxc-checkpoint cannot dump it again ("Failed getting
                // freezer path"): run the same CRIU dump directly.
                let r = match r {
                    Err(e) if e.to_string().contains("Failed getting freezer path") => {
                        tracing::info!("lxc-checkpoint cannot dump the restored container {name} (freezer path); running criu dump directly");
                        direct_lxc_dump(&lxcpath, &name, dir, timeout).await
                    }
                    other => other,
                };
                if let Err(e) = r {
                    let extra = criu_log_errors(dir, &["dump.log"]);
                    return Err(Error::System(format!("{e}{extra}{}", dump_hint(&extra))));
                }
                Some(dir_size(dir))
            }
            ContainerRuntime::Docker => {
                prepare_dir(dir).await?;
                let blobs_before = docker_small_blobs().await;
                let r = run(
                    Command::new("docker")
                        .args(["checkpoint", "create", "--checkpoint-dir"])
                        .arg(dir)
                        .arg(&c.name)
                        .arg(DOCKER_CHECKPOINT),
                    "docker checkpoint create",
                    timeout,
                )
                .await;
                if let Err(e) = r {
                    // containerd refuses to import a checkpoint whose
                    // byte-identical blob it still holds ("content sha256:...:
                    // already exists", intermittent in the guest-power CI run).
                    // That happens after CRIU finished: the images are in the
                    // checkpoint directory and the container is stopped, which
                    // is all the resume path needs (it copies the directory).
                    if e.to_string().contains("already exists")
                        && docker_dump_complete(&dir.join(DOCKER_CHECKPOINT))
                        && !docker_running(&c.name).await
                    {
                        tracing::warn!(
                            "docker checkpoint create of {} reported a duplicate containerd blob ({e}); the CRIU dump is complete, keeping it",
                            c.name
                        );
                    } else {
                        let extra = criu_log_errors(&dir.join(DOCKER_CHECKPOINT), &["dump.log"]);
                        return Err(Error::System(format!("{e}{extra}")));
                    }
                }
                docker_drop_new_blobs(&blobs_before).await;
                Some(dir_size(dir))
            }
            ContainerRuntime::Incus | ContainerRuntime::Lxd => {
                let cli = if c.runtime == ContainerRuntime::Incus {
                    "incus"
                } else {
                    "lxc"
                };
                // Stateful stop needs this key on the instance.
                let _ = run(
                    Command::new(cli).args(["config", "set", &c.name, "migration.stateful=true"]),
                    "set migration.stateful",
                    Duration::from_secs(30),
                )
                .await;
                run(
                    Command::new(cli).args(["stop", &c.name, "--stateful"]),
                    &format!("{cli} stop --stateful"),
                    timeout,
                )
                .await?;
                None
            }
            ContainerRuntime::Podman => {
                run(
                    Command::new("podman").args(["container", "checkpoint", &c.name]),
                    "podman container checkpoint",
                    timeout,
                )
                .await?;
                None
            }
        };
        if let Some(stored) = self.containers.write().await.get_mut(id) {
            stored.status = ContainerStatus::Stopped;
        }
        Ok(ContainerSaveOutcome {
            size_bytes,
            mechanism,
        })
    }

    /// Restore container `id` from the state saved by
    /// [`Self::save_container_state`]; it continues where it was. The saved
    /// state is not deleted here (see [`Self::discard_container_state`]).
    pub async fn resume_container_state(
        &self,
        id: &str,
        dir: &Path,
        timeout: Duration,
    ) -> Result<()> {
        let c = self.stored(id).await?;
        match c.runtime {
            ContainerRuntime::Lxc => {
                let (name, lxcpath) = self.lxc_name_and_path(&c);
                // LXC 6.0 hands CRIU the literal profile name "generated" and
                // the restore dies in the kernel ("can't write lsm profile").
                let fix = name_generated_apparmor_profile(&lxcpath, &name, dir).await;
                tracing::info!(
                    "lxc restore of {name}: AppArmor profile named explicitly: {}",
                    fix.is_some()
                );
                // The dump that saved this container stopped it, and LXC's monitor
                // removes the container's cgroups a moment later; the fresh cgroup the
                // restore runs from is made at the same path.
                for _ in 0..50 {
                    if lxc_cgroup_gone(&name) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                let (mut cmd, ck_cgroup) = checkpoint_command(&name);
                // Relative mode: the restore reads its config from a copy
                // that carries the key (no edit of the container's own file).
                let rcfile = lxcpath.join(&name).join("restore.rcfile");
                if ck_cgroup.is_some() {
                    let text = std::fs::read_to_string(lxcpath.join(&name).join("config"))
                        .unwrap_or_default();
                    std::fs::write(&rcfile, with_relative_key(&text))
                        .map_err(|e| Error::System(format!("{}: {e}", rcfile.display())))?;
                    cmd.arg("--rcfile").arg(&rcfile);
                }
                let r = run_detached(
                    cmd.arg("--lxcpath")
                        .arg(&lxcpath)
                        .arg("-n")
                        .arg(&name)
                        .arg("-D")
                        .arg(dir)
                        .args(["-r", "-v"]),
                    "lxc-checkpoint --restore",
                    timeout,
                    Some((
                        dir.join("restore.log"),
                        "Killing processes because of failure",
                    )),
                )
                .await;
                if let Some((cfg, original)) = fix {
                    let _ = tokio::fs::write(cfg, original).await;
                }
                // The restored container lives in `ck_cgroup`, as after a start: it stays.
                drop(ck_cgroup);
                if let Err(e) = r {
                    let extra = criu_log_errors(dir, &["restore.log"]);
                    return Err(Error::System(format!("{e}{extra}")));
                }
                // lxc-checkpoint returns while the restored container's monitor is still
                // coming up; until it answers (init pid) lxc-attach and lxc-stop fail.
                let up = wait_lxc_init_pid(&lxcpath, &name).await;
                let _ = std::fs::remove_file(&rcfile);
                up?;
            }
            ContainerRuntime::Docker => {
                // `docker start --checkpoint-dir` is refused by current
                // daemons ("custom checkpointdir is not supported"): the
                // checkpoint is put where the daemon looks for it first.
                install_docker_checkpoint(&c.name, dir).await?;
                let r = run(
                    Command::new("docker")
                        .args(["start", "--checkpoint", DOCKER_CHECKPOINT])
                        .arg(&c.name),
                    "docker start --checkpoint",
                    timeout,
                )
                .await;
                if let Err(e) = r {
                    let extra = criu_log_errors(&dir.join(DOCKER_CHECKPOINT), &["restore.log"]);
                    return Err(Error::System(format!("{e}{extra}")));
                }
            }
            ContainerRuntime::Incus | ContainerRuntime::Lxd => {
                let cli = if c.runtime == ContainerRuntime::Incus {
                    "incus"
                } else {
                    "lxc"
                };
                run(
                    Command::new(cli).args(["start", &c.name]),
                    &format!("{cli} start (restore)"),
                    timeout,
                )
                .await?;
            }
            ContainerRuntime::Podman => {
                if let Ok(img) = run(
                    Command::new("podman").args(["inspect", "--format", "{{.Image}}", &c.name]),
                    "podman inspect",
                    Duration::from_secs(30),
                )
                .await
                {
                    ensure_podman_apparmor_profile(img.trim()).await;
                }
                run(
                    Command::new("podman").args(["container", "restore", &c.name]),
                    "podman container restore",
                    timeout,
                )
                .await?;
            }
        }
        if let Err(e) = self.name_host_veths(id).await {
            tracing::warn!("container {id}: host-side interfaces not renamed: {e}");
        }
        if let Some(stored) = self.containers.write().await.get_mut(id) {
            stored.status = ContainerStatus::Running;
        }
        Ok(())
    }

    /// Throw away runtime-side saved state of `id` (Docker's checkpoint
    /// entry); the state directory itself is the caller's to delete.
    pub async fn discard_container_state(&self, id: &str, _dir: &Path) {
        if let Ok(c) = self.stored(id).await {
            if c.runtime == ContainerRuntime::Docker {
                let _ = Command::new("docker")
                    .args(["checkpoint", "rm"])
                    .arg(&c.name)
                    .arg(DOCKER_CHECKPOINT)
                    .output()
                    .await;
            }
        }
    }
}

/// What to do about a CRIU dump failure that has a known cause on the node.
fn dump_hint(criu_errors: &str) -> &'static str {
    if criu_errors.contains("Unsupported link") {
        " (CRIU cannot dump the container's network namespace because the kernel created fallback \
         tunnel devices in it, e.g. erspan0 when ip_gre is loaded: set the sysctl \
         net.core.fb_tunnels_only_for_init_net=1 and restart the container)"
    } else {
        ""
    }
}

/// `criu dump` of LXC container `name` with the arguments `lxc-checkpoint`
/// uses, stopping it (the dump kills the tasks). For containers whose LXC
/// command handler cannot say where their cgroup is (restored ones).
async fn direct_lxc_dump(
    lxcpath: &Path,
    name: &str,
    dir: &Path,
    timeout: Duration,
) -> Result<String> {
    let pid = run(
        Command::new("lxc-info")
            .arg("-P")
            .arg(lxcpath)
            .args(["-n", name, "-p", "-H"]),
        "lxc-info",
        Duration::from_secs(30),
    )
    .await?
    .trim()
    .to_string();
    if pid.parse::<u32>().is_err() {
        return Err(Error::System(format!(
            "container {name} has no init pid ({pid})"
        )));
    }
    // The payload cgroup: the `lxc.payload.*` component of init's cgroup.
    let cg = std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .map_err(|e| Error::System(format!("cannot read the cgroup of {pid}: {e}")))?;
    let rel = cg
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .and_then(|p| {
            let mut out = String::new();
            for comp in p.split('/').filter(|c| !c.is_empty()) {
                out.push('/');
                out.push_str(comp);
                if comp.starts_with("lxc.payload.") {
                    return Some(out);
                }
            }
            None
        })
        .ok_or_else(|| Error::System(format!("no lxc.payload cgroup for {name} in {cg}")))?;
    let controllers = std::fs::read_to_string("/sys/fs/cgroup/cgroup.controllers")
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(",");
    let rel_trim = rel.trim_start_matches('/');
    let criu = std::env::var("HORCRUX_CRIU_BIN").unwrap_or_else(|_| "criu".into());
    let mut cmd = Command::new(criu);
    cmd.args([
        "dump",
        "--tcp-established",
        "--file-locks",
        "--link-remap",
        "--manage-cgroups=full",
        "--ext-mount-map",
        "auto",
        "--enable-external-sharing",
        "--enable-external-masters",
        "--enable-fs",
        "hugetlbfs",
        "--enable-fs",
        "tracefs",
        "-v4",
    ])
    .arg("-D")
    .arg(dir)
    .arg("-o")
    .arg(dir.join("dump.log"))
    .arg("--cgroup-root")
    .arg(format!("{controllers}:{rel_trim}"))
    .args([
        "--ext-mount-map",
        "/sys/fs/fuse/connections:sys/fs/fuse/connections",
        "-t",
        &pid,
        "--skip-in-flight",
    ])
    .arg("--freeze-cgroup")
    .arg(format!("/sys/fs/cgroup/{rel_trim}"))
    .arg("--force-irmap");
    let out = run(&mut cmd, "criu dump", timeout).await?;
    // The dump killed the tasks; let LXC notice (and clean its cgroup up).
    for _ in 0..30 {
        let st = Command::new("lxc-info")
            .arg("-P")
            .arg(lxcpath)
            .args(["-n", name, "-s", "-H"])
            .output()
            .await
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        if st == "STOPPED" {
            return Ok(out);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let _ = Command::new("lxc-stop")
        .arg("-P")
        .arg(lxcpath)
        .args(["-n", name, "-k"])
        .output()
        .await;
    Ok(out)
}

/// Where a checkpoint keeps the AppArmor profile LXC generated for the
/// container (LXC deletes its own copy when the container stops, and the
/// kernel forgets it at reboot).
const APPARMOR_COPY: &str = "hx-apparmor-profile";

/// Before an LXC dump: keep the container's generated AppArmor profile next
/// to the checkpoint (see [`APPARMOR_COPY`]).
fn keep_apparmor_profile(lxcpath: &Path, name: &str, dir: &Path) {
    let lp = lxcpath.to_string_lossy().to_string();
    let own = lxcpath
        .join(name)
        .join("apparmor")
        .join(format!("lxc-{name}_<{}>", lp.replace('/', "-")));
    // LXC's file is gone once the container was restored (and not started
    // by LXC itself): then the copy kept in the container directory.
    let kept = lxcpath.join(name).join(APPARMOR_COPY);
    if let Some(f) = [own, kept].into_iter().find(|f| f.exists()) {
        let _ = std::fs::copy(&f, dir.join(APPARMOR_COPY));
    }
}

/// For a container whose config says `lxc.apparmor.profile = generated`:
/// load the profile kept with the checkpoint (or LXC's own copy) and name it
/// explicitly in the config for the restore; LXC 6.0 hands CRIU the literal
/// "generated" otherwise. Returns the config path and its original text, to
/// put back afterwards.
async fn name_generated_apparmor_profile(
    lxcpath: &Path,
    name: &str,
    dir: &Path,
) -> Option<(PathBuf, String)> {
    let cfg = lxcpath.join(name).join("config");
    let text = tokio::fs::read_to_string(&cfg).await.ok()?;
    if !text
        .lines()
        .any(|l| l.trim() == "lxc.apparmor.profile = generated")
    {
        return None;
    }
    let lp = lxcpath.to_string_lossy().to_string();
    let own = lxcpath
        .join(name)
        .join("apparmor")
        .join(format!("lxc-{name}_<{}>", lp.replace('/', "-")));
    let file = [dir.join(APPARMOR_COPY), own]
        .into_iter()
        .find(|f| f.exists())?;
    let body = tokio::fs::read_to_string(&file).await.ok()?;
    // Keep it with the container for its next checkpoint.
    let _ = tokio::fs::write(lxcpath.join(name).join(APPARMOR_COPY), &body).await;
    // `profile "lxc-NAME_</var/lib/lxc>" flags=(...) {`
    let profile = body
        .lines()
        .find_map(|l| l.trim().strip_prefix("profile \""))
        .and_then(|r| r.split('"').next())
        .map(str::to_string)?;
    let apparmor_parser = [
        "apparmor_parser",
        "/usr/sbin/apparmor_parser",
        "/sbin/apparmor_parser",
    ];
    let mut loaded = false;
    for bin in apparmor_parser {
        if let Ok(o) = Command::new(bin)
            .args(["-r", "-W"])
            .arg(&file)
            .output()
            .await
        {
            loaded = o.status.success();
            break;
        }
    }
    if !loaded {
        return None;
    }
    let edited: String = text
        .lines()
        .map(|l| {
            if l.trim() == "lxc.apparmor.profile = generated" {
                format!("lxc.apparmor.profile = {profile}")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    tokio::fs::write(&cfg, edited).await.ok()?;
    Some((cfg, text))
}

/// Podman installs its default AppArmor profile (`containers-default-<ver>`)
/// when a container is *started*, never when one is restored, and the kernel
/// forgets it at every reboot: a restore after a reboot, or on a node that
/// never ran a container, dies in the kernel ("can't write lsm profile").
/// Running a throw-away container from `image` loads it (the profile is
/// installed while the spec is generated, before the command even executes,
/// so it does not matter that the entrypoint may not exist in the image).
pub(super) async fn ensure_podman_apparmor_profile(image: &str) {
    // a name of its own for every call: two calls at once shared "hx-aa-probe-<pid>", and the cleanup below
    // then removed the other call's probe. Only the container made here is ever removed.
    let Ok(tok) = horcrux_private_tmp::token() else {
        return;
    };
    let probe = format!("hx-aa-probe-{}", tok.replace('.', "-"));
    let _ = tokio::time::timeout(
        Duration::from_secs(60),
        Command::new("podman")
            .args([
                "run",
                "--rm",
                "--pull=never",
                "--network=none",
                "--name",
                &probe,
                "--entrypoint",
                "/bin/true",
                image,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status(),
    )
    .await;
    let _ = Command::new("podman")
        .args(["rm", "-f", &probe])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

/// Copy the checkpoint `dir`/horcrux-save into the daemon's own checkpoint
/// store of container `name`, replacing an older one.
async fn install_docker_checkpoint(name: &str, dir: &Path) -> Result<()> {
    let root = run(
        Command::new("docker").args(["info", "--format", "{{.DockerRootDir}}"]),
        "docker info",
        Duration::from_secs(30),
    )
    .await?;
    let id = run(
        Command::new("docker").args(["inspect", "--format", "{{.Id}}", name]),
        "docker inspect",
        Duration::from_secs(30),
    )
    .await?;
    let dest = PathBuf::from(root.trim())
        .join("containers")
        .join(id.trim())
        .join("checkpoints");
    let target = dest.join(DOCKER_CHECKPOINT);
    let _ = tokio::fs::remove_dir_all(&target).await;
    tokio::fs::create_dir_all(&dest)
        .await
        .map_err(|e| Error::System(format!("cannot create {}: {e}", dest.display())))?;
    run(
        Command::new("cp")
            .arg("-a")
            .arg(dir.join(DOCKER_CHECKPOINT))
            .arg(&target),
        "copy the checkpoint into Docker's store",
        Duration::from_secs(300),
    )
    .await?;
    // `docker start --checkpoint` uploads the checkpoint as a content blob
    // into containerd, and fails with "commit failed: content sha256:...
    // already exists" when a byte-identical checkpoint was uploaded before
    // and its blob has not been garbage-collected yet (intermittent in the
    // guest-power CI run). A unique marker file makes every upload's digest
    // different; CRIU ignores files it does not know.
    write_resume_marker(&target)?;
    Ok(())
}

/// A marker file of its own name in `target` (made new: no link followed, 0600, never a name that exists).
fn write_resume_marker(target: &Path) -> Result<PathBuf> {
    let (mut f, marker) = horcrux_private_tmp::create_file_in(target, ".horcrux-resume", "")
        .map_err(|e| {
            Error::System(format!(
                "cannot write a resume marker in {}: {e}",
                target.display()
            ))
        })?;
    std::io::Write::write_all(&mut f, b"horcrux resume marker\n")
        .map_err(|e| Error::System(format!("cannot write {}: {e}", marker.display())))?;
    Ok(marker)
}

async fn prepare_dir(dir: &Path) -> Result<()> {
    // CRIU needs a clean, empty directory of its own.
    let _ = tokio::fs::remove_dir_all(dir).await;
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| Error::System(format!("cannot create {}: {e}", dir.display())))
}

#[cfg(test)]
mod tests {
    #[test]
    fn dump_seize_timeout_requires_a_blocked_task() {
        let msg = "Timeout reached. Try to interrupt: 0; Unseizable non-zombie 3292 found, state D, err -1/4";
        assert!(is_transient_dump_error(msg));
        assert!(!is_transient_dump_error(&msg.replace("state D", "state R")));
        assert!(!is_transient_dump_error("Timeout reached"));
    }

    #[tokio::test]
    async fn dump_is_tried_again_while_a_socket_has_unread_data() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let n = AtomicU32::new(0);
        let r = retry_transient_dump(
            Duration::from_secs(30),
            Duration::from_millis(1),
            || async {
                if n.fetch_add(1, Ordering::SeqCst) < 2 {
                    Err(Error::System(
                        "incus stop --stateful failed: (00.29) Error (criu/sk-netlink.c:77): netlink: The socket has data to read".into(),
                    ))
                } else {
                    Ok(7)
                }
            },
            || async { true },
        )
        .await;
        assert_eq!(r.unwrap(), 7);
        assert_eq!(n.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn dump_gives_up_clearly_and_never_retries_other_errors_or_a_stopped_guest() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let n = AtomicU32::new(0);
        let r: Result<()> = retry_transient_dump(
            Duration::from_secs(30),
            Duration::from_millis(1),
            || async {
                n.fetch_add(1, Ordering::SeqCst);
                Err(Error::System("netlink: The socket has data to read".into()))
            },
            || async { true },
        )
        .await;
        let e = r.unwrap_err().to_string();
        assert_eq!(n.load(Ordering::SeqCst), TRANSIENT_DUMP_TRIES);
        assert!(e.contains("tried 5 time(s)"), "{e}");
        assert!(e.contains("holds unread data"), "{e}");
        assert!(e.contains("keeps running"), "{e}");
        let n = AtomicU32::new(0);
        let r: Result<()> = retry_transient_dump(
            Duration::from_secs(30),
            Duration::from_millis(1),
            || async {
                n.fetch_add(1, Ordering::SeqCst);
                Err(Error::System(
                    "Can't open file root: Permission denied".into(),
                ))
            },
            || async { true },
        )
        .await;
        assert!(r.is_err());
        assert_eq!(n.load(Ordering::SeqCst), 1);
        let n = AtomicU32::new(0);
        let r: Result<()> = retry_transient_dump(
            Duration::from_secs(30),
            Duration::from_millis(1),
            || async {
                n.fetch_add(1, Ordering::SeqCst);
                Err(Error::System("The socket has data to read".into()))
            },
            || async { false },
        )
        .await;
        let e = r.unwrap_err().to_string();
        assert!(e.contains("no longer running"), "{e}");
        assert!(!e.contains("keeps running"), "{e}");
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dump_reasons_are_named() {
        assert_eq!(
            transient_dump_reason(
                "Error (criu/sk-netlink.c:77): netlink: The socket has data to read"
            ),
            Some("a socket of the container holds unread data")
        );
        assert!(transient_dump_reason("Unseizable non-zombie 1 found, state R").is_none());
        assert!(transient_dump_reason(
            "Timeout reached. Try to interrupt: 0; Unseizable non-zombie 3292 found, state D, err -1/4"
        )
        .unwrap()
        .contains("blocked in kernel I/O"));
    }

    #[tokio::test]
    async fn dump_retries_stay_inside_the_budget() {
        let t = Instant::now();
        let r: Result<()> = retry_transient_dump(
            Duration::from_millis(300),
            Duration::from_millis(100),
            || async { Err(Error::System("The socket has data to read".into())) },
            || async { true },
        )
        .await;
        assert!(r.is_err());
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn sixteen_threads_make_sixteen_different_resume_markers() {
        let d = tempfile::tempdir().unwrap();
        let hs: Vec<_> = (0..16)
            .map(|_| {
                let t = d.path().to_path_buf();
                std::thread::spawn(move || {
                    (0..50)
                        .map(|_| write_resume_marker(&t).unwrap())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let all: std::collections::HashSet<_> =
            hs.into_iter().flat_map(|h| h.join().unwrap()).collect();
        assert_eq!(all.len(), 16 * 50);
        assert!(all.iter().all(|p| p
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".horcrux-resume.")));
    }

    #[tokio::test]
    async fn sixteen_detached_runs_at_once_keep_their_own_output_and_leave_nothing() {
        let d = tempfile::tempdir().unwrap();
        let scratch = d.path().join("scratch");
        let mut hs = Vec::new();
        for n in 0..16 {
            let s = scratch.clone();
            hs.push(tokio::spawn(async move {
                let mut c = Command::new("sh");
                c.args([
                    "-c",
                    &format!("echo out-{n}; echo err-{n} >&2; sleep 0.2; echo out-{n}"),
                ]);
                run_detached_in(&s, &mut c, "test", Duration::from_secs(20), None).await
            }));
        }
        for (n, h) in hs.into_iter().enumerate() {
            assert_eq!(h.await.unwrap().unwrap(), format!("out-{n}\nout-{n}\n"));
        }
        assert_eq!(
            std::fs::read_dir(&scratch).unwrap().count(),
            0,
            "files left behind"
        );
    }

    #[tokio::test]
    async fn a_planted_link_or_open_scratch_folder_is_refused_and_nothing_is_written_through_it() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let victim = d.path().join("victim");
        std::fs::create_dir(&victim).unwrap();
        std::fs::write(victim.join("precious"), "keep").unwrap();
        // somebody made the scratch folder a link to a folder of theirs/ours
        let link = d.path().join("scratch-link");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        let mut c = Command::new("true");
        assert!(
            run_detached_in(&link, &mut c, "test", Duration::from_secs(5), None)
                .await
                .is_err()
        );
        // somebody else's open folder
        let open = d.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let mut c = Command::new("true");
        assert!(
            run_detached_in(&open, &mut c, "test", Duration::from_secs(5), None)
                .await
                .is_err()
        );
        // a link planted at a name inside a good folder is never followed (create_new)
        let good = d.path().join("good");
        horcrux_private_tmp::ensure_private_dir(&good).unwrap();
        std::os::unix::fs::symlink(
            victim.join("precious"),
            good.join("hx-run.0.0000000000000000.out"),
        )
        .unwrap();
        let mut c = Command::new("sh");
        c.args(["-c", "echo hi"]);
        assert_eq!(
            run_detached_in(&good, &mut c, "test", Duration::from_secs(5), None)
                .await
                .unwrap(),
            "hi\n"
        );
        assert_eq!(
            std::fs::read_to_string(victim.join("precious")).unwrap(),
            "keep"
        );
    }

    use super::*;

    #[test]
    fn checkpoint_cgroup_plan_per_host_shape() {
        use CheckpointCgroup::*;
        let d = tempfile::tempdir().unwrap();
        let w = |p: &str, t: &str| {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        };
        let plan = |pid1: &str, mode: Option<&str>| checkpoint_cgroup_plan(d.path(), pid1, mode);
        w("cgroup.controllers", "cpu memory pids\n");
        // systemd host: PID 1 in /init.scope, base = the real root (no cgroup.type).
        w("cgroup.subtree_control", "cpu memory pids\n");
        w("cgroup.procs", "");
        assert_eq!(plan("0::/init.scope\n", None), Default);
        // OpenRC host: the cgroups service moved PID 1 and every root process into
        // /openrc. That cgroup holds processes, so LXC cannot make cgroups below it
        // and runs from its own (the start does the same): the restore must too.
        w("openrc/cgroup.type", "domain\n");
        w("openrc/cgroup.subtree_control", "\n");
        w("openrc/cgroup.procs", "1\n412\n");
        assert_eq!(plan("0::/openrc\n", None), Relative);
        assert!(cgroup_escape_blocker(d.path(), "0::/openrc\n").is_none());
        // ... unless the operator forbade it: the verdict names the real reason. An
        // empty /openrc takes CRIU as it is.
        assert_eq!(plan("0::/openrc\n", Some("0")), Default);
        w("openrc/cgroup.procs", "");
        assert_eq!(plan("0::/openrc\n", None), Default);
        // A node nested in Docker (private cgroup namespace): the base is the
        // namespace root, a child cgroup with controllers enabled for its children.
        w("cgroup.type", "domain\n");
        assert_eq!(plan("0::/init.scope\n", None), Relative);
        let Blocked(why) = plan("0::/init.scope\n", Some("0")) else {
            panic!("expected a blocker");
        };
        assert!(
            why.contains("base cgroup /") && why.contains("HORCRUX_LXC_SPAWN_CGROUP"),
            "{why}"
        );
        // Docker, host cgroup namespace: base = the container's scope.
        w("system.slice/docker-x.scope/cgroup.type", "domain\n");
        w(
            "system.slice/docker-x.scope/cgroup.subtree_control",
            "memory\n",
        );
        assert_eq!(
            plan("0::/system.slice/docker-x.scope/init.scope\n", None),
            Relative
        );
        // A child cgroup without controllers for its children (and no processes) can take CRIU.
        w("system.slice/docker-x.scope/cgroup.subtree_control", "\n");
        assert_eq!(plan("0::/system.slice/docker-x.scope\n", None), Default);
        // cgroup v1 only (no 0:: line): nothing to say.
        assert_eq!(plan("4:memory:/\n", None), Default);
        // No unified mount to make a cgroup in: the blocker names that.
        std::fs::remove_file(d.path().join("cgroup.controllers")).unwrap();
        let Blocked(why) = plan("0::/init.scope\n", None) else {
            panic!("expected a blocker");
        };
        assert!(why.contains("no unified cgroup mount"), "{why}");
    }

    #[test]
    fn relative_key_is_added_once_and_replaces_other_values() {
        let c = "lxc.uts.name = a\nlxc.cgroup.relative = 0\nlxc.tty.max = 0\n";
        let t = with_relative_key(c);
        assert_eq!(t.matches("lxc.cgroup.relative").count(), 1);
        assert!(t.ends_with("lxc.cgroup.relative = 1\n") && t.contains("lxc.tty.max = 0"));
        assert_eq!(with_relative_key(&t), t);
    }

    #[tokio::test]
    async fn dump_config_edit_is_undone() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("config");
        std::fs::write(&f, "lxc.uts.name = a\n").unwrap();
        {
            let _g = DumpConfigGuard::new(&f).await.unwrap();
            assert!(std::fs::read_to_string(&f)
                .unwrap()
                .contains("relative = 1"));
        }
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "lxc.uts.name = a\n");
    }

    #[test]
    fn dir_size_sums_nested_files() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("a")).unwrap();
        std::fs::write(d.path().join("a/x"), vec![0u8; 100]).unwrap();
        std::fs::write(d.path().join("y"), vec![0u8; 50]).unwrap();
        assert_eq!(dir_size(d.path()), 150);
        assert_eq!(dir_size(&d.path().join("none")), 0);
    }

    #[test]
    fn criu_errors_are_pulled_from_the_log() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("dump.log"),
            "(00.1) ok\n(00.2) Error (criu/sk-unix.c:1): bad socket\n(00.3) fine\n",
        )
        .unwrap();
        let s = criu_log_errors(d.path(), &["dump.log"]);
        assert!(s.contains("bad socket"), "{s}");
        assert_eq!(criu_log_errors(d.path(), &["restore.log"]), "");
    }

    #[tokio::test]
    async fn missing_criu_is_reported_with_a_reason() {
        // Serialized with the cache: a bogus binary name.
        std::env::set_var("HORCRUX_CRIU_BIN", "/nonexistent/criu-for-test");
        forget_criu_probe();
        let s = criu_status().await;
        assert!(!s.available);
        assert!(s.error.unwrap().contains("not installed"));
        let sup = support(&ContainerRuntime::Incus).await;
        assert!(!sup.supported);
        assert!(sup.reason.is_some());
        std::env::remove_var("HORCRUX_CRIU_BIN");
        forget_criu_probe();
    }
}

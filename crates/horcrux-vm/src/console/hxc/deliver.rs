//! Delivering the guest tools into a VM.
//!
//! Horcrux attaches the guest tools CD (`[console] guest_tools_iso`,
//! label `HXTOOLS`) to every console VM run. The node installs the tools
//! through the QEMU guest agent, always as a managed, removable package:
//!
//! * Windows: the MSI from the CD (Windows Installer);
//! * Linux: the distribution's package from the CD
//!   (`linux/<arch>/horcrux-guest-tools.{deb,rpm,apk}`, installed with the
//!   guest's own package manager so its dependencies resolve) or, on Gentoo,
//!   `app-emulation/horcrux-guest-tools` from the Horcrux overlay; then the
//!   service is enabled and started with whichever init runs (systemd or
//!   OpenRC).
//!
//! Two triggers: automatically when a viewer opens, no tools answer and the
//! agent runs (`guest_tools_auto_install`, one attempt per VM per
//! `guest_tools_auto_install_retry_secs`
//! so a guest without the agent or with a failing install is not hammered
//! on every viewer), and on request (`POST /api/vms/:id/console/guest-tools/install`).
use crate::vm::devices::qga_exec;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// PowerShell run by the guest agent (as SYSTEM) in a Windows guest. The
/// MSI path goes to msiexec unquoted (`E:\\windows\\horcrux-guest-tools-*.msi`
/// has no spaces): quotes embedded in the script did not survive the
/// guest agent's command line and msiexec answered 1619 (package not found).
pub const WINDOWS_INSTALL: &str = "$ErrorActionPreference='Stop'; \
$v=Get-Volume -FileSystemLabel HXTOOLS | Select-Object -First 1; \
if(-not $v -or -not $v.DriveLetter){throw 'the Horcrux guest tools CD (HXTOOLS) is not attached'}; \
$m=Get-ChildItem ($v.DriveLetter + ':\\\\windows\\\\horcrux-guest-tools-*-x64.msi') | Sort-Object Name | Select-Object -Last 1; \
$p=Start-Process msiexec.exe -ArgumentList @('/i',$m.FullName,'/qn','/norestart') -Wait -PassThru; \
if($p.ExitCode -eq 0 -or $p.ExitCode -eq 3010){try{$a=$env:ProgramFiles+'\\Horcrux\\Guest Tools\\horcrux-guest-agent.exe'; if(Test-Path $a){& $a --hibernate-setup | Out-Null}}catch{}}; \
exit $p.ExitCode";

/// POSIX sh run by the guest agent (as root) in a Linux guest. Exit codes:
/// 0 installed and started, 3 no tools CD, 4 no package for this
/// distribution, 5 mount failed, 6 the service did not start, other = the
/// package manager's own failure.
pub const LINUX_INSTALL: &str = r#"set -u
arch=$(uname -m)
dev=""
for d in /dev/disk/by-label/HXTOOLS /dev/sr* /dev/cdrom*; do
  [ -b "$d" ] || continue
  if [ "$d" = /dev/disk/by-label/HXTOOLS ] || blkid "$d" 2>/dev/null | grep -q 'LABEL="HXTOOLS"'; then dev=$d; break; fi
done
[ -n "$dev" ] || { echo "the Horcrux guest tools CD (HXTOOLS) is not attached" >&2; exit 3; }
mnt=$(mktemp -d)
mount -o ro "$dev" "$mnt" || exit 5
trap 'umount "$mnt" 2>/dev/null; rmdir "$mnt" 2>/dev/null' EXIT
pkg="$mnt/linux/$arch/horcrux-guest-tools"
rc=0
if command -v emerge >/dev/null 2>&1; then
  emerge --quiet --noreplace app-emulation/horcrux-guest-tools; rc=$?
elif command -v apk >/dev/null 2>&1 && [ -f "$pkg.apk" ]; then
  apk add --allow-untrusted "$pkg.apk"; rc=$?
elif command -v apt-get >/dev/null 2>&1 && [ -f "$pkg.deb" ]; then
  cp "$pkg.deb" /tmp/horcrux-guest-tools.deb
  DEBIAN_FRONTEND=noninteractive apt-get install -y /tmp/horcrux-guest-tools.deb; rc=$?
  rm -f /tmp/horcrux-guest-tools.deb
elif command -v dpkg >/dev/null 2>&1 && [ -f "$pkg.deb" ]; then
  dpkg -i "$pkg.deb"; rc=$?
elif command -v dnf >/dev/null 2>&1 && [ -f "$pkg.rpm" ]; then
  dnf install -y "$pkg.rpm"; rc=$?
elif command -v zypper >/dev/null 2>&1 && [ -f "$pkg.rpm" ]; then
  zypper --non-interactive install --allow-unsigned-rpm "$pkg.rpm"; rc=$?
elif command -v rpm >/dev/null 2>&1 && [ -f "$pkg.rpm" ]; then
  rpm -U --replacepkgs "$pkg.rpm"; rc=$?
else
  echo "no Horcrux guest tools package for this distribution ($arch); the CD's linux/ directory has the static agent and service files" >&2
  exit 4
fi
[ $rc -eq 0 ] || exit $rc
if [ -d /run/systemd/system ]; then
  systemctl daemon-reload
  systemctl enable horcrux-guest-agent.service || echo "systemctl enable failed; the agent runs until the next boot" >&2
  systemctl restart horcrux-guest-agent.service || exit 6
elif command -v rc-service >/dev/null 2>&1; then
  rc-update add horcrux-guest-agent default >/dev/null; rc-service horcrux-guest-agent restart || exit 6
fi
# Hibernation (passthrough VMs hibernate themselves at host shutdown): never fails the install.
ag=$(command -v horcrux-guest-agent 2>/dev/null || echo /usr/bin/horcrux-guest-agent)
if [ -x "$ag" ]; then "$ag" --hibernate-setup || echo "hibernation setup: see the line above; run horcrux-guest-agent --hibernate-status in the guest" >&2; fi
echo installed
"#;

/// Result of one install, for the API and the session's `ctl` channel.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct InstallReport {
    /// `guest-get-osinfo` id (mswindows, debian, alpine, ...).
    pub os: String,
    pub ok: bool,
    pub exit_code: Option<i64>,
    pub message: String,
    /// Tail of the installer's output.
    pub output: String,
}

/// The latest install per VM (automatic or requested), for
/// `GET /api/vms/:id/console/guest-tools`.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct InstallState {
    /// `waiting`, `installing`, `stopped`, `installed` or `failed`.
    pub state: String,
    /// `auto` (a viewer opened) or the user who asked.
    pub by: String,
    pub started: chrono::DateTime<chrono::Utc>,
    pub finished: Option<chrono::DateTime<chrono::Utc>>,
    pub report: Option<InstallReport>,
    pub error: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

pub fn summary(
    state: Option<&InstallState>,
    live: Option<&str>,
    running: bool,
    blocked: Option<&str>,
) -> String {
    if !running {
        return "Waiting for the guest to start".into();
    }
    if let Some(version) = live {
        return format!("Guest tools installed · {version}");
    }
    match state {
        Some(s) if s.state == "installed" => match &s.version {
            Some(version) => format!("Guest tools installed · {version}"),
            None => "Guest tools installed · waiting for the version from the guest".into(),
        },
        Some(s) if s.state == "installing" => {
            format!("Installing the Horcrux guest tools ({})...", s.by)
        }
        Some(s) if s.state == "failed" => format!(
            "Guest tools install failed: {}",
            s.error.as_deref().unwrap_or_default()
        ),
        Some(_) => "Waiting for the guest · retrying automatically".into(),
        None => blocked.unwrap_or("Guest tools are not connected").into(),
    }
}

static STATES: Mutex<Option<HashMap<String, InstallState>>> = Mutex::new(None);

/// The latest install, including a request restored from disk.
pub fn last_install(vm: &str) -> Option<InstallState> {
    STATES
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|m| m.get(vm).cloned()))
}

/// Keep the version from the authenticated console handshake after disconnect.
pub fn remember_version(vm: &str, qga: &Path, version: String) {
    let mut states = STATES.lock().unwrap();
    let Some(st) = states.as_mut().and_then(|m| m.get_mut(vm)) else {
        return;
    };
    if st.version.as_ref() == Some(&version) {
        return;
    }
    st.version = Some(version);
    if st.state == "installed" {
        if let Err(e) = save(qga, st) {
            tracing::warn!("{e}");
        }
    }
}

fn set_state(vm: &str, mut st: InstallState) {
    if let Ok(mut g) = STATES.lock() {
        let map = g.get_or_insert_with(HashMap::new);
        if let Some(prev) = map.get(vm).filter(|p| p.started == st.started) {
            st.version.clone_from(&prev.version);
        }
        map.insert(vm.to_string(), st);
    }
}

/// An install recorded as `installing` by [`begin_install`]; finish it
/// with [`run_install`].
#[derive(Debug)]
pub struct InstallTicket {
    vm: String,
    started: chrono::DateTime<chrono::Utc>,
}

/// Record an install of this VM as `installing` (`by` = `auto` or the
/// requesting user), checked and set under one lock, so two triggers can't
/// both start one and a caller that answers right after this call (the
/// install API's 202) already shows the record. Refused while another
/// install of the same VM runs.
pub fn begin_install(vm: &str, by: &str) -> Result<InstallTicket, String> {
    let mut g = STATES
        .lock()
        .map_err(|_| "the guest tools install record is unavailable".to_string())?;
    let map = g.get_or_insert_with(HashMap::new);
    if map
        .get(vm)
        .map(|s| s.finished.is_none() || by == "auto")
        .unwrap_or(false)
    {
        return Err("an install of the guest tools is already running in this VM".into());
    }
    let started = chrono::Utc::now();
    map.insert(
        vm.to_string(),
        InstallState {
            state: "installing".into(),
            by: by.into(),
            started,
            finished: None,
            report: None,
            error: None,
            version: None,
        },
    );
    Ok(InstallTicket {
        vm: vm.to_string(),
        started,
    })
}

/// Run an install and record it (`by` = `auto` or the requesting user).
/// Refused while another install of the same VM runs.
pub async fn install_recorded(
    vm: &str,
    qga: &Path,
    by: &str,
    timeout_secs: u64,
) -> Result<InstallReport, String> {
    run_install(begin_install(vm, by)?, qga, timeout_secs).await
}

fn journal(qga: &Path) -> PathBuf {
    crate::vm::sidecar::api_file(qga, "install.json")
        .unwrap_or_else(|| qga.with_extension("install.json"))
}

fn save(qga: &Path, state: &InstallState) -> Result<(), String> {
    let path = journal(qga);
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))
        .map_err(|e| e.to_string())?;
    let data = serde_json::to_vec(state).map_err(|e| e.to_string())?;
    use std::io::Write;
    tmp.write_all(&data)
        .and_then(|()| tmp.persist(path).map(|_| ()).map_err(|e| e.error))
        .map_err(|e| format!("Cannot save guest tools request: {e}"))
}

static WAKE: std::sync::LazyLock<Mutex<HashMap<String, std::sync::Arc<tokio::sync::Notify>>>> =
    std::sync::LazyLock::new(Mutex::default);

pub fn try_now(vm: &str) -> bool {
    if let Some(wake) = WAKE.lock().unwrap().get(vm) {
        wake.notify_one();
        true
    } else {
        false
    }
}

/// Restore the original request before accepting new work on boot or API restart.
pub fn resume(vm: &str, qga: PathBuf, timeout: u64) {
    let Ok(data) = std::fs::read(journal(&qga)) else {
        return;
    };
    let Ok(st) = serde_json::from_slice::<InstallState>(&data) else {
        return;
    };
    let mut states = STATES.lock().unwrap();
    let map = states.get_or_insert_with(HashMap::new);
    if map
        .get(vm)
        .is_some_and(|s| s.finished.is_none() && s.state != "stopped")
    {
        return;
    }
    map.insert(vm.into(), st.clone());
    if st.finished.is_some() {
        return;
    }
    if !guest_running(vm, &qga) {
        map.get_mut(vm).unwrap().state = "stopped".into();
        return;
    }
    let ticket = InstallTicket {
        vm: vm.into(),
        started: st.started,
    };
    map.get_mut(vm).unwrap().state = "waiting".into();
    tokio::spawn(async move {
        let _ = run_install(ticket, &qga, timeout).await;
    });
}

fn guest_running(vm: &str, qga: &Path) -> bool {
    if cfg!(test) {
        return qga.exists();
    }
    crate::vm::qemu::QemuManager::process_running(vm)
}

pub fn record_request(ticket: &InstallTicket, qga: &Path) -> Result<(), String> {
    let mut st = last_install(&ticket.vm).ok_or("Missing install request")?;
    if let Err(e) = save(qga, &st) {
        st.state = "failed".into();
        st.finished = Some(chrono::Utc::now());
        st.error = Some(e.clone());
        set_state(&ticket.vm, st);
        return Err(e);
    }
    Ok(())
}

pub async fn run_install(
    ticket: InstallTicket,
    qga: &Path,
    timeout_secs: u64,
) -> Result<InstallReport, String> {
    record_request(&ticket, qga)?;
    let InstallTicket { vm, started, .. } = ticket;
    let mut st = last_install(&vm).ok_or("Missing install request")?;
    let wake = std::sync::Arc::new(tokio::sync::Notify::new());
    WAKE.lock().unwrap().insert(vm.clone(), wake.clone());
    let mut delay = 1;
    // temp-name-ok: replay key of ONE install request, the same on every retry on purpose (guest replays the saved exit
    // code under it); not a temp name: guest folder is root-only and installs of one VM run in turn, each with its own time
    let key = started.timestamp_nanos_opt().unwrap().to_string();
    let result = loop {
        if !guest_running(&vm, qga) {
            st.state = "stopped".into();
            break Err("Waiting for the guest to start".into());
        }
        match attempt(qga, timeout_secs, &key, &vm, &wake).await {
            Ok(rep) => {
                st.state = if rep.ok { "installed" } else { "failed" }.into();
                if !rep.ok {
                    st.error = Some(format!(
                        "{} {}. Check the tools CD, disk space and installer log, then choose Try now.",
                        rep.message, rep.output.trim()
                    ));
                }
                st.finished = Some(chrono::Utc::now());
                st.report = Some(rep.clone());
                break Ok(rep);
            }
            Err(e) => {
                tracing::debug!("Waiting for guest tools on {vm}: {e}");
                st.state = "waiting".into();
                set_state(&vm, st.clone());
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(delay)) => delay=(delay*2).min(60),
                    _ = wake.notified() => delay=1,
                }
            }
        }
    };
    WAKE.lock().unwrap().remove(&vm);
    let mut states = STATES.lock().unwrap();
    let map = states.get_or_insert_with(HashMap::new);
    st.version = map.get(&vm).and_then(|s| s.version.clone());
    if let Err(e) = save(qga, &st) {
        tracing::warn!("{e}");
    }
    map.insert(vm, st);
    result
}
static LAST: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

fn due(vm: &str, retry: Duration) -> bool {
    let Ok(mut g) = LAST.lock() else { return false };
    let map = g.get_or_insert_with(HashMap::new);
    match map.get(vm) {
        Some(t) if t.elapsed() < retry => false,
        _ => {
            map.insert(vm.to_string(), Instant::now());
            true
        }
    }
}

/// Start automatic delivery once. Subsequent viewers observe the same request.
pub fn spawn_install(
    vm_id: String,
    qga: PathBuf,
    timeout_secs: u64,
    retry_secs: u64,
) -> Option<tokio::task::JoinHandle<Result<String, String>>> {
    if last_install(&vm_id).is_some() || !due(&vm_id, Duration::from_secs(retry_secs)) {
        return None;
    }
    Some(tokio::spawn(async move {
        let r = install_recorded(&vm_id, &qga, "auto", timeout_secs).await;
        match &r {
            Ok(rep) if rep.ok => tracing::info!("console guest tools on {vm_id}: {}", rep.message),
            Ok(rep) => tracing::info!(
                "console guest tools on {vm_id} not installed: {} {}",
                rep.message,
                rep.output
            ),
            Err(e) => tracing::info!("console guest tools on {vm_id} not installed: {e}"),
        }
        match r {
            Ok(rep) if rep.ok => Ok(rep.message),
            Ok(rep) => Err(rep.message),
            Err(e) => Err(e),
        }
    }))
}

/// What to run in the guest for its OS (`guest-get-osinfo` id).
pub fn install_command(os_id: &str) -> (&'static str, Vec<String>) {
    if os_id == "mswindows" {
        (
            "powershell.exe",
            vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-ExecutionPolicy".into(),
                "Bypass".into(),
                "-Command".into(),
                WINDOWS_INSTALL.into(),
            ],
        )
    } else {
        ("/bin/sh", vec!["-c".into(), LINUX_INSTALL.into()])
    }
}

fn message(os: &str, code: i64) -> (bool, String) {
    let windows = os == "mswindows";
    match code {
        0 => (true, "installed".into()),
        3010 if windows => (true, "installed (Windows asks for a restart)".into()),
        3 if !windows => (
            false,
            "the Horcrux guest tools CD is not attached to this VM run (restart the VM to get it)"
                .into(),
        ),
        4 if !windows => (
            false,
            "no Horcrux guest tools package for this distribution".into(),
        ),
        6 if !windows => (false, "installed, but the service did not start".into()),
        c => (false, format!("installer exit code {c}")),
    }
}

fn tail(b64: Option<&Value>) -> String {
    use base64::Engine as _;
    let text = b64
        .and_then(Value::as_str)
        .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default();
    let t = text.trim();
    let start = t.len().saturating_sub(2000);
    let start = (start..t.len())
        .find(|&i| t.is_char_boundary(i))
        .unwrap_or(t.len());
    t[start..].to_string()
}

/// QGA may have run guest-exec even if its reply (or the final status) was
/// lost. Serialize in the guest and replay the exit code for this request.
/// Kernel locks are released on process death, including a guest reboot.
fn guarded_command(id: &str, key: &str) -> (&'static str, Vec<String>) {
    let (path, mut args) = install_command(id);
    let script = if id == "mswindows" {
        let body = WINDOWS_INSTALL.replace("exit $p.ExitCode", "$rc=$p.ExitCode");
        format!(
            r#"$ErrorActionPreference='Stop';
$d=$env:ProgramFiles+'\Horcrux\InstallState';
[IO.Directory]::CreateDirectory($d) | Out-Null;
$f=$d+'\{key}.exit';
while($true){{try{{$lock=[IO.File]::Open($d+'\lock','OpenOrCreate','ReadWrite','None');break}}catch [IO.IOException]{{Start-Sleep 2}}}};
try{{
if(Test-Path $f){{exit ([int][IO.File]::ReadAllText($f))}};
try{{{body}}}catch{{[Console]::Error.WriteLine($_.Exception.Message);$rc=1}};
[IO.File]::WriteAllText($f+'.tmp',[string]$rc);
[IO.File]::Move($f+'.tmp',$f);
exit $rc
}}finally{{$lock.Dispose()}}"#
        )
    } else {
        format!(
            r#"umask 077
d=/var/lib/horcrux-install
mkdir -p "$d" || exit 1
exec 9>"$d/lock"
flock 9 || exit 1
f="$d/{key}.exit"
if [ -f "$f" ]; then exit "$(cat "$f")"; fi
(
{LINUX_INSTALL}
) 9>&-
rc=$?
echo "$rc" > "$f.tmp" && mv "$f.tmp" "$f" || exit 1
exit "$rc""#
        )
    };
    *args.last_mut().unwrap() = script;
    (path, args)
}

async fn attempt(
    qga: &Path,
    timeout_secs: u64,
    key: &str,
    vm: &str,
    wake: &tokio::sync::Notify,
) -> Result<InstallReport, String> {
    let os = qga_exec(qga, "guest-get-osinfo", json!({}), 10)
        .await
        .map_err(|e| e.to_string())?;
    let id = os
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if matches!(
        id.as_str(),
        "freebsd" | "openbsd" | "netbsd" | "darwin" | "solaris"
    ) || id.is_empty()
    {
        return Ok(InstallReport {
            os: id,
            ok: false,
            exit_code: None,
            message: "Unsupported guest OS. Use Windows or a supported Linux distribution".into(),
            output: String::new(),
        });
    }
    let (path, args) = guarded_command(&id, key);
    let r = qga_exec(
        qga,
        "guest-exec",
        json!({"path": path, "arg": args, "capture-output": true}),
        15,
    )
    .await
    .map_err(|e| e.to_string())?;
    let pid = r
        .get("pid")
        .and_then(Value::as_i64)
        .ok_or("guest-exec gave no pid")?;
    if let Some(mut st) = last_install(vm) {
        st.state = "installing".into();
        set_state(vm, st);
    }
    // The guest agent can stop answering for a while during an install
    // (Windows: an MSI that adds a driver); keep asking until the deadline.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    let mut last_err = String::new();
    let mut interval = 1;
    while tokio::time::Instant::now() < deadline {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(interval)) => (),
            _ = wake.notified() => interval=1,
        }
        if !guest_running(vm, qga) {
            return Err("guest stopped".into());
        }
        let st = match qga_exec(qga, "guest-exec-status", json!({"pid": pid}), 10).await {
            Ok(st) => {
                interval = 1;
                st
            }
            Err(e) => {
                interval = (interval * 2).min(60);
                last_err = e.to_string();
                if last_err.contains("does not exist") || last_err.contains("not found") {
                    break;
                }
                if let Some(mut st) = last_install(vm) {
                    st.state = "waiting".into();
                    set_state(vm, st);
                }
                continue;
            }
        };
        if let Some(mut progress) = last_install(vm).filter(|s| s.state == "waiting") {
            progress.state = "installing".into();
            set_state(vm, progress);
        }
        if st.get("exited").and_then(Value::as_bool) == Some(true) {
            let code = st.get("exitcode").and_then(Value::as_i64).unwrap_or(-1);
            let (ok, message) = message(&id, code);
            let mut output = tail(st.get("out-data"));
            let err = tail(st.get("err-data"));
            if !err.is_empty() {
                output = format!("{output}\n{err}").trim().to_string();
            }
            return Ok(InstallReport {
                os: id,
                ok,
                exit_code: Some(code),
                message,
                output,
            });
        }
    }
    if last_err.is_empty() {
        Err(format!("installer still running after {timeout_secs} s"))
    } else {
        Err(format!(
            "no installer result within {timeout_secs} s (last guest agent error: {last_err})"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_and_finished_launches_run_one_installer() {
        let dir = tempfile::tempdir().unwrap();
        let (_, args) = guarded_command("debian", "42");
        let script = args[1]
            .replace("/var/lib/horcrux-install", dir.path().to_str().unwrap())
            .replace(
                LINUX_INSTALL,
                "echo start >> \"$d/count\"; sleep 0.2; exit 17",
            );
        let launch = || {
            std::process::Command::new("/bin/sh")
                .args(["-c", &script])
                .spawn()
                .unwrap()
        };
        let mut first = launch();
        let mut second = launch();
        for process in [&mut first, &mut second, &mut launch()] {
            assert_eq!(process.wait().unwrap().code(), Some(17));
        }
        assert_eq!(launch().wait().unwrap().code(), Some(17));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("count")).unwrap(),
            "start\n"
        );
    }

    #[test]
    fn windows_installs_the_msi_from_the_cd() {
        let (p, a) = install_command("mswindows");
        assert_eq!(p, "powershell.exe");
        let s = a.last().unwrap();
        assert!(
            s.contains("FileSystemLabel HXTOOLS") && s.contains("msiexec.exe") && s.contains("/qn")
        );
        // the install ends by preparing the guest for hibernation
        assert!(s.contains("--hibernate-setup") && s.contains("Guest Tools"));
    }

    #[test]
    fn linux_installs_the_distribution_package_and_starts_the_service() {
        for os in ["debian", "alpine", "fedora", "gentoo", "ubuntu"] {
            let (p, a) = install_command(os);
            assert_eq!(p, "/bin/sh");
            let s = &a[1];
            for want in [
                "linux/$arch/horcrux-guest-tools",
                ".deb",
                ".rpm",
                ".apk",
                "app-emulation/horcrux-guest-tools",
                "systemctl enable horcrux-guest-agent.service",
                "systemctl restart horcrux-guest-agent.service || exit 6",
                "rc-update add horcrux-guest-agent default",
                "LABEL=\"HXTOOLS\"",
                "--hibernate-setup",
            ] {
                assert!(s.contains(want), "{want}");
            }
        }
    }

    #[test]
    fn exit_codes_are_explained() {
        assert!(message("mswindows", 0).0);
        assert!(message("mswindows", 3010).0);
        assert!(!message("mswindows", 1603).0);
        assert!(message("debian", 3).1.contains("CD"));
        assert!(message("alpine", 4)
            .1
            .contains("no Horcrux guest tools package"));
        assert!(!message("debian", 6).0);
    }

    #[test]
    fn output_tail_is_decoded_and_bounded() {
        use base64::Engine as _;
        let long = "x".repeat(5000) + "end";
        let v = Value::String(base64::engine::general_purpose::STANDARD.encode(long));
        let t = tail(Some(&v));
        assert!(t.len() <= 2000 && t.ends_with("end"));
        assert_eq!(tail(None), "");
    }

    #[test]
    fn begin_install_records_installing_at_once_and_refuses_a_second() {
        let t = begin_install("vm-begin", "admin").expect("first install starts");
        let st = last_install("vm-begin").expect("recorded before any await");
        assert_eq!((st.state.as_str(), st.by.as_str()), ("installing", "admin"));
        assert!(begin_install("vm-begin", "auto").is_err());
        // another VM is independent
        assert!(begin_install("vm-begin-other", "auto").is_ok());
        // a finished install allows the next one
        set_state(
            "vm-begin",
            InstallState {
                state: "failed".into(),
                by: st.by.clone(),
                started: t.started,
                finished: Some(chrono::Utc::now()),
                report: None,
                error: Some("x".into()),
                version: None,
            },
        );
        assert!(begin_install("vm-begin", "admin").is_ok());
    }

    #[test]
    fn one_attempt_per_interval() {
        let r = Duration::from_secs(600);
        assert!(due("vm-a", r));
        assert!(!due("vm-a", r));
        assert!(due("vm-b", r));
        // a zero wait allows the next attempt at once
        assert!(due("vm-c", Duration::ZERO));
        assert!(due("vm-c", Duration::ZERO));
    }
}

#[cfg(test)]
mod recovery;

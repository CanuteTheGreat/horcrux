//! Self-heal for a guest whose display manager gave up at boot because an
//! older Horcrux guest tools build held DRM master (see `drm`): GDM/SDDM/
//! LightDM hit their start limit and stay `failed`, so the screen is blank
//! until someone restarts them.
//!
//! Done once per boot, ~20 s after the agent starts, and only when ALL hold:
//! the display-manager unit exists and is `failed` (a unit an admin stopped
//! is `inactive` and is left alone), no graphical user session exists, and
//! nobody but us has the card open. That is exactly what a boot would do.
use std::process::Command;

const MARKER: &str = "/run/horcrux-guest-agent-dm-recovered";

pub fn spawn(card: String) {
    if unsafe { libc::geteuid() } != 0 || std::path::Path::new(MARKER).exists() {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(20));
        run_once(&card);
    });
}

fn sh(prog: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(prog).args(args).output().ok()?;
    Some(String::from_utf8_lossy(&o.stdout).to_string())
}

/// `systemctl show -p Id -p LoadState -p ActiveState` output -> unit to heal.
pub fn failed_unit(show: &str) -> Option<String> {
    let get = |k: &str| {
        show.lines()
            .find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
            .map(str::trim)
    };
    (get("LoadState") == Some("loaded") && get("ActiveState") == Some("failed"))
        .then(|| get("Id").map(str::to_string))
        .flatten()
        .filter(|id| !id.is_empty())
}

fn graphical_user_session() -> bool {
    let Some(list) = sh("loginctl", &["list-sessions", "--no-legend"]) else {
        return false;
    };
    list.lines()
        .filter_map(|l| l.split_whitespace().next())
        .any(|id| {
            sh(
                "loginctl",
                &["show-session", id, "-p", "Type", "-p", "Class"],
            )
            .map(|t| {
                t.contains("Class=user") && (t.contains("Type=x11") || t.contains("Type=wayland"))
            })
            .unwrap_or(false)
        })
}

fn run_once(card: &str) {
    let Some(show) = sh(
        "systemctl",
        &[
            "show",
            "display-manager.service",
            "-p",
            "Id",
            "-p",
            "LoadState",
            "-p",
            "ActiveState",
        ],
    ) else {
        return;
    };
    let Some(unit) = failed_unit(&show) else {
        return;
    };
    if graphical_user_session() || super::drm::display_server_holds(card) {
        return;
    }
    let _ = std::fs::write(MARKER, b"1");
    eprintln!("guest tools: {unit} is failed and no desktop is running; restarting it once");
    let _ = Command::new("systemctl")
        .args(["reset-failed", &unit])
        .status();
    let _ = Command::new("systemctl")
        .args(["start", "--no-block", &unit])
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_loaded_failed_unit_is_healed() {
        assert_eq!(
            failed_unit("Id=gdm.service\nLoadState=loaded\nActiveState=failed\n").as_deref(),
            Some("gdm.service")
        );
        assert_eq!(
            failed_unit("Id=gdm.service\nLoadState=loaded\nActiveState=inactive\n"),
            None
        );
        assert_eq!(
            failed_unit("Id=display-manager.service\nLoadState=not-found\nActiveState=inactive\n"),
            None
        );
    }
}

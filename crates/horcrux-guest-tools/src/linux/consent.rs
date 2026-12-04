//! The consent question of an X11 host desktop (C6): X11 has no portal,
//! so the agent asks the user itself with the desktop's own dialog tool
//! (`consent_command`; `auto` = the first of zenity, kdialog, yad,
//! Xdialog, gxmessage, xmessage found). Only "yes" counts: a "no", a
//! closed dialog, a missing tool or no answer within
//! `consent_timeout_secs` refuses the session.
use crate::config::Config;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The outcome of asking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Granted,
    Denied,
    Timeout,
    /// No dialog tool could be started (refused too).
    NoTool(String),
}

/// The question shown to the desktop's user.
pub fn question(viewer: &str, owner: bool) -> String {
    let who = if viewer.is_empty() { "Someone" } else { viewer };
    if owner {
        format!(
            "Horcrux Console: {who} (your account) wants to view and control this desktop from another device. Allow?"
        )
    } else {
        format!("Horcrux Console: {who} wants to view and control this desktop. Allow?")
    }
}

/// argv of a dialog tool for `question` (None: unknown tool).
pub fn argv(tool: &str, question: &str, timeout_secs: u64) -> Option<Vec<String>> {
    let name = tool.rsplit('/').next().unwrap_or(tool);
    let t = timeout_secs.to_string();
    let v: Vec<&str> = match name {
        "zenity" => vec![
            tool,
            "--question",
            "--title=Horcrux Console",
            "--ok-label=Allow",
            "--cancel-label=Deny",
            "--default-cancel",
            "--timeout",
            &t,
            "--text",
            question,
        ],
        "kdialog" => vec![
            tool,
            "--title",
            "Horcrux Console",
            "--yes-label",
            "Allow",
            "--no-label",
            "Deny",
            "--warningyesno",
            question,
        ],
        "yad" => vec![
            tool,
            "--title=Horcrux Console",
            "--button=Deny:1",
            "--button=Allow:0",
            "--timeout",
            &t,
            "--text",
            question,
        ],
        "Xdialog" => vec![
            tool,
            "--title",
            "Horcrux Console",
            "--yesno",
            question,
            "0",
            "0",
        ],
        "gxmessage" | "xmessage" => vec![
            tool,
            "-center",
            "-buttons",
            "Deny:1,Allow:0",
            "-default",
            "Deny",
            "-timeout",
            &t,
            question,
        ],
        _ => return None,
    };
    Some(v.into_iter().map(String::from).collect())
}

/// The tools tried by `auto`, in order.
pub const TOOLS: &[&str] = &[
    "zenity",
    "kdialog",
    "yad",
    "Xdialog",
    "gxmessage",
    "xmessage",
];

/// Ask (blocking, at most `consent_timeout_secs`).
pub fn ask(cfg: &Config, viewer: &str, owner: bool) -> Answer {
    let q = question(viewer, owner);
    let timeout = cfg.consent_timeout_secs.max(5);
    let argv = if cfg.consent_command == "auto" {
        TOOLS
            .iter()
            .find(|t| super::session::which(t))
            .and_then(|t| argv(t, &q, timeout))
    } else {
        // a custom command: the question is its last argument
        let mut v: Vec<String> = cfg
            .consent_command
            .split_whitespace()
            .map(String::from)
            .collect();
        v.push(q.clone());
        (!v.is_empty()).then_some(v)
    };
    let Some(argv) = argv else {
        return Answer::NoTool(format!(
            "no consent dialog tool found (install one of {}, or set consent_command)",
            TOOLS.join(", ")
        ));
    };
    let mut child = match Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return Answer::NoTool(format!("{}: {e}", argv[0])),
    };
    let until = Instant::now() + Duration::from_secs(timeout);
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                return match st.code() {
                    Some(0) => Answer::Granted,
                    // zenity/yad: 5 = their own timeout
                    Some(5) | Some(70) => Answer::Timeout,
                    _ => Answer::Denied,
                };
            }
            Ok(None) if Instant::now() >= until => {
                let _ = child.kill();
                let _ = child.wait();
                return Answer::Timeout;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => return Answer::Denied,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn question_names_the_viewer() {
        assert!(question("bob@pam", false).contains("bob@pam wants to view"));
        assert!(question("alice@pam", true).contains("your account"));
        assert!(question("", false).starts_with("Horcrux Console: Someone"));
    }

    #[test]
    fn dialogs_default_to_deny_and_time_out() {
        let z = argv("/usr/bin/zenity", "q?", 30).unwrap().join(" ");
        assert!(
            z.contains("--question") && z.contains("--default-cancel"),
            "{z}"
        );
        assert!(
            z.contains("--timeout 30") && z.ends_with("--text q?"),
            "{z}"
        );
        let x = argv("xmessage", "q?", 9).unwrap().join(" ");
        assert!(
            x.contains("-default Deny") && x.contains("-timeout 9"),
            "{x}"
        );
        assert!(argv("rm", "q?", 9).is_none());
    }

    #[test]
    fn only_yes_counts() {
        let cfg = |cmd: &str| Config {
            consent_command: cmd.into(),
            consent_timeout_secs: 5,
            ..Config::default()
        };
        assert_eq!(ask(&cfg("true"), "a", false), Answer::Granted);
        assert_eq!(ask(&cfg("false"), "a", false), Answer::Denied);
        assert!(matches!(
            ask(&cfg("/nonexistent/dialog"), "a", false),
            Answer::NoTool(_)
        ));
        // no answer in time: refused after the timeout
        let dir = std::env::temp_dir().join(format!("hxgt-consent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("slow-dialog");
        std::fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let t = Instant::now();
        assert_eq!(
            ask(&cfg(&script.display().to_string()), "a", false),
            Answer::Timeout
        );
        assert!(t.elapsed() < Duration::from_secs(15));
        std::fs::remove_dir_all(dir).ok();
    }
}

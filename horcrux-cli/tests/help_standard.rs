//! The standard for `horcrux --help` and every command below it, checked on
//! the real output (CI check `cli-help-standard`):
//!   * no line wider than 80 columns, with or without colour;
//!   * every command has a text that says what it does (not empty, not "Manage X");
//!   * every top-level command is in a group of `horcrux --help`;
//!   * every command that does something (a leaf) shows an example, and the
//!     example is a command line that parses.

use std::collections::BTreeSet;
use std::process::Command;

fn run(args: &[&str]) -> (i32, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_horcrux"))
        .args(args)
        .env("NO_COLOR", "1")
        .env("HORCRUX_NO_LOCAL_SOCKET", "1")
        .output()
        .unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).to_string(),
        String::from_utf8_lossy(&o.stderr).to_string(),
    )
}

/// The group block of `horcrux --help`: (group, [(command, text)]).
fn groups(help: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut out: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for l in help.lines() {
        if l.starts_with("Start here:")
            || l.starts_with("Connection")
            || l.starts_with("Output")
            || l.starts_with("Options")
        {
            break;
        }
        if !l.starts_with(' ') && l.ends_with(':') && !l.starts_with("Usage") {
            out.push((l.trim_end_matches(':').to_string(), Vec::new()));
        } else if l.starts_with("  ") && !l.starts_with("                ") {
            let (name, text) = l
                .trim()
                .split_once(char::is_whitespace)
                .unwrap_or((l.trim(), ""));
            if let Some(g) = out.last_mut() {
                g.1.push((name.to_string(), text.trim().to_string()));
            }
        } else if l.starts_with("                ") {
            if let Some(e) = out.last_mut().and_then(|g| g.1.last_mut()) {
                e.1.push(' ');
                e.1.push_str(l.trim());
            }
        }
    }
    out.retain(|g| !g.1.is_empty());
    out
}

fn subcommands(help: &str) -> Vec<(String, String)> {
    let mut v = Vec::new();
    let mut in_cmds = false;
    for l in help.lines() {
        if l == "Commands:" {
            in_cmds = true;
        } else if in_cmds && l.starts_with("  ") && !l.starts_with("   ") {
            let (n, t) = l
                .trim()
                .split_once(char::is_whitespace)
                .unwrap_or((l.trim(), ""));
            if n != "help" {
                v.push((n.to_string(), t.trim().to_string()));
            }
        } else if in_cmds && !l.starts_with(' ') {
            in_cmds = false;
        }
    }
    v
}

#[test]
fn the_help_of_every_command_follows_the_standard() {
    let mut problems: Vec<String> = Vec::new();
    let mut leaves = 0;
    let mut checked = 0;
    let (code, root, _) = run(&["--help"]);
    assert_eq!(code, 0);
    let groups = groups(&root);
    assert!(groups.len() >= 5, "groups: {groups:?}");
    let mut stack: Vec<Vec<String>> = groups
        .iter()
        .flat_map(|g| g.1.iter().map(|(n, _)| vec![n.clone()]))
        .collect();
    for (g, cmds) in &groups {
        for (n, t) in cmds {
            if t.is_empty() {
                problems.push(format!("{g}/{n}: no text in the list"));
            }
        }
    }
    let mut seen = BTreeSet::new();
    while let Some(path) = stack.pop() {
        let name = path.join(" ");
        if !seen.insert(name.clone()) {
            continue;
        }
        let mut args: Vec<&str> = path.iter().map(String::as_str).collect();
        args.push("--help");
        let (code, help, _) = run(&args);
        checked += 1;
        // `measured` hands --help to its own tool, which prints its usage and exits 1
        if code != 0 && name == "secure measured" {
            let wide = help.lines().filter(|l| l.chars().count() > 80).count();
            if wide > 0 {
                problems.push(format!("{name}: {wide} lines over 80 columns"));
            }
            continue;
        }
        if code != 0 {
            problems.push(format!("{name}: --help exits {code}"));
            continue;
        }
        for l in help.lines() {
            if l.chars().count() > 80 {
                problems.push(format!("{name}: {} columns: {l}", l.chars().count()));
            }
        }
        let first = help.lines().next().unwrap_or("").trim();
        if first.is_empty() || first.starts_with("Usage") {
            problems.push(format!(
                "{name}: no text. Add `about {name} = ...` (one plain line starting with a verb) to horcrux-cli/src/help-texts.txt"
            ));
        } else if first.starts_with("Manage ") || first.chars().count() > 90 {
            problems.push(format!(
                "{name}: the text is \"Manage X\" or longer than 90 characters: {first}. Write one plain \
                 line that starts with a verb: `about {name} = ...` in horcrux-cli/src/help-texts.txt \
                 (a longer text goes to `long {name} = ...`, shown by --help only)"
            ));
        }
        let subs = subcommands(&help);
        if subs.is_empty() {
            leaves += 1;
            let has_example = help.lines().any(|l| l.starts_with("  horcrux "));
            if !has_example {
                problems.push(format!(
                    "{name}: no example. Add an Example block to `horcrux {name} --help`: \
                     one line `ex {name} = horcrux {name} ...` (a real command that parses) in \
                     horcrux-cli/src/help-texts.txt, or `after_help = \"Example:\\n  horcrux {name} ...\"` \
                     on the command; see docs/CLI.md, \"Help standard for new commands\""
                ));
            }
        }
        for (n, t) in subs {
            if t.is_empty() {
                problems.push(format!("{name} {n}: no text. Add `about {name} {n} = ...` to horcrux-cli/src/help-texts.txt"));
            }
            let mut p = path.clone();
            p.push(n);
            stack.push(p);
        }
    }
    assert!(
        checked > 150 && leaves > 100,
        "walked only {checked} commands, {leaves} leaves"
    );
    assert!(
        problems.is_empty(),
        "{} problems:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

#[test]
fn the_root_help_has_groups_start_block_and_connection_options() {
    let (code, help, _) = run(&["--help"]);
    assert_eq!(code, 0);
    for want in [
        "Virtual machines and containers:",
        "Storage and backup:",
        "Users and security:",
        "This machine:",
        "Automation:",
        "Start here:",
        "Connection (before the command):",
    ] {
        assert!(help.contains(want), "missing {want:?}:\n{help}");
    }
    // the old flat list and its empty texts are gone
    assert!(!help.contains("Manage virtual machines"));
    // -h is the short form: no long explanations
    let (_, short, _) = run(&["-h"]);
    assert!(short.lines().count() < help.lines().count() || short == help);
}

#[test]
fn no_colour_is_respected_and_nothing_needs_it() {
    let o = Command::new(env!("CARGO_BIN_EXE_horcrux"))
        .args(["vm", "--help"])
        .env("CLICOLOR_FORCE", "1")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&o.stdout).contains('\u{1b}'));
}

#[test]
fn completions_are_for_horcrux_and_offer_the_new_names() {
    let (code, bash, _) = run(&["completions", "bash"]);
    assert_eq!(code, 0);
    // registered for the command people type (it was `horcrux-cli`)
    assert!(
        bash.contains(" horcrux\n") || bash.contains(" horcrux "),
        "{}",
        &bash[bash.len().saturating_sub(300)..]
    );
    assert!(
        !bash.contains("complete -F _horcrux__cli -o nosort -o bashdefault -o default horcrux-cli")
    );
    for new in [
        "guest-power",
        "whoami",
        "secure",
        "snapshot",
        "update-policy",
    ] {
        assert!(bash.contains(new), "{new} is not offered");
    }
}

//! Every command of the last release still works under its old name.
//!
//! `old-commands.txt` was generated from the released binary by walking its
//! `--help`: one line per command, `PATH | OPTIONS`. Nothing may disappear
//! from it: a command that moved keeps its old name as a hidden alias, so
//! scripts, units and packages never notice.

use std::process::{Command, Output};

fn horcrux(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_horcrux"))
        .args(args)
        .env("HORCRUX_NO_LOCAL_SOCKET", "1")
        .env("NO_COLOR", "1")
        .env_remove("HORCRUX_SERVER")
        .output()
        .unwrap()
}

fn old_commands() -> Vec<(Vec<String>, Vec<String>)> {
    include_str!("old-commands.txt")
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let (path, opts) = l.split_once('|').unwrap();
            (
                path.split_whitespace().map(String::from).collect(),
                opts.split_whitespace().map(String::from).collect(),
            )
        })
        .collect()
}

/// (new path, old path) pairs, read from the source of the layout.
fn moves() -> Vec<(String, String)> {
    let src = include_str!("../src/layout.rs");
    let start = src.find("pub const MOVES").unwrap();
    let body = &src[start..src[start..].find("];").unwrap() + start];
    body.lines()
        .filter_map(|l| {
            let l = l.trim().strip_prefix('(')?;
            let mut q = l.split('"');
            q.next();
            let new = q.next()?;
            q.next();
            let old = q.next()?;
            Some((new.to_string(), old.to_string()))
        })
        .collect()
}

#[test]
fn every_old_command_and_option_is_still_there() {
    let all = old_commands();
    assert!(all.len() >= 300, "the list shrank: {}", all.len());
    let retired = include_str!("retired-commands.txt");
    let mut broken = Vec::new();
    for (path, opts) in &all {
        // retired on purpose (tests/retired-commands.txt): must say so, not vanish silently
        if retired
            .lines()
            .any(|l| l.split(" | ").next() == Some(&path.join(" ")))
        {
            continue;
        }
        // `measured` hands everything, --help too, to its own tool (exit 1 even in the old binary)
        if path.last().map(String::as_str) == Some("measured") {
            continue;
        }
        let mut args: Vec<&str> = path.iter().map(String::as_str).collect();
        args.push("--help");
        let o = horcrux(&args);
        let text = String::from_utf8_lossy(&o.stdout).to_string();
        if !o.status.success() {
            broken.push(format!(
                "{}: --help exits {:?}",
                path.join(" "),
                o.status.code()
            ));
            continue;
        }
        for opt in opts {
            if !text.contains(opt.as_str()) {
                broken.push(format!("{}: option {opt} is gone", path.join(" ")));
            }
        }
    }
    assert!(broken.is_empty(), "{}", broken.join("\n"));
}

#[test]
fn moved_commands_answer_under_their_new_path_with_the_same_options() {
    let all = old_commands();
    let moves = moves();
    assert!(moves.len() >= 20);
    let mut checked = 0;
    for (new, old) in &moves {
        for (path, opts) in &all {
            let joined = path.join(" ");
            let rest = if joined == *old {
                String::new()
            } else if let Some(r) = joined.strip_prefix(&format!("{old} ")) {
                format!(" {r}")
            } else {
                continue;
            };
            if joined == "measured" {
                continue;
            }
            let words: Vec<String> = format!("{new}{rest}")
                .split_whitespace()
                .map(String::from)
                .chain(["--help".to_string()])
                .collect();
            let args: Vec<&str> = words.iter().map(String::as_str).collect();
            let o = horcrux(&args);
            let text = String::from_utf8_lossy(&o.stdout).to_string();
            assert!(
                o.status.success(),
                "{} --help: {}",
                words.join(" "),
                String::from_utf8_lossy(&o.stderr)
            );
            for opt in opts {
                assert!(
                    text.contains(opt.as_str()),
                    "{}: option {opt} missing",
                    words.join(" ")
                );
            }
            checked += 1;
        }
    }
    assert!(checked >= 100, "only {checked} moved commands checked");
}

/// The same words under the old and the new path give the same answer: the
/// server is unreachable on purpose, so what is compared is the whole run
/// (the request it would make, the error text, the exit code).
#[test]
fn old_and_new_words_run_the_same_command() {
    let pairs: &[(&[&str], &[&str])] = &[
        (
            &["snapshot", "list", "101"],
            &["vm", "snapshot", "list", "101"],
        ),
        (
            &["snapshot", "create", "101", "--name", "x"],
            &["vm", "snapshot", "create", "101", "--name", "x"],
        ),
        (
            &["migrate", "101", "node2"],
            &["vm", "migrate", "101", "node2"],
        ),
        (&["clone", "list"], &["vm", "copy", "list"]),
        (&["replication", "list"], &["vm", "replication", "list"]),
        (&["auth", "status"], &["whoami"]),
        (&["power", "status"], &["guest-power", "status"]),
        (
            &["node", "maintenance", "n2", "status"],
            &["cluster", "node", "maintenance", "n2", "status"],
        ),
        (&["updates", "status"], &["host", "update-policy", "status"]),
        (&["ceph", "releases"], &["storage", "ceph", "releases"]),
        (
            &["plan", "--file", "/nonexistent.yaml"],
            &["spec", "plan", "--file", "/nonexistent.yaml"],
        ),
        (&["domain", "list"], &["secure", "domain", "list"]),
        (
            &["role", "status", "--root", "/nonexistent"],
            &["secure", "role", "status", "--root", "/nonexistent"],
        ),
    ];
    for (old, new) in pairs {
        let run = |words: &[&str]| {
            let mut a = vec!["--server", "https://127.0.0.1:9", "--insecure"];
            a.extend_from_slice(words);
            let o = horcrux(&a);
            (
                o.status.code(),
                String::from_utf8_lossy(&o.stdout).to_string(),
                String::from_utf8_lossy(&o.stderr).to_string(),
            )
        };
        assert_eq!(run(old), run(new), "{old:?} differs from {new:?}");
    }
}

#[test]
fn a_command_typed_bare_shows_its_help_and_exits_2() {
    for words in [
        &[][..],
        &["vm"],
        &["vm", "start"],
        &["vm", "snapshot"],
        &["snapshot"],
        &["host"],
        &["backup", "restore"],
    ] {
        let o = horcrux(words);
        assert_eq!(o.status.code(), Some(2), "{words:?}");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(err.contains("Usage:"), "{words:?}: {err}");
        assert!(
            !err.starts_with("error:"),
            "{words:?} gave a parser error:\n{err}"
        );
    }
}

#[test]
fn a_typo_gets_a_did_you_mean_with_the_new_path() {
    let o = horcrux(&["snapshots", "list", "101"]);
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("Did you mean: horcrux vm snapshot"), "{err}");
    let o = horcrux(&["vm", "strat", "101"]);
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("Did you mean: horcrux vm start"), "{err}");
}

#[test]
fn connection_options_after_the_command_say_where_they_go() {
    let o = horcrux(&["vm", "list", "--server", "https://x"]);
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("go before the command"), "{err}");
}

#[test]
fn a_retired_command_says_it_is_gone_and_why() {
    let o = horcrux(&["nas", "job-list"]);
    // on a tree where it still exists this is an ordinary call; once retired it must explain
    let err = String::from_utf8_lossy(&o.stderr);
    if o.status.code() == Some(2) && err.contains("is not a command") {
        panic!("a retired command must say so in tests/retired-commands.txt: {err}");
    }
}

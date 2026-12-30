//! The shape of the command line: which commands exist under which name, how
//! `horcrux --help` groups them, and the texts people read.
//!
//! The derive code in `commands/*.rs` stays the one place where a command is
//! *implemented*, under the name it was first released with. This module
//! builds the clap tree people *see* from it:
//!
//!   * [`MOVES`] gives a command its better place (`vm snapshot` for
//!     `snapshot`, `login` for `auth login`, ...). The old path stays in the
//!     tree as a hidden command, so every script, unit and package that uses
//!     the old words keeps working with the same output and exit code.
//!   * [`GROUPS`] is the list `horcrux --help` prints, one line per command,
//!     taken from the command's own text.
//!   * `help-texts.txt` holds the short text and the examples of every
//!     visible command by its *new* path (`about vm = ...`, `ex vm start = ...`).
//!
//! A command typed with a new path is parsed against this tree (help, errors
//! and did-you-mean show the new words), then its words are mapped back to
//! the old path and parsed by the derive code ([`parse`]). The tests at the
//! bottom, and `tests/help_standard.rs`, keep all of that honest.

use clap::{Command, CommandFactory, FromArgMatches};
use std::collections::BTreeMap;

/// (new path, old path): the old path stays as a hidden alias.
pub const MOVES: &[(&str, &str)] = &[
    ("vm snapshot", "snapshot"),
    ("vm console", "console"),
    ("vm migrate", "migrate"),
    ("vm replication", "replication"),
    ("vm copy", "clone"),
    ("login", "auth login"),
    ("logout", "auth logout"),
    ("whoami", "auth status"),
    ("user register", "auth register"),
    ("user change-password", "auth change-password"),
    ("secure role", "role"),
    ("secure policy", "policy"),
    ("secure netvm", "netvm"),
    ("secure svcvm", "svcvm"),
    ("secure measured", "measured"),
    ("secure domain", "domain"),
    ("guest-power", "power"),
    ("host update", "update"),
    ("host update-policy", "updates"),
    ("host kernel", "kernel"),
    ("host versions", "versions"),
    ("host config", "config"),
    ("storage ceph", "ceph"),
    ("spec plan", "plan"),
    ("spec apply", "apply"),
    ("spec export", "export"),
    ("cluster node", "node"),
];

/// Commands that exist only to hold moved ones (not in the derive code).
const NAMESPACES: &[(&str, &str)] = &[("host", "host"), ("secure", "secure"), ("spec", "spec")];

/// Old top-level names whose commands all moved: hidden as a whole.
const RETIRED_TOPS: &[&str] = &["auth"];

/// The groups of `horcrux --help`, most used first.
pub const GROUPS: &[(&str, &[&str])] = &[
    (
        "Virtual machines and containers",
        &["vm", "container", "sandbox", "import", "guest-power"],
    ),
    (
        "Storage and backup",
        &["storage", "backup", "datastore", "nas"],
    ),
    ("Cluster and monitoring", &["cluster", "ha", "monitor"]),
    (
        "Users and security",
        &["login", "logout", "whoami", "user", "audit", "secure"],
    ),
    ("This machine", &["host", "inspect", "doctor", "version"]),
    ("Automation", &["api", "spec", "completions"]),
];

/// The options every command takes before its own words: they get their own
/// block in `--help`. (name of the arg, heading)
const CONNECTION: &[&str] = &["server", "ca_cert", "insecure", "api_key", "api_key_file"];

const TEXTS: &str = include_str!("help-texts.txt");

/// Commands that were retired on purpose (`PATH | reason`), see the file.
pub const RETIRED: &str = include_str!("../tests/retired-commands.txt");

/// Why a command path no longer exists, if it was retired.
pub fn retired_reason(path: &str) -> Option<&'static str> {
    RETIRED
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once(" | "))
        .find(|(p, _)| *p == path)
        .map(|(_, why)| why.trim())
}

/// Short texts and examples by new path.
#[derive(Default)]
pub struct Texts {
    pub about: BTreeMap<String, String>,
    pub examples: BTreeMap<String, Vec<String>>,
    pub long: BTreeMap<String, String>,
}

pub fn texts() -> Texts {
    let mut t = Texts::default();
    for line in TEXTS.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(" = ") else {
            panic!("help-texts.txt: no ' = ' in {line:?}");
        };
        let (kind, path) = key.split_once(' ').unwrap_or((key, ""));
        let (path, value) = (path.trim().to_string(), value.trim().to_string());
        match kind {
            "about" => {
                t.about.insert(path, value);
            }
            "ex" => t.examples.entry(path).or_default().push(value),
            "long" => {
                t.long.insert(path, value);
            }
            other => panic!("help-texts.txt: unknown kind {other:?}"),
        }
    }
    t
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn find<'a>(cmd: &'a Command, path: &[&str]) -> Option<&'a Command> {
    let mut cur = cmd;
    for p in path {
        cur = cur.find_subcommand(p)?;
    }
    Some(cur)
}

fn words(path: &str) -> Vec<&str> {
    path.split_whitespace().collect()
}

/// Add `child` under `parent_path` (creating a namespace command on demand).
fn graft(root: Command, parent_path: &[&str], child: Command) -> Command {
    match parent_path.split_first() {
        None => root.subcommand(child),
        Some((first, rest)) => {
            let name = *first;
            if root.find_subcommand(name).is_none() {
                let (_, about) = NAMESPACES
                    .iter()
                    .find(|(n, _)| *n == name)
                    .unwrap_or_else(|| panic!("layout: no command or namespace {name:?}"));
                root.subcommand(
                    Command::new(leak(name.to_string()))
                        .about(*about)
                        .subcommand_required(true)
                        .arg_required_else_help(true),
                )
                .mut_subcommand(name, |c| graft(c, rest, child))
            } else {
                root.mut_subcommand(name, |c| graft(c, rest, child))
            }
        }
    }
}

/// What `horcrux --help` and every parse error use: [`tree`] with the groups
/// printed instead of clap's flat command list.
pub fn command() -> Command {
    root_help(tree())
}

/// The tree people see: the derive tree with every move applied, the old
/// paths hidden, texts, examples, widths and "no arguments shows help".
/// (Shell completions use this one: the old names are hidden, so they are
/// not offered, and the new ones are.)
pub fn tree() -> Command {
    let base = crate::Cli::command();
    let mut root = base.clone();
    let texts = texts();

    for (new, old) in MOVES {
        let (new, old) = (words(new), words(old));
        let mut moved = find(&base, &old)
            .unwrap_or_else(|| panic!("layout: old command {old:?} does not exist"))
            .clone();
        let (last, parent) = new.split_last().unwrap();
        moved = moved.name(*last);
        root = graft(root, parent, moved);
    }
    // old paths: hidden
    for (_, old) in MOVES {
        let old = words(old);
        root = hide_path(root, &old);
    }
    for top in RETIRED_TOPS {
        root = root.mut_subcommand(*top, |c| c.hide(true));
    }
    // texts of everything that did not move (and of the namespaces)
    root = apply_tree_texts(root, &mut Vec::new(), &texts);
    root = root_options(root);
    harden(root, &mut Vec::new())
}

fn hide_path(root: Command, path: &[&str]) -> Command {
    match path.split_first() {
        Some((first, [])) => root.mut_subcommand(*first, |c| c.hide(true)),
        Some((first, rest)) => root.mut_subcommand(*first, |c| hide_path(c, rest)),
        None => root,
    }
}

/// Apply texts to the visible tree (the unmoved commands and namespaces).
fn apply_tree_texts(cmd: Command, path: &mut Vec<String>, texts: &Texts) -> Command {
    let names: Vec<(String, bool)> = cmd
        .get_subcommands()
        .map(|c| (c.get_name().to_string(), c.is_hide_set()))
        .collect();
    let mut cmd = cmd;
    if !path.is_empty() {
        cmd = set_text(cmd, &path.join(" "), texts);
    }
    for (n, hidden) in names {
        if hidden || n == "help" {
            continue;
        }
        path.push(n.clone());
        let p = path.clone();
        cmd = cmd.mut_subcommand(n, |c| apply_tree_texts(c, &mut p.clone(), texts));
        path.pop();
    }
    cmd
}

fn set_text(cmd: Command, path: &str, texts: &Texts) -> Command {
    let mut cmd = cmd;
    if let Some(short) = texts.about.get(path) {
        // the old (usually longer) text becomes the long text of `--help`
        let old = cmd.get_about().map(|s| s.to_string());
        let long = texts
            .long
            .get(path)
            .cloned()
            // a long old text is kept for `--help`; a short one ("Manage X") is not
            .or_else(|| old.filter(|o| o.chars().count() > 70));
        cmd = cmd.about(leak(short.clone()));
        if let Some(long) = long {
            cmd = cmd.long_about(leak(format!("{short}\n\n{long}")));
        }
    } else if let Some(long) = texts.long.get(path) {
        let short = cmd.get_about().map(|s| s.to_string()).unwrap_or_default();
        cmd = cmd.long_about(leak(format!("{short}\n\n{long}")));
    }
    if let Some(ex) = texts.examples.get(path) {
        let mut s = String::from(if ex.len() == 1 {
            "Example:"
        } else {
            "Examples:"
        });
        for e in ex {
            s.push_str("\n  ");
            s.push_str(e);
        }
        cmd = cmd.after_help(leak(s));
    }
    cmd
}

/// Width 80, and a command that needs words or arguments shows its help
/// (exit 2) instead of a parser error when typed bare. A usage line wider than
/// 80 columns is broken at a space; a bare positional gets a plain text.
fn harden(cmd: Command, path: &mut Vec<String>) -> Command {
    let names: Vec<String> = cmd
        .get_subcommands()
        .map(|c| c.get_name().to_string())
        .collect();
    let root = path.is_empty();
    let needs_args = cmd
        .get_arguments()
        .any(|a| a.is_required_set() && a.get_id() != "help" && a.get_id() != "version");
    let mut cmd = cmd.term_width(80).max_term_width(80);
    if root || cmd.is_subcommand_required_set() || (names.is_empty() && needs_args) {
        cmd = cmd.arg_required_else_help(true);
    }
    if !root {
        let top = path[0].as_str();
        let bare: Vec<String> = cmd
            .get_positionals()
            .filter(|a| a.get_help().is_none())
            .map(|a| a.get_id().to_string())
            .collect();
        for id in bare {
            let text = match id.as_str() {
                "id" => match top {
                    "vm" => "VM ID",
                    "container" => "Container ID",
                    "backup" => "Backup ID (see `backup list`)",
                    "storage" => "Storage pool ID",
                    "sandbox" => "Sandbox ID",
                    "secure" => "Domain ID (see `secure domain list`)",
                    _ => "ID (see the list command)",
                },
                "name" => "Name",
                _ => continue,
            };
            cmd = cmd.mut_arg(id, |a| a.help(text));
        }
        let full = format!("horcrux {}", path.join(" "));
        let usage = cmd.clone().bin_name(full).render_usage().to_string();
        let usage = usage.trim_start_matches("Usage: ").trim().to_string();
        if usage.lines().any(|l| l.chars().count() + 7 > 80) {
            cmd = cmd.override_usage(leak(wrap_usage(&usage)));
        }
    }
    for n in names {
        path.push(n.clone());
        let mut p = path.clone();
        cmd = cmd.mut_subcommand(&n, |c| harden(c, &mut p));
        path.pop();
    }
    cmd
}

/// Break a usage line at spaces so that "Usage: " + line fits in 80 columns.
fn wrap_usage(usage: &str) -> String {
    let mut out = String::new();
    let mut line = String::new();
    for word in usage.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() + 7 > 80 {
            out.push_str(&line);
            out.push_str("\n         ");
            line.clear();
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    out.push_str(&line);
    out
}

/// The text of `horcrux --help`: groups of commands, then the start block.
fn root_help(root: Command) -> Command {
    let mut groups = String::new();
    for (title, names) in GROUPS {
        groups.push_str(title);
        groups.push_str(":\n");
        for n in *names {
            let about = root
                .find_subcommand(n)
                .unwrap_or_else(|| panic!("layout: group command {n:?} does not exist"))
                .get_about()
                .map(|s| s.to_string())
                .unwrap_or_default();
            groups.push_str(&wrap_entry(n, &about));
        }
        groups.push('\n');
    }
    let groups = groups.trim_end().to_string() + "\n";
    let hidden_all = root
        .get_subcommands()
        .map(|c| c.get_name().to_string())
        .collect::<Vec<_>>();
    let mut root = root
        .help_template(
            "{about-with-newline}\n{usage-heading} {usage}\n\n{before-help}{all-args}{after-help}",
        )
        .override_usage("horcrux [OPTIONS] <COMMAND>")
        .before_help(leak(groups))
        .after_help(START_BLOCK);
    // the groups replace clap's flat "Commands:" list
    for n in hidden_all {
        root = root.mut_subcommand(n, |c| c.hide(true).hide_possible_values(true));
    }
    root
}

const START_BLOCK: &str = "\
Start here:
  horcrux --server https://horcrux.example.com login   Sign in once
  horcrux vm list                                       See your virtual machines
  horcrux vm start 101                                  Start VM 101
  horcrux backup create 101                             Back VM 101 up now
  horcrux doctor                                        Check this machine

Every command has its own help and examples: horcrux vm --help
Not in the command line yet (use the web page or `horcrux api`): changing
networks and firewall rules, uploading ISOs and disk images, templates.";

/// `  name  text`, wrapped to 80 columns with the text aligned.
fn wrap_entry(name: &str, text: &str) -> String {
    const NAME_W: usize = 14;
    let mut out = String::new();
    let mut line = format!("  {:<w$}", name, w = NAME_W);
    let mut first = true;
    for word in text.split_whitespace() {
        if line.len() + 1 + word.len() > 80 && !first {
            out.push_str(line.trim_end());
            out.push('\n');
            line = format!("  {:<w$}", "", w = NAME_W);
            first = true;
        }
        if !first {
            line.push(' ');
        }
        line.push_str(word);
        first = false;
    }
    out.push_str(line.trim_end());
    out.push('\n');
    out
}

/// The root options in their own blocks with short texts (`-h`); the long
/// explanations and the environment variables are in `--help`.
pub fn root_options(cmd: Command) -> Command {
    let mut cmd = cmd;
    for id in CONNECTION {
        cmd = cmd.mut_arg(*id, |a| a.help_heading("Connection (before the command)"));
    }
    cmd.mut_arg("output", |a| a.help_heading("Output"))
}

// ---------------------------------------------------------------------------
// parse: new words -> old words

/// Parse `args` (argv[0] first). Help, version and every error come from the
/// visible tree, so they show the new words; the command itself is parsed by
/// the derive code from the old words.
pub fn parse(args: Vec<String>) -> crate::Cli {
    let cmd = crate::layout::command();
    let matches = match cmd.clone().try_get_matches_from(&args) {
        Ok(m) => m,
        Err(e) => crate::errors::exit_with(&cmd, &args, e),
    };
    let old_args = to_old_words(&cmd, &matches, &args);
    match crate::Cli::command().try_get_matches_from(&old_args) {
        Ok(m) => match crate::Cli::from_arg_matches(&m) {
            Ok(cli) => cli,
            Err(e) => e.exit(),
        },
        Err(e) => e.exit(),
    }
}

/// Replace the command words of a new path by the words of its old path.
pub fn to_old_words(cmd: &Command, matches: &clap::ArgMatches, args: &[String]) -> Vec<String> {
    // the chain of command names clap matched
    let mut chain: Vec<String> = Vec::new();
    let mut m = matches;
    while let Some((name, sub)) = m.subcommand() {
        chain.push(name.to_string());
        m = sub;
    }
    // where those words are in argv
    let mut pos: Vec<usize> = Vec::new();
    let mut cur = cmd;
    let mut i = 1;
    'chain: for name in &chain {
        while i < args.len() {
            let tok = &args[i];
            i += 1;
            if tok == "--" {
                break 'chain;
            }
            if let Some(long) = tok.strip_prefix("--") {
                if !long.contains('=') && takes_value(cur, Some(long), None) {
                    i += 1;
                }
                continue;
            }
            if let Some(short) = tok.strip_prefix('-') {
                if short.chars().count() == 1 && takes_value(cur, None, short.chars().next()) {
                    i += 1;
                }
                continue;
            }
            if tok == name {
                pos.push(i - 1);
                match cur.find_subcommand(name) {
                    Some(next) => cur = next,
                    None => break 'chain,
                }
                continue 'chain;
            }
        }
        break;
    }
    if pos.len() != chain.len() {
        return args.to_vec();
    }
    // longest move whose new path is the start of the chain
    let best = MOVES
        .iter()
        .map(|(n, o)| (words(n), words(o)))
        .filter(|(n, _)| n.len() <= chain.len() && n.iter().zip(&chain).all(|(a, b)| a == b))
        .max_by_key(|(n, _)| n.len());
    let Some((new, old)) = best else {
        return args.to_vec();
    };
    let mut out: Vec<String> = Vec::new();
    for (idx, a) in args.iter().enumerate() {
        if idx == pos[0] {
            out.extend(old.iter().map(|s| s.to_string()));
        } else if pos[1..new.len()].contains(&idx) {
            // dropped: part of the new path
        } else {
            out.push(a.clone());
        }
    }
    out
}

fn takes_value(cmd: &Command, long: Option<&str>, short: Option<char>) -> bool {
    cmd.get_arguments()
        .find(|a| {
            long.is_some_and(|l| a.get_long() == Some(l))
                || short.is_some_and(|s| a.get_short() == Some(s))
        })
        .map(|a| a.get_action().takes_values())
        .unwrap_or(false)
}

/// Every visible command path of the tree (for the tests).
#[cfg(test)]
pub fn visible_paths(cmd: &Command) -> Vec<(Vec<String>, Command)> {
    fn walk(c: &Command, path: &mut Vec<String>, out: &mut Vec<(Vec<String>, Command)>) {
        for s in c.get_subcommands() {
            if s.is_hide_set() && !(path.is_empty() && is_group_member(s.get_name())) {
                continue;
            }
            if s.get_name() == "help" {
                continue;
            }
            path.push(s.get_name().to_string());
            out.push((path.clone(), s.clone()));
            walk(s, path, out);
            path.pop();
        }
    }
    let mut out = Vec::new();
    walk(cmd, &mut Vec::new(), &mut out);
    out
}

/// The root hides all its commands in clap's own list (the groups replace
/// it); the commands of the groups are the visible ones.
pub fn is_group_member(name: &str) -> bool {
    GROUPS.iter().any(|(_, n)| n.contains(&name))
}

/// Is this one of the root options that go before the command?
pub fn is_connection_option(name: &str) -> bool {
    [
        "--server",
        "--ca-cert",
        "--insecure",
        "--api-key",
        "--api-key-file",
        "--output",
        "-s",
        "-o",
    ]
    .contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell_words(s: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut quote: Option<char> = None;
        let mut any = false;
        for c in s.chars() {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), c) => cur.push(c),
                (None, '"') | (None, '\'') => {
                    quote = Some(c);
                    any = true;
                }
                (None, c) if c.is_whitespace() => {
                    if any || !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                        any = false;
                    }
                }
                (None, c) => cur.push(c),
            }
        }
        if any || !cur.is_empty() {
            out.push(cur);
        }
        out
    }

    /// An example that does not parse teaches the wrong thing.
    #[test]
    fn every_example_parses_against_the_tree_people_see() {
        let cmd = command();
        let mut n = 0;
        let mut bad = Vec::new();
        for (path, list) in &texts().examples {
            assert!(
                visible_paths(&cmd)
                    .iter()
                    .any(|(p, _)| p.join(" ") == *path),
                "help-texts.txt has an example for `{path}`, which is not a visible command: fix the path (texts are keyed by the NEW path) or delete the line"
            );
            for ex in list {
                let ex = ex.split(" > ").next().unwrap();
                let words = shell_words(ex);
                assert_eq!(words[0], "horcrux", "{ex}");
                if let Err(e) = cmd.clone().try_get_matches_from(&words) {
                    bad.push(format!(
                        "{ex}\n    {}",
                        e.to_string().lines().next().unwrap_or("")
                    ));
                }
                n += 1;
            }
        }
        assert!(n > 200, "only {n} examples");
        assert!(
            bad.is_empty(),
            "{} examples do not parse:\n{}",
            bad.len(),
            bad.join("\n")
        );
    }

    /// Every top-level command is in a group of `horcrux --help`, or is the
    /// old name of a command that moved (hidden alias).
    #[test]
    fn every_top_level_command_is_in_a_group_or_a_hidden_old_name() {
        let cmd = command();
        let old: Vec<&str> = MOVES
            .iter()
            .map(|(_, o)| o.split_whitespace().next().unwrap())
            .chain(RETIRED_TOPS.iter().copied())
            .collect();
        let mut loose = Vec::new();
        for c in cmd.get_subcommands() {
            let n = c.get_name();
            if n != "help" && !is_group_member(n) && !old.contains(&n) {
                loose.push(n.to_string());
            }
        }
        assert!(
            loose.is_empty(),
            "top-level command(s) {loose:?} are in no group of `horcrux --help`: add each to GROUPS in \
             horcrux-cli/src/layout.rs (and an `about NAME = ...` line in help-texts.txt), or move it \
             under an existing command with MOVES (see docs/CLI.md, \"Help standard for new commands\")"
        );
        for (g, names) in GROUPS {
            for n in *names {
                assert!(cmd.find_subcommand(n).is_some(), "{g}: {n} does not exist");
            }
        }
        // nothing is listed twice
        let mut all: Vec<&str> = GROUPS.iter().flat_map(|(_, n)| n.iter().copied()).collect();
        all.sort();
        let len = all.len();
        all.dedup();
        assert_eq!(len, all.len(), "a command is in two groups");
    }

    #[test]
    fn a_moved_command_is_found_under_both_paths_and_the_old_one_is_hidden() {
        let cmd = command();
        for (new, old) in MOVES {
            let n = find(&cmd, &words(new)).unwrap_or_else(|| panic!("no {new}"));
            // (the root hides its commands in clap's own list: the groups show them)
            let top = !new.contains(' ');
            assert!(
                if top {
                    is_group_member(new)
                } else {
                    !n.is_hide_set()
                },
                "{new} must be visible"
            );
            let o = find(&cmd, &words(old)).unwrap_or_else(|| panic!("old {old} is gone"));
            assert!(o.is_hide_set(), "{old} must be hidden");
        }
    }

    fn old_words(line: &str) -> String {
        let cmd = command();
        let args: Vec<String> = shell_words(line);
        let m = cmd.clone().try_get_matches_from(&args).unwrap();
        to_old_words(&cmd, &m, &args).join(" ")
    }

    #[test]
    fn new_words_become_the_old_words() {
        assert_eq!(
            old_words("horcrux vm snapshot list 101"),
            "horcrux snapshot list 101"
        );
        assert_eq!(
            old_words("horcrux -s https://h -o json vm snapshot create 101 --name x"),
            "horcrux -s https://h -o json snapshot create 101 --name x"
        );
        assert_eq!(
            old_words("horcrux login --username a"),
            "horcrux auth login --username a"
        );
        assert_eq!(old_words("horcrux whoami"), "horcrux auth status");
        assert_eq!(
            old_words("horcrux host update-policy check"),
            "horcrux updates check"
        );
        assert_eq!(
            old_words("horcrux cluster node maintenance n2 on"),
            "horcrux node maintenance n2 on"
        );
        assert_eq!(old_words("horcrux vm copy list"), "horcrux clone list");
        // a value that looks like a command word is a value
        assert_eq!(
            old_words("horcrux --server vm vm list"),
            "horcrux --server vm vm list"
        );
        // old words and unmoved commands pass through untouched
        assert_eq!(
            old_words("horcrux snapshot list 101"),
            "horcrux snapshot list 101"
        );
        assert_eq!(old_words("horcrux vm start 101"), "horcrux vm start 101");
        assert_eq!(
            old_words("horcrux vm exec 101 -- vm start"),
            "horcrux vm exec 101 -- vm start"
        );
    }
}

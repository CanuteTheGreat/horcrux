//! Errors a person can act on: what happened, what to do.
//!
//! Two kinds: the command line itself (a typo, a missing argument; clap finds
//! it, this module words it) and a command that ran and failed (the server is
//! unreachable, the login ran out; [`explain`] adds the next step).

use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::Command;

/// Print a command-line error the way the help standard asks and exit with
/// clap's code (2). Help and version requests pass straight through.
pub fn exit_with(root: &Command, args: &[String], e: clap::Error) -> ! {
    match e.kind() {
        ErrorKind::DisplayHelp
        | ErrorKind::DisplayVersion
        | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => e.exit(),
        _ => {}
    }
    let (cur, path) = command_at(root, args);
    let shown = path_text(&path);
    match e.kind() {
        ErrorKind::InvalidSubcommand => {
            if let Some(ContextValue::String(typo)) = e.get(ContextKind::InvalidSubcommand) {
                let full = format!("{} {typo}", path.join(" "));
                if let Some(why) = crate::layout::retired_reason(full.trim()) {
                    eprintln!("error: 'horcrux {}' is gone: {why}", full.trim());
                    eprintln!("Run '{shown} --help' to see what there is now.");
                    std::process::exit(2);
                }
                eprintln!("error: '{typo}' is not a command of '{shown}'");
                if let Some(s) = suggest(&cur, &path, typo) {
                    eprintln!("  Did you mean: {s}");
                }
                eprintln!("Run '{shown} --help' to see the commands.");
                std::process::exit(2);
            }
        }
        ErrorKind::UnknownArgument => {
            if let Some(ContextValue::String(arg)) = e.get(ContextKind::InvalidArg) {
                let name = arg.split('=').next().unwrap_or(arg);
                if crate::layout::is_connection_option(name) && !path.is_empty() {
                    eprintln!("error: '{name}' is not an option of '{shown}'");
                    eprintln!(
                        "  Connection options go before the command: horcrux {name} <value> {}",
                        path.join(" ")
                    );
                    eprintln!("Run 'horcrux --help' to see them all.");
                    std::process::exit(2);
                }
            }
        }
        _ => {}
    }
    // what clap says (what happened, the usage), then an example of the command
    let _ = e.print();
    if let Some(ex) = cur.get_after_help() {
        let ex = ex.to_string();
        if ex.starts_with("Example") {
            eprintln!("\n{ex}");
        }
    }
    std::process::exit(e.exit_code());
}

fn path_text(path: &[String]) -> String {
    let mut s = String::from("horcrux");
    for p in path {
        s.push(' ');
        s.push_str(p);
    }
    s
}

/// The deepest command the words of `args` name, and its path.
fn command_at(root: &Command, args: &[String]) -> (Command, Vec<String>) {
    let mut cur = root.clone();
    let mut path = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let tok = &args[i];
        i += 1;
        if tok == "--" {
            break;
        }
        if tok.starts_with('-') {
            let takes = !tok.contains('=')
                && cur.get_arguments().any(|a| {
                    let hit = match tok.strip_prefix("--") {
                        Some(l) => a.get_long() == Some(l),
                        None => tok.len() == 2 && a.get_short() == tok.chars().nth(1),
                    };
                    hit && a.get_action().takes_values()
                });
            if takes {
                i += 1;
            }
            continue;
        }
        match cur.find_subcommand(tok).cloned() {
            Some(next) => {
                path.push(next.get_name().to_string());
                cur = next;
            }
            None => break,
        }
    }
    (cur, path)
}

/// The closest command to a mistyped word: among the commands at this level,
/// and the old names of moved commands, shown with their new path.
fn suggest(cur: &Command, path: &[String], typo: &str) -> Option<String> {
    let mut candidates: Vec<(String, String)> = Vec::new(); // (word, path to show)
    for s in cur.get_subcommands() {
        let name = s.get_name();
        let visible = if path.is_empty() {
            crate::layout::is_group_member(name)
        } else {
            !s.is_hide_set()
        };
        if visible && name != "help" {
            let mut p = path.to_vec();
            p.push(name.to_string());
            candidates.push((name.to_string(), path_text(&p)));
        }
    }
    // a word that used to be a command and moved
    for (new, old) in crate::layout::MOVES {
        let old: Vec<&str> = old.split_whitespace().collect();
        let (word, parent) = old.split_last().unwrap();
        if parent.len() == path.len() && parent.iter().zip(path).all(|(a, b)| a == b) {
            candidates.push((word.to_string(), format!("horcrux {new}")));
        }
    }
    candidates
        .into_iter()
        .map(|(w, shown)| (strsim::jaro_winkler(typo, &w), shown))
        .filter(|(score, _)| *score >= 0.8)
        .max_by(|a, b| a.0.partial_cmp(&b.0).unwrap())
        .map(|(_, shown)| shown)
}

/// The next step for a command that failed, from the error text. `None` when
/// the message already says what to do.
pub fn explain(message: &str) -> Option<&'static str> {
    let m = message.to_lowercase();
    if m.contains("connection refused") || m.contains("error sending request") {
        Some("The server did not answer. Check the address (--server or HORCRUX_SERVER) and that the Horcrux service is running on it.")
    } else if m.contains("dns error") || m.contains("failed to lookup") {
        Some("The server name was not found. Check the spelling of --server.")
    } else if m.contains("certificate") || m.contains("unknownissuer") {
        Some("The server's certificate is not trusted. Pass its CA with --ca-cert FILE, or --insecure for a test machine.")
    } else if m.contains("401") || m.contains("unauthorized") {
        Some("You are not signed in, or the login ran out. Run: horcrux login")
    } else if m.contains("403") || m.contains("forbidden") {
        Some("Your account may not do this. Ask an administrator for the role that allows it (horcrux user grant).")
    } else {
        None
    }
}

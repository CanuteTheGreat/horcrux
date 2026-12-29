//! Generates the command registry for src/commands/ (see the header of
//! src/commands/mod.rs): the `mod` list and the `Commands` enum with its
//! dispatch, so a new command area needs no edit to a shared file.

use std::fmt::Write as _;
use std::path::Path;

fn camel(name: &str) -> String {
    name.split('_')
        .map(|p| {
            let mut c = p.chars();
            c.next()
                .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                .unwrap_or_default()
        })
        .collect()
}

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let dir = Path::new(&manifest).join("src/commands");
    println!("cargo:rerun-if-changed=src/commands");
    println!("cargo:rerun-if-changed=build.rs");

    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("src/commands")
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".rs") && n != "mod.rs")
        .map(|n| n.trim_end_matches(".rs").to_string())
        .collect();
    names.sort();

    let mut mods = String::new();
    // (order, name) of the files that are command areas
    let mut areas: Vec<(u32, String)> = Vec::new();
    for name in &names {
        let path = dir.join(format!("{name}.rs"));
        println!("cargo:rerun-if-changed={}", path.display());
        let text = std::fs::read_to_string(&path).unwrap();
        writeln!(
            mods,
            "#[path = {:?}]\npub mod {name};",
            path.display().to_string()
        )
        .unwrap();
        if text.contains("impl crate::commands::Area for Cmd") {
            let order = text
                .lines()
                .take_while(|l| l.starts_with("//!") || l.trim().is_empty())
                .find_map(|l| l.strip_prefix("//! registry-order:"))
                .map(|n| n.trim().parse().expect("registry-order must be a number"))
                .unwrap_or(u32::MAX);
            areas.push((order, name.clone()));
        }
    }
    areas.sort();

    let mut variants = String::new();
    let mut local = String::new();
    let mut socket = String::new();
    let mut run = String::new();
    for (_, name) in &areas {
        let v = camel(name);
        writeln!(variants, "    #[command(flatten)]\n    {v}({name}::Cmd),").unwrap();
        writeln!(
            local,
            "            Commands::{v}(c) => Area::local(c, output),"
        )
        .unwrap();
        writeln!(
            socket,
            "            Commands::{v}(c) => Area::uses_local_socket(c),"
        )
        .unwrap();
        writeln!(
            run,
            "            Commands::{v}(c) => Area::run(c, ctx).await,"
        )
        .unwrap();
    }
    let out = format!(
        "{mods}\n\
         // Every command of every area (the area files' `Cmd` enums, flattened); not a doc comment, clap would print it.\n\
         #[derive(clap::Subcommand)]\npub enum Commands {{\n{variants}}}\n\n\
         impl Commands {{\n\
         \x20   pub fn local(&self, output: &str) -> Option<Result<()>> {{\n        match self {{\n{local}        }}\n    }}\n\n\
         \x20   pub fn uses_local_socket(&self) -> bool {{\n        match self {{\n{socket}        }}\n    }}\n\n\
         \x20   pub async fn run(self, ctx: &mut Ctx<'_>) -> Result<()> {{\n        match self {{\n{run}        }}\n    }}\n}}\n"
    );
    let out_dir = std::env::var("OUT_DIR").unwrap();
    std::fs::write(Path::new(&out_dir).join("commands_registry.rs"), out).unwrap();
}

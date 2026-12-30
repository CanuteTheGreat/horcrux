//! Horcrux CLI
//!
//! Command-line interface for Horcrux virtualization platform
mod api;
mod commands;
mod config;
mod errors;
mod layout;
mod output;

use anyhow::Result;
#[allow(unused_imports)]
use clap::CommandFactory as _;
use clap::Parser;
use commands::Commands;

#[derive(Parser)]
#[command(about = "Work with virtual machines, containers, storage and backups on a Horcrux server", long_about = None)]
#[command(disable_help_subcommand = false)]
#[command(version = commands::platform::version_line(), long_version = commands::platform::version_report())]
#[command(propagate_version = true)]
pub(crate) struct Cli {
    /// Server to talk to (default: this machine)
    ///
    /// The address of the Horcrux server, e.g. https://horcrux.example.com.
    /// Plain http:// is redirected to HTTPS. Environment: HORCRUX_SERVER.
    #[arg(
        short,
        long,
        env = "HORCRUX_SERVER",
        default_value = "https://localhost",
        value_name = "URL",
        hide_env = true,
        hide_default_value = true
    )]
    server: String,

    /// CA certificate that proves the server (PEM file)
    ///
    /// Defaults to this node's own CA (/etc/horcrux/ssl/ca.pem) when that
    /// file is readable. Environment: HORCRUX_CA_CERT.
    #[arg(long, env = "HORCRUX_CA_CERT", value_name = "FILE", hide_env = true)]
    ca_cert: Option<std::path::PathBuf>,

    /// Skip the certificate check (test machines only)
    ///
    /// Environment: HORCRUX_INSECURE, which accepts 1/0, true/false, yes/no,
    /// on/off.
    #[arg(
        long,
        env = "HORCRUX_INSECURE",
        hide_env = true,
        action = clap::ArgAction::SetTrue,
        value_parser = clap::builder::BoolishValueParser::new()
    )]
    insecure: bool,

    /// Service-account key (hx_...) for scripts and jobs
    ///
    /// Sent with every request, so scripts and host jobs need no login. Create
    /// one with `POST /api/users/<name>/api-keys`; see docs/SERVICE-ACCOUNTS.md.
    /// Environment: HORCRUX_API_KEY. Prefer --api-key-file: a key on the
    /// command line shows in the process list.
    #[arg(
        long,
        env = "HORCRUX_API_KEY",
        hide_env_values = true,
        hide_env = true,
        value_name = "KEY"
    )]
    api_key: Option<String>,

    /// Read the service-account key from a file
    ///
    /// The first line of the file is the key, so it stays out of the process
    /// list and the environment. Environment: HORCRUX_API_KEY_FILE.
    #[arg(
        long,
        env = "HORCRUX_API_KEY_FILE",
        value_name = "FILE",
        hide_env = true
    )]
    api_key_file: Option<std::path::PathBuf>,

    /// Result format: table, json or yaml
    #[arg(short, long, default_value = "table", value_name = "FORMAT")]
    output: String,

    #[command(subcommand)]
    command: Commands,
}

#[tokio::main]
async fn main() {
    // What anyhow's own `main` result would print (`Error: ...`, exit 1), and
    // then, for the failures a person can fix, what to do.
    if let Err(e) = real_main().await {
        eprintln!("Error: {e:?}");
        if let Some(hint) = errors::explain(&format!("{e:#}")) {
            eprintln!("\nWhat to do: {hint}");
        }
        std::process::exit(1);
    }
}

async fn real_main() -> Result<()> {
    let cli = layout::parse(std::env::args().collect());

    // Host-local commands (version, doctor, role, policy, netvm, measured, config, update,
    // updates): root on the node, no API and no login; each area decides in `local`.
    if let Some(done) = cli.command.local(&cli.output) {
        return done;
    }

    // Load config
    let mut config = config::Config::load().unwrap_or_default();

    // Initialize API client
    let ca_cert = cli.ca_cert.clone().or_else(|| {
        let local = std::path::PathBuf::from("/etc/horcrux/ssl/ca.pem");
        std::fs::File::open(&local).is_ok().then_some(local)
    });
    let api_key = resolve_api_key(cli.api_key.as_deref(), cli.api_key_file.as_deref())?;
    // Root on the manager's host: the local admin socket, no login (so recovery
    // never depends on a cached token that has expired). The socket serves the
    // whole API (one route table with HTTPS); only `auth` is about the login
    // itself and so stays on HTTPS.
    let served = cli.command.uses_local_socket();
    let sock = std::path::Path::new(api::LOCAL_ADMIN_SOCKET);
    let use_socket = api::prefer_local_socket(
        std::env::var_os("HORCRUX_SERVER").is_some() || cli.server != "https://localhost",
        api_key.is_some(),
        api::running_as_root(),
        tokio::net::UnixStream::connect(sock).await.is_ok(),
        served,
        std::env::var_os("HORCRUX_NO_LOCAL_SOCKET").is_some(),
    );
    let api_client = if use_socket {
        api::ApiClient::with_unix_socket(sock)?
    } else {
        api::ApiClient::with_tls(&cli.server, ca_cert.as_deref(), cli.insecure)?
    };

    // Load token from config if available (not needed on the local socket)
    if let (false, Some(token)) = (use_socket, &config.token) {
        api_client.set_token(token.clone()).await;
    }
    // A service account's API key beats a stored login token.
    if let Some(key) = api_key {
        api_client.set_token(key).await;
    }

    // Execute command: every area runs its own commands (commands/<area>.rs).
    let mut ctx = commands::Ctx {
        api: &api_client,
        output: &cli.output,
        config: &mut config,
    };
    cli.command.run(&mut ctx).await?;

    Ok(())
}

/// The API key from `--api-key` or the first line of `--api-key-file`.
fn resolve_api_key(
    key: Option<&str>,
    file: Option<&std::path::Path>,
) -> anyhow::Result<Option<String>> {
    if let Some(k) = key.map(str::trim).filter(|k| !k.is_empty()) {
        return Ok(Some(k.to_string()));
    }
    let Some(path) = file else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("reading API key file {}: {}", path.display(), e))?;
    let k = text.lines().next().unwrap_or("").trim();
    if k.is_empty() {
        anyhow::bail!("API key file {} is empty", path.display());
    }
    Ok(Some(k.to_string()))
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn api_key_comes_from_the_flag_or_the_first_line_of_a_file() {
        assert_eq!(resolve_api_key(None, None).unwrap(), None);
        assert_eq!(
            resolve_api_key(Some(" hx_abc "), None).unwrap().as_deref(),
            Some("hx_abc")
        );
        let dir = std::env::temp_dir().join(format!("hx-cli-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("key");
        std::fs::write(&f, "hx_fromfile\nignored\n").unwrap();
        // the flag wins over the file
        assert_eq!(
            resolve_api_key(Some("hx_flag"), Some(&f))
                .unwrap()
                .as_deref(),
            Some("hx_flag")
        );
        assert_eq!(
            resolve_api_key(None, Some(&f)).unwrap().as_deref(),
            Some("hx_fromfile")
        );
        std::fs::write(&f, "\n").unwrap();
        assert!(resolve_api_key(None, Some(&f)).is_err());
        assert!(resolve_api_key(None, Some(&dir.join("missing"))).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every `horcrux ...` command line in a `sh step` block of docs/OCCLUMENCY-QUICKSTART.md must parse against the real command line:
    /// a renamed or removed option fails here instead of leaving the guide wrong. (Parsing only: nothing is run.)
    #[test]
    fn docs_quickstart_command_lines_parse() {
        use clap::Parser;
        let doc = include_str!("../../docs/OCCLUMENCY-QUICKSTART.md");
        let (mut inside, mut n) = (false, 0);
        for line in doc.lines() {
            if line.starts_with("```sh step") {
                inside = true;
            } else if line.starts_with("```") {
                inside = false;
            } else if inside && line.starts_with("horcrux ") {
                let words: Vec<&str> = line.split_whitespace().collect();
                if let Err(e) = Cli::try_parse_from(words.iter().copied()) {
                    panic!("`{line}` in docs/OCCLUMENCY-QUICKSTART.md does not parse: {e}");
                }
                n += 1;
            }
        }
        assert!(
            n >= 20,
            "only {n} command lines found: did the markers change?"
        );
        // what a user cannot guess (found by the whole-path lane): the kernel needs the IOMMU on before `role preflight` says GO, and `apply` claims
        // no network card without --accept-network-loss
        assert!(
            doc.contains("intel_iommu=on"),
            "the guide must say how to turn the IOMMU on in the kernel"
        );
        assert!(
            doc.contains("--accept-network-loss"),
            "the guide must say that network cards are claimed only with --accept-network-loss"
        );
    }

    /// The registry (build.rs over commands/*.rs) lists every top-level command, in the
    /// order `horcrux --help` shows them. A new area appears at the end unless its file
    /// carries a `//! registry-order: N` line.
    #[test]
    fn registered_top_level_commands() {
        use clap::CommandFactory;
        let names: Vec<String> = Cli::command()
            .get_subcommands()
            .map(|c| c.get_name().to_string())
            .collect();
        let expected = [
            "datastore",
            "api",
            "ceph",
            "kernel",
            "versions",
            "version",
            "doctor",
            "role",
            "policy",
            "netvm",
            "measured",
            "svcvm",
            "power",
            "domain",
            "sandbox",
            "vm",
            "storage",
            "backup",
            "node",
            "cluster",
            "user",
            "ha",
            "migrate",
            "console",
            "monitor",
            "audit",
            "auth",
            "import",
            "inspect",
            "container",
            "snapshot",
            "clone",
            "replication",
            "nas",
            "plan",
            "apply",
            "export",
            "config",
            "update",
            "updates",
            "completions",
        ];
        assert_eq!(names, expected);
    }

    #[test]
    fn vm_exec_and_reset_parse() {
        let c = Cli::try_parse_from([
            "horcrux", "vm", "exec", "101", "-t", "9", "-e", "A=1", "--stdin", "-", "--",
            "/bin/sh", "-c", "echo hi",
        ])
        .unwrap();
        match c.command {
            Commands::Vm(commands::vm::Cmd::Vm {
                command:
                    commands::vm::VmCommands::Exec {
                        id,
                        timeout,
                        env,
                        stdin,
                        command,
                    },
            }) => {
                assert_eq!((id.as_str(), timeout), ("101", Some(9)));
                assert_eq!(env, vec!["A=1".to_string()]);
                assert_eq!(stdin.as_deref(), Some("-"));
                assert_eq!(command, vec!["/bin/sh", "-c", "echo hi"]);
            }
            _ => panic!("not vm exec"),
        }
        // a command is required
        assert!(Cli::try_parse_from(["horcrux", "vm", "exec", "101"]).is_err());
        assert!(Cli::try_parse_from(["horcrux", "vm", "reset", "101"]).is_ok());
    }

    /// `HORCRUX_INSECURE=1` used to be refused ("invalid value '1' for
    /// '--insecure' [possible values: true, false]"). Env access is
    /// process-wide, so every case runs in this one test.
    #[test]
    fn insecure_flag_and_env_accept_boolish_values() {
        let parse = || Cli::try_parse_from(["horcrux", "vm", "list"]).map(|c| c.insecure);
        std::env::remove_var("HORCRUX_INSECURE");
        assert!(!parse().unwrap());
        for (v, want) in [
            ("1", true),
            ("yes", true),
            ("true", true),
            ("on", true),
            ("0", false),
            ("no", false),
            ("false", false),
            ("off", false),
        ] {
            std::env::set_var("HORCRUX_INSECURE", v);
            assert_eq!(parse().unwrap(), want, "HORCRUX_INSECURE={v}");
        }
        std::env::remove_var("HORCRUX_INSECURE");
        assert!(
            Cli::try_parse_from(["horcrux", "--insecure", "vm", "list"])
                .unwrap()
                .insecure
        );
    }
}

//! The `horcrux-api` binary: everything lives in the `horcrux_api` library;
//! this only starts the server, or runs the host-integration command
//! `horcrux-api guests <stop|boot|status>` (see api/guest_state/agent.rs), or the
//! HA dead-man fence agent `horcrux-api ha-fence-agent` (api/ha_fence_agent.rs),
//! or `horcrux-api incus` (api/incus_instances.rs).

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    horcrux_common::buildinfo::mark_started();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("guests") {
        std::process::exit(horcrux_api::api::guest_state::agent::cli_main(&args[1..]).await);
    }
    if args.first().map(String::as_str) == Some("config-merge") {
        std::process::exit(horcrux_api::api::config_merge::cli_main(&args[1..]));
    }
    if args.first().map(String::as_str) == Some("update-policy") {
        std::process::exit(
            horcrux_api::api::system_admin::update_policy::cli_main(&args[1..]).await,
        );
    }
    #[cfg(any(feature = "lxd", feature = "incus"))]
    if args.first().map(String::as_str) == Some("incus") {
        std::process::exit(horcrux_api::api::incus_instances::cli_main(&args[1..]).await);
    }
    #[cfg(feature = "cluster")]
    if args.first().map(String::as_str) == Some("ha-fence-agent") {
        std::process::exit(horcrux_api::api::ha_fence_agent::agent_main().await);
    }
    if let Some(a) = args.first() {
        // The server takes no arguments: anything else is a mistyped
        // command, not a request to start (and fight over the database).
        let help = matches!(a.as_str(), "-h" | "--help" | "help");
        let usage = "usage: horcrux-api                      run the server (as root)\n       \
                     horcrux-api guests <stop|boot|status>   host power integration\n       \
                     horcrux-api ha-fence-agent              HA dead-man fence agent\n       \
                     horcrux-api config-merge [--dry-run|--revert|--status]   merge the shipped default config (horcrux config merge)\n       \
                     horcrux-api update-policy show|set ...   update track and policy (horcrux updates)";
        #[cfg(any(feature = "lxd", feature = "incus"))]
        let usage = format!(
            "{usage}\n       {}",
            horcrux_api::api::incus_instances::CLI_USAGE
        );
        if help {
            println!("{usage}");
            return Ok(());
        }
        eprintln!("horcrux-api: unknown argument {a:?}\n{usage}");
        std::process::exit(2);
    }
    horcrux_api::app::run().await
}

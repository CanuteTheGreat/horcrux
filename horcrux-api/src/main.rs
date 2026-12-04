//! The `horcrux-api` binary: everything lives in the `horcrux_api` library;
//! this only starts the server, or runs the host-integration command
//! `horcrux-api guests <stop|boot|status>` (see api/guest_state/agent.rs), or the
//! HA dead-man fence agent `horcrux-api ha-fence-agent` (api/ha_fence_agent.rs),
//! or the headless desktop session helper `horcrux-api desktop-session`
//! (desktop_session.rs, started by the node for the Horcrux Console).

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // the headless desktop session helper (Horcrux Console C6): a plain
    // process (PAM, fork as the user) before any runtime threads exist
    if args.first().map(String::as_str) == Some("desktop-session") {
        std::process::exit(horcrux_api::desktop_session::main(&args[1..]));
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run(args))
}

async fn run(args: Vec<String>) -> anyhow::Result<()> {
    if args.first().map(String::as_str) == Some("guests") {
        std::process::exit(horcrux_api::api::guest_state::agent::cli_main(&args[1..]).await);
    }
    #[cfg(feature = "cluster")]
    if args.first().map(String::as_str) == Some("ha-fence-agent") {
        std::process::exit(horcrux_api::api::ha_fence_agent::agent_main().await);
    }
    horcrux_api::app::run().await
}

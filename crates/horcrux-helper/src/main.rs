//! horcrux-helperd: the root helper daemon. `horcrux-helperd [--policy FILE]`.
use horcrux_helper::ops::Ctx;
use horcrux_helper::policy::{Policy, DEFAULT_POLICY_FILE};
use std::sync::Arc;

fn main() {
    tracing_subscriber::fmt().with_target(false).init();
    let mut file = std::path::PathBuf::from(DEFAULT_POLICY_FILE);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--policy" => file = args.next().unwrap_or_default().into(),
            other => {
                eprintln!("horcrux-helperd: unknown argument {other:?}; usage: horcrux-helperd [--policy FILE]");
                std::process::exit(2);
            }
        }
    }
    if !nix::unistd::geteuid().is_root() {
        eprintln!(
            "horcrux-helperd must run as root (it exists to do what the API account may not)"
        );
        std::process::exit(1);
    }
    let policy = match Policy::load(&file, 0) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("horcrux-helperd: policy: {e}");
            std::process::exit(1);
        }
    };
    let ctx = Arc::new(Ctx::new(policy));
    let l = match horcrux_helper::server::bind(&ctx) {
        Ok(l) => l,
        Err(e) => {
            eprintln!(
                "horcrux-helperd: socket {}: {e}",
                ctx.policy.socket.display()
            );
            std::process::exit(1);
        }
    };
    tracing::info!(socket = %ctx.policy.socket.display(), "horcrux-helperd ready");
    if let Err(e) = horcrux_helper::server::serve(l, ctx) {
        eprintln!("horcrux-helperd: {e}");
        std::process::exit(1);
    }
}

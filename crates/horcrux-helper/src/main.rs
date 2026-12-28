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
    // files the helper makes for others to read (pidfiles) must not depend on how the init system set the umask
    nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o022));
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
    horcrux_isolate::set_sidecar_root(policy.sidecar_dir.clone());
    // the API records how each start went (`isolation::note`): that one directory belongs to it, the ledgers beside it stay root's
    if let Some((uid, gid)) = policy.api {
        let status = policy.sidecar_dir.join(".isolation/status");
        if std::fs::create_dir_all(&status).is_ok() {
            let _ = std::os::unix::fs::chown(&status, Some(uid), Some(gid));
        }
        // the API's own per-VM files (console state) while it has no root: `<sidecar dir>/api`
        let api = policy.sidecar_dir.join("api");
        if std::fs::create_dir_all(&api).is_ok() {
            let _ = std::os::unix::fs::chown(&api, Some(uid), Some(gid));
        }
    }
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

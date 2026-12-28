//! horcrux-relay: see the crate docs. Started by the init system as an
//! unprivileged account; it only ever talks to descriptors horcrux-api hands
//! it. `horcrux-relay [--socket PATH] [--allow-uid N]`.
use horcrux_relay::server;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use tokio::net::UnixListener;
use tracing::info;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    // least privilege without a helper program: no_new_privs for this process and everything it starts (the OpenRC script used setpriv, which not every install has)
    // SAFETY: prctl(2) with integer arguments only
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        eprintln!(
            "cannot set no_new_privs: {}",
            std::io::Error::last_os_error()
        );
        std::process::exit(1);
    }
    let mut socket = PathBuf::from("/run/horcrux-relay/relay.sock");
    // Only root (the API) may hand over a descriptor; tests add their own uid.
    let mut allowed: Vec<u32> = vec![0];
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--socket" => socket = args.next().expect("--socket PATH").into(),
            "--allow-uid" => allowed.push(args.next().and_then(|v| v.parse().ok()).expect("uid")),
            _ => {
                eprintln!("usage: horcrux-relay [--socket PATH] [--allow-uid N]");
                std::process::exit(2);
            }
        }
    }
    let _ = std::fs::remove_file(&socket);
    let listener = match UnixListener::bind(&socket) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("cannot bind {}: {e}", socket.display());
            std::process::exit(1);
        }
    };
    let _ = std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600));
    let uid = nix::unistd::getuid().as_raw();
    info!(
        "horcrux-relay listening on {} as uid {uid}",
        socket.display()
    );
    if uid == 0 && std::env::var_os("HORCRUX_RELAY_ALLOW_ROOT").is_none() {
        eprintln!("refusing to run as root (set HORCRUX_RELAY_ALLOW_ROOT=1 to override)");
        std::process::exit(1);
    }
    server::serve(listener, allowed).await;
}

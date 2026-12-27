//! The net VM supervisor daemon (OpenRC `horcrux-netvm` / systemd `horcrux-netvm.service` run this).
//! Exits 0 and does nothing when the host has no `/etc/horcrux/occlumency/netvm.toml` or it says `enabled = false`: a host that did not choose the
//! role pays nothing (the service is only enabled by `horcrux netvm setup`).
fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| horcrux_netvm::config::CONFIG_PATH.to_string());
    match horcrux_netvm::real::run(&path) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("horcrux-netvmd: {e}");
            std::process::exit(
                if e.contains("does not exist") || e.contains("enabled is false") {
                    0
                } else {
                    1
                },
            );
        }
    }
}

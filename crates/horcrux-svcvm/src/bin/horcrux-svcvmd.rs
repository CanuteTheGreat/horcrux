//! The USB/audio service VM supervisor daemon (OpenRC `horcrux-svcvm` / systemd `horcrux-svcvm.service` run `horcrux svcvm run`, which is this).
//! Exits 0 and does nothing when the host has no `/etc/horcrux/occlumency/svcvm.toml` or it enables neither VM.
fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| horcrux_svcvm::config::CONFIG_PATH.to_string());
    if let Err(e) = horcrux_svcvm::real::run(&path) {
        eprintln!("horcrux-svcvmd: {e}");
        std::process::exit(
            if e.contains("does not exist") || e.contains("nothing to do") {
                0
            } else {
                1
            },
        );
    }
}

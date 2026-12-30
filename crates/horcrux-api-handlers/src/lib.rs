//! HTTP handler modules split out of `horcrux-api` (2026-12-30).
//!
//! Why a second crate: rustc needed 5.4 GB (dev) to 5.8 GB (release, Build-1) for the single `horcrux_api` crate of ~108k lines
//! and ~245k monomorphized axum/serde items, 6.5 GiB on the HOGSMEADE guests, in job containers of 6-7 GiB; every crate-level
//! cut lowers the compile peak of each job. `ci/rustc-peak.py` fails a job above 6 GB (check `rustc-peak-budget`).
//! The modules here keep their code unchanged: `crate::vm`, `crate::db`, `crate::error`, `crate::AppState` ... resolve through the
//! same re-exports as in `horcrux-api`, and `horcrux_api::api::<module>` re-exports each of them (api/mod.rs).
#![allow(dead_code)]

pub use horcrux_auth::audit;
pub use horcrux_auth::auth;
pub use horcrux_auth::middleware;
pub use horcrux_auth::tls;
pub use horcrux_auth::websocket;
#[cfg(feature = "backup")]
pub use horcrux_backup::backup;
pub use horcrux_cluster::cluster;
#[cfg(feature = "cluster")]
pub use horcrux_cluster::ha;
pub use horcrux_cluster::migration;
pub use horcrux_container::container;
pub use horcrux_core::config;
pub use horcrux_core::db;
pub use horcrux_core::encryption;
pub use horcrux_core::error;
pub use horcrux_core::features;
pub use horcrux_core::logging;
pub use horcrux_core::secrets;
pub use horcrux_core::settings;
pub use horcrux_core::validation;
pub use horcrux_core::web_settings;
#[cfg(feature = "kubernetes")]
pub use horcrux_k8s::kubernetes;
pub use horcrux_monitoring::alerts;
pub use horcrux_monitoring::metrics;
pub use horcrux_monitoring::metrics_explorer;
pub use horcrux_monitoring::monitoring;
pub use horcrux_monitoring::notification_channels;
pub use horcrux_monitoring::notification_matchers;
pub use horcrux_monitoring::observability;
pub use horcrux_monitoring::prometheus;
pub use horcrux_monitoring::webhooks;
pub use horcrux_sdn::firewall;
pub use horcrux_sdn::sdn;
pub use horcrux_storage::cloudinit;
pub use horcrux_storage::storage;
pub use horcrux_storage::template;
pub use horcrux_vm::console;
pub use horcrux_vm::domain;
pub use horcrux_vm::gpu;
pub use horcrux_vm::vm;

pub mod state;
pub use state::AppState;
pub mod handlers;
pub mod init;

/// Capability probes shared by unit tests that need the sandbox to behave
/// like a normal Linux box.
#[cfg(test)]
pub mod test_env {
    /// True when this process may signal its own child. Some CI job
    /// containers (rw-man-03 burst runner: `docker exec` processes carry the
    /// AppArmor label `docker-default//&unconfined`) deny EVERY signal, even
    /// SIGKILL from root to its own child (EACCES/EPERM), so tests that assert a
    /// kill took effect cannot say anything there. A test that needs it
    /// calls this first and, if false, prints why and returns; the
    /// assertions stay untouched everywhere signals work.
    pub fn can_signal_own_children() -> bool {
        let Ok(mut c) = std::process::Command::new("sleep").arg("30").spawn() else {
            return true; // cannot probe: run the real assertions
        };
        // The denial applies once the child has exec'd into its own AppArmor
        // label; before that (still our forked image) a kill succeeds, so
        // wait for the exec first.
        for _ in 0..150 {
            let cmd = std::fs::read(format!("/proc/{}/cmdline", c.id())).unwrap_or_default();
            if cmd.starts_with(b"sleep") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let r = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(c.id() as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
        let _ = c.kill();
        let _ = c.wait();
        match r {
            Err(nix::errno::Errno::EPERM | nix::errno::Errno::EACCES) => {
                eprintln!(
                    "SKIPPED (sandbox): kill(2) of our own child is denied (EPERM/EACCES) \
                     (AppArmor/seccomp denies signals in this container)"
                );
                false
            }
            _ => true,
        }
    }
}

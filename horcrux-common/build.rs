//! The ONE place build identity enters the binaries (module `buildinfo`).
//!
//! Reads three environment variables set by whoever builds (CI, the image build, an ebuild):
//!   HORCRUX_BUILD_COMMIT   git commit, 7..40 lowercase hex digits
//!   HORCRUX_BUILD_EPOCH    commit time, UTC seconds since 1970 (never the wall clock of the build)
//!   HORCRUX_BUILD_CHANNEL  `release` or `daily`
//! Anything missing or malformed becomes the literal `unknown`. This script never runs git and never
//! reads the clock, so the same sources and the same variables always give the same binary (ebuild
//! builds stay reproducible).
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for (key, ok) in [
        ("HORCRUX_BUILD_COMMIT", valid_commit as fn(&str) -> bool),
        ("HORCRUX_BUILD_EPOCH", valid_epoch),
        ("HORCRUX_BUILD_CHANNEL", valid_channel),
    ] {
        println!("cargo:rerun-if-env-changed={key}");
        let value = match std::env::var(key) {
            Ok(v) if v.trim().is_empty() => "unknown".to_string(),
            Ok(v) if ok(v.trim()) => v.trim().to_string(),
            Ok(v) => {
                println!("cargo:warning={key}={v:?} is not valid, using \"unknown\"");
                "unknown".to_string()
            }
            Err(_) => "unknown".to_string(),
        };
        println!("cargo:rustc-env={key}={value}");
    }
}

fn valid_commit(v: &str) -> bool {
    (7..=40).contains(&v.len()) && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_epoch(v: &str) -> bool {
    !v.is_empty() && v.len() <= 12 && v.bytes().all(|b| b.is_ascii_digit())
}

fn valid_channel(v: &str) -> bool {
    matches!(v, "release" | "daily")
}

//! A node that replaces packages in the background (horcrux-autoupdate, the post-sync hook) must never fail a job with an internal error
//! because a helper program (qemu-img, qemu-system-*, tar, zstd ...) cannot load a library for a moment. The update itself is fixed not to
//! leave such a gap (horcrux-restore-dev installs a library before its users); this is the second line of defence, also for a node that
//! was interrupted half way: a helper that dies with "error while loading shared libraries" is started again for a while, and when the
//! library does not come back the caller gets a plain message that says what is going on and what to do, never "INTERNAL_ERROR".
use std::io;
use std::process::Output;
use std::time::{Duration, Instant};

/// Written by horcrux-autoupdate / horcrux-restore-dev while they change packages (one line of text, removed afterwards).
pub const MARKER: &str = "/run/horcrux-package-update";
const DEFAULT_WAIT_SECS: u64 = 600;
const DEFAULT_STEP_SECS: u64 = 10;

/// True when a helper died because the dynamic loader could not find one of its libraries (exit 127 with the loader's own message).
pub fn loader_failure(code: Option<i32>, stderr: &str) -> bool {
    stderr.contains("error while loading shared libraries")
        || (code == Some(127) && stderr.contains("cannot open shared object file"))
}

/// The line the package update left in [`MARKER`], when it is running now.
pub fn update_running() -> Option<String> {
    let t = std::fs::read_to_string(MARKER).ok()?;
    let t = t.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// The plain-words message for a job that could not run because a library is missing.
pub fn gap_message(prog: &str, stderr: &str) -> String {
    let lib = stderr
        .split("error while loading shared libraries:")
        .nth(1)
        .and_then(|r| r.split(':').next())
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| format!(" ({l})"))
        .unwrap_or_default();
    let why = match update_running() {
        Some(what) => format!("this node is updating its software packages right now ({what})"),
        None => "a software package update on this node did not finish or left a library out"
            .to_string(),
    };
    format!(
        "'{prog}' cannot start: a library it needs is missing{lib}; {why}. Nothing was changed. \
         Try again in a few minutes; if it keeps failing run `horcrux-restore-dev` as root (it repairs missing libraries)"
    )
}

fn waits() -> (Duration, Duration) {
    let get = |k: &str, d: u64| {
        Duration::from_secs(
            std::env::var(k)
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(d),
        )
    };
    (
        get("HORCRUX_LIBRARY_GAP_WAIT_SECS", DEFAULT_WAIT_SECS),
        get("HORCRUX_LIBRARY_GAP_STEP_SECS", DEFAULT_STEP_SECS),
    )
}

/// Run `f` (blocking: call it from spawn_blocking) and run it again while the helper fails only because a library is missing, for at most
/// HORCRUX_LIBRARY_GAP_WAIT_SECS (default 10 minutes, every 10 s). Returns the last result: the caller turns a remaining loader failure
/// into [`gap_message`].
pub fn retry_on_loader_gap<F: FnMut() -> io::Result<Output>>(
    prog: &str,
    mut f: F,
) -> io::Result<Output> {
    let (wait, step) = waits();
    let start = Instant::now();
    let mut warned = false;
    loop {
        let out = f()?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.success()
            || !loader_failure(out.status.code(), &stderr)
            || start.elapsed() >= wait
        {
            return Ok(out);
        }
        if !warned {
            warned = true;
            eprintln!(
                "horcrux: {prog} cannot load a library right now (package update in progress?), retrying every {}s for up to {}s",
                step.as_secs(),
                wait.as_secs()
            );
        }
        std::thread::sleep(step);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    fn out(code: i32, err: &str) -> Output {
        Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: vec![],
            stderr: err.as_bytes().to_vec(),
        }
    }
    const GAP: &str = "qemu-img: error while loading shared libraries: libnghttp3.so.9: cannot open shared object file: No such file or directory";

    #[test]
    fn recognises_the_loader_message_and_nothing_else() {
        assert!(loader_failure(Some(127), GAP));
        assert!(loader_failure(
            Some(1),
            "x: error while loading shared libraries: libz.so.1: cannot open"
        ));
        assert!(!loader_failure(
            Some(1),
            "qemu-img: Could not open 'a.qcow2'"
        ));
        assert!(!loader_failure(Some(127), "sh: foo: not found"));
    }

    #[test]
    fn message_names_the_library_and_the_action() {
        let m = gap_message("qemu-img", GAP);
        assert!(
            m.contains("libnghttp3.so.9") && m.contains("Try again in a few minutes"),
            "{m}"
        );
        assert!(!m.contains("INTERNAL"));
    }

    // one test: the wait/step come from process-wide environment variables
    #[test]
    fn retries_until_the_library_is_back_and_gives_up_cleanly() {
        std::env::set_var("HORCRUX_LIBRARY_GAP_WAIT_SECS", "30");
        std::env::set_var("HORCRUX_LIBRARY_GAP_STEP_SECS", "0");
        let mut n = 0;
        let o = retry_on_loader_gap("qemu-img", || {
            n += 1;
            Ok(if n < 4 { out(127, GAP) } else { out(0, "") })
        })
        .unwrap();
        assert!(o.status.success());
        assert_eq!(n, 4);

        let mut m = 0;
        retry_on_loader_gap("qemu-img", || {
            m += 1;
            Ok(out(1, "qemu-img: Could not open"))
        })
        .unwrap();
        assert_eq!(m, 1, "a real error is not retried");

        std::env::set_var("HORCRUX_LIBRARY_GAP_WAIT_SECS", "0");
        let mut k = 0;
        let o = retry_on_loader_gap("qemu-img", || {
            k += 1;
            Ok(out(127, GAP))
        })
        .unwrap();
        assert_eq!((k, o.status.code()), (1, Some(127)));
    }
}

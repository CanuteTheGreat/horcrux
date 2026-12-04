//! The Horcrux printer on Linux guests: a CUPS queue (`print_printer_name`,
//! default `Horcrux`) on the `horcrux:/` backend shipped with the tools
//! (`/usr/lib/cups/backend/horcrux`) and a PPD that has CUPS turn every
//! job into PDF (cups-filters). The backend leaves each finished job in
//! `print_spool`; the file module sends it to the viewer.
use crate::config::Config;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Where the tools' CUPS backend is installed (Debian/Fedora/Alpine
/// packages; Gentoo uses CUPS's libexec directory).
pub const BACKENDS: [&str; 2] = [
    "/usr/lib/cups/backend/horcrux",
    "/usr/libexec/cups/backend/horcrux",
];
pub const PPD: &str = "/usr/share/horcrux-guest-tools/horcrux-printer.ppd";

fn quiet(c: &mut Command) -> bool {
    c.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// The spool when the printer works here: CUPS present, our backend
/// installed, the queue added (added now when missing).
pub fn ensure(cfg: &Config) -> Option<PathBuf> {
    if !cfg.print
        || !BACKENDS.iter().any(|b| Path::new(b).exists())
        || !super::session::which("lpadmin")
    {
        return None;
    }
    let spool = PathBuf::from(&cfg.print_spool);
    if std::fs::create_dir_all(&spool).is_err() {
        return None;
    }
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&spool, std::fs::Permissions::from_mode(0o700));
    }
    let name = &cfg.print_printer_name;
    if !quiet(Command::new("lpstat").args(["-v", name])) {
        let mut c = Command::new("lpadmin");
        c.args([
            "-p",
            name,
            "-E",
            "-v",
            "horcrux:/",
            "-D",
            "Horcrux Console printer",
        ]);
        c.args(["-L", "Prints to the Horcrux Console viewer"]);
        if Path::new(PPD).exists() {
            c.args(["-P", PPD]);
        }
        c.args(["-o", "printer-is-shared=false"]);
        if !quiet(&mut c) {
            eprintln!("print: lpadmin could not add the {name} printer (is CUPS running?)");
            return None;
        }
    }
    Some(spool)
}

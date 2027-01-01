//! Publish a shell fixture without ever opening the public name for writing.
use std::{io::Write, os::unix::fs::PermissionsExt, path::Path, process::Command};

pub fn install(path: &Path, body: impl AsRef<str>) {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap()).unwrap();
    let body = body.as_ref().strip_prefix("#!/bin/sh\n").unwrap();
    writeln!(
        file,
        "#!/bin/sh\n[ \"$HX_FIXTURE_PROBE\" = 1 ] && exit 0\n{body}"
    )
    .unwrap();
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o755))
        .unwrap();
    let closed = file.into_temp_path();
    closed.persist(path).unwrap();

    // A concurrent fork can retain the writable descriptor until exec, even
    // across rename. Once exec succeeds no writer remains. Never run the
    // fixture body in the probe or replay a tool that actually started.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match Command::new(path)
            .env_clear()
            .env("HX_FIXTURE_PROBE", "1")
            .status()
        {
            Err(e)
                if e.raw_os_error() == Some(nix::libc::ETXTBSY)
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::yield_now()
            }
            result => {
                assert!(result.unwrap().success());
                return;
            }
        }
    }
}

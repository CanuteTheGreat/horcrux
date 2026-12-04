//! Headless file transfer checks (`--files-list`, `--upload`, `--download`,
//! `--wait-print`): parsing of the command line values and the entries of
//! the JSON report's `files` object (CI e2e and diagnostics).
use horcrux_console_client::files::FileEvent;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// `LOCAL:GUESTDIR`: the guest folder is after the last colon, so a
/// Windows path (`C:\files\a.bin:Downloads`) works.
pub fn parse_upload(spec: &str) -> Result<(PathBuf, String), String> {
    let (local, dir) = spec
        .rsplit_once(':')
        .ok_or_else(|| format!("--upload {spec}: expected LOCAL:GUESTDIR"))?;
    if local.is_empty() {
        return Err(format!("--upload {spec}: no local file"));
    }
    Ok((PathBuf::from(local), dir.trim_matches('/').to_string()))
}

/// `GUESTPATH:LOCALDIR`: the guest path is before the first colon, so a
/// Windows folder (`docs/a.txt:C:\downloads`) works.
pub fn parse_download(spec: &str) -> Result<(String, PathBuf), String> {
    let (path, dir) = spec
        .split_once(':')
        .ok_or_else(|| format!("--download {spec}: expected GUESTPATH:LOCALDIR"))?;
    if path.trim_matches('/').is_empty() || dir.is_empty() {
        return Err(format!("--download {spec}: expected GUESTPATH:LOCALDIR"));
    }
    Ok((path.trim_matches('/').to_string(), PathBuf::from(dir)))
}

pub fn sha256_file(p: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut f = std::fs::File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

pub fn listing_entry(ev: Option<&FileEvent>) -> Value {
    match ev {
        Some(FileEvent::Listing {
            path,
            root,
            entries,
            error,
            ..
        }) => json!({"path": path, "root": root, "entries": entries, "error": error}),
        _ => json!({"path": null, "root": null, "entries": [], "error": "no listing came"}),
    }
}

fn failure(ev: Option<&FileEvent>) -> Option<String> {
    match ev {
        Some(FileEvent::Failed { error, .. }) => Some(error.clone()),
        Some(FileEvent::Done { .. }) => None,
        _ => Some("timeout".into()),
    }
}

/// One upload: where it is in the guest, how many bytes, how long.
pub fn upload_entry(local: &Path, ev: Option<&FileEvent>, secs: f64) -> Value {
    let (guest_path, bytes) = match ev {
        Some(FileEvent::Done { path, size, .. }) => (Some(path.clone()), *size),
        _ => (None, 0),
    };
    json!({
        "local": local.to_string_lossy(),
        "guest_path": guest_path,
        "bytes": bytes,
        "secs": secs,
        "error": failure(ev),
    })
}

/// One download: the local file, its size and SHA-256 (read back from
/// the disk, not from the transfer).
pub fn download_entry(guest_path: &str, ev: Option<&FileEvent>, secs: f64) -> Value {
    let local = match ev {
        Some(FileEvent::Done { path, .. }) => Some(path.clone()),
        _ => None,
    };
    let mut error = failure(ev);
    let (mut bytes, mut sha) = (0u64, None);
    if let Some(l) = &local {
        match std::fs::metadata(l)
            .map_err(|e| e.to_string())
            .and_then(|m| Ok((m.len(), sha256_file(Path::new(l))?)))
        {
            Ok((n, h)) => {
                bytes = n;
                sha = Some(h);
            }
            Err(e) => error = error.or(Some(e)),
        }
    }
    json!({
        "guest_path": guest_path,
        "local": local,
        "bytes": bytes,
        "sha256": sha,
        "secs": secs,
        "error": error,
    })
}

pub fn print_entry(ev: &FileEvent) -> Value {
    match ev {
        FileEvent::Print {
            name,
            size,
            mime,
            path,
            ..
        } => json!({"name": name, "path": path, "size": size, "mime": mime}),
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs() {
        assert_eq!(
            parse_upload("/tmp/a.bin:Downloads").unwrap(),
            (PathBuf::from("/tmp/a.bin"), "Downloads".into())
        );
        assert_eq!(
            parse_upload("C:\\files\\a.bin:/in/").unwrap(),
            (PathBuf::from("C:\\files\\a.bin"), "in".into())
        );
        assert_eq!(parse_upload("/tmp/a:").unwrap().1, "");
        assert!(parse_upload("nocolon").is_err() && parse_upload(":x").is_err());
        assert_eq!(
            parse_download("docs/a.txt:/tmp/dl").unwrap(),
            ("docs/a.txt".into(), PathBuf::from("/tmp/dl"))
        );
        assert_eq!(
            parse_download("a.txt:C:\\dl").unwrap(),
            ("a.txt".into(), PathBuf::from("C:\\dl"))
        );
        assert!(parse_download("a.txt").is_err() && parse_download(":x").is_err());
        assert!(parse_download("a.txt:").is_err());
    }

    #[test]
    fn report_entries() {
        let dir = std::env::temp_dir().join(format!("hxc-filesrun-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("x.txt");
        std::fs::write(&f, b"abc").unwrap();
        // sha256("abc")
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256_file(&f).unwrap(), abc);
        let done = FileEvent::Done {
            id: 1,
            up: false,
            name: "x.txt".into(),
            size: 3,
            path: f.to_string_lossy().into(),
        };
        let d = download_entry("docs/x.txt", Some(&done), 0.5);
        assert_eq!(d["sha256"], abc);
        assert_eq!(d["bytes"], 3);
        assert_eq!(d["guest_path"], "docs/x.txt");
        assert!(d["error"].is_null());
        // a file that vanished is an error, not a silent zero
        std::fs::remove_file(&f).unwrap();
        let d = download_entry("docs/x.txt", Some(&done), 0.5);
        assert!(d["error"].is_string() && d["sha256"].is_null());
        let _ = std::fs::remove_dir_all(&dir);
        let failed = FileEvent::Failed {
            id: 2,
            name: "n".into(),
            error: "no such file".into(),
        };
        let d = download_entry("n", Some(&failed), 1.0);
        assert_eq!(d["error"], "no such file");
        assert!(d["local"].is_null());
        assert_eq!(download_entry("n", None, 1.0)["error"], "timeout");
        let up = FileEvent::Done {
            id: 3,
            up: true,
            name: "a.bin".into(),
            size: 2 << 20,
            path: "Downloads/a.bin".into(),
        };
        let u = upload_entry(Path::new("/tmp/a.bin"), Some(&up), 2.0);
        assert_eq!(u["guest_path"], "Downloads/a.bin");
        assert_eq!(u["bytes"], 2 << 20);
        assert_eq!(u["local"], "/tmp/a.bin");
        assert!(u["error"].is_null());
        assert_eq!(
            upload_entry(Path::new("/x"), Some(&failed), 0.1)["error"],
            "no such file"
        );
        let l = listing_entry(Some(&FileEvent::Listing {
            req: 1,
            path: "".into(),
            root: "/root".into(),
            entries: json!([{"name": "docs", "dir": true}]),
            error: None,
        }));
        assert_eq!(l["root"], "/root");
        assert_eq!(l["entries"][0]["name"], "docs");
        assert!(listing_entry(None)["error"].is_string());
        let p = print_entry(&FileEvent::Print {
            id: 9,
            name: "j.pdf".into(),
            size: 1234,
            mime: "application/pdf".into(),
            path: "/tmp/j.pdf".into(),
        });
        assert_eq!(p["size"], 1234);
        assert_eq!(p["mime"], "application/pdf");
        assert_eq!(p["name"], "j.pdf");
    }
}

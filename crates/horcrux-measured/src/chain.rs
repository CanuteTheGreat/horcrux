//! The boot chain on disk: the EFI system partition's files (fingerprinted at every boot, compared before the next one) and what a new shim will measure.
//!
//! Why: a boot loader or shim that is rewritten on disk (a package update, `grub-install --removable`, a firmware tool) changes what the NEXT boot measures into PCR 7,
//! while the running system still unseals fine (the PCRs have not changed yet). Measured on a real old install: shim extends PCR 7 with its `SbatLevel`; replace shim by
//! plain GRUB and that event is gone, so the sealed key no longer matches and the vault stays locked (docs/OCCLUMENCY-MEASURED.md).
use crate::{state, Result};
use ring::digest;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const MAX_FILES: usize = 4000;
const MAX_FILE: u64 = 64 << 20;

/// The EFI system partition: `HORCRUX_MEASURED_ESP`, else the first of /boot/efi, /efi, /boot that has an EFI directory.
pub fn esp() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("HORCRUX_MEASURED_ESP") {
        return Some(PathBuf::from(p));
    }
    ["/boot/efi", "/efi", "/boot"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.join("EFI").is_dir())
}

fn sha256_file(p: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(p)?;
    let mut c = digest::Context::new(&digest::SHA256);
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        c.update(&buf[..n]);
    }
    Ok(hex::encode(c.finish().as_ref()))
}

/// path (relative to the ESP) -> sha256 of every regular file under EFI/ (case of the names kept as the FAT driver shows them)
pub fn fingerprint(esp: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![esp.join("EFI")];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(m) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if m.is_dir() {
                stack.push(p);
            } else if m.is_file() && m.len() <= MAX_FILE && out.len() < MAX_FILES {
                if let (Ok(h), Ok(rel)) = (sha256_file(&p), p.strip_prefix(esp)) {
                    out.insert(rel.to_string_lossy().into_owned(), h);
                }
            }
        }
    }
    out
}

/// what was on the ESP at the boot that is running now (written by the boot service at every start)
pub fn recorded(dir: &Path) -> Option<BTreeMap<String, String>> {
    serde_json::from_slice(&std::fs::read(dir.join("boot-chain.json")).ok()?).ok()
}

pub fn record(dir: &Path, fp: &BTreeMap<String, String>) -> Result<()> {
    state::write_atomic(
        &dir.join("boot-chain.json"),
        serde_json::to_string_pretty(fp)?.as_bytes(),
        0o600,
    )
}

/// the files that changed (added, removed, different) between two fingerprints
pub fn changed(old: &BTreeMap<String, String>, new: &BTreeMap<String, String>) -> Vec<String> {
    let mut v: Vec<String> = new
        .iter()
        .filter(|(k, h)| old.get(*k) != Some(h))
        .map(|(k, _)| k.clone())
        .collect();
    v.extend(
        old.keys()
            .filter(|k| !new.contains_key(*k))
            .map(|k| format!("{k} (removed)")),
    );
    v
}

/// The SBAT revocation levels a shim carries (`sbat,1,2022052400\n` plus optional `grub,2\n` lines): every NUL-delimited string of the file whose first line is
/// `sbat,<digits>,<digits>`. The SBAT metadata every EFI binary carries (`sbat,1,SBAT Version,sbat,1,...`) is not a level and does not match. The section is not
/// looked up by name: its name is longer than the 8 characters a PE section name holds, and how a linker stores it varies.
pub fn sbat_levels(pe: &[u8]) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = vec![];
    if pe.get(..2) != Some(b"MZ") {
        return out;
    }
    let mut i = 0;
    while i + 5 <= pe.len() && out.len() < 8 {
        let Some(at) = pe[i..].windows(5).position(|w| w == b"sbat,") else {
            break;
        };
        let start = i + at;
        let end = pe[start..]
            .iter()
            .position(|b| *b == 0)
            .map(|n| start + n)
            .unwrap_or(pe.len());
        let s = &pe[start..end.min(start + 512)];
        let first = s.split(|b| *b == b'\n').next().unwrap_or(&[]);
        let mut f = first.split(|b| *b == b',');
        let ok = f.next() == Some(b"sbat")
            && f.next()
                .is_some_and(|x| !x.is_empty() && x.iter().all(u8::is_ascii_digit))
            && f.next()
                .is_some_and(|x| !x.is_empty() && x.iter().all(u8::is_ascii_digit))
            && f.next().is_none()
            && s.len() > first.len(); // ends in a newline
        if ok && !out.iter().any(|x| x == s) {
            out.push(s.to_vec());
        }
        i = start + 5;
    }
    out
}

/// SBAT levels any possible first-stage loader on the ESP could write (BOOTX64.EFI and every shim*.efi); empty when none of them is a shim with a level table
pub fn loader_levels(esp: &Path, fp: &BTreeMap<String, String>) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = vec![];
    for rel in fp.keys() {
        let low = rel.to_ascii_lowercase();
        let base = low.rsplit('/').next().unwrap_or("");
        if base == "bootx64.efi" || (base.starts_with("shim") && base.ends_with(".efi")) {
            if let Ok(b) = std::fs::read(esp.join(rel)) {
                for l in sbat_levels(&b) {
                    if !out.contains(&l) {
                        out.push(l);
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn pe(body: &[u8]) -> Vec<u8> {
        let mut b = b"MZ".to_vec();
        b.extend(vec![0u8; 62]);
        b.extend(body);
        b
    }

    #[test]
    fn levels_are_level_strings_not_sbat_metadata() {
        let img = pe(b"junk\0sbat,1,SBAT Version,sbat,1,https://example\nshim,2,UEFI shim\n\0\x0c\0\0\0sbat,1,2021030218\n\0sbat,1,2022052400\ngrub,2\n\0tail");
        assert_eq!(
            sbat_levels(&img),
            vec![
                b"sbat,1,2021030218\n".to_vec(),
                b"sbat,1,2022052400\ngrub,2\n".to_vec()
            ]
        );
        // not a PE, no newline, a letter in the date: nothing
        assert!(sbat_levels(b"sbat,1,2021030218\n\0").is_empty());
        assert!(sbat_levels(&pe(b"sbat,1,2021030218\0")).is_empty());
        assert!(sbat_levels(&pe(b"sbat,1,20210x\n\0")).is_empty());
        for n in 0..img.len() {
            let _ = sbat_levels(&img[..n]);
        }
    }

    #[test]
    fn fingerprint_and_changes() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("EFI/BOOT")).unwrap();
        std::fs::write(t.path().join("EFI/BOOT/BOOTX64.EFI"), b"shim").unwrap();
        std::fs::write(t.path().join("EFI/BOOT/grubx64.efi"), b"grub").unwrap();
        let a = fingerprint(t.path());
        assert_eq!(a.len(), 2);
        assert!(changed(&a, &a).is_empty());
        std::fs::write(t.path().join("EFI/BOOT/BOOTX64.EFI"), b"plain grub").unwrap();
        std::fs::remove_file(t.path().join("EFI/BOOT/grubx64.efi")).unwrap();
        let b = fingerprint(t.path());
        let c = changed(&a, &b);
        assert_eq!(
            c,
            vec![
                "EFI/BOOT/BOOTX64.EFI".to_string(),
                "EFI/BOOT/grubx64.efi (removed)".to_string()
            ]
        );
        let d = tempfile::tempdir().unwrap();
        record(d.path(), &a).unwrap();
        assert_eq!(recorded(d.path()).unwrap(), a);
    }
}

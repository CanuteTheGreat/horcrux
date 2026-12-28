//! The trust label: stored and signed on the host, never taken from a guest.
//!
//! The key lives in `<domains dir>/label.key` (32 random bytes, mode 0600,
//! owned by the manager's account). A guest's QEMU runs as its own account
//! with access to exactly the paths on its command line, so it can read
//! neither this key nor the database. The signature makes a record that was
//! edited outside this code (database edit, restored backup of another
//! node) show as unverified instead of drawing a colour.
use hmac::{Hmac, Mac};
use horcrux_common::domain::{Domain, SignedLabel};
use horcrux_common::{Error, Result};
use sha2::Sha256;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct Key([u8; 32]);

impl Key {
    pub fn from_bytes(b: [u8; 32]) -> Self {
        Key(b)
    }

    /// Read the key, creating it on first use. A key file that is not mode
    /// 0600 or not 32 bytes is refused, never silently replaced (replacing
    /// it would make every stored label unverified).
    pub fn load_or_create(path: &Path) -> Result<Self> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if !meta.file_type().is_file() || meta.permissions().mode() & 0o077 != 0 {
                    return Err(Error::System(format!(
                        "{} must be a regular file with mode 0600",
                        path.display()
                    )));
                }
                let raw = std::fs::read(path).map_err(|e| Error::System(e.to_string()))?;
                let b: [u8; 32] = raw.try_into().map_err(|_| {
                    Error::System(format!("{} is not a 32 byte key", path.display()))
                })?;
                Ok(Key(b))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                use rand::RngCore;
                let mut b = [0u8; 32];
                rand::rngs::OsRng.fill_bytes(&mut b);
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| Error::System(e.to_string()))?;
                    // the key's directory is this account's alone
                    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                        .map_err(|e| Error::System(e.to_string()))?;
                }
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(path)
                    .map_err(|e| Error::System(format!("{}: {e}", path.display())))?;
                f.write_all(&b).map_err(|e| Error::System(e.to_string()))?;
                f.sync_all().map_err(|e| Error::System(e.to_string()))?;
                Ok(Key(b))
            }
            Err(e) => Err(Error::System(format!("{}: {e}", path.display()))),
        }
    }

    pub fn sign(&self, d: &Domain) -> String {
        let mut m = HmacSha256::new_from_slice(&self.0).expect("hmac accepts any key length");
        m.update(&d.signed_bytes());
        hex::encode(m.finalize().into_bytes())
    }

    pub fn seal(&self, d: &mut Domain) {
        d.sig = self.sign(d);
    }

    pub fn verify(&self, d: &Domain) -> bool {
        let want = self.sign(d);
        want.as_bytes().ct_eq(d.sig.as_bytes()).into()
    }

    /// The label a viewer may draw. Colour and text come from the verified
    /// record; an unverified record yields a label that says so in red.
    pub fn viewer_label(&self, d: &Domain) -> SignedLabel {
        use horcrux_common::domain::{Class, Trust};
        if self.verify(d) {
            SignedLabel {
                domain_id: d.id.clone(),
                name: d.name.clone(),
                class: d.class,
                trust: d.label.trust,
                colour: d.label.trust.colour().into(),
                on_colour: d.label.trust.on_colour().into(),
                text: d.label.text.clone(),
                sig: d.sig.clone(),
                verified: true,
            }
        } else {
            SignedLabel {
                domain_id: d.id.clone(),
                name: "UNVERIFIED".into(),
                class: Class::Custom,
                trust: Trust::Red,
                colour: Trust::Red.colour().into(),
                on_colour: Trust::Red.on_colour().into(),
                text: "UNVERIFIED LABEL".into(),
                sig: String::new(),
                verified: false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_common::domain::{Class, Trust};

    fn sample() -> Domain {
        Domain {
            id: "dom0123456789".into(),
            name: "work".into(),
            class: Class::Work,
            label: Class::Work.default_label(),
            zone: "work".into(),
            template: "t".into(),
            template_version: 1,
            disposable: false,
            vm_id: "dom0123456789".into(),
            memory_mb: 512,
            cpus: 1,
            vsock_cid: 1000,
            created_at: 0,
            home_encryption: Default::default(),
            sig: String::new(),
        }
    }

    #[test]
    fn sealed_record_verifies_and_every_edit_breaks_it() {
        let k = Key::from_bytes([7; 32]);
        let mut d = sample();
        k.seal(&mut d);
        assert!(k.verify(&d));
        for edit in [
            |d: &mut Domain| d.name = "evil".into(),
            |d: &mut Domain| d.label.trust = Trust::Green,
            |d: &mut Domain| d.label.text = "SAFE".into(),
            |d: &mut Domain| d.zone = "lan".into(),
            |d: &mut Domain| d.class = Class::Personal,
            |d: &mut Domain| d.disposable = true,
        ] {
            let mut t = d.clone();
            edit(&mut t);
            assert!(!k.verify(&t));
            let v = k.viewer_label(&t);
            assert!(!v.verified && v.trust == Trust::Red && v.text == "UNVERIFIED LABEL");
        }
        assert!(!Key::from_bytes([8; 32]).verify(&d));
    }

    #[test]
    fn key_file_is_0600_and_loose_modes_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub/label.key");
        let a = Key::load_or_create(&p).unwrap();
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let b = Key::load_or_create(&p).unwrap();
        assert_eq!(a.0, b.0);
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Key::load_or_create(&p).is_err());
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&p, b"short").unwrap();
        assert!(Key::load_or_create(&p).is_err());
    }
}

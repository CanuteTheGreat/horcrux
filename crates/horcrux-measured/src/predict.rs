//! What PCR 7 will be at the next boot when the boot files on the ESP change, worked out BEFORE the reboot from this boot's event log and the new files.
//!
//! PCR 7 = the firmware's Secure Boot configuration (SecureBoot, PK, KEK, db, dbx, up to the first separator) + whatever the loader chain measures after it
//! (firmware authority events, and shim's `SbatLevel`). The configuration part is read from the log of THIS boot and is not changed: a different Secure Boot
//! key store gives a different value, so a changed key still locks the vault (nothing here lowers the protection). Only the loader part is varied. The log is
//! accepted only when its replay equals the live PCR 7 (it is this boot's log and complete).
use crate::eventlog::{self as el, Event};
use crate::{err, Result};

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub label: String,
    /// PCR 7, lower-case hex
    pub pcr7: String,
}

pub const MAX_CANDIDATES: usize = 6;

/// The values PCR 7 can have at the next boot, other than the one it has now. `levels` = SBAT levels the new shim(s) could write (may be empty).
pub fn candidates(events: &[Event], live_pcr7: &str, levels: &[Vec<u8>]) -> Result<Vec<Candidate>> {
    let live = live_pcr7.trim().to_ascii_lowercase();
    let replayed = hex::encode(el::replay(events, 7)?);
    if replayed != live {
        return err(format!(
            "the event log does not replay to the PCR 7 of this boot ({replayed} against {live}): it is not this boot's log, so nothing can be predicted from it"
        ));
    }
    let Some(sep) = el::loader_part_start(events, 7) else {
        return err("the event log has no separator in PCR 7: the firmware configuration cannot be told from the loader's events");
    };
    let mut config: Vec<[u8; 32]> = vec![];
    let mut post: Vec<([u8; 32], bool)> = vec![];
    for (i, e) in events
        .iter()
        .enumerate()
        .filter(|(_, e)| e.pcr == 7 && e.etype != el::EV_NO_ACTION)
    {
        let Some(d) = e.sha256().and_then(|d| <[u8; 32]>::try_from(d).ok()) else {
            return err(format!("event {} has no SHA-256 digest", e.index));
        };
        if i < sep {
            config.push(d);
        } else {
            post.push((d, e.is_sbat_level()));
        }
    }
    let fold_with = |extra: &[[u8; 32]]| {
        let mut all = config.clone();
        all.extend(extra);
        hex::encode(el::fold(&all))
    };
    let mut out: Vec<Candidate> = vec![];
    let mut add = |label: String, v: String| {
        if v != live && !out.iter().any(|c| c.pcr7 == v) && out.len() < MAX_CANDIDATES {
            out.push(Candidate { label, pcr7: v });
        }
    };
    // a loader that measures nothing of its own (plain GRUB): only the firmware's configuration
    add(
        "a loader that adds no measurement to PCR 7 (no shim)".into(),
        fold_with(&[]),
    );
    // the loader's other events kept, shim's SbatLevel dropped
    let without: Vec<[u8; 32]> = post.iter().filter(|p| !p.1).map(|p| p.0).collect();
    add(
        "the same loader events without shim's SbatLevel".into(),
        fold_with(&without),
    );
    // a (new) shim with another SBAT level
    for l in levels {
        let nd = el::sbat_level_digest(l);
        let mut v: Vec<[u8; 32]> = vec![];
        let mut put = false;
        for p in &post {
            if p.1 {
                if !put {
                    v.push(nd);
                    put = true;
                }
            } else {
                v.push(p.0);
            }
        }
        if !put {
            v.push(nd);
        }
        add(
            format!(
                "shim with SBAT level {:?}",
                String::from_utf8_lossy(l).lines().next().unwrap_or("")
            ),
            fold_with(&v),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eventlog::tests::{build, var_event};
    use crate::eventlog::*;

    fn log(sbat: Option<&[u8]>) -> Vec<Event> {
        let mut ev = vec![
            (
                7,
                EV_EFI_VARIABLE_DRIVER_CONFIG,
                var_event("SecureBoot", [1; 16], &[1]),
            ),
            (
                7,
                EV_EFI_VARIABLE_DRIVER_CONFIG,
                var_event("db", [2; 16], b"keys"),
            ),
            (7, EV_SEPARATOR, vec![0; 4]),
        ];
        if let Some(l) = sbat {
            ev.push((
                7,
                EV_EFI_VARIABLE_AUTHORITY,
                variable_event_data(SHIM_GUID, "SbatLevel", l),
            ));
        }
        parse(&build(&ev)).unwrap()
    }
    fn live(ev: &[Event]) -> String {
        hex::encode(replay(ev, 7).unwrap())
    }

    #[test]
    fn plain_grub_replacing_shim_is_predicted_exactly() {
        let before = log(Some(b"sbat,1,2021030218\n"));
        let after = log(None); // what the real nested install measured after `grub-install --removable`
        let c = candidates(&before, &live(&before), &[]).unwrap();
        assert!(c.iter().any(|c| c.pcr7 == live(&after)), "{c:?}");
    }

    #[test]
    fn a_new_shim_with_another_level_is_predicted() {
        let before = log(Some(b"sbat,1,2021030218\n"));
        let after = log(Some(b"sbat,1,2022052400\ngrub,2\n"));
        let lv = vec![
            b"sbat,1,2021030218\n".to_vec(),
            b"sbat,1,2022052400\ngrub,2\n".to_vec(),
        ];
        let c = candidates(&before, &live(&before), &lv).unwrap();
        assert!(c.iter().any(|c| c.pcr7 == live(&after)), "{c:?}");
        assert!(
            c.iter().all(|c| c.pcr7 != live(&before)),
            "the current value is not a candidate"
        );
    }

    #[test]
    fn plain_grub_to_shim_is_predicted() {
        let before = log(None);
        let after = log(Some(b"sbat,1,2021030218\n"));
        let c = candidates(&before, &live(&before), &[b"sbat,1,2021030218\n".to_vec()]).unwrap();
        assert!(c.iter().any(|c| c.pcr7 == live(&after)));
    }

    #[test]
    fn a_changed_secure_boot_key_is_never_a_candidate() {
        let before = log(Some(b"sbat,1,1\n"));
        let other = {
            let ev = vec![
                (
                    7,
                    EV_EFI_VARIABLE_DRIVER_CONFIG,
                    var_event("SecureBoot", [1; 16], &[1]),
                ),
                (
                    7,
                    EV_EFI_VARIABLE_DRIVER_CONFIG,
                    var_event("db", [2; 16], b"ANOTHER keys"),
                ),
                (7, EV_SEPARATOR, vec![0; 4]),
            ];
            parse(&build(&ev)).unwrap()
        };
        let cands = candidates(&before, &live(&before), &[b"sbat,1,1\n".to_vec()]).unwrap();
        for c in &cands {
            assert_ne!(c.pcr7, live(&other), "{}", c.label);
        }
    }

    #[test]
    fn a_log_that_is_not_this_boots_is_refused() {
        let ev = log(Some(b"sbat,1,1\n"));
        let e = candidates(&ev, &"00".repeat(32), &[])
            .unwrap_err()
            .to_string();
        assert!(e.contains("not this boot's log"), "{e}");
        // no separator
        let ns = parse(&build(&[(
            7,
            EV_EFI_VARIABLE_DRIVER_CONFIG,
            var_event("SecureBoot", [1; 16], &[1]),
        )]))
        .unwrap();
        assert!(candidates(&ns, &live(&ns), &[]).is_err());
    }
}

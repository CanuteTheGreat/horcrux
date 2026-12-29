//! The firmware's TCG event log (`/sys/kernel/security/tpm0/binary_bios_measurements`, crypto-agile format): parse it, replay a PCR from it, and say in words
//! WHICH event a PCR value comes from. This is what names the event that moved PCR 7 when a boot loader is rewritten (docs/OCCLUMENCY-MEASURED.md).
//!
//! Only the parts the owner needs: parsing is strict about lengths (a log that does not parse is refused, never guessed), replay is checked against the live PCR by
//! the caller. SHA-256 only (the bank the sealing uses).
use crate::{err, Result};
use ring::digest;

pub const EV_NO_ACTION: u32 = 3;
pub const EV_SEPARATOR: u32 = 4;
pub const EV_EFI_ACTION: u32 = 0x8000_0007;
pub const EV_EFI_VARIABLE_DRIVER_CONFIG: u32 = 0x8000_0001;
pub const EV_EFI_VARIABLE_BOOT: u32 = 0x8000_0002;
pub const EV_EFI_BOOT_SERVICES_APPLICATION: u32 = 0x8000_0003;
pub const EV_EFI_VARIABLE_AUTHORITY: u32 = 0x8000_00e0;
pub const ALG_SHA256: u16 = 0x000b;
const MAX_EVENTS: usize = 100_000;

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub index: usize,
    pub pcr: u32,
    pub etype: u32,
    /// (algorithm id, digest)
    pub digests: Vec<(u16, Vec<u8>)>,
    pub data: Vec<u8>,
}

impl Event {
    pub fn sha256(&self) -> Option<&[u8]> {
        self.digests
            .iter()
            .find(|(a, _)| *a == ALG_SHA256)
            .map(|(_, d)| d.as_slice())
    }
    pub fn type_name(&self) -> String {
        match self.etype {
            EV_NO_ACTION => "EV_NO_ACTION".into(),
            EV_SEPARATOR => "EV_SEPARATOR".into(),
            EV_EFI_ACTION => "EV_EFI_ACTION".into(),
            EV_EFI_VARIABLE_DRIVER_CONFIG => "EV_EFI_VARIABLE_DRIVER_CONFIG".into(),
            EV_EFI_VARIABLE_BOOT => "EV_EFI_VARIABLE_BOOT".into(),
            EV_EFI_BOOT_SERVICES_APPLICATION => "EV_EFI_BOOT_SERVICES_APPLICATION".into(),
            EV_EFI_VARIABLE_AUTHORITY => "EV_EFI_VARIABLE_AUTHORITY".into(),
            0x8000_0006 => "EV_EFI_GPT_EVENT".into(),
            0x8000_0008 => "EV_EFI_PLATFORM_FIRMWARE_BLOB".into(),
            0x8000_000a => "EV_EFI_HANDOFF_TABLES".into(),
            0x8000_0010 => "EV_EFI_HCRTM_EVENT".into(),
            n => format!("type 0x{n:x}"),
        }
    }
    /// one line, in plain words: what this event is
    pub fn describe(&self) -> String {
        match self.etype {
            EV_EFI_VARIABLE_DRIVER_CONFIG | EV_EFI_VARIABLE_BOOT | EV_EFI_VARIABLE_AUTHORITY => {
                match parse_variable(&self.data) {
                    Some(v) => {
                        let what = if self.etype == EV_EFI_VARIABLE_AUTHORITY {
                            "authority"
                        } else if self.etype == EV_EFI_VARIABLE_BOOT {
                            "boot variable"
                        } else {
                            "variable"
                        };
                        format!(
                            "{what} {} (guid {}, {} bytes, data sha256 {})",
                            v.name,
                            v.guid,
                            v.data.len(),
                            hex::encode(&digest::digest(&digest::SHA256, &v.data).as_ref()[..8])
                        )
                    }
                    None => "variable (unparsable data)".into(),
                }
            }
            EV_EFI_ACTION | EV_SEPARATOR => {
                let t: String = self
                    .data
                    .iter()
                    .take(80)
                    .map(|b| {
                        if (0x20..0x7f).contains(b) {
                            *b as char
                        } else {
                            '.'
                        }
                    })
                    .collect();
                t
            }
            EV_EFI_BOOT_SERVICES_APPLICATION => "a loaded EFI application (image)".into(),
            _ => String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Variable {
    pub guid: String,
    pub name: String,
    pub data: Vec<u8>,
}

fn guid_str(b: &[u8]) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{}-{}",
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
        hex::encode(&b[8..10]),
        hex::encode(&b[10..16])
    )
}

/// UEFI_VARIABLE_DATA: guid(16), name length in chars u64, data length u64, UTF-16LE name, data
pub fn parse_variable(d: &[u8]) -> Option<Variable> {
    if d.len() < 32 {
        return None;
    }
    let nl = u64::from_le_bytes(d[16..24].try_into().ok()?) as usize;
    let dl = u64::from_le_bytes(d[24..32].try_into().ok()?) as usize;
    let nb = nl.checked_mul(2)?;
    let end = 32usize.checked_add(nb)?.checked_add(dl)?;
    if end > d.len() {
        return None;
    }
    let units: Vec<u16> = d[32..32 + nb]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    Some(Variable {
        guid: guid_str(&d[..16]),
        name: String::from_utf16_lossy(&units),
        data: d[32 + nb..end].to_vec(),
    })
}

struct Rd<'a>(&'a [u8], usize);
impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let e = self
            .1
            .checked_add(n)
            .filter(|e| *e <= self.0.len())
            .ok_or_else(|| {
                crate::Error::Msg("the event log ends in the middle of an event".into())
            })?;
        let s = &self.0[self.1..e];
        self.1 = e;
        Ok(s)
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn left(&self) -> usize {
        self.0.len() - self.1
    }
}

fn alg_size(a: u16) -> Option<usize> {
    match a {
        0x0004 => Some(20),
        0x000b | 0x0012 => Some(32),
        0x000c => Some(48),
        0x000d => Some(64),
        _ => None,
    }
}

/// Parse a crypto-agile log (the first event is the legacy-format "Spec ID Event03" header, then TCG_PCR_EVENT2 records).
pub fn parse(b: &[u8]) -> Result<Vec<Event>> {
    let mut r = Rd(b, 0);
    // the header event: pcr u32, type u32, sha1 digest[20], size u32, data
    let _pcr = r.u32()?;
    let t = r.u32()?;
    r.take(20)?;
    let sz = r.u32()? as usize;
    let hd = r.take(sz)?;
    if t != EV_NO_ACTION || !hd.starts_with(b"Spec ID Event03\0") {
        return err("this is not a crypto-agile TCG event log (no Spec ID Event03 header)");
    }
    // algorithm table: 16 sig, u32 class, u8 minor, major, errata, uintn, u32 count, (u16 alg, u16 size)*
    if hd.len() < 28 {
        return err("the event log header is too short");
    }
    let n = u32::from_le_bytes(hd[24..28].try_into().unwrap()) as usize;
    if n == 0 || n > 8 || hd.len() < 28 + n * 4 {
        return err("the event log header lists no usable digest algorithms");
    }
    let mut algs = vec![];
    for i in 0..n {
        let a = u16::from_le_bytes(hd[28 + i * 4..30 + i * 4].try_into().unwrap());
        let s = u16::from_le_bytes(hd[30 + i * 4..32 + i * 4].try_into().unwrap()) as usize;
        if alg_size(a).is_some_and(|x| x != s) {
            return err(
                "the event log header gives a digest size that does not match its algorithm",
            );
        }
        algs.push((a, s));
    }
    let mut out = vec![];
    while r.left() > 0 {
        if out.len() >= MAX_EVENTS {
            return err("the event log has more events than any real one");
        }
        let pcr = r.u32()?;
        let etype = r.u32()?;
        let dc = r.u32()? as usize;
        if dc > 8 {
            return err("an event lists too many digests");
        }
        let mut digests = vec![];
        for _ in 0..dc {
            let a = r.u16()?;
            let s = match algs.iter().find(|(x, _)| *x == a) {
                Some((_, s)) => *s,
                None => {
                    return err(format!(
                        "an event uses digest algorithm 0x{a:x} that the header does not list"
                    ))
                }
            };
            digests.push((a, r.take(s)?.to_vec()));
        }
        let es = r.u32()? as usize;
        let data = r.take(es)?.to_vec();
        out.push(Event {
            index: out.len() + 1, // the header event is number 0, as in tpm2_eventlog
            pcr,
            etype,
            digests,
            data,
        });
    }
    Ok(out)
}

/// SHA-256 PCR value after replaying every event of `pcr` (the starting value is zero; EV_NO_ACTION events are not extended).
pub fn replay(events: &[Event], pcr: u32) -> Result<[u8; 32]> {
    let mut v = [0u8; 32];
    for e in events
        .iter()
        .filter(|e| e.pcr == pcr && e.etype != EV_NO_ACTION)
    {
        let d = match e.sha256() {
            Some(d) if d.len() == 32 => d,
            _ => return err(format!("event {} has no SHA-256 digest", e.index)),
        };
        let mut c = digest::Context::new(&digest::SHA256);
        c.update(&v);
        c.update(d);
        v.copy_from_slice(c.finish().as_ref());
    }
    Ok(v)
}

/// A table of the events of one PCR for the owner (index, type, digest start, what it is).
pub fn table(events: &[Event], pcr: u32) -> Vec<String> {
    events
        .iter()
        .filter(|e| e.pcr == pcr && e.etype != EV_NO_ACTION)
        .map(|e| {
            format!(
                "#{:<3} {:<34} {} {}",
                e.index,
                e.type_name(),
                e.sha256().map(|d| hex::encode(&d[..8])).unwrap_or_default(),
                e.describe()
            )
        })
        .collect()
}

/// Compare two logs for one PCR: the events that are only in one of them (by SHA-256 digest, as a multiset in order), in words.
pub fn diff(before: &[Event], after: &[Event], pcr: u32) -> Vec<String> {
    let key = |e: &Event| e.sha256().map(|d| d.to_vec()).unwrap_or_default();
    let b: Vec<&Event> = before
        .iter()
        .filter(|e| e.pcr == pcr && e.etype != EV_NO_ACTION)
        .collect();
    let a: Vec<&Event> = after
        .iter()
        .filter(|e| e.pcr == pcr && e.etype != EV_NO_ACTION)
        .collect();
    let mut out = vec![];
    let mut used = vec![false; a.len()];
    for e in &b {
        match a
            .iter()
            .enumerate()
            .position(|(i, x)| !used[i] && key(x) == key(e))
        {
            Some(i) => used[i] = true,
            None => out.push(format!(
                "only BEFORE: #{} {} {}",
                e.index,
                e.type_name(),
                e.describe()
            )),
        }
    }
    for (i, e) in a.iter().enumerate() {
        if !used[i] {
            out.push(format!(
                "only AFTER:  #{} {} {}",
                e.index,
                e.type_name(),
                e.describe()
            ));
        }
    }
    out
}

/// shim's vendor GUID (605dab50-e046-4300-abb6-3dd810dd8b23), under which it keeps SbatLevel and the MOK variables
pub const SHIM_GUID: [u8; 16] = [
    0x50, 0xab, 0x5d, 0x60, 0x46, 0xe0, 0x00, 0x43, 0xab, 0xb6, 0x3d, 0xd8, 0x10, 0xdd, 0x8b, 0x23,
];

/// the event data of a UEFI variable (what the firmware or shim hashes): guid, name length (chars), data length, UTF-16LE name, data
pub fn variable_event_data(guid: [u8; 16], name: &str, data: &[u8]) -> Vec<u8> {
    let u: Vec<u16> = name.encode_utf16().collect();
    let mut d = guid.to_vec();
    d.extend((u.len() as u64).to_le_bytes());
    d.extend((data.len() as u64).to_le_bytes());
    for c in u {
        d.extend(c.to_le_bytes());
    }
    d.extend(data);
    d
}

/// The SHA-256 digest of the event shim logs into PCR 7 for its SBAT revocation level (found on a real old install: `SbatLevel`, EV_EFI_VARIABLE_AUTHORITY).
pub fn sbat_level_digest(level: &[u8]) -> [u8; 32] {
    let mut o = [0u8; 32];
    o.copy_from_slice(
        digest::digest(
            &digest::SHA256,
            &variable_event_data(SHIM_GUID, "SbatLevel", level),
        )
        .as_ref(),
    );
    o
}

impl Event {
    /// is this shim's SbatLevel event?
    pub fn is_sbat_level(&self) -> bool {
        self.etype == EV_EFI_VARIABLE_AUTHORITY
            && parse_variable(&self.data)
                .is_some_and(|v| v.name == "SbatLevel" && v.guid == guid_str(&SHIM_GUID))
    }
}

/// The SHA-256 events of one PCR in log order, as digests only.
pub fn pcr_digests(events: &[Event], pcr: u32) -> Vec<(usize, [u8; 32], bool)> {
    events
        .iter()
        .filter(|e| e.pcr == pcr && e.etype != EV_NO_ACTION)
        .filter_map(|e| {
            let d: [u8; 32] = e.sha256()?.try_into().ok()?;
            Some((e.index, d, e.is_sbat_level()))
        })
        .collect()
}

/// Extend a zero PCR with these digests in order.
pub fn fold(digests: &[[u8; 32]]) -> [u8; 32] {
    let mut v = [0u8; 32];
    for d in digests {
        let mut c = digest::Context::new(&digest::SHA256);
        c.update(&v);
        c.update(d);
        v.copy_from_slice(c.finish().as_ref());
    }
    v
}

/// Where the part of a PCR that depends on the loader starts: the index just after the first EV_SEPARATOR of that PCR (everything before it is firmware
/// configuration: SecureBoot, PK, KEK, db, dbx). None when there is no separator.
pub fn loader_part_start(events: &[Event], pcr: u32) -> Option<usize> {
    events
        .iter()
        .position(|e| e.pcr == pcr && e.etype == EV_SEPARATOR)
        .map(|i| i + 1)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn var_event(name: &str, guid: [u8; 16], data: &[u8]) -> Vec<u8> {
        let mut d = guid.to_vec();
        let u: Vec<u16> = name.encode_utf16().collect();
        d.extend((u.len() as u64).to_le_bytes());
        d.extend((data.len() as u64).to_le_bytes());
        for c in u {
            d.extend(c.to_le_bytes());
        }
        d.extend(data);
        d
    }

    /// a crypto-agile log with SHA-1 and SHA-256 banks
    pub fn build(events: &[(u32, u32, Vec<u8>)]) -> Vec<u8> {
        let mut hd = b"Spec ID Event03\0".to_vec();
        hd.extend(0u32.to_le_bytes());
        hd.extend([0, 2, 0, 2]);
        hd.extend(2u32.to_le_bytes());
        hd.extend([4, 0, 20, 0, 0x0b, 0, 32, 0]);
        hd.push(0);
        let mut o = vec![];
        o.extend(0u32.to_le_bytes());
        o.extend(EV_NO_ACTION.to_le_bytes());
        o.extend([0u8; 20]);
        o.extend((hd.len() as u32).to_le_bytes());
        o.extend(&hd);
        for (pcr, t, data) in events {
            o.extend(pcr.to_le_bytes());
            o.extend(t.to_le_bytes());
            o.extend(2u32.to_le_bytes());
            o.extend(4u16.to_le_bytes());
            o.extend([0u8; 20]);
            o.extend(0x0bu16.to_le_bytes());
            o.extend(digest::digest(&digest::SHA256, data).as_ref());
            o.extend((data.len() as u32).to_le_bytes());
            o.extend(data);
        }
        o
    }

    #[test]
    fn parse_replay_and_describe() {
        let sb = var_event("SecureBoot", [1; 16], &[1]);
        let auth = var_event("db", [2; 16], b"owner-guid-16byt-CERT");
        let log = build(&[
            (7, EV_EFI_VARIABLE_DRIVER_CONFIG, sb.clone()),
            (7, EV_SEPARATOR, vec![0; 4]),
            (7, EV_EFI_VARIABLE_AUTHORITY, auth.clone()),
            (4, EV_EFI_BOOT_SERVICES_APPLICATION, b"img".to_vec()),
        ]);
        let ev = parse(&log).unwrap();
        assert_eq!(ev.len(), 4);
        // replay by hand
        let mut v = [0u8; 32];
        for d in [&sb, &vec![0u8; 4], &auth] {
            let mut c = digest::Context::new(&digest::SHA256);
            c.update(&v);
            c.update(digest::digest(&digest::SHA256, d).as_ref());
            v.copy_from_slice(c.finish().as_ref());
        }
        assert_eq!(replay(&ev, 7).unwrap(), v);
        assert_eq!(replay(&ev, 3).unwrap(), [0u8; 32]);
        let t = table(&ev, 7);
        assert_eq!(t.len(), 3);
        assert!(t[0].contains("variable SecureBoot"), "{}", t[0]);
        assert!(t[2].contains("authority db"), "{}", t[2]);
    }

    #[test]
    fn diff_names_the_event_that_differs() {
        let a = parse(&build(&[
            (
                7,
                EV_EFI_VARIABLE_DRIVER_CONFIG,
                var_event("SecureBoot", [1; 16], &[1]),
            ),
            (
                7,
                EV_EFI_VARIABLE_AUTHORITY,
                var_event("Shim", [3; 16], b"cert-A"),
            ),
        ]))
        .unwrap();
        let b = parse(&build(&[(
            7,
            EV_EFI_VARIABLE_DRIVER_CONFIG,
            var_event("SecureBoot", [1; 16], &[1]),
        )]))
        .unwrap();
        let d = diff(&a, &b, 7);
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].starts_with("only BEFORE") && d[0].contains("authority Shim"));
        assert!(diff(&a, &a, 7).is_empty());
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        assert!(parse(&[]).is_err());
        assert!(parse(&[0u8; 40]).is_err());
        let mut l = build(&[(7, EV_SEPARATOR, vec![0; 4])]);
        l.truncate(l.len() - 2);
        assert!(parse(&l).is_err(), "cut in the middle of an event");
        // an event with an algorithm the header does not list
        let mut l = build(&[(7, EV_SEPARATOR, vec![0; 4])]);
        let at = l.len() - 76; // the last record: 12 bytes of header, 22 + 34 bytes of digests, 4 + 4 of data
        l[at + 12] = 0x0d; // sha512 id in the first digest slot
        assert!(parse(&l).is_err());
    }

    #[test]
    fn sbat_level_digest_is_the_one_a_real_shim_logged() {
        // taken from the event log of a real old install (published image, OVMF + swtpm): EventNum 37, PCR 7, SbatLevel = "sbat,1,2021030218\n"
        assert_eq!(
            hex::encode(sbat_level_digest(b"sbat,1,2021030218\n")),
            "922e939a5565798a5ef12fe09d8b49bf951a8e7f89a0cca7a51636693d41a34d"
        );
    }

    #[test]
    fn config_and_loader_parts_of_pcr_7() {
        let sb = var_event("SecureBoot", [1; 16], &[1]);
        let sbat = variable_event_data(SHIM_GUID, "SbatLevel", b"sbat,1,1\n");
        let ev = parse(&build(&[
            (7, EV_EFI_VARIABLE_DRIVER_CONFIG, sb),
            (7, EV_SEPARATOR, vec![0; 4]),
            (7, EV_EFI_VARIABLE_AUTHORITY, sbat),
        ]))
        .unwrap();
        assert_eq!(loader_part_start(&ev, 7), Some(2));
        assert!(!ev[0].is_sbat_level() && !ev[1].is_sbat_level() && ev[2].is_sbat_level());
        let dg = pcr_digests(&ev, 7);
        assert_eq!(dg.len(), 3);
        assert!(dg[2].2, "the third is the SbatLevel event");
        assert_eq!(
            fold(&dg.iter().map(|d| d.1).collect::<Vec<_>>()),
            replay(&ev, 7).unwrap()
        );
    }

    #[test]
    fn variable_parser_rejects_lies() {
        assert!(parse_variable(&[0; 10]).is_none());
        let mut d = var_event("db", [0; 16], b"x");
        d[24..32].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(parse_variable(&d).is_none());
        let mut d = var_event("db", [0; 16], b"x");
        d[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(parse_variable(&d).is_none());
    }
}

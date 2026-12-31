//! What the system pages used to ask a tool for, read from the files and kernel interfaces the tools themselves read
//! (`rc-service -l`, `rc-update show`, `timedatectl list-timezones`, `locale -a`, `ip route show default`, `dpkg-query -W`).
//! Every function takes the tree to read below (`rooted(...)` in production), so a test points it at a scratch directory.
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

/// `rc-service -l`: the init scripts of `etc/init.d` (files, or links to files; no hidden names), sorted.
pub fn rc_init_scripts(root: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(root.join("etc/init.d"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter(|e| std::fs::metadata(e.path()).is_ok_and(|m| m.is_file()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// `rc-update show`: the services that have a link in some runlevel below `etc/runlevels`.
pub fn rc_enabled(root: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    for level in std::fs::read_dir(root.join("etc/runlevels"))
        .into_iter()
        .flatten()
        .flatten()
    {
        for svc in std::fs::read_dir(level.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            out.insert(svc.file_name().to_string_lossy().into_owned());
        }
    }
    out
}

/// `timedatectl list-timezones`: the zones and links of `tzdata.zi`, else the third column of `zone1970.tab`.
pub fn timezones(root: &Path) -> Vec<String> {
    let zone_dir = root.join("usr/share/zoneinfo");
    let mut out = BTreeSet::new();
    if let Ok(t) = std::fs::read_to_string(zone_dir.join("tzdata.zi")) {
        for l in t.lines() {
            let f: Vec<&str> = l.split_whitespace().collect();
            match f.as_slice() {
                ["Z", name, ..] => out.insert(name.to_string()),
                ["L", _, link, ..] => out.insert(link.to_string()),
                _ => false,
            };
        }
    }
    if out.is_empty() {
        if let Ok(t) = std::fs::read_to_string(zone_dir.join("zone1970.tab")) {
            for l in t.lines().filter(|l| !l.starts_with('#')) {
                if let Some(z) = l.split('\t').nth(2) {
                    out.insert(z.trim().to_string());
                }
            }
        }
    }
    out.into_iter()
        .filter(|z| !z.is_empty() && !z.contains(".."))
        .collect()
}

/// `locale -a`: the directories of `usr/lib/locale` and the names in glibc's `locale-archive`.
pub fn locales(root: &Path) -> Vec<String> {
    let dir = root.join("usr/lib/locale");
    let mut out = BTreeSet::new();
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n != "locale-archive" && e.path().is_dir() {
            out.insert(n);
        }
    }
    if let Ok(f) = std::fs::File::open(dir.join("locale-archive")) {
        use std::io::Read;
        let mut b = Vec::new();
        // the archive holds every generated locale (a few MB); a bound keeps a damaged file from filling memory
        if f.take(256 << 20).read_to_end(&mut b).is_ok() {
            out.extend(locale_archive_names(&b));
        }
    }
    out.into_iter().collect()
}

/// The locale names of a glibc locale archive (`struct locarhead` with its name hash table; native byte order).
pub fn locale_archive_names(b: &[u8]) -> Vec<String> {
    let word = |at: usize| -> Option<usize> {
        let w: [u8; 4] = b.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(u32::from_ne_bytes(w) as usize)
    };
    let mut out = vec![];
    // magic, serial, then namehash_offset, namehash_used, namehash_size
    if word(0) != Some(0xde02_0109) {
        return out;
    }
    let (Some(off), Some(size)) = (word(8), word(16)) else {
        return out;
    };
    for i in 0..size.min(1 << 20) {
        let ent = off + i * 12;
        // hashval, name_offset, locrec_offset: a slot is used when it points at a record
        let (Some(name), Some(rec)) = (word(ent + 4), word(ent + 8)) else {
            break;
        };
        if rec == 0 || name == 0 || name >= b.len() {
            continue;
        }
        let end = b[name..].iter().position(|c| *c == 0).map(|e| name + e);
        if let Some(end) = end.filter(|e| e - name <= 255) {
            out.push(String::from_utf8_lossy(&b[name..end]).into_owned());
        }
    }
    out
}

/// The default routes, in the shape `ip -j route show` prints them (`dst`, `gateway`, `dev`, `family`), from the kernel tables
/// `/proc/net/route` and `/proc/net/ipv6_route` below `root`.
pub fn default_routes(root: &Path) -> Vec<serde_json::Value> {
    let mut out = vec![];
    let v4 = std::fs::read_to_string(root.join("proc/net/route")).unwrap_or_default();
    for l in v4.lines().skip(1) {
        let f: Vec<&str> = l.split_whitespace().collect();
        // Iface Destination Gateway Flags RefCnt Use Metric Mask
        if f.len() < 8 || f[1] != "00000000" || f[7] != "00000000" {
            continue;
        }
        let flags = u32::from_str_radix(f[3], 16).unwrap_or(0);
        if flags & 0x2 == 0 || flags & 0x1 == 0 {
            continue;
        }
        let Ok(gw) = u32::from_str_radix(f[2], 16) else {
            continue;
        };
        out.push(serde_json::json!({
            "dst": "default",
            "gateway": std::net::Ipv4Addr::from(gw.swap_bytes()).to_string(),
            "dev": f[0],
            "metric": f[6].parse::<u64>().unwrap_or(0),
            "family": "inet",
        }));
    }
    let v6 = std::fs::read_to_string(root.join("proc/net/ipv6_route")).unwrap_or_default();
    for l in v6.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        // dst plen src plen nexthop metric refcnt use flags dev
        if f.len() < 10 || f[0] != "0".repeat(32) || f[1] != "00" || f[4] == "0".repeat(32) {
            continue;
        }
        let flags = u32::from_str_radix(f[8], 16).unwrap_or(0);
        if flags & 0x1 == 0 || flags & 0x2 == 0 {
            continue;
        }
        let Ok(bits) = u128::from_str_radix(f[4], 16) else {
            continue;
        };
        out.push(serde_json::json!({
            "dst": "default",
            "gateway": std::net::Ipv6Addr::from(bits).to_string(),
            "dev": f[9],
            "metric": u64::from_str_radix(f[5], 16).unwrap_or(0),
            "family": "inet6",
        }));
    }
    out
}

/// `dpkg-query -W -f='${db:Status-Abbrev}\t${Package}\t${Version}\t${Installed-Size}\t${binary:Summary}\n'`, from
/// `var/lib/dpkg/status`: one line per package, the abbreviated status first (`ii ` = installed).
pub fn dpkg_installed(root: &Path) -> std::io::Result<String> {
    let t = std::fs::read_to_string(root.join("var/lib/dpkg/status"))?;
    Ok(dpkg_status_table(&t))
}

pub fn dpkg_status_table(status: &str) -> String {
    let mut rows: BTreeMap<String, String> = BTreeMap::new();
    for stanza in status.split("\n\n") {
        let mut f: BTreeMap<&str, &str> = BTreeMap::new();
        for l in stanza.lines() {
            if l.starts_with([' ', '\t']) {
                continue;
            }
            if let Some((k, v)) = l.split_once(':') {
                f.insert(k, v.trim());
            }
        }
        let (Some(name), Some(status)) = (f.get("Package"), f.get("Status")) else {
            continue;
        };
        let mut w = status.split_whitespace();
        let (want, _flag, state) = (w.next(), w.next(), w.next());
        let abbrev = format!(
            "{}{}",
            match want {
                Some("install") => 'i',
                Some("hold") => 'h',
                Some("deinstall") => 'r',
                Some("purge") => 'p',
                _ => 'u',
            },
            match state {
                Some("installed") => 'i',
                Some("not-installed") => 'n',
                Some("config-files") => 'c',
                Some("unpacked") => 'U',
                Some("half-configured") => 'F',
                Some("half-installed") => 'H',
                Some("triggers-awaited") => 'W',
                Some("triggers-pending") => 't',
                _ => '?',
            }
        );
        let summary = f
            .get("Description")
            .map(|d| d.lines().next().unwrap_or(""))
            .unwrap_or("");
        rows.insert(
            name.to_string(),
            format!(
                "{abbrev}\t{name}\t{}\t{}\t{summary}\n",
                f.get("Version").copied().unwrap_or(""),
                f.get("Installed-Size").copied().unwrap_or("")
            ),
        );
    }
    rows.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn rc_scripts_and_runlevels_are_read_from_etc() {
        let d = tree();
        let init = d.path().join("etc/init.d");
        std::fs::create_dir_all(&init).unwrap();
        std::fs::write(init.join("sshd"), "").unwrap();
        std::fs::write(init.join("net.lo"), "").unwrap();
        std::fs::write(init.join(".keep"), "").unwrap();
        std::fs::create_dir(init.join("subdir")).unwrap();
        std::os::unix::fs::symlink("sshd", init.join("net.eth0")).unwrap();
        assert_eq!(rc_init_scripts(d.path()), ["net.eth0", "net.lo", "sshd"]);
        let rl = d.path().join("etc/runlevels");
        std::fs::create_dir_all(rl.join("default")).unwrap();
        std::fs::create_dir_all(rl.join("boot")).unwrap();
        std::os::unix::fs::symlink("/etc/init.d/sshd", rl.join("default/sshd")).unwrap();
        std::os::unix::fs::symlink("/etc/init.d/net.lo", rl.join("boot/net.lo")).unwrap();
        let on = rc_enabled(d.path());
        assert!(on.contains("sshd") && on.contains("net.lo") && !on.contains("net.eth0"));
        assert!(rc_init_scripts(Path::new("/nonexistent-root")).is_empty());
    }

    #[test]
    fn timezones_come_from_tzdata_zi_then_zone_tab() {
        let d = tree();
        let z = d.path().join("usr/share/zoneinfo");
        std::fs::create_dir_all(&z).unwrap();
        std::fs::write(
            z.join("tzdata.zi"),
            "# version 2024a\nR x 1 2 - -\nZ Europe/Berlin 0:53:28 - LMT 1893 Ap\nZ UTC 0 - UTC\nL Europe/Berlin Europe/Busingen\nL UTC Etc/UTC\n",
        )
        .unwrap();
        assert_eq!(
            timezones(d.path()),
            ["Etc/UTC", "Europe/Berlin", "Europe/Busingen", "UTC"]
        );
        std::fs::remove_file(z.join("tzdata.zi")).unwrap();
        std::fs::write(
            z.join("zone1970.tab"),
            "# c\nDE,AT\t+5230+01322\tEurope/Berlin\tGermany\n",
        )
        .unwrap();
        assert_eq!(timezones(d.path()), ["Europe/Berlin"]);
    }

    #[test]
    fn locales_from_directories_and_the_archive() {
        let d = tree();
        let l = d.path().join("usr/lib/locale");
        std::fs::create_dir_all(l.join("C.utf8")).unwrap();
        // header: magic, serial, namehash_offset (56), used, size (2); the rest of the header is not read
        let mut a = vec![0u8; 56];
        a[0..4].copy_from_slice(&0xde02_0109u32.to_ne_bytes());
        a[8..12].copy_from_slice(&56u32.to_ne_bytes());
        a[12..16].copy_from_slice(&1u32.to_ne_bytes());
        a[16..20].copy_from_slice(&2u32.to_ne_bytes());
        let name_at = 56 + 24;
        // slot 0 unused, slot 1 used
        a.extend_from_slice(&[0u8; 12]);
        a.extend_from_slice(&7u32.to_ne_bytes());
        a.extend_from_slice(&(name_at as u32).to_ne_bytes());
        a.extend_from_slice(&1000u32.to_ne_bytes());
        a.extend_from_slice(b"en_US.utf8\0");
        assert_eq!(locale_archive_names(&a), ["en_US.utf8"]);
        std::fs::write(l.join("locale-archive"), &a).unwrap();
        assert_eq!(locales(d.path()), ["C.utf8", "en_US.utf8"]);
        assert!(locale_archive_names(b"not an archive").is_empty());
        assert!(locale_archive_names(&a[..60]).is_empty());
    }

    #[test]
    fn default_routes_read_the_kernel_tables() {
        let d = tree();
        let net = d.path().join("proc/net");
        std::fs::create_dir_all(&net).unwrap();
        std::fs::write(
            net.join("route"),
            "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
             eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
             eth0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n",
        )
        .unwrap();
        std::fs::write(
            net.join("ipv6_route"),
            "00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000400 00000001 00000000 00000003 eth1\n\
             fe800000000000000000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00000001 eth1\n",
        )
        .unwrap();
        let r = default_routes(d.path());
        assert_eq!(r.len(), 2);
        assert_eq!(r[0]["gateway"], "192.168.1.1");
        assert_eq!(r[0]["dev"], "eth0");
        assert_eq!(r[0]["dst"], "default");
        assert_eq!(r[1]["gateway"], "fe80::1");
        assert!(default_routes(Path::new("/nonexistent-root")).is_empty());
    }

    #[test]
    fn the_dpkg_table_has_the_shape_the_query_printed() {
        let status = "Package: zlib1g\nStatus: install ok installed\nInstalled-Size: 150\nVersion: 1:1.2.13\nDescription: compression library - runtime\n more text\n\nPackage: gone\nStatus: deinstall ok config-files\nVersion: 1\nDescription: removed\n\nPackage: aaa\nStatus: install ok installed\nVersion: 2\nDescription: first\n";
        let t = dpkg_status_table(status);
        assert_eq!(
            t,
            "ii\taaa\t2\t\tfirst\nrc\tgone\t1\t\tremoved\nii\tzlib1g\t1:1.2.13\t150\tcompression library - runtime\n"
        );
        let parsed = crate::handlers::system_admin::packages::parse_dpkg_query(&t);
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            parsed[1],
            (
                "zlib1g".into(),
                "1:1.2.13".into(),
                "compression library - runtime".into(),
                Some(150 * 1024)
            )
        );
    }
}

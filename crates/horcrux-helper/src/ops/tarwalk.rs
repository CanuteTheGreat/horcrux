//! A tar stream checked member by member before it reaches the extractor.
//!
//! [`walk`] reads an archive once, in blocks. It forwards a member (its extension headers, its header, its data) to the sink only
//! after the member passed every rule, so nothing unchecked ever reaches `tar -x`, and the bytes that were checked are the bytes
//! that are extracted (there is no second read of a file the API could change in between).
//!
//! Rules (anything else is refused, the archive is not repaired):
//! * every header block has a correct checksum; types are regular file (also GNU sparse), directory, symbolic link, hard link,
//!   fifo, and the extension headers `x` (pax, per member), `L` and `K` (GNU long names); `g` (global pax) and everything else is
//!   refused; a size is only allowed where data follows;
//! * a member name is relative, has no `..`, is not empty (after dropping `.` components), is at most 16384 bytes;
//! * no member may be written below a symbolic link the same archive made (this is how a tar escapes its directory), and a member
//!   may not take the name of a symbolic link it made;
//! * a hard link names a regular file member of the same archive (not a link, not a directory);
//! * block devices are refused; character devices only the few a container's `/dev` carries.
use std::collections::HashSet;
use std::hash::BuildHasher;
use std::io::{Read, Write};

const BLOCK: usize = 512;
const MAX_EXT: u64 = 1 << 20;
pub const MAX_NAME: usize = 16384;

fn cstr(b: &[u8]) -> &[u8] {
    &b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())]
}

fn octal(b: &[u8]) -> Result<u64, String> {
    // GNU base-256 (high bit of the first byte) for big values
    if b[0] & 0x80 != 0 {
        if b[0] & 0x40 != 0 {
            return Err("negative number in a header".into());
        }
        let mut v: u64 = (b[0] & 0x3f) as u64;
        for x in &b[1..] {
            v = v.checked_mul(256).ok_or("number too big")? + *x as u64;
        }
        return Ok(v);
    }
    let t: &[u8] = cstr(b);
    let t = std::str::from_utf8(t).map_err(|_| "bad number in a header")?;
    let t = t.trim_matches(|c| c == ' ' || c == '\0');
    if t.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(t, 8).map_err(|_| format!("bad octal number {t:?} in a header"))
}

fn read_block<R: Read>(r: &mut R, b: &mut [u8; BLOCK]) -> Result<bool, String> {
    let mut n = 0;
    while n < BLOCK {
        match r.read(&mut b[n..]) {
            Ok(0) if n == 0 => return Ok(false),
            Ok(0) => return Err("the archive is cut off in a header".into()),
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("reading the archive: {e}")),
        }
    }
    Ok(true)
}

fn checksum_ok(h: &[u8; BLOCK]) -> Result<(), String> {
    let want = octal(&h[148..156])?;
    let mut sum: u64 = 0;
    for (i, b) in h.iter().enumerate() {
        sum += if (148..156).contains(&i) {
            32
        } else {
            *b as u64
        };
    }
    // some writers sum signed bytes
    let signed: i64 = h
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if (148..156).contains(&i) {
                32
            } else {
                *b as i8 as i64
            }
        })
        .sum();
    if sum == want || signed as u64 == want {
        Ok(())
    } else {
        Err("a header block has a wrong checksum".into())
    }
}

fn copy_exact<R: Read, W: Write>(r: &mut R, w: &mut W, mut n: u64) -> Result<(), String> {
    let mut buf = vec![0u8; 64 * 1024];
    while n > 0 {
        let want = (buf.len() as u64).min(n) as usize;
        let got = match r.read(&mut buf[..want]) {
            Ok(0) => return Err("the archive is cut off in the data of a member".into()),
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("reading the archive: {e}")),
        };
        w.write_all(&buf[..got]).map_err(sink_err)?;
        n -= got as u64;
    }
    Ok(())
}

fn sink_err(e: std::io::Error) -> String {
    format!("the extractor stopped: {e}")
}

fn padded(n: u64) -> u64 {
    n.div_ceil(BLOCK as u64) * BLOCK as u64
}

/// The `key=value` records of a pax header.
fn pax(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let sp = data[i..]
            .iter()
            .position(|c| *c == b' ')
            .ok_or("bad pax record")?;
        let len: usize = std::str::from_utf8(&data[i..i + sp])
            .ok()
            .and_then(|t| t.parse().ok())
            .ok_or("bad pax record length")?;
        if len < sp + 3 || i + len > data.len() || data[i + len - 1] != b'\n' {
            return Err("bad pax record".into());
        }
        let rec = &data[i + sp + 1..i + len - 1];
        let eq = rec
            .iter()
            .position(|c| *c == b'=')
            .ok_or("bad pax record")?;
        out.push((
            String::from_utf8_lossy(&rec[..eq]).to_string(),
            rec[eq + 1..].to_vec(),
        ));
        i += len;
    }
    Ok(out)
}

/// What the rules remember about the archive so far.
#[derive(Default)]
pub struct Rules {
    links: HashSet<String>,
    files: HashSet<u64>,
    hasher: std::collections::hash_map::RandomState,
    pub members: u64,
}

const CHAR_DEVICES: &[(u64, Option<u64>)] = &[
    (1, Some(3)),
    (1, Some(5)),
    (1, Some(7)),
    (1, Some(8)),
    (1, Some(9)),
    (5, Some(0)),
    (5, Some(1)),
    (5, Some(2)),
    (10, Some(200)),
    (10, Some(229)),
    (4, None),
    (136, None),
];

impl Rules {
    fn hash(&self, s: &str) -> u64 {
        self.hasher.hash_one(s)
    }

    /// `a/./b//c` -> `a/b/c`; an error for an absolute name, `..`, too long, empty (`None` = the top directory itself).
    pub fn normalise(name: &[u8]) -> Result<Option<String>, String> {
        if name.len() > MAX_NAME {
            return Err("a member name is longer than 16384 bytes".into());
        }
        let s = std::str::from_utf8(name).map_err(|_| "a member name is not UTF-8")?;
        if s.starts_with('/') {
            return Err(format!("absolute member name {s:?}"));
        }
        let mut parts = Vec::new();
        for c in s.split('/') {
            match c {
                "" | "." => {}
                ".." => return Err(format!("member name with '..': {s:?}")),
                c => parts.push(c),
            }
        }
        if parts.is_empty() {
            return Ok(None);
        }
        Ok(Some(parts.join("/")))
    }

    fn below_a_link(&self, norm: &str) -> bool {
        if self.links.is_empty() {
            return false;
        }
        if self.links.contains(norm) {
            return true;
        }
        let mut end = 0;
        while let Some(i) = norm[end..].find('/') {
            end += i;
            if self.links.contains(&norm[..end]) {
                return true;
            }
            end += 1;
        }
        false
    }

    /// Check one member and remember it.
    fn member(
        &mut self,
        typ: u8,
        name: &[u8],
        link: &[u8],
        major: u64,
        minor: u64,
    ) -> Result<(), String> {
        let norm = Self::normalise(name)?;
        if let Some(n) = &norm {
            if self.below_a_link(n) {
                return Err(format!(
                    "member {n:?} would be written through a symbolic link the archive made"
                ));
            }
        }
        match typ {
            b'5' => {}
            b'0' | 0 | b'7' | b'S' => {
                let Some(n) = norm else {
                    return Err("a file member without a name".into());
                };
                self.files.insert(self.hash(&n));
            }
            b'2' => {
                let Some(n) = norm else {
                    return Err("a symbolic link member without a name".into());
                };
                if link.is_empty() || link.len() > MAX_NAME {
                    return Err(format!("symbolic link {n:?} has no usable target"));
                }
                self.links.insert(n);
            }
            b'1' => {
                let Some(n) = norm else {
                    return Err("a hard link member without a name".into());
                };
                let t = Self::normalise(link)?.ok_or("a hard link to the top directory")?;
                if self.below_a_link(&t) || !self.files.contains(&self.hash(&t)) {
                    return Err(format!(
                        "hard link {n:?} does not name a regular file member of the archive"
                    ));
                }
                self.files.insert(self.hash(&n));
            }
            b'6' => {}
            b'3' => {
                if !CHAR_DEVICES
                    .iter()
                    .any(|(a, b)| *a == major && b.is_none_or(|b| b == minor))
                {
                    return Err(format!(
                        "character device {major}:{minor} is not one a container's /dev carries"
                    ));
                }
            }
            b'4' => return Err("block device members are refused".into()),
            t => return Err(format!("member type {:?} is not accepted", t as char)),
        }
        self.members += 1;
        Ok(())
    }
}

/// Read `r` to its end (two zero blocks are written to `w` in its place), forwarding only members that pass [`Rules`].
pub fn walk<R: Read, W: Write>(r: &mut R, w: &mut W, rules: &mut Rules) -> Result<(), String> {
    let mut h = [0u8; BLOCK];
    loop {
        // one member: extension headers, then its own header
        let mut held: Vec<u8> = Vec::new();
        let mut long_name: Option<Vec<u8>> = None;
        let mut long_link: Option<Vec<u8>> = None;
        let mut pax_name: Option<Vec<u8>> = None;
        let mut pax_link: Option<Vec<u8>> = None;
        let mut pax_size: Option<u64> = None;
        loop {
            if !read_block(r, &mut h)? {
                return Err("the archive ends without its end marker".into());
            }
            if h.iter().all(|b| *b == 0) {
                if !held.is_empty() {
                    return Err("the archive ends inside a member".into());
                }
                w.write_all(&[0u8; 2 * BLOCK]).map_err(sink_err)?;
                return Ok(());
            }
            checksum_ok(&h)?;
            let typ = h[156];
            let size = octal(&h[124..136])?;
            match typ {
                b'x' | b'L' | b'K' => {
                    if size > MAX_EXT {
                        return Err("an extension header is too big".into());
                    }
                    let mut data = vec![0u8; padded(size) as usize];
                    r.read_exact(&mut data)
                        .map_err(|_| "the archive is cut off in an extension header")?;
                    held.extend_from_slice(&h);
                    held.extend_from_slice(&data);
                    data.truncate(size as usize);
                    match typ {
                        b'L' => long_name = Some(cstr(&data).to_vec()),
                        b'K' => long_link = Some(cstr(&data).to_vec()),
                        _ => {
                            for (k, v) in pax(&data)? {
                                match k.as_str() {
                                    "path" => pax_name = Some(v),
                                    "linkpath" => pax_link = Some(v),
                                    "size" => {
                                        pax_size = Some(
                                            std::str::from_utf8(&v)
                                                .ok()
                                                .and_then(|t| t.parse().ok())
                                                .ok_or("bad pax size")?,
                                        )
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    continue;
                }
                b'g' => return Err("a global pax header is not accepted".into()),
                _ => {}
            }
            // the member's own header
            let magic = &h[257..263];
            let mut name: Vec<u8> = cstr(&h[0..100]).to_vec();
            if magic == b"ustar\0" {
                let prefix = cstr(&h[345..500]);
                if !prefix.is_empty() {
                    let mut n = prefix.to_vec();
                    n.push(b'/');
                    n.extend_from_slice(&name);
                    name = n;
                }
            }
            let name = pax_name.take().or(long_name.take()).unwrap_or(name);
            let link = pax_link
                .take()
                .or(long_link.take())
                .unwrap_or_else(|| cstr(&h[157..257]).to_vec());
            let data_size = pax_size.take().unwrap_or(size);
            let has_data = matches!(typ, b'0' | 0 | b'7' | b'S');
            if !has_data && data_size != 0 {
                return Err(format!("member type {:?} with data", typ as char));
            }
            let major = octal(&h[329..337]).unwrap_or(0);
            let minor = octal(&h[337..345]).unwrap_or(0);
            rules.member(typ, &name, &link, major, minor)?;
            w.write_all(&held).map_err(sink_err)?;
            w.write_all(&h).map_err(sink_err)?;
            if typ == b'S' {
                // old GNU sparse: extension blocks follow while the flag is set
                let mut ext = h[482] != 0;
                while ext {
                    let mut e = [0u8; BLOCK];
                    if !read_block(r, &mut e)? {
                        return Err("the archive is cut off in a sparse map".into());
                    }
                    w.write_all(&e).map_err(sink_err)?;
                    ext = e[504] != 0;
                }
            }
            if has_data {
                copy_exact(r, w, padded(data_size))?;
            }
            break;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A header block by hand.
    pub fn header(name: &str, typ: u8, size: u64, link: &str) -> [u8; BLOCK] {
        let mut h = [0u8; BLOCK];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..107].copy_from_slice(b"0000644");
        h[108..115].copy_from_slice(b"0000000");
        h[116..123].copy_from_slice(b"0000000");
        h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
        h[136..147].copy_from_slice(b"00000000000");
        h[156] = typ;
        h[157..157 + link.len()].copy_from_slice(link.as_bytes());
        h[257..263].copy_from_slice(b"ustar ");
        h[263..265].copy_from_slice(b" \0");
        fix(&mut h);
        h
    }

    pub fn fix(h: &mut [u8; BLOCK]) {
        for b in &mut h[148..156] {
            *b = b' ';
        }
        let sum: u64 = h.iter().map(|b| *b as u64).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes()[..7].as_ref());
        h[155] = b' ';
    }

    pub fn file(name: &str, data: &[u8]) -> Vec<u8> {
        let mut v = header(name, b'0', data.len() as u64, "").to_vec();
        v.extend_from_slice(data);
        v.resize(v.len().div_ceil(BLOCK) * BLOCK, 0);
        v
    }

    pub fn end() -> Vec<u8> {
        vec![0u8; 2 * BLOCK]
    }

    fn run(parts: &[Vec<u8>]) -> Result<(Vec<u8>, u64), String> {
        let tar: Vec<u8> = parts.concat();
        let mut out = Vec::new();
        let mut rules = Rules::default();
        walk(&mut tar.as_slice(), &mut out, &mut rules)?;
        Ok((out, rules.members))
    }

    #[test]
    fn a_plain_archive_passes_unchanged() {
        let mut null = header("ct/rootfs/dev/null", b'3', 0, "");
        null[329..337].copy_from_slice(b"0000001\0");
        null[337..345].copy_from_slice(b"0000003\0");
        fix(&mut null);
        let a = [
            header("ct/", b'5', 0, "").to_vec(),
            file("ct/rootfs/etc/hostname", b"web\n"),
            header("ct/rootfs/sbin/reboot", b'2', 0, "/bin/busybox").to_vec(),
            null.to_vec(),
            end(),
        ];
        let (out, n) = run(&a).unwrap();
        assert_eq!(n, 4);
        assert_eq!(out, a.concat());
    }

    #[test]
    fn absolute_and_dotdot_names_are_refused_and_nothing_is_forwarded() {
        for bad in ["/etc/passwd", "../x", "a/../../x", "a/b/../../../x"] {
            let tar = [file("ok", b"x"), file(bad, b"evil"), end()].concat();
            let mut out = Vec::new();
            let e = walk(&mut tar.as_slice(), &mut out, &mut Rules::default()).unwrap_err();
            assert!(e.contains("absolute") || e.contains(".."), "{bad}: {e}");
            // the member before it was forwarded, the bad one and what follows were not
            assert_eq!(out, file("ok", b"x"), "{bad}");
        }
    }

    #[test]
    fn nothing_is_written_through_a_symlink_of_the_same_archive() {
        let a = [
            header("ct", b'2', 0, "/etc").to_vec(),
            file("ct/passwd", b"root::0:0"),
            end(),
        ];
        assert!(run(&a).unwrap_err().contains("symbolic link"));
        // a directory that takes a link's name
        let a = [
            header("x", b'2', 0, "/").to_vec(),
            header("x/", b'5', 0, "").to_vec(),
            end(),
        ];
        assert!(run(&a).is_err());
        // deeper
        let a = [
            header("a/b", b'2', 0, "../../..").to_vec(),
            file("a/b/c/d", b"x"),
            end(),
        ];
        assert!(run(&a).is_err());
        // a link name that merely starts alike is fine
        let a = [
            header("ab", b'2', 0, "/etc").to_vec(),
            file("abc/x", b"x"),
            end(),
        ];
        assert!(run(&a).is_ok());
    }

    #[test]
    fn hard_links_only_to_regular_members_before_them() {
        let ok = [file("a", b"x"), header("b", b'1', 0, "a").to_vec(), end()];
        assert!(run(&ok).is_ok());
        for bad in [
            vec![header("b", b'1', 0, "/etc/shadow").to_vec(), end()],
            vec![header("b", b'1', 0, "../a").to_vec(), end()],
            vec![header("b", b'1', 0, "missing").to_vec(), end()],
            vec![
                header("s", b'2', 0, "/etc").to_vec(),
                header("h", b'1', 0, "s").to_vec(),
                header("h/x", b'0', 0, "").to_vec(),
                end(),
            ],
        ] {
            assert!(run(&bad).is_err());
        }
    }

    #[test]
    fn devices_and_unknown_types_are_refused() {
        assert!(run(&[header("d", b'4', 0, "").to_vec(), end()])
            .unwrap_err()
            .contains("block"));
        let mut sda = header("sda", b'3', 0, "");
        sda[329..337].copy_from_slice(b"0000010\0");
        sda[337..345].copy_from_slice(b"0000000\0");
        fix(&mut sda);
        assert!(run(&[sda.to_vec(), end()]).is_err());
        assert!(run(&[header("x", b'D', 0, "").to_vec(), end()]).is_err());
        assert!(run(&[header("x", b'g', 0, "").to_vec(), end()]).is_err());
        // size on a directory or link
        assert!(run(&[header("d", b'5', 512, "").to_vec(), end()]).is_err());
    }

    #[test]
    fn a_bad_checksum_and_a_cut_off_archive_are_refused() {
        let mut bad = file("a", b"x");
        bad[0] = b'b';
        assert!(run(&[bad, end()]).unwrap_err().contains("checksum"));
        let cut = file("a", &[7u8; 2000]);
        let tar = &cut[..cut.len() - 700];
        let mut out = Vec::new();
        assert!(walk(&mut &tar[..], &mut out, &mut Rules::default()).is_err());
        assert!(run(&[file("a", b"x")]).is_err(), "no end marker");
    }

    #[test]
    fn long_names_and_pax_paths_are_judged_by_their_real_name() {
        // GNU long name
        let name = format!("{}/../../x", "d".repeat(150));
        let mut l = header("././@LongLink", b'L', name.len() as u64 + 1, "").to_vec();
        let mut data = name.clone().into_bytes();
        data.push(0);
        data.resize(BLOCK, 0);
        l.extend_from_slice(&data);
        let a = [l, file("short", b"x"), end()];
        assert!(run(&a).is_err());
        // pax path that escapes is judged, not the short name in the header
        let pax_of = |path: &str| {
            let body = format!(" path={path}\n");
            let mut len = body.len() + 1;
            while format!("{len}{body}").len() != len {
                len += 1;
            }
            let rec = format!("{len}{body}");
            let mut x = header("PaxHeader/a", b'x', rec.len() as u64, "").to_vec();
            let mut data = rec.into_bytes();
            data.resize(BLOCK, 0);
            x.extend_from_slice(&data);
            x
        };
        assert!(run(&[pax_of("../../etc/x"), file("innocent", b"x"), end()]).is_err());
        assert!(run(&[pax_of("/etc/x"), file("innocent", b"x"), end()]).is_err());
        assert!(run(&[pax_of("dir/fine.x"), file("innocent", b"x"), end()]).is_ok());
    }

    #[test]
    fn a_member_is_not_forwarded_before_it_is_checked() {
        // the bad member sits after a long good one: the sink sees exactly the good one
        let good = file("good", &vec![1u8; 100_000]);
        let tar = [good.clone(), file("/evil", b"x"), end()].concat();
        let mut out = Vec::new();
        assert!(walk(&mut tar.as_slice(), &mut out, &mut Rules::default()).is_err());
        assert_eq!(out, good);
    }
}

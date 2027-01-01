//! Horcrux-native deduplicating archive format (`compression: "dedup"`).
//!
//! This is NOT the Proxmox Backup Server protocol: it is a content-addressed
//! chunk store that sits next to the archives of one backup storage.
//!
//! - every payload file (manifest, disks, rootfs) is cut into fixed 4 MiB
//!   chunks; a chunk is named by the SHA-256 of its bytes and stored once, gzip
//!   compressed, at `<storage>/.hxchunks/ab/cd/<sha256>`;
//! - the "archive" is a small JSON index (`*.hxidx`) listing each file's
//!   chunks, so a second backup of a guest that mostly didn't change only
//!   writes the chunks that changed (incremental), and identical chunks of
//!   different guests are stored once;
//! - reading a chunk re-hashes it, so extract and verify detect any damage;
//! - deleting a backup runs a garbage collection that removes the chunks no
//!   index refers to any more.
use horcrux_common::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const CHUNK_SIZE: usize = 4 * 1024 * 1024;
pub const INDEX_EXT: &str = "hxidx";
const CHUNK_DIR: &str = ".hxchunks";
const INDEX_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct IndexFile {
    name: String,
    size: u64,
    chunks: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Index {
    version: u32,
    chunk_size: usize,
    files: Vec<IndexFile>,
}

/// What a backup wrote.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DedupStats {
    pub chunks: usize,
    pub new_chunks: usize,
    /// Bytes of chunks written by this backup (after compression).
    pub new_bytes: u64,
    /// Chunk files that were found on disk but damaged (empty, cut off, not a gzip of this chunk) and
    /// were written again by this backup.
    pub repaired_chunks: usize,
}

pub(crate) fn chunk_root(index: &Path) -> PathBuf {
    index
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(CHUNK_DIR)
}

pub(crate) fn chunk_path(root: &Path, hash: &str) -> PathBuf {
    root.join(&hash[0..2]).join(&hash[2..4]).join(hash)
}

pub(crate) fn valid_hash(h: &str) -> bool {
    h.len() == 64
        && h.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn io(e: std::io::Error) -> Error {
    Error::System(format!("backup chunk store: {e}"))
}

fn read_full(f: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        let r = f.read(&mut buf[n..])?;
        if r == 0 {
            break;
        }
        n += r;
    }
    Ok(n)
}

/// What is at a chunk's final name.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum ChunkFile {
    Missing,
    Whole,
    Damaged,
}

/// Is the file at `path` the complete gzip of `raw`? One small read, no gunzip: a gzip file starts with the magic `1f 8b` and
/// ends with the CRC-32 and the length (mod 2^32) of the RAW data, both little endian. We hold the raw chunk, so any empty, short or
/// cut-off file, and any file of another chunk, fails one of these checks. (Whether every byte in the middle is intact is the job
/// of `verify_chunks`, which re-hashes.) Anything that is not a plain file (a planted link) counts as damaged.
fn check_chunk_file(path: &Path, raw: &[u8]) -> ChunkFile {
    let md = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ChunkFile::Missing,
        Err(_) => return ChunkFile::Damaged,
    };
    // 10 byte header + 8 byte trailer + at least the end of the deflate stream
    if !md.is_file() || md.len() < 20 {
        return ChunkFile::Damaged;
    }
    let ok = (|| -> std::io::Result<bool> {
        let mut f = std::fs::File::open(path)?;
        let mut magic = [0u8; 2];
        f.read_exact(&mut magic)?;
        let mut tail = [0u8; 8];
        f.seek(SeekFrom::End(-8))?;
        f.read_exact(&mut tail)?;
        let mut crc = flate2::Crc::new();
        crc.update(raw);
        let crc_now = crc.sum();
        let crc_file = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]);
        let len_file = u32::from_le_bytes([tail[4], tail[5], tail[6], tail[7]]);
        Ok(magic == [0x1f, 0x8b] && crc_file == crc_now && len_file == raw.len() as u32)
    })();
    if ok.unwrap_or(false) {
        ChunkFile::Whole
    } else {
        ChunkFile::Damaged
    }
}

/// A new, empty file of its own name next to `dest` (same folder, so the rename cannot cross a device): `.<leaf>.<counter>.<random>.tmp`,
/// made with create-new (O_EXCL) and O_NOFOLLOW, mode 0600. Two threads, two processes or a crashed earlier run never share a name, and
/// nobody can predict it. The caller removes it on failure: it is the caller's own file.
fn create_tmp(dest: &Path) -> std::io::Result<(std::fs::File, PathBuf)> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let leaf: String = dest
        .file_name()
        .map(|n| n.to_string_lossy().chars().take(80).collect())
        .unwrap_or_default();
    for _ in 0..32 {
        let tmp = dir.join(format!(
            ".{leaf}.{:x}.{:016x}.tmp",
            SEQ.fetch_add(1, Ordering::Relaxed),
            uuid::Uuid::new_v4().as_u128() as u64
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
            .open(&tmp)
        {
            Ok(f) => return Ok((f, tmp)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no unused temporary file name"))
}

fn sync_dir(dir: &Path) {
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Put one packed chunk at its final name, complete or not at all. The bytes go to a new file of its own name in the same folder and are
/// fsynced BEFORE the file gets the final name, so the final name is never seen short or empty (by a reader, by a crash, by
/// another thread). `replace` (the file there is damaged): rename over it. Otherwise the file is linked to the final name, which never
/// replaces a chunk a concurrent writer has just put there (same name = same content). Returns true when this call stored the chunk.
fn store_chunk(path: &Path, packed: &[u8], replace: bool) -> std::io::Result<bool> {
    let (mut f, tmp) = create_tmp(path)?;
    let done = f
        .write_all(packed)
        .and_then(|()| f.sync_all())
        .and_then(|()| {
            drop(f);
            if replace {
                std::fs::rename(&tmp, path).map(|()| true)
            } else {
                match std::fs::hard_link(&tmp, path) {
                    Ok(()) => Ok(true),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                    // a file system without hard links: the name is still free, take it by rename
                    Err(_) if std::fs::symlink_metadata(path).is_err() => {
                        std::fs::rename(&tmp, path).map(|()| true)
                    }
                    Err(e) => Err(e),
                }
            }
        });
    // the temporary name is ours in every case (after a rename it is already gone)
    let _ = std::fs::remove_file(&tmp);
    if done.is_ok() {
        sync_dir(path.parent().unwrap_or_else(|| Path::new(".")));
    }
    done
}

const LOCK_FILE: &str = ".hxchunks.lock";

/// The lock of a chunk store (a file next to the chunk folder; gc removes the chunk folder, so it cannot live in there). A backup
/// holds it SHARED from the first chunk to the written index; gc takes it EXCLUSIVE. Without it gc could delete a chunk a running
/// backup has just decided to reuse: that chunk is old (the grace time looks at the file's age) and not in any index yet, because
/// the running backup has none. `flock` works between threads (separate open files) and between processes. Returns None when the
/// file system has no locks (the caller goes on without: same as before this lock existed).
fn lock_store(storage: &Path, exclusive: bool) -> std::io::Result<Option<std::fs::File>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
        .open(storage.join(LOCK_FILE))?;
    let op = if exclusive {
        nix::libc::LOCK_EX | nix::libc::LOCK_NB
    } else {
        nix::libc::LOCK_SH
    };
    loop {
        // SAFETY: plain flock on a descriptor we own
        if unsafe { nix::libc::flock(f.as_raw_fd(), op) } == 0 {
            return Ok(Some(f));
        }
        let e = std::io::Error::last_os_error();
        match e.raw_os_error() {
            Some(nix::libc::EINTR) => continue,
            Some(nix::libc::EWOULDBLOCK) => return Err(e), // gc: a backup is writing
            Some(nix::libc::ENOLCK) | Some(nix::libc::ENOSYS) | Some(nix::libc::EOPNOTSUPP) => {
                return Ok(None)
            }
            _ => return Err(e),
        }
    }
}

/// Cut `files` (relative to `dir`) into chunks and write the index `out`.
pub fn write_dedup(dir: &Path, files: &[String], out: &Path) -> Result<DedupStats> {
    let root = chunk_root(out);
    std::fs::create_dir_all(&root).map_err(io)?;
    // shared lock until the index is written: gc (a deleted backup) waits for us, or skips this round
    let _store_lock =
        lock_store(out.parent().unwrap_or_else(|| Path::new(".")), false).map_err(io)?;
    let mut stats = DedupStats::default();
    let mut index = Index {
        version: INDEX_VERSION,
        chunk_size: CHUNK_SIZE,
        files: Vec::new(),
    };
    let mut buf = vec![0u8; CHUNK_SIZE];
    for name in files {
        let mut f = std::fs::File::open(dir.join(name)).map_err(io)?;
        let mut entry = IndexFile {
            name: name.clone(),
            size: 0,
            chunks: Vec::new(),
        };
        loop {
            let n = read_full(&mut f, &mut buf).map_err(io)?;
            if n == 0 {
                break;
            }
            let hash = hex::encode(Sha256::digest(&buf[..n]));
            let path = chunk_path(&root, &hash);
            stats.chunks += 1;
            // what is on disk under this name: whole (reuse it), not there (write it) or damaged (write it again)
            let found = check_chunk_file(&path, &buf[..n]);
            if found != ChunkFile::Whole {
                std::fs::create_dir_all(path.parent().expect("chunk path has a parent"))
                    .map_err(io)?;
                let mut enc =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                enc.write_all(&buf[..n]).map_err(io)?;
                let packed = enc.finish().map_err(io)?;
                let replace = found == ChunkFile::Damaged;
                if store_chunk(&path, &packed, replace).map_err(io)? {
                    if replace {
                        tracing::warn!(
                            "backup chunk {hash}: the file on disk was damaged, written again"
                        );
                        stats.repaired_chunks += 1;
                    } else {
                        stats.new_chunks += 1;
                        stats.new_bytes += packed.len() as u64;
                    }
                }
            }
            entry.size += n as u64;
            entry.chunks.push(hash);
        }
        index.files.push(entry);
    }
    let json = serde_json::to_vec(&index)
        .map_err(|e| Error::System(format!("serialize backup index: {e}")))?;
    // a new file of its own name, fsync, rename: the index is the old one or the whole new one, never a part
    let (mut f, tmp) = create_tmp(out).map_err(io)?;
    let done = f
        .write_all(&json)
        .and_then(|()| f.sync_all())
        .and_then(|()| {
            drop(f);
            std::fs::rename(&tmp, out)
        });
    if let Err(e) = done {
        let _ = std::fs::remove_file(&tmp); // ours: made by create_tmp above
        return Err(io(e));
    }
    sync_dir(out.parent().unwrap_or_else(|| Path::new(".")));
    Ok(stats)
}

fn read_index(path: &Path) -> Result<Index> {
    let raw = std::fs::read(path)
        .map_err(|e| Error::System(format!("backup index {}: {e}", path.display())))?;
    let idx: Index = serde_json::from_slice(&raw)
        .map_err(|e| Error::System(format!("invalid backup index {}: {e}", path.display())))?;
    if idx.version > INDEX_VERSION {
        return Err(Error::System(format!(
            "backup index version {} is newer than this Horcrux supports",
            idx.version
        )));
    }
    Ok(idx)
}

/// Every distinct chunk the index refers to, in first-use order.
pub fn index_chunks(index: &Path) -> Result<Vec<String>> {
    let idx = read_index(index)?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for f in &idx.files {
        for h in &f.chunks {
            if !valid_hash(h) {
                return Err(Error::System(format!(
                    "invalid chunk id {h:?} in the index"
                )));
            }
            if seen.insert(h.clone()) {
                out.push(h.clone());
            }
        }
    }
    Ok(out)
}

/// Is `packed` the complete gzip of a chunk that hashes to `hash`? (What is uploaded must be intact: a
/// damaged local chunk is reported, never copied.)
pub fn check_packed(hash: &str, packed: &[u8]) -> Result<()> {
    let mut data = Vec::new();
    flate2::read::GzDecoder::new(packed)
        .read_to_end(&mut data)
        .map_err(|e| Error::System(format!("chunk {hash} is corrupted: {e}")))?;
    let got = hex::encode(Sha256::digest(&data));
    if got != hash {
        return Err(Error::System(format!(
            "chunk {hash} is corrupted (its content hashes to {got})"
        )));
    }
    Ok(())
}

/// One chunk's bytes, checked against its name.
fn load_chunk(root: &Path, hash: &str) -> Result<Vec<u8>> {
    if !valid_hash(hash) {
        return Err(Error::System(format!(
            "invalid chunk id {hash:?} in the index"
        )));
    }
    let path = chunk_path(root, hash);
    let packed = std::fs::read(&path)
        .map_err(|e| Error::System(format!("chunk {hash} is missing or unreadable: {e}")))?;
    let mut data = Vec::new();
    flate2::read::GzDecoder::new(&packed[..])
        .read_to_end(&mut data)
        .map_err(|e| Error::System(format!("chunk {hash} is corrupted: {e}")))?;
    let got = hex::encode(Sha256::digest(&data));
    if got != hash {
        return Err(Error::System(format!(
            "chunk {hash} is corrupted (its content hashes to {got})"
        )));
    }
    Ok(data)
}

/// Rebuild the files of the backup `index` into `dir`.
pub fn extract_dedup(index: &Path, dir: &Path) -> Result<()> {
    let idx = read_index(index)?;
    let root = chunk_root(index);
    for f in &idx.files {
        if f.name.contains('/') || f.name.starts_with('.') {
            return Err(Error::System(format!(
                "invalid file name {:?} in the index",
                f.name
            )));
        }
        let mut out = std::fs::File::create(dir.join(&f.name)).map_err(io)?;
        let mut total = 0u64;
        for h in &f.chunks {
            let data = load_chunk(&root, h)?;
            total += data.len() as u64;
            out.write_all(&data).map_err(io)?;
        }
        if total != f.size {
            return Err(Error::System(format!(
                "{} rebuilt to {total} bytes, the index says {}",
                f.name, f.size
            )));
        }
    }
    Ok(())
}

/// Check every chunk the index refers to (exists, decompresses, hashes to
/// its name); returns the number of chunks checked.
pub fn verify_chunks(index: &Path) -> Result<usize> {
    let idx = read_index(index)?;
    let root = chunk_root(index);
    let mut n = 0;
    for f in &idx.files {
        for h in &f.chunks {
            load_chunk(&root, h)?;
            n += 1;
        }
    }
    Ok(n)
}

/// Remove chunks no index in `storage` refers to. A chunk younger than
/// `grace` is kept: a backup that is still running has written chunks but not
/// yet its index. Returns (chunks removed, bytes freed).
pub fn gc(storage: &Path, grace: std::time::Duration) -> Result<(usize, u64)> {
    let root = storage.join(CHUNK_DIR);
    if !root.is_dir() {
        return Ok((0, 0));
    }
    // not while a backup is writing (it holds the lock shared): its chunks are not in any index yet. Nothing is lost by
    // skipping, the chunks go with the next delete.
    let _store_lock = match lock_store(storage, true) {
        Ok(l) => l,
        Err(e) if e.raw_os_error() == Some(nix::libc::EWOULDBLOCK) => {
            tracing::info!("backup chunk store: cleanup skipped, a backup is being written");
            return Ok((0, 0));
        }
        Err(e) => return Err(io(e)),
    };
    let mut live: HashSet<String> = HashSet::new();
    for e in std::fs::read_dir(storage).map_err(io)?.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == INDEX_EXT) {
            // an unreadable index could refer to anything: keep everything
            let idx = read_index(&p)?;
            live.extend(idx.files.into_iter().flat_map(|f| f.chunks));
        }
    }
    let (mut removed, mut freed) = (0, 0);
    let now = std::time::SystemTime::now();
    for a in std::fs::read_dir(&root).map_err(io)?.flatten() {
        for b in std::fs::read_dir(a.path()).into_iter().flatten().flatten() {
            for c in std::fs::read_dir(b.path()).into_iter().flatten().flatten() {
                let name = c.file_name().to_string_lossy().to_string();
                if !valid_hash(&name) || live.contains(&name) {
                    continue;
                }
                let Ok(md) = c.metadata() else { continue };
                let age = md
                    .modified()
                    .ok()
                    .and_then(|m| now.duration_since(m).ok())
                    .unwrap_or_default();
                if age >= grace && std::fs::remove_file(c.path()).is_ok() {
                    removed += 1;
                    freed += md.len();
                }
            }
            let _ = std::fs::remove_dir(b.path());
        }
        let _ = std::fs::remove_dir(a.path());
    }
    let _ = std::fs::remove_dir(&root);
    Ok((removed, freed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(len: usize, seed: u32) -> Vec<u8> {
        let mut x: u64 = 0x9e3779b97f4a7c15 ^ u64::from(seed);
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect()
    }

    fn chunk_files(storage: &Path) -> usize {
        let root = storage.join(CHUNK_DIR);
        walk(&root)
    }
    fn walk(p: &Path) -> usize {
        std::fs::read_dir(p)
            .map(|rd| {
                rd.flatten()
                    .map(|e| {
                        if e.path().is_dir() {
                            walk(&e.path())
                        } else {
                            1
                        }
                    })
                    .sum()
            })
            .unwrap_or(0)
    }

    #[test]
    fn second_backup_only_stores_changed_chunks_and_roundtrips() {
        let src = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let big = data(CHUNK_SIZE * 2 + 1000, 1);
        std::fs::write(src.path().join("disk-0.img"), &big).unwrap();
        std::fs::write(src.path().join("manifest.json"), b"{\"a\":1}").unwrap();
        let names = vec!["manifest.json".to_string(), "disk-0.img".to_string()];
        let idx1 = store.path().join("one.hxidx");
        let s1 = write_dedup(src.path(), &names, &idx1).unwrap();
        assert_eq!((s1.chunks, s1.new_chunks), (4, 4));

        // change a few bytes in the middle chunk only
        let mut changed = big.clone();
        changed[CHUNK_SIZE + 10] ^= 0xff;
        std::fs::write(src.path().join("disk-0.img"), &changed).unwrap();
        let idx2 = store.path().join("two.hxidx");
        let s2 = write_dedup(src.path(), &names, &idx2).unwrap();
        assert_eq!(s2.chunks, 4);
        assert_eq!(s2.new_chunks, 1, "only the changed chunk is written");
        assert!(s2.new_bytes < s1.new_bytes);
        assert_eq!(chunk_files(store.path()), 5);

        // both restore byte for byte
        for (idx, want) in [(&idx1, &big), (&idx2, &changed)] {
            let out = tempfile::tempdir().unwrap();
            extract_dedup(idx, out.path()).unwrap();
            assert_eq!(&std::fs::read(out.path().join("disk-0.img")).unwrap(), want);
            assert_eq!(
                std::fs::read(out.path().join("manifest.json")).unwrap(),
                b"{\"a\":1}"
            );
            assert_eq!(verify_chunks(idx).unwrap(), 4);
        }
    }

    #[test]
    fn damage_is_detected_and_gc_keeps_shared_chunks() {
        let src = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("f"), data(CHUNK_SIZE + 5, 7)).unwrap();
        let names = vec!["f".to_string()];
        let a = store.path().join("a.hxidx");
        let b = store.path().join("b.hxidx");
        write_dedup(src.path(), &names, &a).unwrap();
        write_dedup(src.path(), &names, &b).unwrap();
        assert_eq!(chunk_files(store.path()), 2);

        // deleting one backup keeps what the other needs
        std::fs::remove_file(&a).unwrap();
        assert_eq!(gc(store.path(), std::time::Duration::ZERO).unwrap().0, 0);
        assert_eq!(verify_chunks(&b).unwrap(), 2);

        // a flipped byte in a chunk is found by verify and by extract
        let idx = read_index(&b).unwrap();
        let victim = chunk_path(&store.path().join(CHUNK_DIR), &idx.files[0].chunks[0]);
        let mut packed = std::fs::read(&victim).unwrap();
        let mid = packed.len() / 2;
        packed[mid] ^= 0x55;
        std::fs::write(&victim, packed).unwrap();
        assert!(verify_chunks(&b)
            .unwrap_err()
            .to_string()
            .contains("corrupted"));
        let out = tempfile::tempdir().unwrap();
        assert!(extract_dedup(&b, out.path()).is_err());
        // a missing chunk too
        std::fs::remove_file(&victim).unwrap();
        assert!(verify_chunks(&b)
            .unwrap_err()
            .to_string()
            .contains("missing"));

        // deleting the last backup frees everything (a young chunk survives the grace period)
        std::fs::remove_file(&b).unwrap();
        let (n, _) = gc(store.path(), std::time::Duration::from_secs(3600)).unwrap();
        assert_eq!(n, 0, "young chunks are kept");
        let (n, freed) = gc(store.path(), std::time::Duration::ZERO).unwrap();
        assert_eq!(n, 1);
        assert!(freed > 0);
        assert!(!store.path().join(CHUNK_DIR).exists());
    }

    #[test]
    fn index_names_and_ids_are_validated() {
        let store = tempfile::tempdir().unwrap();
        let idx = store.path().join("x.hxidx");
        std::fs::write(
            &idx,
            r#"{"version":1,"chunk_size":4194304,"files":[{"name":"../evil","size":0,"chunks":[]}]}"#,
        )
        .unwrap();
        let out = tempfile::tempdir().unwrap();
        assert!(extract_dedup(&idx, out.path())
            .unwrap_err()
            .to_string()
            .contains("invalid file name"));
        std::fs::write(
            &idx,
            r#"{"version":1,"chunk_size":4194304,"files":[{"name":"f","size":1,"chunks":["../../etc/passwd"]}]}"#,
        )
        .unwrap();
        assert!(extract_dedup(&idx, out.path())
            .unwrap_err()
            .to_string()
            .contains("invalid chunk id"));
        std::fs::write(&idx, r#"{"version":9,"chunk_size":1,"files":[]}"#).unwrap();
        assert!(verify_chunks(&idx)
            .unwrap_err()
            .to_string()
            .contains("newer"));
    }

    // ---- the chunk store under concurrency, crashes and a full disk -------------------------------------------------------

    /// A source file of `2 chunks + seed * 1000` bytes whose first chunk is the same for every seed (so all writers hammer one
    /// shared chunk) and whose other chunks differ.
    fn source(root: &Path, seed: u32) -> (PathBuf, Vec<u8>) {
        let dir = root.join(format!("s{seed}"));
        std::fs::create_dir_all(&dir).unwrap();
        let mut body = data(CHUNK_SIZE, 0);
        body.extend(data(CHUNK_SIZE + seed as usize * 1000, 100 + seed));
        std::fs::write(dir.join("disk.img"), &body).unwrap();
        (dir, body)
    }

    /// The backup says ok: it must restore byte for byte.
    fn assert_restores(idx: &Path, want: &[u8]) {
        assert_eq!(
            verify_chunks(idx).unwrap(),
            want.len().div_ceil(CHUNK_SIZE),
            "{idx:?}"
        );
        let out = tempfile::tempdir().unwrap();
        extract_dedup(idx, out.path()).unwrap();
        assert!(
            std::fs::read(out.path().join("disk.img")).unwrap() == want,
            "{idx:?} restores different bytes"
        );
    }

    /// Only whole chunk files and our own `.tmp` files may be in the chunk store.
    fn assert_store_is_clean(storage: &Path) {
        fn walk(p: &Path, bad: &mut Vec<PathBuf>, root: &Path) {
            for e in std::fs::read_dir(p).unwrap().flatten() {
                let (path, name) = (e.path(), e.file_name().to_string_lossy().to_string());
                if path.is_dir() {
                    walk(&path, bad, root);
                } else if valid_hash(&name) {
                    if load_chunk(root, &name).is_err() {
                        bad.push(path);
                    }
                } else if !(name.starts_with('.') && name.ends_with(".tmp")) {
                    bad.push(path);
                }
            }
        }
        let root = storage.join(CHUNK_DIR);
        let mut bad = Vec::new();
        if root.is_dir() {
            walk(&root, &mut bad, &root);
        }
        assert!(
            bad.is_empty(),
            "damaged or foreign files in the chunk store: {bad:?}"
        );
    }

    #[test]
    fn sixteen_threads_writing_the_same_chunks_never_damage_one() {
        let storage = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let (dir, body) = source(src.path(), 1);
        for round in 0..3 {
            let s = storage.path().join(format!("r{round}"));
            std::fs::create_dir_all(&s).unwrap();
            let gate = std::sync::Arc::new(std::sync::Barrier::new(16));
            let hs: Vec<_> = (0..16)
                .map(|t| {
                    let (gate, s, d) = (gate.clone(), s.clone(), dir.clone());
                    std::thread::spawn(move || {
                        gate.wait();
                        write_dedup(
                            &d,
                            &["disk.img".to_string()],
                            &s.join(format!("b{t}.hxidx")),
                        )
                    })
                })
                .collect();
            for h in hs {
                h.join().unwrap().expect("a concurrent backup failed");
            }
            for t in 0..16 {
                assert_restores(&s.join(format!("b{t}.hxidx")), &body);
            }
            assert_store_is_clean(&s);
            // nothing is left over from the writers: only chunks
            let mut tmp = 0;
            for e in walkdir_files(&s.join(CHUNK_DIR)) {
                if e.to_string_lossy().ends_with(".tmp") {
                    tmp += 1;
                }
            }
            assert_eq!(
                tmp, 0,
                "temporary files left behind by writers that did not fail"
            );
        }
    }

    fn walkdir_files(p: &Path) -> Vec<PathBuf> {
        let mut v = Vec::new();
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                v.extend(walkdir_files(&e.path()));
            } else {
                v.push(e.path());
            }
        }
        v
    }

    /// Empty, cut off, of another chunk, a planted link: all are found by the 10 byte check and written again.
    #[test]
    fn a_damaged_chunk_file_is_found_and_written_again() {
        let storage = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let (dir, body) = source(src.path(), 2);
        let first = storage.path().join("a.hxidx");
        write_dedup(&dir, &["disk.img".into()], &first).unwrap();
        let root = storage.path().join(CHUNK_DIR);
        let idx = read_index(&first).unwrap();
        let paths: Vec<PathBuf> = idx.files[0]
            .chunks
            .iter()
            .map(|h| chunk_path(&root, h))
            .collect();
        assert_eq!(paths.len(), 3);
        let good = std::fs::read(&paths[0]).unwrap();
        // 1 empty, 2 cut off in the middle, 3 a link to a file of somebody else
        std::fs::write(&paths[0], b"").unwrap();
        std::fs::write(&paths[1], &std::fs::read(&paths[1]).unwrap()[..1000]).unwrap();
        let victim = storage.path().join("victim");
        std::fs::write(&victim, "not ours").unwrap();
        std::fs::remove_file(&paths[2]).unwrap();
        std::os::unix::fs::symlink(&victim, &paths[2]).unwrap();
        let st = write_dedup(&dir, &["disk.img".into()], &storage.path().join("b.hxidx")).unwrap();
        assert_eq!(st.repaired_chunks, 3, "{st:?}");
        assert_eq!(st.new_chunks, 0);
        assert_eq!(std::fs::read(&paths[0]).unwrap(), good);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "not ours");
        assert_restores(&storage.path().join("b.hxidx"), &body);
        // and a whole chunk is left alone (same inode)
        use std::os::unix::fs::MetadataExt;
        let ino = std::fs::metadata(&paths[0]).unwrap().ino();
        let st = write_dedup(&dir, &["disk.img".into()], &storage.path().join("c.hxidx")).unwrap();
        assert_eq!((st.repaired_chunks, st.new_chunks), (0, 0));
        assert_eq!(std::fs::metadata(&paths[0]).unwrap().ino(), ino);
    }

    /// The child of the kill and disk-full tests: does nothing in a normal run. `HX_DEDUP_CHILD` = `mode|storage|sources|ok-log`.
    #[test]
    fn child_writer() {
        let Ok(spec) = std::env::var("HX_DEDUP_CHILD") else {
            return;
        };
        let v: Vec<&str> = spec.split('|').collect();
        let (mode, storage, srcs, oklog) = (
            v[0],
            PathBuf::from(v[1]),
            PathBuf::from(v[2]),
            PathBuf::from(v[3]),
        );
        if mode == "fsize" {
            // the disk fills up: a write beyond 1 MiB of one file fails (EFBIG), like ENOSPC
            unsafe {
                nix::libc::signal(nix::libc::SIGXFSZ, nix::libc::SIG_IGN);
                let l = nix::libc::rlimit {
                    rlim_cur: 1 << 20,
                    rlim_max: 1 << 20,
                };
                assert_eq!(nix::libc::setrlimit(nix::libc::RLIMIT_FSIZE, &l), 0);
            }
        }
        use std::io::Write;
        let log = |line: String| {
            // one small append: atomic, so the parent reads whole lines even after a kill
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&oklog)
                .unwrap();
            f.write_all(line.as_bytes()).unwrap();
        };
        for i in 0u32.. {
            let name = format!("b{}-{i}.hxidx", std::process::id());
            let (seed, dir) = if mode == "run" {
                // a backup of its own content every time (one shared chunk, one new chunk), so every cycle really writes
                let seed = 1000 + (std::process::id() % 10_000) * 100 + i % 100;
                let dir = srcs.join(format!("c{}-{i}", std::process::id()));
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("disk.img"), body_of(seed)).unwrap();
                (seed, dir)
            } else {
                let seed = i % 4;
                (seed, srcs.join(format!("s{seed}")))
            };
            // "S" just before the write, "K" just after it said ok: what is between them is a write in progress
            log(format!("S {name} {seed}\n"));
            let r = write_dedup(&dir, &["disk.img".into()], &storage.join(&name));
            match r {
                Ok(_) => log(format!("K {name} {seed}\n")),
                Err(_) if mode == "fsize" => return, // the failure is the point
                Err(e) => panic!("{e}"),
            }
            if mode == "run" {
                let _ = std::fs::remove_dir_all(&dir); // ours: made above
            }
            if mode == "fsize" && i > 50 {
                panic!("the write limit never hit");
            }
        }
    }

    fn child(mode: &str, storage: &Path, srcs: &Path, oklog: &Path) -> std::process::Child {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "backup::dedup::tests::child_writer",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(
                "HX_DEDUP_CHILD",
                format!(
                    "{mode}|{}|{}|{}",
                    storage.display(),
                    srcs.display(),
                    oklog.display()
                ),
            )
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }

    /// The bytes of the source of seed `seed`: 0..4 are the `source()` files; a larger seed is 1 MiB of its own (one chunk that is
    /// new every time, and small: under a slow host the time of this test is the time of generating, gzipping and syncing it).
    fn body_of(seed: u32) -> Vec<u8> {
        if seed < 4 {
            let mut b = data(CHUNK_SIZE, 0);
            b.extend(data(CHUNK_SIZE + seed as usize * 1000, 100 + seed));
            b
        } else {
            data(1 << 20, seed)
        }
    }

    /// Every backup the child reported ok ("K" lines from line `from` on) restores byte for byte; what it was doing when it
    /// died may not. Returns the number of lines in the log.
    fn check_ok_backups(storage: &Path, oklog: &Path, from: usize) -> usize {
        let text = std::fs::read_to_string(oklog).unwrap_or_default();
        let mut n = 0;
        for line in text.lines() {
            n += 1;
            if n <= from {
                continue;
            }
            let mut it = line.split(' ');
            if it.next() != Some("K") {
                continue;
            }
            let (name, seed) = (it.next().unwrap(), it.next().unwrap());
            assert_restores(&storage.join(name), &body_of(seed.parse().unwrap()));
        }
        n
    }

    /// State-driven, not lucky: cycles go on until at least `want` (3; `HX_KILL_TEST_GOAL`) children were killed IN THE MIDDLE of a backup
    /// ("S" logged, no "K" yet) and at least `want` backups finished ok, whatever the speed of the host. The moment of the kill adapts: 3 cycles in a row where
    /// nothing finished -> wait twice as long; 3 in a row where the child was not caught writing -> half as long. A loud end after
    /// `MAX_CYCLES`, with the numbers.
    #[test]
    fn kill_minus_nine_in_the_middle_of_writes_leaves_no_damaged_chunk_and_every_ok_backup_restores(
    ) {
        const MAX_CYCLES: u32 = 300;
        // 3 killed and 3 finished in CI (a loaded shard took 15 minutes for 5 and 5); the nightly sets HX_KILL_TEST_GOAL=5
        let want: usize = std::env::var("HX_KILL_TEST_GOAL")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|n| *n >= 1)
            .unwrap_or(3);
        let storage = tempfile::tempdir().unwrap();
        let srcs = tempfile::tempdir().unwrap();
        let oklog = storage.path().join("ok.log");
        let lines = |p: &Path| {
            std::fs::read_to_string(p)
                .map(|t| t.lines().count())
                .unwrap_or(0)
        };
        let mut wait = std::time::Duration::from_millis(300);
        let (mut mid, mut done, mut cycles) = (0usize, 0usize, 0u32);
        let (mut none_streak, mut caught_none_streak) = (0, 0);
        let mut checked = 0;
        while (mid < want || done < want) && cycles < MAX_CYCLES {
            cycles += 1;
            let before = lines(&oklog);
            let mut c = child("run", storage.path(), srcs.path(), &oklog);
            // the child is writing from its first "S" line on
            let t = std::time::Instant::now();
            while lines(&oklog) <= before {
                assert!(
                    t.elapsed() < std::time::Duration::from_secs(300),
                    "the child never started a backup in 300 s (cycle {cycles})"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            std::thread::sleep(wait);
            c.kill().unwrap(); // SIGKILL
            c.wait().unwrap();
            let text = std::fs::read_to_string(&oklog).unwrap();
            let this: Vec<&str> = text.lines().skip(before).collect();
            let finished = this.iter().filter(|l| l.starts_with("K ")).count();
            let caught = this.last().is_some_and(|l| l.starts_with("S "));
            done += finished;
            mid += usize::from(caught);
            checked = check_ok_backups(storage.path(), &oklog, checked);
            if finished == 0 {
                none_streak += 1;
                caught_none_streak = 0;
            } else if !caught {
                caught_none_streak += 1;
                none_streak = 0;
            } else {
                none_streak = 0;
                caught_none_streak = 0;
            }
            if none_streak >= 3 {
                wait = (wait * 2).min(std::time::Duration::from_secs(120));
                none_streak = 0;
            }
            if caught_none_streak >= 3 {
                wait = (wait / 2).max(std::time::Duration::from_millis(2));
                caught_none_streak = 0;
            }
        }
        eprintln!("kill test: {cycles} cycles, {mid} killed mid-write, {done} finished ok, last wait {wait:?}");
        assert!(
            mid >= want && done >= want,
            "after {cycles} cycles only {mid} children were killed in the middle of a backup and only {done} backups finished \
             (want {want} of each): the test could not do its job on this host"
        );
        // whatever the killed writers left: only our own .tmp files, and every chunk under a final name is whole
        assert_store_is_clean(storage.path());
        // the next backup on the same store works and restores
        let (dir, body) = source(srcs.path(), 3);
        write_dedup(
            &dir,
            &["disk.img".into()],
            &storage.path().join("after.hxidx"),
        )
        .unwrap();
        assert_restores(&storage.path().join("after.hxidx"), &body);
    }

    #[test]
    fn a_write_that_fails_half_way_leaves_no_partial_chunk_and_no_false_ok() {
        let storage = tempfile::tempdir().unwrap();
        let srcs = tempfile::tempdir().unwrap();
        for s in 0..4 {
            source(srcs.path(), s);
        }
        let oklog = storage.path().join("ok.log");
        let mut c = child("fsize", storage.path(), srcs.path(), &oklog);
        assert!(
            c.wait().unwrap().success(),
            "the child must see the write fail, not finish or crash"
        );
        check_ok_backups(storage.path(), &oklog, 0);
        assert_store_is_clean(storage.path());
        assert!(!storage.path().join("b-failed.hxidx").exists());
        // no index is left for the failed backup either
        for e in std::fs::read_dir(storage.path()).unwrap().flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.ends_with(".hxidx") {
                assert!(
                    std::fs::read_to_string(storage.path().join("ok.log"))
                        .unwrap_or_default()
                        .contains(&format!("K {n} ")),
                    "index {n} of a backup that did not say ok"
                );
            }
        }
    }

    /// A real small file system (needs root and mount; skipped where the test cannot mount one).
    #[test]
    fn a_full_tmpfs_fails_the_backup_cleanly_and_the_next_one_works() {
        let mnt = tempfile::tempdir().unwrap();
        let st = std::process::Command::new("mount")
            .args(["-t", "tmpfs", "-o", "size=7m", "tmpfs"])
            .arg(mnt.path())
            .status();
        if !st.map(|s| s.success()).unwrap_or(false) {
            eprintln!("SKIPPED: cannot mount a tmpfs here (needs root)");
            return;
        }
        struct Umount(PathBuf);
        impl Drop for Umount {
            fn drop(&mut self) {
                let _ = std::process::Command::new("umount").arg(&self.0).status();
            }
        }
        let _u = Umount(mnt.path().to_path_buf());
        let srcs = tempfile::tempdir().unwrap();
        let bodies: Vec<Vec<u8>> = (0..4).map(|s| source(srcs.path(), s).1).collect();
        let mut oks = Vec::new();
        let mut failed = 0;
        for seed in 0..4u32 {
            // random data does not compress: 2 chunks = 8 MiB do not fit in 7 MiB
            let name = format!("t{seed}.hxidx");
            match write_dedup(
                &srcs.path().join(format!("s{seed}")),
                &["disk.img".into()],
                &mnt.path().join(&name),
            ) {
                Ok(_) => oks.push((name, seed)),
                Err(_) => failed += 1,
            }
        }
        assert!(failed > 0, "the tmpfs never got full");
        assert_store_is_clean(mnt.path());
        for (name, seed) in &oks {
            assert_restores(&mnt.path().join(name), &bodies[*seed as usize]);
        }
        for e in std::fs::read_dir(mnt.path()).unwrap().flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            assert!(
                n == CHUNK_DIR || n == LOCK_FILE || oks.iter().any(|(o, _)| *o == n),
                "index {n} left by a failed backup"
            );
        }
    }

    /// Delete-a-backup runs gc while another backup of the same content is being written: the running backup has decided to reuse
    /// a chunk (its file is old, so the grace time does not protect it) and has no index yet, so gc finds the chunk unreferenced.
    #[test]
    fn gc_never_deletes_a_chunk_a_running_backup_reuses() {
        for round in 0..15 {
            let storage = tempfile::tempdir().unwrap();
            let src = tempfile::tempdir().unwrap();
            let (dir, body) = source(src.path(), 2);
            let a = storage.path().join("a.hxidx");
            write_dedup(&dir, &["disk.img".into()], &a).unwrap();
            std::fs::remove_file(&a).unwrap(); // the backup A is deleted: its chunks are unreferenced
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let g = {
                let (stop, s) = (stop.clone(), storage.path().to_path_buf());
                std::thread::spawn(move || {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let _ = gc(&s, std::time::Duration::ZERO);
                    }
                })
            };
            let b = storage.path().join("b.hxidx");
            let r = write_dedup(&dir, &["disk.img".into()], &b);
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            g.join().unwrap();
            r.unwrap();
            assert_restores(&b, &body);
            let _ = round;
        }
    }

    #[test]
    fn gc_leaves_everything_alone_while_a_backup_holds_the_store() {
        let storage = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let (dir, _) = source(src.path(), 1);
        let a = storage.path().join("a.hxidx");
        write_dedup(&dir, &["disk.img".into()], &a).unwrap();
        std::fs::remove_file(&a).unwrap();
        let before = chunk_files(storage.path());
        assert!(before > 0);
        {
            let _running = lock_store(storage.path(), false).unwrap();
            assert_eq!(
                gc(storage.path(), std::time::Duration::ZERO).unwrap(),
                (0, 0)
            );
            assert_eq!(chunk_files(storage.path()), before);
        }
        // the backup is over: now the unreferenced chunks go
        assert_eq!(
            gc(storage.path(), std::time::Duration::ZERO).unwrap().0,
            before
        );
    }
}

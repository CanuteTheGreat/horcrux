//! File and drive transfer and the guest printer for native clients (C5):
//! the web client's `files` data channel protocol (see the node's
//! `hxc/files.rs`), with files read from and written to the client's disk.
//! The receiver acknowledges every data message; a sender keeps at most
//! the window in flight.
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Unacknowledged bytes in flight per upload (the node's default window).
pub const WINDOW: u64 = 1 << 20;
/// Data message size (every node and browser takes it).
pub const CHUNK: usize = 32 << 10;

/// What the app asks for. Ids (and list request numbers) are the app's
/// own, below 2^31.
#[derive(Debug, Clone, PartialEq)]
pub enum FileCmd {
    List {
        req: u32,
        path: String,
    },
    /// Upload a local file into a folder of the guest (relative to its
    /// file root, `""` = the root).
    Upload {
        id: u32,
        local: PathBuf,
        dir: String,
    },
    /// Download a guest file into a local folder.
    Download {
        id: u32,
        path: String,
        dest: PathBuf,
    },
    Cancel {
        id: u32,
    },
    /// Where print jobs go from now on (kept across reconnects).
    PrintDir {
        dir: PathBuf,
    },
}

/// What happened, for the app (also its JSON for the mobile apps).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum FileEvent {
    Listing {
        req: u32,
        path: String,
        root: String,
        entries: Value,
        error: Option<String>,
    },
    Progress {
        id: u32,
        up: bool,
        name: String,
        bytes: u64,
        size: u64,
    },
    Done {
        id: u32,
        up: bool,
        name: String,
        size: u64,
        /// Upload: where it is in the guest; download: the local file.
        path: String,
    },
    Failed {
        id: u32,
        name: String,
        error: String,
    },
    /// The guest printed: the job is a local file now (PDF).
    Print {
        id: u32,
        name: String,
        size: u64,
        mime: String,
        path: String,
    },
}

/// A message for the `files` channel.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    Text(String),
    Data(Vec<u8>),
}

struct Up {
    file: File,
    name: String,
    size: u64,
    sent: u64,
    acked: u64,
}

struct Down {
    file: Option<File>,
    part: PathBuf,
    dest: PathBuf,
    name: String,
    size: u64,
    got: u64,
    print: bool,
    mime: String,
}

/// Where print jobs are saved, shared by the connections of a session.
pub type PrintDir = std::sync::Arc<std::sync::Mutex<PathBuf>>;

#[derive(Default)]
pub struct FileClient {
    ups: HashMap<u32, Up>,
    downs: HashMap<u32, Down>,
    print_dir: PrintDir,
}

/// `name`, else `name (1).ext`, ... whichever is free in `dir`.
pub fn free_name(dir: &Path, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1..)
        .map(|n| format!("{stem} ({n}){ext}"))
        .find(|c| !dir.join(c).exists())
        .unwrap_or_else(|| name.to_string())
}

/// A name from the guest, made safe for a local file.
fn local_name(name: &str) -> String {
    let n: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let n = n.trim_matches(|c| c == '.' || c == ' ').to_string();
    if n.is_empty() {
        "file".into()
    } else {
        n
    }
}

fn data_msg(id: u32, off: u64, b: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(12 + b.len());
    m.extend_from_slice(&id.to_le_bytes());
    m.extend_from_slice(&off.to_le_bytes());
    m.extend_from_slice(b);
    m
}

impl FileClient {
    pub fn new(print_dir: PrintDir) -> Self {
        Self {
            print_dir,
            ..Default::default()
        }
    }

    fn print_dir(&self) -> PathBuf {
        self.print_dir.lock().map(|p| p.clone()).unwrap_or_default()
    }

    /// An app command: the messages to send and any immediate events.
    pub fn command(&mut self, c: FileCmd) -> (Vec<Out>, Vec<FileEvent>) {
        match c {
            FileCmd::List { req, path } => (
                vec![Out::Text(
                    json!({"t": "list", "req": req, "path": path}).to_string(),
                )],
                vec![],
            ),
            FileCmd::Upload { id, local, dir } => {
                let name = local
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let opened = File::open(&local).and_then(|f| {
                    let m = f.metadata()?;
                    if m.is_dir() {
                        return Err(std::io::Error::other("folders cannot be uploaded"));
                    }
                    Ok((f, m.len()))
                });
                match opened {
                    Ok((file, size)) => {
                        let open =
                            json!({"t": "put", "id": id, "path": dir, "name": name, "size": size});
                        self.ups.insert(
                            id,
                            Up {
                                file,
                                name,
                                size,
                                sent: 0,
                                acked: 0,
                            },
                        );
                        let mut out = vec![Out::Text(open.to_string())];
                        out.extend(self.pump());
                        (out, vec![])
                    }
                    Err(e) => (
                        vec![],
                        vec![FileEvent::Failed {
                            id,
                            name,
                            error: e.to_string(),
                        }],
                    ),
                }
            }
            FileCmd::Download { id, path, dest } => {
                let name = path.rsplit('/').next().unwrap_or("").to_string();
                self.downs.insert(
                    id,
                    Down {
                        file: None,
                        part: PathBuf::new(),
                        dest,
                        name,
                        size: 0,
                        got: 0,
                        print: false,
                        mime: String::new(),
                    },
                );
                (
                    vec![Out::Text(
                        json!({"t": "get", "id": id, "path": path}).to_string(),
                    )],
                    vec![],
                )
            }
            FileCmd::PrintDir { dir } => {
                if let Ok(mut p) = self.print_dir.lock() {
                    *p = dir;
                }
                (vec![], vec![])
            }
            FileCmd::Cancel { id } => {
                let mut ev = vec![];
                if let Some(u) = self.ups.remove(&id) {
                    ev.push(FileEvent::Failed {
                        id,
                        name: u.name,
                        error: "cancelled".into(),
                    });
                }
                if let Some(d) = self.downs.remove(&id) {
                    let _ = std::fs::remove_file(&d.part);
                    ev.push(FileEvent::Failed {
                        id,
                        name: d.name,
                        error: "cancelled".into(),
                    });
                }
                (
                    vec![Out::Text(json!({"t": "cancel", "id": id}).to_string())],
                    ev,
                )
            }
        }
    }

    /// Upload data that fits in the windows now.
    pub fn pump(&mut self) -> Vec<Out> {
        let mut out = Vec::new();
        let mut failed = Vec::new();
        let mut buf = vec![0u8; CHUNK];
        for (id, u) in self.ups.iter_mut() {
            while u.sent < u.size && u.sent - u.acked < WINDOW {
                let want = ((u.size - u.sent) as usize).min(CHUNK);
                match u.file.read(&mut buf[..want]) {
                    Ok(0) | Err(_) => {
                        failed.push(*id);
                        break;
                    }
                    Ok(n) => {
                        out.push(Out::Data(data_msg(*id, u.sent, &buf[..n])));
                        u.sent += n as u64;
                    }
                }
            }
        }
        for id in failed {
            self.ups.remove(&id);
            out.push(Out::Text(json!({"t": "cancel", "id": id}).to_string()));
        }
        out
    }

    /// A message from the node on the `files` channel.
    pub fn message(&mut self, data: &[u8], binary: bool) -> (Vec<Out>, Vec<FileEvent>) {
        if binary {
            return self.data(data);
        }
        let Ok(v) = serde_json::from_slice::<Value>(data) else {
            return (vec![], vec![]);
        };
        let id = v["id"].as_u64().unwrap_or(0) as u32;
        let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
        match v["t"].as_str().unwrap_or("") {
            "listing" => (
                vec![],
                vec![FileEvent::Listing {
                    req: v["req"].as_u64().unwrap_or(0) as u32,
                    path: s("path"),
                    root: s("root"),
                    entries: v["entries"].clone(),
                    error: v["error"].as_str().map(str::to_string),
                }],
            ),
            "open" => {
                let print = v["kind"] == "print";
                if print {
                    let dest = self.print_dir();
                    let _ = std::fs::create_dir_all(&dest);
                    self.downs.insert(
                        id,
                        Down {
                            file: None,
                            part: PathBuf::new(),
                            dest,
                            name: s("name"),
                            size: 0,
                            got: 0,
                            print: true,
                            mime: s("mime"),
                        },
                    );
                }
                let Some(d) = self.downs.get_mut(&id) else {
                    return (
                        vec![Out::Text(json!({"t": "cancel", "id": id}).to_string())],
                        vec![],
                    );
                };
                if !s("name").is_empty() {
                    d.name = s("name");
                }
                d.size = v["size"].as_u64().unwrap_or(0);
                d.mime = s("mime");
                d.part = d.dest.join(format!(".{}.{id}.part", local_name(&d.name)));
                match File::create(&d.part) {
                    Ok(f) => d.file = Some(f),
                    Err(e) => {
                        let name = d.name.clone();
                        self.downs.remove(&id);
                        return (
                            vec![Out::Text(json!({"t": "cancel", "id": id}).to_string())],
                            vec![FileEvent::Failed {
                                id,
                                name,
                                error: e.to_string(),
                            }],
                        );
                    }
                }
                if d.size == 0 {
                    return self.finish_down(id);
                }
                (vec![], vec![])
            }
            "status" => {
                if let Some(e) = v["error"].as_str() {
                    let name = self
                        .ups
                        .remove(&id)
                        .map(|u| u.name)
                        .or_else(|| {
                            self.downs.remove(&id).map(|d| {
                                let _ = std::fs::remove_file(&d.part);
                                d.name
                            })
                        })
                        .unwrap_or_default();
                    return (
                        vec![],
                        vec![FileEvent::Failed {
                            id,
                            name,
                            error: e.to_string(),
                        }],
                    );
                }
                let Some(u) = self.ups.get_mut(&id) else {
                    return (vec![], vec![]);
                };
                u.acked = u.acked.max(v["bytes"].as_u64().unwrap_or(0));
                if v["done"].as_bool() == Some(true) {
                    let u = self.ups.remove(&id).unwrap();
                    return (
                        vec![],
                        vec![FileEvent::Done {
                            id,
                            up: true,
                            name: u.name,
                            size: u.size,
                            path: s("path"),
                        }],
                    );
                }
                let ev = FileEvent::Progress {
                    id,
                    up: true,
                    name: u.name.clone(),
                    bytes: u.acked,
                    size: u.size,
                };
                (self.pump(), vec![ev])
            }
            "cancel" => {
                let (_, ev) = self.command(FileCmd::Cancel { id });
                (vec![], ev)
            }
            _ => (vec![], vec![]),
        }
    }

    fn data(&mut self, b: &[u8]) -> (Vec<Out>, Vec<FileEvent>) {
        if b.len() < 12 {
            return (vec![], vec![]);
        }
        let id = u32::from_le_bytes(b[..4].try_into().unwrap());
        let off = u64::from_le_bytes(b[4..12].try_into().unwrap());
        let Some(d) = self.downs.get_mut(&id) else {
            return (vec![], vec![]);
        };
        let bytes = &b[12..];
        let err = if off != d.got || d.got + bytes.len() as u64 > d.size {
            Some("data out of order".to_string())
        } else {
            d.file
                .as_mut()
                .map(|f| f.write_all(bytes).map_err(|e| e.to_string()))
                .unwrap_or(Err("not open".into()))
                .err()
        };
        if let Some(e) = err {
            let (o, ev) = self.command(FileCmd::Cancel { id });
            let ev = ev
                .into_iter()
                .map(|x| match x {
                    FileEvent::Failed { id, name, .. } => FileEvent::Failed {
                        id,
                        name,
                        error: e.clone(),
                    },
                    x => x,
                })
                .collect();
            return (o, ev);
        }
        d.got += bytes.len() as u64;
        let done = d.got == d.size;
        let ack =
            Out::Text(json!({"t": "status", "id": id, "bytes": d.got, "done": done}).to_string());
        if done {
            let (mut o, ev) = self.finish_down(id);
            o.insert(0, ack);
            return (o, ev);
        }
        let ev = (!d.print).then(|| FileEvent::Progress {
            id,
            up: false,
            name: d.name.clone(),
            bytes: d.got,
            size: d.size,
        });
        (vec![ack], ev.into_iter().collect())
    }

    fn finish_down(&mut self, id: u32) -> (Vec<Out>, Vec<FileEvent>) {
        let Some(mut d) = self.downs.remove(&id) else {
            return (vec![], vec![]);
        };
        let r = d
            .file
            .take()
            .map(|mut f| f.flush().and_then(|_| f.sync_all()))
            .unwrap_or(Ok(()));
        let name = free_name(&d.dest, &local_name(&d.name));
        let dst = d.dest.join(&name);
        let out = if d.size == 0 {
            vec![Out::Text(
                json!({"t": "status", "id": id, "bytes": 0, "done": true}).to_string(),
            )]
        } else {
            vec![]
        };
        match r.and_then(|_| std::fs::rename(&d.part, &dst)) {
            Ok(()) => {
                let path = dst.display().to_string();
                let ev = if d.print {
                    FileEvent::Print {
                        id,
                        name,
                        size: d.size,
                        mime: d.mime,
                        path,
                    }
                } else {
                    FileEvent::Done {
                        id,
                        up: false,
                        name,
                        size: d.size,
                        path,
                    }
                };
                (out, vec![ev])
            }
            Err(e) => {
                let _ = std::fs::remove_file(&d.part);
                (
                    out,
                    vec![FileEvent::Failed {
                        id,
                        name: d.name,
                        error: e.to_string(),
                    }],
                )
            }
        }
    }

    /// The connection is gone: every transfer fails with `why`.
    pub fn fail_all(&mut self, why: &str) -> Vec<FileEvent> {
        let mut ev: Vec<FileEvent> = self
            .ups
            .drain()
            .map(|(id, u)| FileEvent::Failed {
                id,
                name: u.name,
                error: why.into(),
            })
            .collect();
        for (id, d) in self.downs.drain() {
            let _ = std::fs::remove_file(&d.part);
            if !d.print {
                ev.push(FileEvent::Failed {
                    id,
                    name: d.name,
                    error: why.into(),
                });
            }
        }
        ev
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hxcc-files-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn text(o: &Out) -> Value {
        match o {
            Out::Text(t) => serde_json::from_str(t).unwrap(),
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn upload_stays_in_the_window_and_finishes() {
        let d = tmp("up");
        let f = d.join("big.bin");
        std::fs::write(&f, vec![5u8; (WINDOW as usize) + 3 * CHUNK + 7]).unwrap();
        let mut c = FileClient::new(std::sync::Arc::new(std::sync::Mutex::new(d.join("print"))));
        let (out, ev) = c.command(FileCmd::Upload {
            id: 1,
            local: f.clone(),
            dir: "Downloads".into(),
        });
        assert!(ev.is_empty());
        assert_eq!(text(&out[0])["t"], "put");
        assert_eq!(text(&out[0])["size"], WINDOW + 3 * CHUNK as u64 + 7);
        let sent: usize = out[1..]
            .iter()
            .map(|o| match o {
                Out::Data(b) => b.len() - 12,
                _ => 0,
            })
            .sum();
        assert_eq!(
            sent as u64, WINDOW,
            "no more than the window before an acknowledgement"
        );
        let (more, ev) = c.message(br#"{"t":"status","id":1,"bytes":65536}"#, false);
        assert!(matches!(ev[0], FileEvent::Progress { bytes: 65536, .. }));
        assert_eq!(more.len(), 2, "64 KiB acknowledged: two more chunks");
        let (_, ev) = c.message(
            br#"{"t":"status","id":1,"bytes":1146887,"done":true,"path":"Downloads/big.bin"}"#,
            false,
        );
        assert!(
            matches!(&ev[0], FileEvent::Done { up: true, path, .. } if path == "Downloads/big.bin")
        );
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn download_and_print_land_on_disk() {
        let d = tmp("down");
        let mut c = FileClient::new(std::sync::Arc::new(std::sync::Mutex::new(d.join("print"))));
        c.command(FileCmd::Download {
            id: 4,
            path: "Docs/a b.txt".into(),
            dest: d.clone(),
        });
        std::fs::write(d.join("a b.txt"), "older").unwrap();
        c.message(
            br#"{"t":"open","id":4,"kind":"file","name":"a b.txt","size":6}"#,
            false,
        );
        let (o, ev) = c.message(&data_msg(4, 0, b"hel"), true);
        assert_eq!(text(&o[0])["bytes"], 3);
        assert!(matches!(
            ev[0],
            FileEvent::Progress {
                bytes: 3,
                size: 6,
                ..
            }
        ));
        let (o, ev) = c.message(&data_msg(4, 3, b"lo!"), true);
        assert_eq!(text(&o[0])["done"], true);
        match &ev[0] {
            FileEvent::Done { path, .. } => {
                assert!(path.ends_with("a b (1).txt"), "{path}");
                assert_eq!(std::fs::read(path).unwrap(), b"hello!");
            }
            e => panic!("{e:?}"),
        }
        // print job: unasked, saved under print_dir
        c.message(
            br#"{"t":"open","id":2147483650,"kind":"print","name":"7-doc.pdf","size":4,"mime":"application/pdf"}"#,
            false,
        );
        let (_, ev) = c.message(&data_msg(2147483650, 0, b"%PDF"), true);
        match &ev[0] {
            FileEvent::Print { path, mime, .. } => {
                assert_eq!(mime, "application/pdf");
                assert_eq!(std::fs::read(path).unwrap(), b"%PDF");
            }
            e => panic!("{e:?}"),
        }
        // out of order data fails the transfer
        c.command(FileCmd::Download {
            id: 5,
            path: "x".into(),
            dest: d.clone(),
        });
        c.message(
            br#"{"t":"open","id":5,"kind":"file","name":"x","size":9}"#,
            false,
        );
        let (o, ev) = c.message(&data_msg(5, 4, b"abc"), true);
        assert_eq!(text(&o[0])["t"], "cancel");
        assert!(matches!(&ev[0], FileEvent::Failed { error, .. } if error.contains("order")));
        assert_eq!(local_name("../a:b"), "_a_b");
        let _ = std::fs::remove_dir_all(d);
    }
}

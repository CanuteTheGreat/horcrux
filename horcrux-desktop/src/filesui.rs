//! The Files window (C5): the guest's folders and the transfers, drawn over
//! the console picture while it is open. Everything here is plain state and
//! pixels; `main.rs` feeds it keys, clicks and the client core's file
//! events, and turns the returned [`Act`] into [`FileCmd`]s. While it is
//! open nothing goes to the guest.
use crate::ui::{self, Canvas, Key, Rect};
use horcrux_console_client::files::{FileCmd, FileEvent};
use serde_json::Value;
use std::path::PathBuf;

/// Request number of the root listing the app asks for by itself (to see
/// whether the guest has a `Downloads` folder); the window's own start at 2.
pub const RESOLVE_REQ: u32 = 1;
/// Finished and failed transfers kept in the list.
const KEEP: usize = 50;
/// Transfer lines shown (the newest).
const SHOWN: usize = 4;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
}

/// The listing's entries as the window shows them: folders first, each
/// group by name without regard to case.
pub fn parse_entries(v: &Value) -> Vec<Entry> {
    let mut out: Vec<Entry> = v
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|e| {
                    Some(Entry {
                        name: e["name"].as_str()?.to_string(),
                        dir: e["dir"].as_bool().unwrap_or(false),
                        size: e["size"].as_u64().unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

pub fn fsize(n: u64) -> String {
    const K: f64 = 1024.0;
    let f = n as f64;
    if n < 1024 {
        format!("{n} B")
    } else if f < K * K {
        format!("{:.1} KB", f / K)
    } else if f < K * K * K {
        format!("{:.1} MB", f / (K * K))
    } else {
        format!("{:.2} GB", f / (K * K * K))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Running,
    Done(String),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Transfer {
    pub id: u32,
    pub up: bool,
    pub print: bool,
    pub name: String,
    pub bytes: u64,
    pub size: u64,
    pub state: State,
}

impl Transfer {
    pub fn line(&self) -> String {
        let what = if self.print {
            "print"
        } else if self.up {
            "up"
        } else {
            "down"
        };
        match &self.state {
            State::Running => {
                let pct = (self.bytes * 100)
                    .checked_div(self.size)
                    .map_or("...".to_string(), |p| format!("{p}%"));
                format!(
                    "{what} {} {pct} ({} of {})",
                    self.name,
                    fsize(self.bytes),
                    fsize(self.size)
                )
            }
            State::Done(p) if p.is_empty() => {
                format!("{what} {} done ({})", self.name, fsize(self.size))
            }
            State::Done(p) => format!("{what} {} done: {p}", self.name),
            State::Failed(e) => format!("{what} {} failed: {e}", self.name),
        }
    }
}

/// What the app has to do after a key or a click.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    None,
    /// List this guest folder.
    List(String),
    /// Download this guest file.
    Download(String),
    Close,
}

/// What a file event means for the rest of the app.
#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    None,
    /// A line for the status/title.
    Text(String),
    /// An upload finished: the open folder may have changed.
    Refresh(String),
    /// The guest printed: the job is this local file.
    Print {
        name: String,
        path: PathBuf,
    },
}

/// Where things are for a window size and text scale.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout {
    pub scale: i32,
    pub panel: Rect,
    pub list: Rect,
    pub row_h: i32,
    pub rows: usize,
    pub xfers: Rect,
    pub hint: Rect,
}

impl Layout {
    pub fn new(w: i32, h: i32, scale: i32) -> Layout {
        let s = scale.max(1);
        let ch = 8 * s;
        let m = ch;
        let panel = Rect {
            x: m,
            y: m,
            w: (w - 2 * m).max(0),
            h: (h - 2 * m).max(0),
        };
        let pad = ch;
        let inner_w = (panel.w - 2 * pad).max(0);
        let top = panel.y + pad + 3 * ch; // title and folder line
        let hint_h = 2 * ch;
        let hint = Rect {
            x: panel.x + pad,
            y: panel.y + panel.h - pad - hint_h,
            w: inner_w,
            h: hint_h,
        };
        let xfers = Rect {
            x: hint.x,
            y: hint.y - ch / 2 - (SHOWN as i32 + 1) * ch,
            w: inner_w,
            h: (SHOWN as i32 + 1) * ch,
        };
        let row_h = ch + ch / 2;
        let list = Rect {
            x: hint.x,
            y: top,
            w: inner_w,
            h: (xfers.y - ch / 2 - top).max(row_h),
        };
        Layout {
            scale: s,
            panel,
            list,
            row_h,
            rows: ((list.h / row_h) as usize).max(1),
            xfers,
            hint,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Row {
    Up,
    Item(usize),
}

pub struct Files {
    pub open: bool,
    /// The session's hello allows files (`hello.files`).
    pub allowed: bool,
    path: String,
    root: String,
    entries: Vec<Entry>,
    selected: usize,
    first: usize,
    loading: bool,
    error: Option<String>,
    pending: Option<u32>,
    next_req: u32,
    next_id: u32,
    pub transfers: Vec<Transfer>,
    /// `Downloads` of the guest's root if it has one (learned from the
    /// first listing), else the root.
    upload_default: Option<String>,
    lay: Layout,
}

impl Default for Files {
    fn default() -> Self {
        Files {
            open: false,
            allowed: false,
            path: String::new(),
            root: String::new(),
            entries: Vec::new(),
            selected: 0,
            first: 0,
            loading: false,
            error: None,
            pending: None,
            next_req: RESOLVE_REQ + 1,
            next_id: 1,
            transfers: Vec::new(),
            upload_default: None,
            lay: Layout::default(),
        }
    }
}

/// Shown when the session does not offer files.
pub const DENIED: &str = "This session does not allow files. The console user needs the \
VM.Console.Files privilege on this VM, file transfer must be enabled on the node (System > \
Horcrux Console), and the guest tools must offer files.";

impl Files {
    /// A new session: forget the old guest's folders and transfers.
    pub fn reset(&mut self) {
        *self = Files::default();
    }

    /// The session's hello. Returns true when the app should ask for the
    /// root listing now (to choose the upload folder).
    pub fn set_hello(&mut self, files: bool) -> bool {
        self.allowed = files;
        files && self.upload_default.is_none()
    }

    pub fn resize(&mut self, w: i32, h: i32, scale: i32) {
        self.lay = Layout::new(w, h, scale);
        self.keep_visible();
    }

    #[cfg(test)]
    pub fn layout(&self) -> &Layout {
        &self.lay
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    #[cfg(test)]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The guest folder dropped files go to: the setting when there is one,
    /// else `Downloads` / the root. `None` until the root listing came.
    pub fn upload_target(&self, setting: Option<String>) -> Option<String> {
        setting.or_else(|| self.upload_default.clone())
    }

    /// Choose the open/close state; opening asks for a fresh listing.
    pub fn set_open(&mut self, on: bool) -> Option<FileCmd> {
        self.open = on;
        if on && self.allowed {
            let p = self.path.clone();
            Some(self.list_cmd(p))
        } else {
            None
        }
    }

    /// A listing request (also remembers it, to ignore stale answers).
    pub fn list_cmd(&mut self, path: String) -> FileCmd {
        let req = self.next_req;
        self.next_req = if req >= 0x7fff_ff00 {
            RESOLVE_REQ + 1
        } else {
            req + 1
        };
        self.pending = Some(req);
        self.loading = true;
        self.error = None;
        FileCmd::List { req, path }
    }

    fn id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = if id >= 0x7fff_ff00 { 1 } else { id + 1 };
        id
    }

    fn push(&mut self, t: Transfer) {
        self.transfers.push(t);
        if self.transfers.len() > KEEP {
            let n = self.transfers.len() - KEEP;
            self.transfers.drain(..n);
        }
    }

    pub fn download_cmd(&mut self, path: &str, dest: PathBuf) -> FileCmd {
        let id = self.id();
        self.push(Transfer {
            id,
            up: false,
            print: false,
            name: path.rsplit('/').next().unwrap_or(path).to_string(),
            bytes: 0,
            size: 0,
            state: State::Running,
        });
        FileCmd::Download {
            id,
            path: path.to_string(),
            dest,
        }
    }

    pub fn upload_cmd(&mut self, local: PathBuf, dir: String) -> FileCmd {
        let id = self.id();
        self.push(Transfer {
            id,
            up: true,
            print: false,
            name: local
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            bytes: 0,
            size: 0,
            state: State::Running,
        });
        FileCmd::Upload { id, local, dir }
    }

    fn join(&self, name: &str) -> String {
        if self.path.is_empty() {
            name.to_string()
        } else {
            format!("{}/{name}", self.path)
        }
    }

    fn parent(&self) -> String {
        self.path
            .rsplit_once('/')
            .map(|(p, _)| p.to_string())
            .unwrap_or_default()
    }

    fn count(&self) -> usize {
        self.entries.len() + usize::from(!self.path.is_empty())
    }

    fn row(&self, i: usize) -> Option<Row> {
        if self.path.is_empty() {
            (i < self.entries.len()).then_some(Row::Item(i))
        } else if i == 0 {
            Some(Row::Up)
        } else {
            (i - 1 < self.entries.len()).then_some(Row::Item(i - 1))
        }
    }

    fn keep_visible(&mut self) {
        let rows = self.lay.rows.max(1);
        if self.selected < self.first {
            self.first = self.selected;
        } else if self.selected >= self.first + rows {
            self.first = self.selected + 1 - rows;
        }
        self.first = self.first.min(self.count().saturating_sub(rows));
    }

    /// Open the selected row: a folder is listed, a file downloaded.
    fn activate(&mut self, i: usize) -> Act {
        match self.row(i) {
            Some(Row::Up) => Act::List(self.parent()),
            Some(Row::Item(k)) => {
                let e = &self.entries[k];
                let p = self.join(&e.name);
                if e.dir {
                    Act::List(p)
                } else {
                    Act::Download(p)
                }
            }
            None => Act::None,
        }
    }

    pub fn key(&mut self, k: Key) -> Act {
        if k == Key::Escape {
            return Act::Close;
        }
        if !self.allowed {
            return Act::None;
        }
        // a listing error stays until the next key
        if self.error.take().is_some() {
            return Act::None;
        }
        match k {
            Key::Up => {
                self.selected = self.selected.saturating_sub(1);
            }
            Key::Down => {
                self.selected = (self.selected + 1).min(self.count().saturating_sub(1));
            }
            Key::Enter => return self.activate(self.selected),
            Key::Backspace if !self.path.is_empty() => return Act::List(self.parent()),
            _ => {}
        }
        self.keep_visible();
        Act::None
    }

    /// The row at a window position.
    pub fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        let l = &self.lay.list;
        if x < l.x || x >= l.x + l.w || y < l.y || y >= l.y + l.h {
            return None;
        }
        let i = self.first + ((y - l.y) / self.lay.row_h) as usize;
        (i < self.count()).then_some(i)
    }

    /// A left click: selects a row, a click on the selected row opens it.
    pub fn click(&mut self, x: i32, y: i32) -> Act {
        if !self.allowed || self.error.take().is_some() {
            return Act::None;
        }
        let Some(i) = self.row_at(x, y) else {
            return Act::None;
        };
        if i == self.selected {
            self.activate(i)
        } else {
            self.selected = i;
            Act::None
        }
    }

    pub fn wheel(&mut self, lines: i32) {
        let max = self.count().saturating_sub(self.lay.rows);
        self.first = (self.first as i64 + lines as i64).clamp(0, max as i64) as usize;
        // keep the selection on screen too
        let rows = self.lay.rows.max(1);
        self.selected = self.selected.clamp(self.first, self.first + rows - 1);
    }

    /// A folder listing from the node.
    pub fn on_listing(
        &mut self,
        req: u32,
        path: String,
        root: String,
        entries: &Value,
        error: Option<String>,
    ) {
        if req == RESOLVE_REQ {
            let has = error.is_none()
                && parse_entries(entries)
                    .iter()
                    .any(|e| e.dir && e.name == "Downloads");
            self.upload_default = Some(if has {
                "Downloads".into()
            } else {
                String::new()
            });
            return;
        }
        if self.pending != Some(req) {
            return;
        }
        self.pending = None;
        self.loading = false;
        match error {
            Some(e) => self.error = Some(e),
            None => {
                // coming back up: select the folder we left
                let left = self
                    .path
                    .strip_prefix(&path)
                    .map(|r| r.trim_start_matches('/'))
                    .filter(|r| !r.is_empty() && !r.contains('/'))
                    .map(str::to_string);
                self.path = path;
                self.root = root;
                self.entries = parse_entries(entries);
                self.selected = 0;
                if let Some(l) = left {
                    if let Some(k) = self.entries.iter().position(|e| e.dir && e.name == l) {
                        self.selected = k + usize::from(!self.path.is_empty());
                    }
                }
                self.first = 0;
                self.keep_visible();
            }
        }
    }

    fn find(&mut self, id: u32) -> Option<&mut Transfer> {
        self.transfers.iter_mut().rev().find(|t| t.id == id)
    }

    /// A transfer or print job event from the client core.
    pub fn on_event(&mut self, ev: &FileEvent) -> Note {
        match ev {
            FileEvent::Listing {
                req,
                path,
                root,
                entries,
                error,
            } => {
                self.on_listing(*req, path.clone(), root.clone(), entries, error.clone());
                Note::None
            }
            FileEvent::Progress {
                id,
                up,
                name,
                bytes,
                size,
            } => {
                if let Some(t) = self.find(*id) {
                    t.bytes = *bytes;
                    t.size = *size;
                    if !name.is_empty() {
                        t.name = name.clone();
                    }
                } else {
                    // a print job the guest started: its id is not ours
                    self.push(Transfer {
                        id: *id,
                        up: *up,
                        print: !*up,
                        name: name.clone(),
                        bytes: *bytes,
                        size: *size,
                        state: State::Running,
                    });
                }
                Note::None
            }
            FileEvent::Done {
                id,
                up,
                name,
                size,
                path,
            } => {
                let shown = path.clone();
                match self.find(*id) {
                    Some(t) => {
                        t.name = name.clone();
                        t.bytes = *size;
                        t.size = *size;
                        t.state = State::Done(shown.clone());
                    }
                    None => self.push(Transfer {
                        id: *id,
                        up: *up,
                        print: false,
                        name: name.clone(),
                        bytes: *size,
                        size: *size,
                        state: State::Done(shown.clone()),
                    }),
                }
                if *up {
                    Note::Refresh(format!("Uploaded {name} ({}) to {shown}", fsize(*size)))
                } else {
                    Note::Text(format!("Downloaded {name} ({}) to {shown}", fsize(*size)))
                }
            }
            FileEvent::Failed { id, name, error } => {
                match self.find(*id) {
                    Some(t) => {
                        t.state = State::Failed(error.clone());
                        if t.name.is_empty() {
                            t.name = name.clone();
                        }
                    }
                    None => self.push(Transfer {
                        id: *id,
                        up: false,
                        print: false,
                        name: name.clone(),
                        bytes: 0,
                        size: 0,
                        state: State::Failed(error.clone()),
                    }),
                }
                Note::Text(format!("Transfer of {name} failed: {error}"))
            }
            FileEvent::Print {
                id,
                name,
                size,
                path,
                ..
            } => {
                match self.find(*id) {
                    Some(t) => {
                        t.print = true;
                        t.name = name.clone();
                        t.bytes = *size;
                        t.size = *size;
                        t.state = State::Done(path.clone());
                    }
                    None => self.push(Transfer {
                        id: *id,
                        up: false,
                        print: true,
                        name: name.clone(),
                        bytes: *size,
                        size: *size,
                        state: State::Done(path.clone()),
                    }),
                }
                Note::Print {
                    name: name.clone(),
                    path: PathBuf::from(path),
                }
            }
        }
    }

    /// The connection was lost: what was running will not finish.
    pub fn abort_running(&mut self, why: &str) {
        for t in &mut self.transfers {
            if t.state == State::Running {
                t.state = State::Failed(why.into());
            }
        }
    }

    /// Transfers still running.
    pub fn running(&self) -> usize {
        self.transfers
            .iter()
            .filter(|t| t.state == State::Running)
            .count()
    }

    pub fn draw(&self, c: &mut Canvas) {
        let l = &self.lay;
        let s = l.scale.max(1);
        let ch = 8 * s;
        c.fill(l.panel, ui::BG);
        c.frame(l.panel, ui::DIM, s.max(1));
        let x = l.hint.x;
        let w = l.hint.w;
        c.text(x, l.panel.y + ch, "Files in the guest", ui::ACCENT, s, w);
        let at = if self.allowed {
            let r = if self.root.is_empty() {
                "Home"
            } else {
                &self.root
            };
            let cols = (w / ch).max(8) as usize;
            let at = if self.path.is_empty() {
                r.to_string()
            } else {
                format!("{r} / {}", self.path.replace('/', " / "))
            };
            ui::tail(&at, cols)
        } else {
            String::new()
        };
        c.text(x, l.panel.y + 2 * ch + ch / 2, &at, ui::TEXT, s, w);
        let cols = (w / ch).max(8) as usize;
        if !self.allowed {
            for (i, t) in ui::wrap(DENIED, cols, 6).iter().enumerate() {
                c.text(x, l.list.y + i as i32 * ch * 3 / 2, t, ui::ERROR, s, w);
            }
        } else if let Some(e) = &self.error {
            for (i, t) in ui::wrap(e, cols, 4).iter().enumerate() {
                c.text(x, l.list.y + i as i32 * ch * 3 / 2, t, ui::ERROR, s, w);
            }
        } else if self.loading && self.entries.is_empty() {
            c.text(x, l.list.y, "Loading...", ui::DIM, s, w);
        } else if self.entries.is_empty() && !self.loading {
            // below the ".." row of an empty subfolder
            let y0 = l.list.y + i32::from(!self.path.is_empty()) * l.row_h + ch / 2;
            for (i, t) in ui::wrap(
                "This folder is empty. Drop files on the window to upload.",
                cols,
                3,
            )
            .iter()
            .enumerate()
            {
                c.text(x, y0 + i as i32 * ch * 3 / 2, t, ui::DIM, s, w);
            }
        }
        if self.allowed && self.error.is_none() {
            for r in 0..l.rows {
                let i = self.first + r;
                let Some(row) = self.row(i) else { break };
                let y = l.list.y + r as i32 * l.row_h;
                let sel = i == self.selected;
                if sel {
                    c.fill(
                        Rect {
                            x: l.list.x,
                            y,
                            w: l.list.w,
                            h: l.row_h,
                        },
                        ui::ACCENT,
                    );
                }
                let col = if sel { ui::DARK } else { ui::TEXT };
                let (name, size) = match row {
                    Row::Up => ("..".to_string(), String::new()),
                    Row::Item(k) => {
                        let e = &self.entries[k];
                        if e.dir {
                            (format!("{}/", e.name), String::new())
                        } else {
                            (e.name.clone(), fsize(e.size))
                        }
                    }
                };
                let sz_w = (size.chars().count() as i32 + 1) * ch;
                let ty = y + (l.row_h - ch) / 2;
                c.text(l.list.x + ch / 2, ty, &name, col, s, l.list.w - sz_w - ch);
                c.text(l.list.x + l.list.w - sz_w, ty, &size, col, s, sz_w);
            }
        }
        // transfers: the newest few
        let n = self.transfers.len();
        let title = if self.running() > 0 {
            format!("Transfers ({} running)", self.running())
        } else {
            "Transfers".into()
        };
        c.text(l.xfers.x, l.xfers.y, &title, ui::ACCENT, s, l.xfers.w);
        if n == 0 {
            c.text(l.xfers.x, l.xfers.y + ch, "None yet", ui::DIM, s, l.xfers.w);
        }
        for (i, t) in self.transfers[n.saturating_sub(SHOWN)..].iter().enumerate() {
            let col = match t.state {
                State::Running => ui::TEXT,
                State::Done(_) => ui::OK,
                State::Failed(_) => ui::ERROR,
            };
            let text = ui::tail(&t.line(), (l.xfers.w / ch).max(8) as usize);
            c.text(
                l.xfers.x,
                l.xfers.y + (i as i32 + 1) * ch,
                &text,
                col,
                s,
                l.xfers.w,
            );
        }
        let hint = "Up/Down select, Enter or click again opens or downloads, Backspace goes up, \
Esc closes. Drop files on the window to upload.";
        for (i, t) in ui::wrap(hint, cols, 2).iter().enumerate() {
            c.text(l.hint.x, l.hint.y + i as i32 * ch, t, ui::DIM, s, w);
        }
    }
}

/// One line over the picture (a strip along the bottom) for a file or print
/// message while the Files window is closed.
pub fn draw_toast(c: &mut Canvas, scale: i32, text: &str, error: bool) {
    let s = scale.max(1);
    let ch = 8 * s;
    let h = 2 * ch;
    c.fill(
        Rect {
            x: 0,
            y: c.h - h,
            w: c.w,
            h,
        },
        ui::DARK,
    );
    let cols = ((c.w - ch) / ch).max(4) as usize;
    c.text(
        ch / 2,
        c.h - h + ch / 2,
        &ui::tail(text, cols),
        if error { ui::ERROR } else { ui::TEXT },
        s,
        c.w - ch,
    );
}

/// A key's name for people: `KeyF` is F, `Digit1` is 1.
pub fn key_label(code: &str) -> String {
    code.strip_prefix("Key")
        .or_else(|| code.strip_prefix("Digit"))
        .unwrap_or(code)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entries() -> Value {
        json!([
            {"name": "report.txt", "dir": false, "size": 1048589},
            {"name": "docs", "dir": true, "size": 0},
            {"name": "Zebra", "dir": true},
            {"name": "alpha.bin", "dir": false, "size": 5},
        ])
    }

    fn open_files() -> Files {
        let mut f = Files::default();
        f.resize(800, 600, 2);
        assert!(f.set_hello(true));
        let Some(FileCmd::List { req, path }) = f.set_open(true) else {
            panic!("opening lists")
        };
        assert_eq!(path, "");
        assert!(req > RESOLVE_REQ);
        f.on_listing(req, "".into(), "/root".into(), &entries(), None);
        f
    }

    fn list_req(c: FileCmd) -> u32 {
        match c {
            FileCmd::List { req, .. } => req,
            c => panic!("{c:?}"),
        }
    }

    #[test]
    fn folders_first_then_by_name() {
        let names: Vec<_> = parse_entries(&entries())
            .into_iter()
            .map(|e| (e.name, e.dir))
            .collect();
        assert_eq!(
            names,
            vec![
                ("docs".into(), true),
                ("Zebra".into(), true),
                ("alpha.bin".into(), false),
                ("report.txt".into(), false)
            ]
        );
        assert!(parse_entries(&json!(null)).is_empty());
    }

    #[test]
    fn keys_navigate_and_download() {
        let mut f = open_files();
        assert_eq!(f.key(Key::Up), Act::None);
        assert_eq!(f.key(Key::Down), Act::None);
        // Zebra is a folder: Enter lists it
        assert_eq!(f.key(Key::Enter), Act::List("Zebra".into()));
        let r = list_req(f.list_cmd("Zebra".into()));
        f.on_listing(
            r,
            "Zebra".into(),
            "/root".into(),
            &json!([{"name": "a.txt", "size": 3}]),
            None,
        );
        assert_eq!(f.path(), "Zebra");
        // row 0 is ".."
        assert_eq!(f.key(Key::Enter), Act::List("".into()));
        assert_eq!(f.key(Key::Down), Act::None);
        assert_eq!(f.key(Key::Enter), Act::Download("Zebra/a.txt".into()));
        assert_eq!(f.key(Key::Down), Act::None, "stays on the last row");
        assert_eq!(f.key(Key::Enter), Act::Download("Zebra/a.txt".into()));
        assert_eq!(f.key(Key::Backspace), Act::List("".into()));
        assert_eq!(f.key(Key::Escape), Act::Close);
        // Backspace in the root does nothing
        let mut r = open_files();
        assert_eq!(r.key(Key::Backspace), Act::None);
    }

    #[test]
    fn going_up_selects_the_folder_we_left() {
        let mut f = open_files();
        let r = list_req(f.list_cmd("Zebra".into()));
        f.on_listing(r, "Zebra".into(), "".into(), &json!([]), None);
        let r = list_req(f.list_cmd("".into()));
        f.on_listing(r, "".into(), "".into(), &entries(), None);
        assert_eq!(f.entries()[f.selected].name, "Zebra");
    }

    #[test]
    fn stale_listings_are_ignored_and_errors_keep_the_folder() {
        let mut f = open_files();
        let old = list_req(f.list_cmd("docs".into()));
        let new = list_req(f.list_cmd("Zebra".into()));
        f.on_listing(old, "docs".into(), "".into(), &json!([]), None);
        assert_eq!(f.path(), "", "answer to an older request");
        f.on_listing(
            new,
            "Zebra".into(),
            "".into(),
            &json!([]),
            Some("denied".into()),
        );
        assert_eq!(f.path(), "");
        assert_eq!(f.entries().len(), 4);
        assert_eq!(f.error.as_deref(), Some("denied"));
        assert_eq!(f.key(Key::Enter), Act::None, "a key dismisses the error");
        assert!(f.error.is_none());
        // an empty folder is a state of its own, not an error
        let r = list_req(f.list_cmd("docs".into()));
        f.on_listing(r, "docs".into(), "".into(), &json!([]), None);
        assert!(f.error.is_none() && f.entries().is_empty());
        assert_eq!(f.key(Key::Down), Act::None);
        assert_eq!(f.key(Key::Enter), Act::List("".into()), "..");
    }

    #[test]
    fn mouse_selects_then_opens() {
        let mut f = open_files();
        let l = f.layout().clone();
        let y = |i: i32| l.list.y + i * l.row_h + 1;
        assert_eq!(f.row_at(l.list.x + 3, y(2)), Some(2));
        assert_eq!(f.row_at(l.list.x - 1, y(2)), None);
        assert_eq!(f.row_at(l.list.x + 3, y(9)), None, "below the last row");
        assert_eq!(f.click(l.list.x + 3, y(3)), Act::None);
        assert_eq!(f.selected, 3);
        assert_eq!(
            f.click(l.list.x + 3, y(3)),
            Act::Download("report.txt".into())
        );
        assert_eq!(f.click(0, 0), Act::None);
    }

    #[test]
    fn scrolling_keeps_the_selection_visible() {
        let many: Vec<Value> = (0..100)
            .map(|i| json!({"name": format!("f{i:03}"), "size": i}))
            .collect();
        let mut f = Files::default();
        f.resize(640, 360, 1);
        f.set_hello(true);
        let r = list_req(f.set_open(true).unwrap());
        f.on_listing(r, "".into(), "".into(), &json!(many), None);
        let rows = f.layout().rows;
        assert!((3..100).contains(&rows));
        for _ in 0..50 {
            f.key(Key::Down);
        }
        assert!(f.selected >= f.first && f.selected < f.first + rows);
        assert_eq!(f.selected, 50);
        f.wheel(-1000);
        assert_eq!(f.first, 0);
        assert!(f.selected < rows);
        f.wheel(1000);
        assert_eq!(f.first, 100 - rows);
        assert!(f.selected >= f.first);
    }

    #[test]
    fn denied_sessions_only_close() {
        let mut f = Files::default();
        f.resize(800, 600, 2);
        assert!(!f.set_hello(false));
        assert!(f.set_open(true).is_none() && f.open);
        assert_eq!(f.key(Key::Down), Act::None);
        assert_eq!(f.key(Key::Enter), Act::None);
        assert_eq!(f.click(100, 100), Act::None);
        assert_eq!(f.key(Key::Escape), Act::Close);
        assert!(DENIED.contains("VM.Console.Files"));
    }

    #[test]
    fn upload_folder_follows_the_guest_root() {
        let mut f = Files::default();
        assert!(f.set_hello(true));
        assert_eq!(f.upload_target(None), None, "not known yet");
        assert_eq!(f.upload_target(Some("In".into())), Some("In".into()));
        f.on_listing(
            RESOLVE_REQ,
            "".into(),
            "/root".into(),
            &json!([{"name": "Downloads", "dir": true}]),
            None,
        );
        assert_eq!(f.upload_target(None).as_deref(), Some("Downloads"));
        assert_eq!(f.upload_target(Some("In".into())), Some("In".into()));
        assert!(!f.set_hello(true), "learned once");
        let mut g = Files::default();
        // a file called Downloads is not a folder
        g.on_listing(
            RESOLVE_REQ,
            "".into(),
            "".into(),
            &json!([{"name": "Downloads", "dir": false}]),
            None,
        );
        assert_eq!(g.upload_target(None).as_deref(), Some(""));
        let mut h = Files::default();
        h.on_listing(
            RESOLVE_REQ,
            "".into(),
            "".into(),
            &json!([]),
            Some("x".into()),
        );
        assert_eq!(h.upload_target(None).as_deref(), Some(""));
        assert!(h.error.is_none(), "the root probe shows nothing");
    }

    #[test]
    fn transfers_progress_finish_and_fail() {
        let mut f = open_files();
        let FileCmd::Upload { id, .. } = f.upload_cmd("/tmp/a.bin".into(), "Downloads".into())
        else {
            panic!()
        };
        let FileCmd::Download { id: did, .. } = f.download_cmd("docs/report.txt", "/tmp/dl".into())
        else {
            panic!()
        };
        assert_ne!(id, did);
        assert_eq!(f.running(), 2);
        f.on_event(&FileEvent::Progress {
            id,
            up: true,
            name: "a.bin".into(),
            bytes: 50,
            size: 200,
        });
        assert!(f.transfers[0].line().contains("25%"));
        let n = f.on_event(&FileEvent::Done {
            id,
            up: true,
            name: "a.bin".into(),
            size: 200,
            path: "Downloads/a.bin".into(),
        });
        assert!(matches!(n, Note::Refresh(t) if t.contains("Downloads/a.bin")));
        let n = f.on_event(&FileEvent::Failed {
            id: did,
            name: "report.txt".into(),
            error: "no such file".into(),
        });
        assert!(matches!(n, Note::Text(t) if t.contains("no such file")));
        assert_eq!(f.running(), 0);
        assert!(matches!(&f.transfers[1].state, State::Failed(e) if e == "no such file"));
        // a guest print job: unknown id, shows up and is handed to the app
        f.on_event(&FileEvent::Progress {
            id: 0x8000_0001,
            up: false,
            name: "job.pdf".into(),
            bytes: 10,
            size: 100,
        });
        assert!(f.transfers[2].print && f.running() == 1);
        let n = f.on_event(&FileEvent::Print {
            id: 0x8000_0001,
            name: "job.pdf".into(),
            size: 100,
            mime: "application/pdf".into(),
            path: "/tmp/p/job.pdf".into(),
        });
        assert_eq!(
            n,
            Note::Print {
                name: "job.pdf".into(),
                path: "/tmp/p/job.pdf".into()
            }
        );
        assert_eq!(f.running(), 0);
        assert_eq!(f.transfers.len(), 3);
        f.upload_cmd("/tmp/y".into(), "".into());
        assert_eq!(f.running(), 1);
        f.abort_running("connection lost");
        assert_eq!(f.running(), 0);
        assert!(matches!(&f.transfers[3].state, State::Failed(e) if e == "connection lost"));
        f.transfers.truncate(3);
        // the list is bounded
        for _ in 0..80 {
            f.upload_cmd("/tmp/x".into(), "".into());
        }
        assert_eq!(f.transfers.len(), KEEP);
    }

    #[test]
    fn key_labels_and_toast() {
        assert_eq!(key_label("KeyF"), "F");
        assert_eq!(key_label("Digit1"), "1");
        assert_eq!(key_label("F9"), "F9");
        let mut px = vec![0u32; 400 * 200];
        draw_toast(
            &mut Canvas {
                px: &mut px,
                w: 400,
                h: 200,
            },
            1,
            "Uploaded a-rather-long-name.bin (3.0 MB) to Downloads/a-rather-long-name.bin",
            true,
        );
        assert!(px.contains(&ui::ERROR));
        assert_eq!(px[0], 0, "only the bottom strip is drawn");
        assert_eq!(px[399 * 200 / 2], 0);
        assert_eq!(px[(200 - 1) * 400], ui::DARK);
    }

    #[test]
    fn sizes() {
        assert_eq!(fsize(5), "5 B");
        assert_eq!(fsize(1536), "1.5 KB");
        assert_eq!(fsize(3 << 20), "3.0 MB");
        assert_eq!(fsize(5 << 30), "5.00 GB");
    }

    /// The window in the states a user meets, drawn as the app draws it:
    /// nothing leaves the window and the text is there; with
    /// `HX_UI_SHOTS=DIR` the pictures are written there as PPM.
    #[test]
    fn files_window_draws_and_fits() {
        let dir = std::env::var_os("HX_UI_SHOTS").map(PathBuf::from);
        let mut states: Vec<(&str, Files, i32, i32, i32)> = Vec::new();
        let mut f = open_files();
        f.upload_cmd("/tmp/photo.jpg".into(), "Downloads".into());
        f.on_event(&FileEvent::Progress {
            id: 1,
            up: true,
            name: "photo.jpg".into(),
            bytes: 300_000,
            size: 1_200_000,
        });
        f.download_cmd("docs/report.txt", "/tmp".into());
        f.on_event(&FileEvent::Failed {
            id: 2,
            name: "report.txt".into(),
            error: "no such file".into(),
        });
        states.push(("files-list-transfers", f, 1280, 800, 2));
        let mut f = Files::default();
        f.set_hello(false);
        f.set_open(true);
        states.push(("files-denied", f, 900, 600, 2));
        let mut f = Files::default();
        f.set_hello(true);
        let r = list_req(f.set_open(true).unwrap());
        f.on_listing(r, "".into(), "".into(), &json!([]), None);
        states.push(("files-empty-small", f, 640, 480, 1));
        let mut f = Files::default();
        f.set_hello(true);
        let r = list_req(f.set_open(true).unwrap());
        f.on_listing(
            r,
            "".into(),
            "".into(),
            &json!([]),
            Some("not found".into()),
        );
        states.push(("files-error", f, 800, 600, 2));
        let mut f = open_files();
        f.upload_cmd(
            "/tmp/a-very-long-file-name-that-does-not-fit-in-the-window-at-all-0123456789.tar.gz"
                .into(),
            "".into(),
        );
        states.push(("files-long-names", f, 500, 400, 2));
        for (name, mut f, w, h, scale) in states {
            f.resize(w, h, scale);
            let mut px = vec![0u32; (w * h) as usize];
            f.draw(&mut Canvas { px: &mut px, w, h });
            assert!(px.contains(&ui::TEXT) || px.contains(&ui::ERROR), "{name}");
            let l = f.layout();
            assert!(
                l.list.y + l.rows as i32 * l.row_h <= l.xfers.y,
                "{name}: rows over the transfers"
            );
            assert!(
                l.xfers.y + l.xfers.h <= l.hint.y,
                "{name}: transfers over the hint"
            );
            assert!(l.hint.y + l.hint.h <= h, "{name}: hint outside the window");
            if let Some(d) = &dir {
                let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
                for p in &px {
                    out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
                }
                std::fs::create_dir_all(d).unwrap();
                std::fs::write(d.join(format!("{name}.ppm")), out).unwrap();
            }
        }
        // a tiny window lays out and draws without panicking
        let mut f = open_files();
        f.resize(100, 80, 1);
        f.draw(&mut Canvas {
            px: &mut vec![0u32; 100 * 80],
            w: 100,
            h: 80,
        });
    }
}

//! The window table of one domain and the limits on what the guest may do to it. Time is passed in (milliseconds), so tests are exact.
use crate::proto::{size_ok, Kind};
use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_windows: usize,
    pub max_creates_per_sec: usize,
    pub max_frames_per_sec: usize,
    pub max_popup_depth: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_windows: 32,
            max_creates_per_sec: 8,
            max_frames_per_sec: 60,
            max_popup_depth: 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    TooManyWindows,
    CreateRate,
    IdInUse,
    UnknownWindow,
    BadParent,
    PopupDepth,
    NoSizeYet,
    RectOutside,
    BadSize,
}

#[derive(Debug)]
struct Win {
    kind: Kind,
    parent: u32,
    size: Option<(u32, u32)>,
    frames: VecDeque<u64>,
}

#[derive(Debug, Default)]
pub struct Table {
    lim: Limits,
    wins: HashMap<u32, Win>,
    creates: VecDeque<u64>,
}

fn window_of(q: &mut VecDeque<u64>, now: u64) {
    while q.front().is_some_and(|t| now.saturating_sub(*t) >= 1000) {
        q.pop_front();
    }
}

impl Table {
    pub fn new(lim: Limits) -> Self {
        Table {
            lim,
            wins: HashMap::new(),
            creates: VecDeque::new(),
        }
    }
    pub fn len(&self) -> usize {
        self.wins.len()
    }
    pub fn is_empty(&self) -> bool {
        self.wins.is_empty()
    }

    fn depth(&self, mut id: u32) -> usize {
        let mut d = 0;
        while let Some(w) = self.wins.get(&id) {
            if w.kind == Kind::Toplevel {
                break;
            }
            d += 1;
            id = w.parent;
        }
        d
    }

    pub fn create(&mut self, now: u64, id: u32, kind: Kind, parent: u32) -> Result<(), Refused> {
        if self.wins.contains_key(&id) {
            return Err(Refused::IdInUse);
        }
        window_of(&mut self.creates, now);
        if self.creates.len() >= self.lim.max_creates_per_sec {
            return Err(Refused::CreateRate);
        }
        if self.wins.len() >= self.lim.max_windows {
            return Err(Refused::TooManyWindows);
        }
        match kind {
            Kind::Toplevel if parent != 0 => return Err(Refused::BadParent),
            Kind::Popup | Kind::Tooltip => {
                if !self.wins.contains_key(&parent) {
                    return Err(Refused::BadParent);
                }
                if self.depth(parent) + 1 > self.lim.max_popup_depth {
                    return Err(Refused::PopupDepth);
                }
            }
            _ => {}
        }
        self.creates.push_back(now);
        self.wins.insert(
            id,
            Win {
                kind,
                parent,
                size: None,
                frames: VecDeque::new(),
            },
        );
        Ok(())
    }

    pub fn resize(&mut self, id: u32, w: u32, h: u32) -> Result<(), Refused> {
        if !size_ok(w, h) {
            return Err(Refused::BadSize);
        }
        self.wins.get_mut(&id).ok_or(Refused::UnknownWindow)?.size = Some((w, h));
        Ok(())
    }

    /// Ok(true): draw it. Ok(false): over the frame rate, drop this frame silently. Err: the guest broke a rule.
    pub fn frame(
        &mut self,
        now: u64,
        id: u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
    ) -> Result<bool, Refused> {
        let max = self.lim.max_frames_per_sec;
        let win = self.wins.get_mut(&id).ok_or(Refused::UnknownWindow)?;
        let (ww, wh) = win.size.ok_or(Refused::NoSizeYet)?;
        if (x as u64) + (w as u64) > ww as u64 || (y as u64) + (h as u64) > wh as u64 {
            return Err(Refused::RectOutside);
        }
        window_of(&mut win.frames, now);
        if win.frames.len() >= max {
            return Ok(false);
        }
        win.frames.push_back(now);
        Ok(true)
    }

    /// Destroying a window destroys its popups and tooltips. Returns every id that went.
    pub fn destroy(&mut self, id: u32) -> Result<Vec<u32>, Refused> {
        if !self.wins.contains_key(&id) {
            return Err(Refused::UnknownWindow);
        }
        let mut gone = vec![id];
        let mut i = 0;
        while i < gone.len() {
            let p = gone[i];
            let kids: Vec<u32> = self
                .wins
                .iter()
                .filter(|(_, w)| w.parent == p && w.kind != Kind::Toplevel)
                .map(|(k, _)| *k)
                .collect();
            gone.extend(kids);
            i += 1;
        }
        for g in &gone {
            self.wins.remove(g);
        }
        Ok(gone)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_count_is_capped() {
        let mut t = Table::new(Limits {
            max_creates_per_sec: 1000,
            ..Limits::default()
        });
        for i in 1..=32 {
            t.create(i as u64, i, Kind::Toplevel, 0).unwrap();
        }
        assert_eq!(
            t.create(99, 33, Kind::Toplevel, 0),
            Err(Refused::TooManyWindows)
        );
        t.destroy(1).unwrap();
        t.create(100, 33, Kind::Toplevel, 0).unwrap();
    }

    #[test]
    fn create_rate_is_capped_and_recovers() {
        let mut t = Table::new(Limits::default());
        for i in 1..=8 {
            t.create(10, i, Kind::Toplevel, 0).unwrap();
        }
        assert_eq!(
            t.create(500, 9, Kind::Toplevel, 0),
            Err(Refused::CreateRate)
        );
        t.create(1010, 9, Kind::Toplevel, 0).unwrap();
    }

    #[test]
    fn ids_parents_and_popup_depth() {
        let mut t = Table::new(Limits::default());
        t.create(0, 1, Kind::Toplevel, 0).unwrap();
        assert_eq!(t.create(0, 1, Kind::Toplevel, 0), Err(Refused::IdInUse));
        assert_eq!(t.create(0, 2, Kind::Toplevel, 1), Err(Refused::BadParent));
        assert_eq!(t.create(0, 3, Kind::Popup, 77), Err(Refused::BadParent));
        let mut p = 1;
        for i in 2..=5 {
            t.create(0, i, Kind::Popup, p).unwrap();
            p = i;
        }
        assert_eq!(t.create(0, 6, Kind::Popup, p), Err(Refused::PopupDepth));
    }

    #[test]
    fn frames_need_a_size_stay_inside_and_are_rate_limited() {
        let mut t = Table::new(Limits::default());
        t.create(0, 1, Kind::Toplevel, 0).unwrap();
        assert_eq!(t.frame(0, 1, 0, 0, 1, 1), Err(Refused::NoSizeYet));
        assert_eq!(t.frame(0, 2, 0, 0, 1, 1), Err(Refused::UnknownWindow));
        t.resize(1, 100, 50).unwrap();
        assert_eq!(t.frame(0, 1, 99, 0, 2, 1), Err(Refused::RectOutside));
        assert_eq!(t.frame(0, 1, u32::MAX, 0, 1, 1), Err(Refused::RectOutside));
        assert_eq!(t.frame(0, 1, 0, 49, 100, 1), Ok(true));
        let mut drawn = 1;
        for _ in 0..200 {
            if t.frame(10, 1, 0, 0, 1, 1) == Ok(true) {
                drawn += 1;
            }
        }
        assert_eq!(drawn, 60);
        assert_eq!(t.frame(1500, 1, 0, 0, 1, 1), Ok(true));
    }

    #[test]
    fn destroying_a_window_takes_its_popups() {
        let mut t = Table::new(Limits::default());
        t.create(0, 1, Kind::Toplevel, 0).unwrap();
        t.create(0, 2, Kind::Popup, 1).unwrap();
        t.create(0, 3, Kind::Tooltip, 2).unwrap();
        t.create(0, 4, Kind::Toplevel, 0).unwrap();
        let mut g = t.destroy(1).unwrap();
        g.sort();
        assert_eq!(g, vec![1, 2, 3]);
        assert_eq!(t.len(), 1);
    }
}

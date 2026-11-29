//! The touch gesture model of the web client (client.html, phase C7), for
//! native apps: the same gestures send the same input, so a phone behaves
//! the same in the browser and in the app.
//!
//! * touch mode: tap = click there; touch and hold, or touch and move =
//!   drag with the left button;
//! * trackpad mode: move = pointer (drawn by the client); tap = click at
//!   the pointer; tap, then touch and move = drag;
//! * both: two-finger tap = right click, three-finger tap = middle click,
//!   two-finger drag = scroll (natural), pinch = zoom and pan.
//!
//! Coordinates are view pixels (the app's console view, origin top left);
//! times are milliseconds on any monotonic clock. The view shows the guest
//! screen fitted ("contain") and then zoomed: screen = t + zoom * fitted.
//! Behaviour values come from the node (`hello.mobile`, `[console] mobile`).
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// The node's touch values (`hello.mobile`). Every field must be there: a
/// node too old to send them gets no touch input rather than made-up values.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TouchSettings {
    pub touch_mode: String,
    pub trackpad_speed_pct: u32,
    pub tap_max_ms: u32,
    pub tap_slop_px: u32,
    pub double_tap_ms: u32,
    pub scroll_step_px: u32,
    pub max_zoom_pct: u32,
    pub virtual_gamepad: String,
    pub key_bar: bool,
    pub data_saver: String,
    pub data_saver_max_kbps: u32,
    pub data_saver_max_fps: u32,
}

impl TouchSettings {
    /// From the session hello (`ctl` `{"t":"hello",...,"mobile":{...}}`).
    pub fn from_hello(hello: &Value) -> Result<TouchSettings, String> {
        let m = hello
            .get("mobile")
            .filter(|m| m.is_object())
            .ok_or("the node sends no touch settings (update the node)")?;
        serde_json::from_value(m.clone()).map_err(|e| format!("touch settings: {e}"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Touch,
    Trackpad,
}

/// What the model asks the app to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// `input` channel motion: kind 1 = absolute guest pixels, 2 = relative.
    Motion { kind: u8, x: i32, y: i32 },
    /// Mouse button (0 left, 1 middle, 2 right).
    Button { b: u32, down: bool },
    /// Wheel steps.
    Wheel { dx: i32, dy: i32 },
    /// Zoom, pan or the trackpad pointer changed: redraw from [`TouchModel::view`].
    View,
    /// A recognised gesture, for tests and diagnostics (`tap`, `hold`,
    /// `drag-start`, `drag-end`, `right-click`, `middle-click`,
    /// `scroll-start`, `pinch-start`, `scroll-end`, `pinch-end`).
    Gesture(&'static str),
}

/// Zoom, pan and the trackpad pointer, for drawing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub zoom: f64,
    pub tx: f64,
    pub ty: f64,
    /// Trackpad pointer in view pixels (None: not shown).
    pub cursor: Option<(f64, f64)>,
}

#[derive(Debug, Clone, Copy)]
struct Pt {
    x0: f64,
    y0: f64,
    x: f64,
    y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Decided {
    None,
    Pinch,
    Scroll,
}

#[derive(Debug, Clone)]
enum Gesture {
    One {
        t0: f64,
        moved: bool,
        pressed: bool,
        lx: f64,
        ly: f64,
        tap_drag: bool,
        p: Option<(i32, i32)>,
        hold_at: Option<f64>,
    },
    Multi {
        three: bool,
        t1: f64,
        decided: Decided,
        d0: f64,
        m0x: f64,
        m0y: f64,
        lmx: f64,
        lmy: f64,
        z0: f64,
        tx0: f64,
        ty0: f64,
        ax: f64,
        ay: f64,
    },
}

pub struct TouchModel {
    s: TouchSettings,
    mode: Mode,
    /// Gaming profile with raw relative motion: trackpad moves are relative.
    relative: bool,
    view_w: f64,
    view_h: f64,
    guest_w: f64,
    guest_h: f64,
    zoom: f64,
    tx: f64,
    ty: f64,
    /// Trackpad pointer in guest pixels.
    cursor: Option<(f64, f64)>,
    /// Pointer position the node reported (cursor channel), for the start.
    guest_cursor: Option<(f64, f64)>,
    pts: BTreeMap<i64, Pt>,
    g: Option<Gesture>,
    last_tap_end: f64,
}

struct Fit {
    s: f64,
    ox: f64,
    oy: f64,
}

impl TouchModel {
    pub fn new(s: TouchSettings) -> TouchModel {
        let mode = if s.touch_mode == "trackpad" {
            Mode::Trackpad
        } else {
            Mode::Touch
        };
        TouchModel {
            s,
            mode,
            relative: false,
            view_w: 0.0,
            view_h: 0.0,
            guest_w: 0.0,
            guest_h: 0.0,
            zoom: 1.0,
            tx: 0.0,
            ty: 0.0,
            cursor: None,
            guest_cursor: None,
            pts: BTreeMap::new(),
            g: None,
            last_tap_end: -1e12,
        }
    }

    pub fn settings(&self) -> &TouchSettings {
        &self.s
    }

    /// The session hello: a gaming session with relative motion moves the
    /// guest pointer by raw deltas in trackpad mode.
    pub fn set_hello(&mut self, hello: &Value) {
        self.relative = hello["profile"] == "gaming" && hello["relative"] == true;
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn set_mode(&mut self, m: Mode) -> Vec<Action> {
        self.mode = m;
        if m == Mode::Trackpad {
            self.cursor_init();
        }
        vec![Action::View]
    }

    /// Size of the console view (pixels).
    pub fn set_view(&mut self, w: f64, h: f64) -> Vec<Action> {
        self.view_w = w;
        self.view_h = h;
        self.apply_zoom();
        vec![Action::View]
    }

    /// Size of the guest screen (decoded picture).
    pub fn set_guest(&mut self, w: f64, h: f64) -> Vec<Action> {
        if (w, h) != (self.guest_w, self.guest_h) {
            self.guest_w = w;
            self.guest_h = h;
            if let Some((x, y)) = self.cursor {
                self.cursor = Some((x.min(w - 1.0).max(0.0), y.min(h - 1.0).max(0.0)));
            }
            self.cursor_init();
        }
        vec![Action::View]
    }

    /// Where the node says the guest pointer is (cursor channel `x`/`y`).
    pub fn set_guest_cursor(&mut self, x: f64, y: f64) {
        self.guest_cursor = (x >= 0.0 && y >= 0.0).then_some((x, y));
    }

    /// Set zoom and pan (the "Fit" button sets 1, 0, 0).
    pub fn set_zoom(&mut self, zoom: f64, tx: f64, ty: f64) -> Vec<Action> {
        self.zoom = zoom;
        self.tx = tx;
        self.ty = ty;
        self.apply_zoom();
        vec![Action::View]
    }

    pub fn view(&self) -> View {
        let cursor = if self.mode == Mode::Trackpad && !self.relative {
            self.cursor.and_then(|(x, y)| self.view_of_guest(x, y))
        } else {
            None
        };
        View {
            zoom: self.zoom,
            tx: self.tx,
            ty: self.ty,
            cursor,
        }
    }

    /// When [`TouchModel::tick`] must run next (a touch held still turns
    /// into a press), if at all.
    pub fn next_deadline(&self) -> Option<f64> {
        match &self.g {
            Some(Gesture::One {
                hold_at: Some(t),
                moved: false,
                pressed: false,
                ..
            }) => Some(*t),
            _ => None,
        }
    }

    pub fn tick(&mut self, now: f64) -> Vec<Action> {
        let mut out = Vec::new();
        if let Some(Gesture::One {
            hold_at,
            moved,
            pressed,
            ..
        }) = &mut self.g
        {
            if let Some(t) = *hold_at {
                if now >= t && !*moved && !*pressed {
                    *pressed = true;
                    *hold_at = None;
                    out.push(Action::Button { b: 0, down: true });
                    out.push(Action::Gesture("hold"));
                }
            }
        }
        out
    }

    fn fit(&self) -> Option<Fit> {
        if self.guest_w <= 0.0 || self.guest_h <= 0.0 || self.view_w <= 0.0 || self.view_h <= 0.0 {
            return None;
        }
        let s = (self.view_w / self.guest_w).min(self.view_h / self.guest_h);
        Some(Fit {
            s,
            ox: (self.view_w - self.guest_w * s) / 2.0,
            oy: (self.view_h - self.guest_h * s) / 2.0,
        })
    }

    /// Guest pixel under a view point (zoom included), clamped to the screen.
    pub fn guest_of_view(&self, x: f64, y: f64) -> Option<(i32, i32)> {
        let f = self.fit()?;
        let qx = (x - self.tx) / self.zoom;
        let qy = (y - self.ty) / self.zoom;
        let gx = ((qx - f.ox) / f.s).round();
        let gy = ((qy - f.oy) / f.s).round();
        Some((
            gx.max(0.0).min(self.guest_w - 1.0) as i32,
            gy.max(0.0).min(self.guest_h - 1.0) as i32,
        ))
    }

    fn view_of_guest(&self, gx: f64, gy: f64) -> Option<(f64, f64)> {
        let f = self.fit()?;
        Some((
            self.tx + self.zoom * (f.ox + gx * f.s),
            self.ty + self.zoom * (f.oy + gy * f.s),
        ))
    }

    fn apply_zoom(&mut self) {
        let (w, h) = (self.view_w, self.view_h);
        let maxz = self.s.max_zoom_pct as f64 / 100.0;
        self.zoom = self.zoom.min(maxz).max(1.0);
        self.tx = self.tx.max(w - w * self.zoom).min(0.0);
        self.ty = self.ty.max(h - h * self.zoom).min(0.0);
        if self.zoom == 1.0 {
            self.tx = 0.0;
            self.ty = 0.0;
        }
    }

    fn cursor_init(&mut self) {
        if self.cursor.is_none() && self.guest_w > 0.0 && self.guest_h > 0.0 {
            self.cursor = Some(
                self.guest_cursor
                    .unwrap_or(((self.guest_w / 2.0).floor(), (self.guest_h / 2.0).floor())),
            );
        }
    }

    fn cursor_point(&mut self) -> Option<(i32, i32)> {
        self.cursor_init();
        self.cursor
            .map(|(x, y)| (x.round() as i32, y.round() as i32))
    }

    /// Keep the trackpad pointer in view while zoomed.
    fn follow_cursor(&mut self) {
        if self.zoom == 1.0 {
            return;
        }
        let Some((cx, cy)) = self.cursor.and_then(|(x, y)| self.view_of_guest(x, y)) else {
            return;
        };
        let (w, h) = (self.view_w, self.view_h);
        let m = w.min(h) * 0.1;
        if cx < m {
            self.tx += m - cx;
        } else if cx > w - m {
            self.tx -= cx - (w - m);
        }
        if cy < m {
            self.ty += m - cy;
        } else if cy > h - m {
            self.ty -= cy - (h - m);
        }
        self.apply_zoom();
    }

    fn cursor_by(&mut self, dx: f64, dy: f64, out: &mut Vec<Action>) {
        let Some(f) = self.fit() else { return };
        self.cursor_init();
        let Some((cx, cy)) = self.cursor else { return };
        let k = self.s.trackpad_speed_pct as f64 / 100.0;
        if self.relative {
            out.push(Action::Motion {
                kind: 2,
                x: (dx * k).round() as i32,
                y: (dy * k).round() as i32,
            });
            return;
        }
        let s = f.s * self.zoom;
        let x = (cx + dx * k / s).max(0.0).min(self.guest_w - 1.0);
        let y = (cy + dy * k / s).max(0.0).min(self.guest_h - 1.0);
        self.cursor = Some((x, y));
        out.push(Action::Motion {
            kind: 1,
            x: x.round() as i32,
            y: y.round() as i32,
        });
        self.follow_cursor();
        out.push(Action::View);
    }

    fn click_at(p: Option<(i32, i32)>, b: u32, out: &mut Vec<Action>) {
        if let Some((x, y)) = p {
            out.push(Action::Motion { kind: 1, x, y });
        }
        out.push(Action::Button { b, down: true });
        out.push(Action::Button { b, down: false });
    }

    fn mid_dist(&self) -> Option<(f64, f64, f64)> {
        let mut it = self.pts.values();
        let a = it.next()?;
        let b = it.next()?;
        let d = (a.x - b.x).hypot(a.y - b.y);
        Some((
            (a.x + b.x) / 2.0,
            (a.y + b.y) / 2.0,
            if d == 0.0 { 1.0 } else { d },
        ))
    }

    /// A finger touched the view.
    pub fn down(&mut self, id: i64, x: f64, y: f64, now: f64) -> Vec<Action> {
        let mut out = Vec::new();
        self.pts.insert(id, Pt { x0: x, y0: y, x, y });
        match self.pts.len() {
            1 => {
                let tap_drag = self.mode == Mode::Trackpad
                    && now - self.last_tap_end < self.s.double_tap_ms as f64;
                let mut p = None;
                let mut hold_at = None;
                if self.mode == Mode::Touch {
                    p = self.guest_of_view(x, y);
                    if let Some((gx, gy)) = p {
                        out.push(Action::Motion {
                            kind: 1,
                            x: gx,
                            y: gy,
                        });
                    }
                    hold_at = Some(now + self.s.tap_max_ms as f64);
                }
                self.g = Some(Gesture::One {
                    t0: now,
                    moved: false,
                    pressed: false,
                    lx: x,
                    ly: y,
                    tap_drag,
                    p,
                    hold_at,
                });
            }
            2 => {
                if let Some(Gesture::One { pressed: false, .. }) = self.g {
                    let (mx, my, d) = self.mid_dist().unwrap_or((x, y, 1.0));
                    self.g = Some(Gesture::Multi {
                        three: false,
                        t1: now,
                        decided: Decided::None,
                        d0: d,
                        m0x: mx,
                        m0y: my,
                        lmx: mx,
                        lmy: my,
                        z0: self.zoom,
                        tx0: self.tx,
                        ty0: self.ty,
                        ax: 0.0,
                        ay: 0.0,
                    });
                }
            }
            3 => {
                if let Some(Gesture::Multi {
                    three,
                    decided: Decided::None,
                    ..
                }) = &mut self.g
                {
                    *three = true;
                }
            }
            _ => {}
        }
        out
    }

    /// A finger moved.
    pub fn move_to(&mut self, id: i64, x: f64, y: f64, _now: f64) -> Vec<Action> {
        let mut out = Vec::new();
        let Some(pt) = self.pts.get_mut(&id) else {
            return out;
        };
        pt.x = x;
        pt.y = y;
        let (x0, y0) = (pt.x0, pt.y0);
        let slop = self.s.tap_slop_px as f64;
        let mode = self.mode;
        let Some(g) = self.g.clone() else { return out };
        match g {
            Gesture::One {
                t0,
                mut moved,
                mut pressed,
                lx,
                ly,
                tap_drag,
                p,
                hold_at,
            } => {
                let (mut fx, mut fy) = (lx, ly);
                if !moved && (x - x0).hypot(y - y0) > slop {
                    // past the tap threshold: the travel so far counts too
                    moved = true;
                    fx = x0;
                    fy = y0;
                }
                if mode == Mode::Touch {
                    if moved && !pressed {
                        pressed = true;
                        out.push(Action::Button { b: 0, down: true });
                        out.push(Action::Gesture("drag-start"));
                    }
                    if let Some((gx, gy)) = self.guest_of_view(x, y) {
                        out.push(Action::Motion {
                            kind: 1,
                            x: gx,
                            y: gy,
                        });
                    }
                } else if moved {
                    if tap_drag && !pressed {
                        pressed = true;
                        out.push(Action::Button { b: 0, down: true });
                        out.push(Action::Gesture("drag-start"));
                    }
                    self.cursor_by(x - fx, y - fy, &mut out);
                }
                self.g = Some(Gesture::One {
                    t0,
                    moved,
                    pressed,
                    lx: x,
                    ly: y,
                    tap_drag,
                    p,
                    hold_at,
                });
            }
            Gesture::Multi {
                three: false,
                t1,
                mut decided,
                d0,
                m0x,
                m0y,
                lmx,
                lmy,
                z0,
                tx0,
                ty0,
                mut ax,
                mut ay,
            } => {
                let Some((mx, my, d)) = self.mid_dist() else {
                    return out;
                };
                if decided == Decided::None {
                    if (d / d0 - 1.0).abs() > 0.15 {
                        decided = Decided::Pinch;
                        out.push(Action::Gesture("pinch-start"));
                    } else if (mx - m0x).hypot(my - m0y) > slop {
                        decided = Decided::Scroll;
                        out.push(Action::Gesture("scroll-start"));
                    }
                }
                match decided {
                    Decided::Pinch => {
                        // keep the content under the fingers' first midpoint
                        // under their midpoint
                        let px = (m0x - tx0) / z0;
                        let py = (m0y - ty0) / z0;
                        let maxz = self.s.max_zoom_pct as f64 / 100.0;
                        self.zoom = (z0 * d / d0).min(maxz).max(1.0);
                        self.tx = mx - px * self.zoom;
                        self.ty = my - py * self.zoom;
                        self.apply_zoom();
                        out.push(Action::View);
                    }
                    Decided::Scroll => {
                        // natural scrolling: content follows the fingers
                        ax += mx - lmx;
                        ay += my - lmy;
                        let step = self.s.scroll_step_px as f64;
                        while ay.abs() >= step {
                            let s = ay.signum();
                            out.push(Action::Wheel {
                                dx: 0,
                                dy: -s as i32,
                            });
                            ay -= s * step;
                        }
                        while ax.abs() >= step {
                            let s = ax.signum();
                            out.push(Action::Wheel {
                                dx: -s as i32,
                                dy: 0,
                            });
                            ax -= s * step;
                        }
                    }
                    Decided::None => {}
                }
                self.g = Some(Gesture::Multi {
                    three: false,
                    t1,
                    decided,
                    d0,
                    m0x,
                    m0y,
                    lmx: mx,
                    lmy: my,
                    z0,
                    tx0,
                    ty0,
                    ax,
                    ay,
                });
            }
            Gesture::Multi { three: true, .. } => {}
        }
        out
    }

    /// A finger left the view (`cancelled`: the system took the touch).
    pub fn up(&mut self, id: i64, _x: f64, _y: f64, now: f64, cancelled: bool) -> Vec<Action> {
        let mut out = Vec::new();
        if self.pts.remove(&id).is_none() {
            return out;
        }
        let Some(g) = self.g.clone() else { return out };
        match g {
            Gesture::One {
                t0,
                moved,
                pressed,
                p,
                ..
            } => {
                if !cancelled && !moved && !pressed && now - t0 < self.s.tap_max_ms as f64 {
                    let at = if self.mode == Mode::Touch {
                        p
                    } else {
                        self.cursor_point()
                    };
                    Self::click_at(at, 0, &mut out);
                    out.push(Action::Gesture("tap"));
                    self.last_tap_end = now;
                }
                if pressed {
                    out.push(Action::Button { b: 0, down: false });
                    out.push(Action::Gesture("drag-end"));
                }
                self.g = None;
            }
            Gesture::Multi {
                three,
                t1,
                decided,
                m0x,
                m0y,
                ..
            } => {
                if !self.pts.is_empty() {
                    return out;
                }
                let quick = now - t1 < self.s.tap_max_ms as f64 * 2.0;
                if !cancelled && decided == Decided::None && quick {
                    let b = if three { 1 } else { 2 };
                    let at = if self.mode == Mode::Touch {
                        self.guest_of_view(m0x, m0y)
                    } else {
                        self.cursor_point()
                    };
                    Self::click_at(at, b, &mut out);
                    out.push(Action::Gesture(if b == 2 {
                        "right-click"
                    } else {
                        "middle-click"
                    }));
                }
                match decided {
                    Decided::Pinch => out.push(Action::Gesture("pinch-end")),
                    Decided::Scroll => out.push(Action::Gesture("scroll-end")),
                    Decided::None => {}
                }
                self.g = None;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hello() -> Value {
        json!({"t": "hello", "profile": "desktop", "mobile": {
            "touch_mode": "touch", "trackpad_speed_pct": 150, "tap_max_ms": 250,
            "tap_slop_px": 12, "double_tap_ms": 300, "scroll_step_px": 40,
            "max_zoom_pct": 400, "virtual_gamepad": "auto", "key_bar": true,
            "data_saver": "auto", "data_saver_max_kbps": 2500, "data_saver_max_fps": 30}})
    }

    /// A 1000x500 view showing a 1000x500 guest (scale 1).
    fn model() -> TouchModel {
        let mut m = TouchModel::new(TouchSettings::from_hello(&hello()).unwrap());
        m.set_hello(&hello());
        m.set_view(1000.0, 500.0);
        m.set_guest(1000.0, 500.0);
        m
    }

    fn input(a: &[Action]) -> Vec<Action> {
        a.iter()
            .filter(|x| !matches!(x, Action::View | Action::Gesture(_)))
            .cloned()
            .collect()
    }

    #[test]
    fn settings_come_from_the_hello_only() {
        assert!(TouchSettings::from_hello(&json!({"t": "hello"})).is_err());
        let mut h = hello();
        h["mobile"].as_object_mut().unwrap().remove("tap_max_ms");
        assert!(TouchSettings::from_hello(&h).is_err());
        assert_eq!(
            TouchSettings::from_hello(&hello()).unwrap().scroll_step_px,
            40
        );
    }

    #[test]
    fn tap_clicks_where_touched() {
        let mut m = model();
        let mut a = m.down(1, 100.0, 50.0, 0.0);
        a.extend(m.up(1, 100.0, 50.0, 100.0, false));
        let at = Action::Motion {
            kind: 1,
            x: 100,
            y: 50,
        };
        assert_eq!(
            input(&a),
            vec![
                at.clone(),
                at,
                Action::Button { b: 0, down: true },
                Action::Button { b: 0, down: false },
            ]
        );
        assert!(a.contains(&Action::Gesture("tap")));
    }

    #[test]
    fn hold_presses_and_drag_moves_with_the_button_down() {
        let mut m = model();
        m.down(1, 10.0, 10.0, 0.0);
        assert_eq!(m.next_deadline(), Some(250.0));
        assert!(m.tick(100.0).is_empty());
        let a = m.tick(250.0);
        assert_eq!(a[0], Action::Button { b: 0, down: true });
        let a = m.move_to(1, 60.0, 10.0, 300.0);
        assert_eq!(
            input(&a),
            vec![Action::Motion {
                kind: 1,
                x: 60,
                y: 10
            }]
        );
        let a = m.up(1, 60.0, 10.0, 400.0, false);
        assert_eq!(input(&a), vec![Action::Button { b: 0, down: false }]);

        // moving past the slop drags at once
        let mut m = model();
        m.down(1, 10.0, 10.0, 0.0);
        let a = m.move_to(1, 40.0, 10.0, 20.0);
        assert_eq!(a[0], Action::Button { b: 0, down: true });
        assert_eq!(m.next_deadline(), None);
    }

    #[test]
    fn two_finger_tap_right_clicks_and_three_middle_clicks() {
        let mut m = model();
        m.down(1, 100.0, 100.0, 0.0);
        m.down(2, 200.0, 100.0, 10.0);
        m.up(1, 100.0, 100.0, 80.0, false);
        let a = m.up(2, 200.0, 100.0, 90.0, false);
        assert_eq!(
            input(&a),
            vec![
                Action::Motion {
                    kind: 1,
                    x: 150,
                    y: 100
                },
                Action::Button { b: 2, down: true },
                Action::Button { b: 2, down: false },
            ]
        );
        let mut m = model();
        m.down(1, 100.0, 100.0, 0.0);
        m.down(2, 200.0, 100.0, 10.0);
        m.down(3, 300.0, 100.0, 20.0);
        m.up(1, 0.0, 0.0, 80.0, false);
        m.up(2, 0.0, 0.0, 85.0, false);
        let a = m.up(3, 0.0, 0.0, 90.0, false);
        assert!(a.contains(&Action::Button { b: 1, down: true }));
    }

    #[test]
    fn two_finger_drag_scrolls_naturally() {
        let mut m = model();
        m.down(1, 100.0, 100.0, 0.0);
        m.down(2, 200.0, 100.0, 0.0);
        let mut a = Vec::new();
        for i in 1..=9 {
            let y = 100.0 + 10.0 * i as f64;
            a.extend(m.move_to(1, 100.0, y, 10.0 * i as f64));
            a.extend(m.move_to(2, 200.0, y, 10.0 * i as f64 + 5.0));
        }
        // fingers down 90 px = content follows: wheel up (dy -1) twice
        let wheels: Vec<_> = input(&a)
            .into_iter()
            .filter(|x| matches!(x, Action::Wheel { .. }))
            .collect();
        assert_eq!(wheels, vec![Action::Wheel { dx: 0, dy: -1 }; 2]);
        let a = m.up(1, 0.0, 0.0, 30.0, false);
        assert!(input(&a).is_empty());
    }

    #[test]
    fn pinch_zooms_around_the_fingers_and_taps_still_hit_the_guest() {
        let mut m = model();
        m.down(1, 400.0, 250.0, 0.0);
        m.down(2, 600.0, 250.0, 0.0);
        m.move_to(1, 300.0, 250.0, 10.0);
        m.move_to(2, 700.0, 250.0, 20.0);
        let v = m.view();
        assert!((v.zoom - 2.0).abs() < 1e-9, "{v:?}");
        // the midpoint (500, 250) stays on the same content
        assert_eq!(m.guest_of_view(500.0, 250.0), Some((500, 250)));
        m.up(1, 0.0, 0.0, 30.0, false);
        m.up(2, 0.0, 0.0, 40.0, false);
        let mut a = m.down(5, 600.0, 250.0, 1000.0);
        a.extend(m.up(5, 600.0, 250.0, 1050.0, false));
        assert_eq!(
            a[0],
            Action::Motion {
                kind: 1,
                x: 550,
                y: 250
            }
        );
        // zoom is capped by max_zoom_pct
        m.set_zoom(9.0, 0.0, 0.0);
        assert_eq!(m.view().zoom, 4.0);
        m.set_zoom(1.0, 0.0, 0.0);
        assert_eq!((m.view().tx, m.view().ty), (0.0, 0.0));
    }

    #[test]
    fn trackpad_moves_the_pointer_and_tap_then_drag_holds_the_button() {
        let mut m = model();
        m.set_mode(Mode::Trackpad);
        assert_eq!(m.view().cursor, Some((500.0, 250.0)));
        m.down(1, 100.0, 100.0, 0.0);
        let a = m.move_to(1, 120.0, 100.0, 10.0);
        // 20 px past the slop from the start, 150 %: +30 guest px
        assert_eq!(
            input(&a),
            vec![Action::Motion {
                kind: 1,
                x: 530,
                y: 250
            }]
        );
        m.up(1, 120.0, 100.0, 20.0, false);
        // tap clicks at the pointer
        m.down(2, 0.0, 0.0, 1000.0);
        let a = m.up(2, 0.0, 0.0, 1050.0, false);
        assert_eq!(
            a[0],
            Action::Motion {
                kind: 1,
                x: 530,
                y: 250
            }
        );
        // a touch right after the tap that moves drags
        m.down(3, 0.0, 0.0, 1100.0);
        let a = m.move_to(3, 30.0, 0.0, 1110.0);
        assert_eq!(a[0], Action::Button { b: 0, down: true });
        let a = m.up(3, 30.0, 0.0, 1200.0, false);
        assert!(a.contains(&Action::Button { b: 0, down: false }));
    }

    #[test]
    fn gaming_relative_trackpad_sends_raw_deltas() {
        let mut m = model();
        let mut h = hello();
        h["profile"] = json!("gaming");
        h["relative"] = json!(true);
        m.set_hello(&h);
        m.set_mode(Mode::Trackpad);
        assert_eq!(m.view().cursor, None);
        m.down(1, 0.0, 0.0, 0.0);
        let a = m.move_to(1, 20.0, 0.0, 10.0);
        assert_eq!(
            input(&a),
            vec![Action::Motion {
                kind: 2,
                x: 30,
                y: 0
            }]
        );
    }
}

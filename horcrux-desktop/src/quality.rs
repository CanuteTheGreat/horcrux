use crate::ui::{self, Canvas, Rect};
use serde_json::{json, Value};

const BITRATES: [u32; 7] = [500, 1000, 2000, 4000, 8000, 16000, 32000];
const SCALES: [u32; 4] = [100, 75, 50, 25];
const FRAME_RATES: [u32; 6] = [10, 15, 30, 60, 120, 240];

pub struct Quality {
    pub available: bool,
    manual: bool,
    bitrate: usize,
    scale: usize,
    fps: usize,
}

impl Default for Quality {
    fn default() -> Self {
        Self {
            available: false,
            manual: false,
            bitrate: 3,
            scale: 0,
            fps: 3,
        }
    }
}

impl Quality {
    pub fn message(&self) -> Value {
        if self.manual {
            json!({"t": "quality", "mode": "manual", "kbps": BITRATES[self.bitrate],
                   "scale_pct": SCALES[self.scale], "fps": FRAME_RATES[self.fps]})
        } else {
            json!({"t": "quality", "mode": "auto"})
        }
    }

    pub fn manual(&self) -> bool {
        self.manual
    }

    pub fn height(&self, scale: i32) -> i32 {
        if self.available {
            22 * scale
        } else {
            0
        }
    }

    pub fn click(&mut self, x: i32, w: i32, backwards: bool) -> bool {
        if x < 0 || x >= w {
            return false;
        }
        let step = |i, n| {
            if backwards {
                (i + n - 1) % n
            } else {
                (i + 1) % n
            }
        };
        match x * 4 / w {
            0 => self.manual = !self.manual,
            1 if self.manual => self.bitrate = step(self.bitrate, BITRATES.len()),
            2 if self.manual => self.scale = step(self.scale, SCALES.len()),
            3 if self.manual => self.fps = step(self.fps, FRAME_RATES.len()),
            _ => return false,
        }
        true
    }

    pub fn draw(&self, c: &mut Canvas<'_>, scale: i32, height: i32) {
        if height == 0 {
            return;
        }
        let scale = scale.min((c.w / 416).max(1));
        let labels = [
            if self.manual {
                "Manual".into()
            } else {
                "Auto".into()
            },
            format!("{} kbps", BITRATES[self.bitrate]),
            format!("Scale {}%", SCALES[self.scale]),
            format!("{} FPS", FRAME_RATES[self.fps]),
        ];
        c.fill(
            Rect {
                x: 0,
                y: 0,
                w: c.w,
                h: height,
            },
            ui::BG,
        );
        for (i, label) in labels.iter().enumerate() {
            let x = i as i32 * c.w / 4 + 2 * scale;
            let end = (i as i32 + 1) * c.w / 4 - 2 * scale;
            let active = i == 0 || self.manual;
            let r = Rect {
                x,
                y: 2 * scale,
                w: end - x,
                h: height - 4 * scale,
            };
            c.fill(r, ui::FIELD);
            if i == 0 {
                c.frame(r, ui::ACCENT, 1);
            }
            c.text(
                x + 3 * scale,
                (height - 8 * scale) / 2,
                label,
                if active { ui::TEXT } else { ui::DIM },
                scale,
                r.w - 5 * scale,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_controls_cycle_and_auto_uses_the_node_default() {
        let mut q = Quality::default();
        assert!(!q.click(150, 400, false));
        assert!(q.click(50, 400, false));
        assert!(q.click(150, 400, true));
        assert!(q.click(250, 400, false));
        assert!(q.click(350, 400, true));
        assert_eq!(
            q.message(),
            json!({"t":"quality","mode":"manual","kbps":2000,"fps":30,"scale_pct":75})
        );
        assert!(q.click(50, 400, false));
        assert_eq!(q.message(), json!({"t":"quality","mode":"auto"}));
    }
}

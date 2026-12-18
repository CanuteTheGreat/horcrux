//! The guest's out-of-band pointer, composited in the same viewport as video.
use crate::ui::Canvas;
use base64::{engine::general_purpose::STANDARD, Engine};
use horcrux_media::yuv::Rect;
use serde_json::Value;

struct Shape {
    w: usize,
    h: usize,
    hot: (usize, usize),
    bgra: Vec<u8>,
}

impl Shape {
    fn parse(v: &Value) -> Option<Self> {
        let dim = |key| v.get(key)?.as_u64().filter(|n| (1..=256).contains(n));
        let (w, h) = (dim("w")? as usize, dim("h")? as usize);
        let hot = |key, size| v.get(key)?.as_u64().filter(|n| *n < size as u64);
        let hot = (hot("hx", w)? as usize, hot("hy", h)? as usize);
        let encoded = v["bgra"].as_str()?;
        let len = 4 * w * h;
        if encoded.len() != len.div_ceil(3) * 4 {
            return None;
        }
        let bgra = STANDARD.decode(encoded).ok()?;
        (bgra.len() == len).then_some(Self { w, h, hot, bgra })
    }
}

#[derive(Default)]
pub struct Cursor {
    shape: Option<Shape>,
    position: Option<(i32, i32)>,
    visible: Option<bool>,
}

impl Cursor {
    pub fn update(&mut self, v: &Value) {
        match v["t"].as_str() {
            Some("shape") => {
                if let Some(shape) = Shape::parse(v) {
                    self.shape = Some(shape);
                }
            }
            Some("pos") => {
                if let (Some(x), Some(y), Some(on)) =
                    (v["x"].as_i64(), v["y"].as_i64(), v["on"].as_bool())
                {
                    self.position = i32::try_from(x).ok().zip(i32::try_from(y).ok());
                    self.visible = Some(on);
                }
            }
            _ => {}
        }
    }

    pub fn move_to(&mut self, x: i32, y: i32) {
        self.position = Some((x, y));
    }

    pub fn replaces_host(&self) -> bool {
        self.visible == Some(false) || (self.shape.is_some() && self.position.is_some())
    }

    pub fn draw(&self, canvas: &mut Canvas<'_>, viewport: Rect, guest: (usize, usize)) {
        let (Some(s), Some((x, y))) = (&self.shape, self.position) else {
            return;
        };
        if self.visible == Some(false) || viewport.w == 0 || guest.0 == 0 || guest.1 == 0 {
            return;
        }
        // Map both the hotspot and the shape through the viewport scale.
        // Work in signed coordinates so a hotspot at an edge clips cleanly.
        let (sx, sy) = (
            viewport.w as f64 / guest.0 as f64,
            viewport.h as f64 / guest.1 as f64,
        );
        let left = viewport.x as i32 + ((x as f64 - s.hot.0 as f64) * sx).floor() as i32;
        let top = viewport.y as i32 + ((y as f64 - s.hot.1 as f64) * sy).floor() as i32;
        let width = (s.w as f64 * sx).round().max(1.0) as i32;
        let height = (s.h as f64 * sy).round().max(1.0) as i32;
        for dy in top.max(viewport.y as i32)
            ..top
                .saturating_add(height)
                .min((viewport.y + viewport.h) as i32)
        {
            let row = (dy - top) as usize * s.h / height as usize;
            for dx in left.max(viewport.x as i32)
                ..left
                    .saturating_add(width)
                    .min((viewport.x + viewport.w) as i32)
            {
                let col = (dx - left) as usize * s.w / width as usize;
                let i = 4 * (row * s.w + col);
                let dst = &mut canvas.px[(dy * canvas.w + dx) as usize];
                let alpha = u32::from(s.bgra[i + 3]);
                let blend = |shift: u32| {
                    let fg = u32::from(s.bgra[i + (shift / 8) as usize]);
                    let bg = (*dst >> shift) & 255;
                    (fg * alpha + bg * (255 - alpha) + 127) / 255
                };
                *dst = blend(16) << 16 | blend(8) << 8 | blend(0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shape_hotspot_alpha_visibility_and_letterbox() {
        let mut c = Cursor::default();
        c.update(&json!({"t":"shape","w":2,"h":1,"hx":1,"hy":0,
                        "bgra":STANDARD.encode([0, 0, 255, 255, 0, 255, 0, 128])}));
        // An invalid shape does not replace a valid one.
        c.update(&json!({"t":"shape","w":257,"h":1,"hx":0,"hy":0,"bgra":""}));
        c.update(&json!({"t":"pos","x":0,"y":0,"on":true}));
        let viewport = Rect {
            x: 2,
            y: 1,
            w: 4,
            h: 2,
        };
        let mut px = [0x0000ff; 24];
        let mut canvas = Canvas {
            px: &mut px,
            w: 8,
            h: 3,
        };
        c.draw(&mut canvas, viewport, (2, 1));
        assert_eq!(
            &canvas.px[8..16],
            &[0xff, 0xff, 0x807f, 0x807f, 0xff, 0xff, 0xff, 0xff]
        );
        c.update(&json!({"t":"pos","x":1,"y":0,"on":false}));
        canvas.px.fill(0);
        c.draw(&mut canvas, viewport, (2, 1));
        assert!(canvas.px.iter().all(|&p| p == 0));
        assert!(c.replaces_host());
    }
}

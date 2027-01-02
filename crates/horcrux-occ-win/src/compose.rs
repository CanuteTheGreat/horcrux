//! The host's own picture of a window: border, label bar and the guest's picture in the inner rectangle only.
//! Pixels are 0xAARRGGBB. The guest can write only through `blit`, which clips to the inner rectangle.

pub const BORDER: u32 = 4;
pub const BAR: u32 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

pub struct Canvas {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u32>,
    colour: u32,
    bar_colour: u32,
}

impl Canvas {
    /// `colour` is looked up by the caller from the fixed palette by the signed record's colour name, never taken from the guest.
    /// None if there is no room for the chrome (the window is then not shown at all).
    pub fn new(w: u32, h: u32, colour: u32) -> Option<Canvas> {
        if w < 2 * BORDER + 16
            || h < 2 * BORDER + BAR + 16
            || (w as u64) * (h as u64) > 64 * 1024 * 1024
        {
            return None;
        }
        let mut c = Canvas {
            w,
            h,
            px: vec![0xFF00_0000; (w * h) as usize],
            colour: colour | 0xFF00_0000,
            bar_colour: colour | 0xFF00_0000,
        };
        c.chrome();
        Some(c)
    }

    pub fn inner(&self) -> Rect {
        Rect {
            x: BORDER,
            y: BORDER + BAR,
            w: self.w - 2 * BORDER,
            h: self.h - 2 * BORDER - BAR,
        }
    }

    /// Paint the border strips and the label bar. Called after every change, and it is the only writer of those pixels.
    pub fn chrome(&mut self) {
        let (w, h) = (self.w, self.h);
        for y in 0..h {
            for x in 0..w {
                let border = x < BORDER || y < BORDER || x >= w - BORDER || y >= h - BORDER;
                let bar = y < BORDER + BAR;
                if border {
                    self.px[(y * w + x) as usize] = self.colour;
                } else if bar {
                    self.px[(y * w + x) as usize] = self.bar_colour;
                }
            }
        }
    }

    /// Copy the guest's BGRX rectangle (`data`, w*h*4 bytes, placed at x,y of the guest's picture which starts at the inner origin).
    /// Anything outside the inner rectangle is dropped. The alpha byte is ignored (forced opaque). Returns pixels written.
    pub fn blit(&mut self, x: u32, y: u32, w: u32, h: u32, data: &[u8]) -> usize {
        if (data.len() as u64) < (w as u64) * (h as u64) * 4 {
            return 0;
        }
        let inner = self.inner();
        let mut n = 0;
        for row in 0..h {
            let dy = inner.y as u64 + y as u64 + row as u64;
            if y as u64 + row as u64 >= inner.h as u64 {
                break;
            }
            for col in 0..w {
                if x as u64 + col as u64 >= inner.w as u64 {
                    break;
                }
                let dx = inner.x as u64 + x as u64 + col as u64;
                let s = ((row as u64 * w as u64 + col as u64) * 4) as usize;
                let v = u32::from_le_bytes([data[s], data[s + 1], data[s + 2], 0xFF]);
                self.px[(dy * self.w as u64 + dx) as usize] = v;
                n += 1;
            }
        }
        n
    }

    pub fn is_chrome(&self, x: u32, y: u32) -> bool {
        let i = self.inner();
        !(x >= i.x && x < i.x + i.w && y >= i.y && y < i.y + i.h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: u32 = 0x00C0_2020;

    fn chrome_of(c: &Canvas) -> Vec<(usize, u32)> {
        (0..c.px.len())
            .filter(|i| c.is_chrome(*i as u32 % c.w, *i as u32 / c.w))
            .map(|i| (i, c.px[i]))
            .collect()
    }

    fn blob(w: u32, h: u32, b: [u8; 4]) -> Vec<u8> {
        b.iter()
            .copied()
            .cycle()
            .take((w * h * 4) as usize)
            .collect()
    }

    #[test]
    fn no_room_means_no_window() {
        assert!(Canvas::new(10, 10, RED).is_none());
        assert!(Canvas::new(200, 100, RED).is_some());
    }

    #[test]
    fn the_border_is_drawn_on_all_four_edges() {
        let c = Canvas::new(200, 120, RED).unwrap();
        for (x, y) in [
            (0, 0),
            (199, 119),
            (0, 60),
            (199, 60),
            (100, 0),
            (100, 119),
            (3, 60),
            (196, 60),
        ] {
            assert_eq!(c.px[(y * 200 + x) as usize], 0xFFC0_2020, "{x},{y}");
        }
    }

    #[test]
    fn hostile_rectangles_never_change_one_chrome_pixel() {
        let mut c = Canvas::new(200, 120, RED).unwrap();
        let before = chrome_of(&c);
        let i = c.inner();
        // huge, oversize, offset past the edge, overflowing offsets, the border's own colour as picture
        let cases: [(u32, u32, u32, u32); 7] = [
            (0, 0, i.w, i.h),
            (0, 0, 400, 300),
            (i.w - 1, i.h - 1, 50, 50),
            (u32::MAX - 2, 0, 10, 10),
            (0, u32::MAX - 2, 10, 10),
            (i.w, 0, 5, 5),
            (0, i.h, 5, 5),
        ];
        for (x, y, w, h) in cases {
            let d = blob(w.min(500), h.min(500), [0x20, 0x20, 0xC0, 0x00]);
            let (w, h) = (w.min(500), h.min(500));
            c.blit(x, y, w, h, &d);
            assert_eq!(chrome_of(&c), before, "{x},{y},{w},{h}");
        }
    }

    #[test]
    fn a_short_buffer_writes_nothing() {
        let mut c = Canvas::new(200, 120, RED).unwrap();
        let snap = c.px.clone();
        assert_eq!(c.blit(0, 0, 10, 10, &[0; 399]), 0);
        assert_eq!(c.px, snap);
    }

    #[test]
    fn the_inner_picture_lands_where_it_should_and_is_opaque() {
        let mut c = Canvas::new(200, 120, RED).unwrap();
        let n = c.blit(0, 0, 2, 2, &blob(2, 2, [1, 2, 3, 0]));
        assert_eq!(n, 4);
        let i = c.inner();
        assert_eq!(c.px[(i.y * 200 + i.x) as usize], 0xFF03_0201);
    }
}

//! The node's question ("may this domain's clipboard or file leave, or come in?") drawn by the client, between the label bar and the
//! picture, in the label's colour. The guest cannot draw here: the picture is laid out below it and everything else is painted over it.
//! Only a click on Allow (or the explicit chord Ctrl+Shift+Y) answers yes; Enter and Escape answer no.
use crate::ui::{self, Canvas, Rect};
use horcrux_console_client::ask::Ask;

/// Height in device pixels at UI scale 1.
pub const HEIGHT: i32 = 84;

#[derive(Debug, Clone, Copy, Default)]
pub struct Hit {
    pub allow: Rect,
    pub deny: Rect,
}

fn inside(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
}

#[derive(Debug, PartialEq, Eq)]
pub enum Click {
    Allow,
    Deny,
    /// Inside the box but on neither button: consumed, nothing is answered.
    Box,
    Outside,
}

impl Hit {
    pub fn click(&self, region: Rect, x: i32, y: i32) -> Click {
        if inside(self.allow, x, y) {
            Click::Allow
        } else if inside(self.deny, x, y) {
            Click::Deny
        } else if inside(region, x, y) {
            Click::Box
        } else {
            Click::Outside
        }
    }
}

pub fn layout(region: Rect, scale: i32) -> Hit {
    let k = 2 * scale;
    let (bw, bh) = (14 * k, 10 * k);
    let y = region.y + region.h - bh - 2 * scale;
    let deny = Rect {
        x: region.x + region.w - 2 * bw - 3 * scale - 8 * scale,
        y,
        w: bw,
        h: bh,
    };
    let allow = Rect {
        x: deny.x + bw + 3 * scale,
        y,
        w: bw,
        h: bh,
    };
    Hit { allow, deny }
}

#[allow(clippy::too_many_arguments)]
/// Draw the question into `region` (the box area). `who` is the label as the node gave it ("WORK (work)").
pub fn draw(
    c: &mut Canvas<'_>,
    region: Rect,
    a: &Ask,
    who: &str,
    scale: i32,
    bg: u32,
    fg: u32,
    more: usize,
) -> Hit {
    let k = 2 * scale;
    c.fill(region, bg);
    let cols = ((region.w - 16 * scale) / (8 * k)).max(8) as usize;
    let mut y = region.y + 2 * scale;
    for line in ui::wrap(&a.sentence(who), cols, 2) {
        c.text(region.x + 8 * scale, y, &line, fg, k, region.w - 16 * scale);
        y += 9 * k;
    }
    if !a.preview.is_empty() {
        let r = Rect {
            x: region.x + 8 * scale,
            y,
            w: region.w - 16 * scale,
            h: 10 * scale,
        };
        c.fill(r, 0x101010);
        c.frame(r, fg, 1);
        c.text(
            r.x + 2 * scale,
            r.y + scale,
            &a.preview,
            0xe0e0e0,
            scale,
            r.w - 4 * scale,
        );
    }
    let hit = layout(region, scale);
    c.fill(hit.deny, 0x101010);
    c.frame(hit.deny, fg, 2);
    c.text(
        hit.deny.x + 2 * k,
        hit.deny.y + k,
        "Deny",
        0xffffff,
        k,
        hit.deny.w - 3 * k,
    );
    c.fill(hit.allow, 0xf5f5f5);
    c.text(
        hit.allow.x + k,
        hit.allow.y + k,
        "Allow once",
        0x101010,
        scale,
        hit.allow.w - 2 * k,
    );
    let who_more = if more > 0 {
        format!("{more} more")
    } else {
        String::new()
    };
    c.text(
        region.x + 8 * scale,
        hit.deny.y + 2 * scale,
        &who_more,
        fg,
        scale,
        40 * scale,
    );
    hit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_allow_button_says_yes() {
        let region = Rect {
            x: 5,
            y: 22,
            w: 790,
            h: HEIGHT,
        };
        let h = layout(region, 1);
        assert_eq!(h.click(region, h.allow.x + 1, h.allow.y + 1), Click::Allow);
        assert_eq!(h.click(region, h.deny.x + 1, h.deny.y + 1), Click::Deny);
        assert_eq!(h.click(region, region.x + 3, region.y + 3), Click::Box);
        assert_eq!(h.click(region, 400, 400), Click::Outside);
        assert!(h.allow.x + h.allow.w <= region.x + region.w && h.deny.x >= region.x);
    }
}

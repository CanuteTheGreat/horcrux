//! One window, one buffer, one order: what the guest can reach and what it cannot (Occlumency frames, native viewer).
//!
//! 1. the buffer is cleared;
//! 2. the guest's picture is converted INTO the picture rectangle only (`yuv::i420_to_xrgb_stride` writes `dw x dh` words of it, no word
//!    outside, and refuses planes shorter than the size says);
//! 3. the client's own bars and the node's question box;
//! 4. the overlays the client opens itself (Files, USB, a toast) and the guest's cursor, which is clipped to the picture;
//! 5. the label bar and the four frame strips, LAST ([`horcrux_console_client::frame::paint`]).
//!
//! So nothing the guest sends (any picture size, a full-screen picture, a huge cursor, a picture that looks like a frame) can change a
//! pixel of the bar or the frame, and a missing or wrong record shows no guest pixel at all.
use crate::askui;
use crate::cursor::Cursor;
use crate::quality::Quality;
use crate::ui::{Canvas, Rect};
use horcrux_console_client::ask::Ask;
use horcrux_console_client::frame::{self, Frame, Geometry};
use horcrux_console_client::session::ToSession;
use horcrux_media::yuv;

pub struct Pic<'a> {
    pub y: &'a [u8],
    pub u: &'a [u8],
    pub v: &'a [u8],
    pub w: usize,
    pub h: usize,
}

pub struct Question<'a> {
    pub ask: &'a Ask,
    pub who: &'a str,
    pub more: usize,
}

pub struct Out {
    pub geometry: Geometry,
    /// Where the picture landed (window coordinates); empty when nothing of the guest is shown.
    pub shown: yuv::Rect,
    /// The question box (window coordinates) and its buttons, when one is open.
    pub ask: Option<(Rect, askui::Hit)>,
    /// The client's own quality bar: where it is (y, height).
    pub quality: (i32, i32),
}

/// Where everything goes in a `w` x `h` window.
pub fn layout(
    frame: &Frame,
    w: i32,
    h: i32,
    scale: i32,
    quality_h: i32,
    ask_open: bool,
) -> (Geometry, (i32, i32), Option<Rect>) {
    let bar_h = if frame.draws() {
        frame::BAR_PX * scale.clamp(1, frame::MAX_SCALE)
    } else {
        0
    };
    let border = if frame.draws() {
        frame::BORDER_PX * scale.clamp(1, frame::MAX_SCALE)
    } else {
        0
    };
    let ask_h = if ask_open {
        askui::HEIGHT * scale.clamp(1, frame::MAX_SCALE)
    } else {
        0
    };
    let g = frame::geometry(frame, w, h, scale, quality_h + ask_h);
    let ask = (ask_open && w > 2 * border).then_some(Rect {
        x: border,
        y: bar_h + quality_h,
        w: w - 2 * border,
        h: ask_h,
    });
    (g, (bar_h, quality_h), ask)
}

/// Compose the whole window. `overlay` paints the client's own windows (Files, USB, toast) after the picture and the bars.
#[allow(clippy::too_many_arguments)]
pub fn compose(
    buf: &mut [u32],
    w: usize,
    h: usize,
    scale: i32,
    frame: &Frame,
    pic: Option<&Pic<'_>>,
    quality: &Quality,
    quality_h: i32,
    question: Option<&Question<'_>>,
    cursor: &Cursor,
    guest_size: (usize, usize),
    overlay: &mut dyn FnMut(&mut Canvas<'_>, &Geometry),
) -> Out {
    let (wi, hi) = (w as i32, h as i32);
    let (geometry, (qy, qh), ask_region) =
        layout(frame, wi, hi, scale, quality_h, question.is_some());
    let mut out = Out {
        geometry,
        shown: yuv::Rect::default(),
        ask: None,
        quality: (qy, qh),
    };
    if w == 0 || h == 0 || buf.len() < w * h {
        return out;
    }
    buf[..w * h].fill(0);
    // 2. the guest's picture, into its rectangle only
    let pr = geometry.picture;
    if !geometry.hidden && pr.w > 0 && pr.h > 0 {
        if let Some(p) = pic.filter(|p| p.w > 0 && p.h > 0) {
            let (x, y, dw, dh) = (pr.x as usize, pr.y as usize, pr.w as usize, pr.h as usize);
            if x + dw <= w && y + dh <= h {
                let mut r = yuv::i420_to_xrgb_stride(
                    p.y,
                    p.w,
                    p.u,
                    p.w.div_ceil(2),
                    p.v,
                    p.w.div_ceil(2),
                    p.w,
                    p.h,
                    &mut buf[y * w + x..],
                    dw,
                    dh,
                    w,
                );
                if r.w > 0 {
                    r.x += x;
                    r.y += y;
                    out.shown = r;
                }
            }
        }
    }
    let mut canvas = Canvas {
        px: buf,
        w: wi,
        h: hi,
    };
    if geometry.hidden && frame.hides_picture() {
        let k = scale.clamp(1, frame::MAX_SCALE);
        let area = Rect {
            x: 0,
            y: qy,
            w: wi,
            h: hi - qy,
        };
        canvas.fill(area, 0x101010);
        canvas.text(
            area.x + 24 * k,
            area.y + 24 * k,
            "The picture is hidden: this viewer cannot tell what this VM is.",
            0xe0e0e0,
            k,
            area.w - 48 * k,
        );
    } else if geometry.hidden && frame.draws() {
        let k = scale.clamp(1, frame::MAX_SCALE);
        canvas.text(
            8 * k,
            qy + 8 * k,
            "Window too small",
            0xe0e0e0,
            k,
            wi - 16 * k,
        );
    }
    // 3. client bars: the quality bar sits below the label bar
    if qh > 0 && qy < hi {
        let rows = (qh).min(hi - qy);
        let start = (qy * wi) as usize;
        let mut sub = Canvas {
            px: &mut canvas.px[start..],
            w: wi,
            h: rows,
        };
        quality.draw(&mut sub, scale.min((wi / 416).max(1)), rows);
    }
    if let (Some(q), Some(region)) = (question, ask_region) {
        let (bg, fg) = frame.colours();
        let hit = askui::draw(
            &mut canvas,
            region,
            q.ask,
            q.who,
            scale.clamp(1, frame::MAX_SCALE),
            bg,
            fg,
            q.more,
        );
        out.ask = Some((region, hit));
    }
    // 4. the client's own windows and the guest's cursor (inside the picture only)
    overlay(&mut canvas, &geometry);
    if out.shown.w > 0 {
        cursor.draw(&mut canvas, out.shown, guest_size);
    }
    // 5. the frame, last
    frame::paint(canvas.px, wi, hi, scale, frame);
    out
}

/// What may still be sent to the guest while its picture is hidden (record missing or wrong): nothing that acts on it. The guest is
/// not shown, so the user could not see what they type, click or paste.
pub fn allowed_when_hidden(m: &ToSession) -> bool {
    matches!(m, ToSession::Bye | ToSession::Keyframe)
        || matches!(m, ToSession::Ctl(v) if matches!(v["t"].as_str(), Some("display" | "quality" | "limits" | "bye")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde_json::json;

    const BLUE: u32 = 0x1565c0;

    fn blue() -> Frame {
        Frame::parse(
            &json!({"mode":"domain","trust":"blue","text":"WORK","name":"work","verified":true}),
        )
    }

    /// A guest picture of colour `(y,u,v)`, `w` x `h`.
    fn solid(w: usize, h: usize, c: (u8, u8, u8)) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        (
            vec![c.0; w * h],
            vec![c.1; w.div_ceil(2) * h.div_ceil(2)],
            vec![c.2; w.div_ceil(2) * h.div_ceil(2)],
        )
    }

    fn draw(
        w: usize,
        h: usize,
        scale: i32,
        f: &Frame,
        pic: Option<&Pic<'_>>,
        cur: &Cursor,
    ) -> (Vec<u32>, Out) {
        let mut buf = vec![0xdead_beefu32; w * h];
        let q = Quality::default();
        let out = compose(
            &mut buf,
            w,
            h,
            scale,
            f,
            pic,
            &q,
            0,
            None,
            cur,
            (1920, 1080),
            &mut |_, _| {},
        );
        (buf, out)
    }

    /// The pixels the guest must never change: the bar and the four strips.
    fn chrome(buf: &[u32], w: usize, h: usize, scale: usize) -> Vec<u32> {
        let (b, bar) = (5 * scale, 22 * scale);
        let mut v = Vec::new();
        for y in 0..h {
            for x in 0..w {
                if y < bar || x < b || x >= w.saturating_sub(b) || y >= h.saturating_sub(b) {
                    v.push(buf[y * w + x]);
                }
            }
        }
        v
    }

    fn reference(w: usize, h: usize, scale: i32) -> Vec<u32> {
        let (buf, _) = draw(w, h, scale, &blue(), None, &Cursor::default());
        chrome(&buf, w, h, scale as usize)
    }

    // ---- the hostile-guest cases of the native viewer (CI lane console-native-frames; counted by `hostile_` in the name) ----

    #[test]
    fn hostile_a_picture_in_the_label_colour_with_a_fake_bar_cannot_change_the_real_one() {
        let (w, h) = (640usize, 480usize);
        let want = reference(w, h, 1);
        // the guest's picture is entirely the label colour, and white (a fake bar's text colour), and the other trust colours
        for c in [
            (82u8, 160, 100),
            (235, 128, 128),
            (60, 90, 240),
            (16, 128, 128),
        ] {
            let (y, u, v) = solid(1920, 1080, c);
            let p = Pic {
                y: &y,
                u: &u,
                v: &v,
                w: 1920,
                h: 1080,
            };
            let (buf, out) = draw(w, h, 1, &blue(), Some(&p), &Cursor::default());
            assert_eq!(chrome(&buf, w, h, 1), want, "colour {c:?}");
            assert!(out.shown.w > 0, "positive control: the picture is shown");
        }
    }

    #[test]
    fn hostile_every_picture_size_stays_inside_the_picture_rectangle() {
        let (w, h) = (500usize, 400usize);
        let want = reference(w, h, 1);
        for (pw, ph) in [
            (1, 1),
            (2, 1),
            (1, 2),
            (3, 7),
            (64, 64),
            (1920, 1),
            (1, 1080),
            (4096, 2160),
            (499, 399),
            (500, 400),
            (501, 401),
            (7680, 4320),
        ] {
            let (y, u, v) = solid(pw, ph, (235, 128, 128));
            let p = Pic {
                y: &y,
                u: &u,
                v: &v,
                w: pw,
                h: ph,
            };
            let (buf, out) = draw(w, h, 1, &blue(), Some(&p), &Cursor::default());
            assert_eq!(chrome(&buf, w, h, 1), want, "{pw}x{ph}");
            let g = out.geometry.picture;
            assert!(
                out.shown.x >= g.x as usize
                    && out.shown.y >= g.y as usize
                    && out.shown.x + out.shown.w <= (g.x + g.w) as usize
                    && out.shown.y + out.shown.h <= (g.y + g.h) as usize,
                "{pw}x{ph} lands inside"
            );
        }
    }

    #[test]
    fn hostile_a_picture_whose_planes_are_shorter_than_its_size_is_not_drawn_and_not_a_crash() {
        let (w, h) = (300usize, 200usize);
        let want = reference(w, h, 1);
        let short = vec![200u8; 10];
        for (pw, ph) in [
            (100, 100),
            (65535, 65535),
            (usize::MAX / 4, 2),
            (0, 0),
            (0, 50),
            (50, 0),
        ] {
            let p = Pic {
                y: &short,
                u: &short,
                v: &short,
                w: pw,
                h: ph,
            };
            let (buf, out) = draw(w, h, 1, &blue(), Some(&p), &Cursor::default());
            assert_eq!(chrome(&buf, w, h, 1), want);
            assert_eq!(out.shown.w, 0, "{pw}x{ph} is not shown");
        }
    }

    #[test]
    fn hostile_a_cursor_image_and_position_far_outside_cannot_paint_the_bar_or_the_frame() {
        let (w, h) = (400usize, 300usize);
        let want = reference(w, h, 1);
        let (y, u, v) = solid(640, 480, (16, 128, 128));
        let p = Pic {
            y: &y,
            u: &u,
            v: &v,
            w: 640,
            h: 480,
        };
        // a 256x256 opaque white cursor, hot spot in its corner, at every edge and far beyond them
        let px: Vec<u8> = [255u8, 255, 255, 255]
            .iter()
            .copied()
            .cycle()
            .take(256 * 256 * 4)
            .collect();
        for (x, yy) in [
            (0i64, 0i64),
            (640, 480),
            (-100000, -100000),
            (i32::MAX as i64, i32::MAX as i64),
            (i32::MIN as i64, 0),
            (320, 0),
            (0, 240),
            (639, 479),
            (300, 5000),
        ] {
            let mut cur = Cursor::default();
            cur.update(
                &json!({"t":"shape","w":256,"h":256,"hx":255,"hy":255,"bgra":STANDARD.encode(&px)}),
            );
            cur.update(&json!({"t":"pos","x":x,"y":yy,"on":true}));
            let (buf, _) = draw(w, h, 1, &blue(), Some(&p), &cur);
            assert_eq!(chrome(&buf, w, h, 1), want, "cursor at {x},{yy}");
        }
    }

    #[test]
    fn hostile_any_window_size_keeps_the_frame_or_hides_the_picture() {
        let (y, u, v) = solid(1920, 1080, (235, 128, 128));
        let p = Pic {
            y: &y,
            u: &u,
            v: &v,
            w: 1920,
            h: 1080,
        };
        for scale in [1, 2, 3, 8, 50] {
            for (w, h) in [
                (1usize, 1usize),
                (10, 10),
                (63, 63),
                (64, 64),
                (100, 40),
                (40, 100),
                (200, 200),
                (800, 600),
                (3840, 2160),
                (2, 5000),
            ] {
                let (buf, out) = draw(w, h, scale, &blue(), Some(&p), &Cursor::default());
                // the top-left pixel is always the frame's (the bar covers the corner)
                assert_eq!(
                    buf[0], BLUE,
                    "{w}x{h} scale {scale}: the corner is the frame"
                );
                if out.geometry.hidden {
                    assert_eq!(out.shown.w, 0, "{w}x{h}: hidden means no guest pixel");
                } else {
                    let g = out.geometry;
                    assert!(g.picture.w >= frame::MIN_PICTURE && g.picture.h >= frame::MIN_PICTURE);
                    // right and bottom strips are the frame colour too
                    assert_eq!(buf[(g.bar.h as usize + 1) * w + (w - 1)], BLUE);
                    assert_eq!(buf[(h - 1) * w + w / 2], BLUE);
                }
            }
        }
    }

    #[test]
    fn hostile_a_missing_or_wrong_record_shows_none_of_the_guest() {
        let (y, u, v) = solid(1920, 1080, (150, 60, 200)); // a colour that is in no palette
        let p = Pic {
            y: &y,
            u: &u,
            v: &v,
            w: 1920,
            h: 1080,
        };
        // positive control: with no frame to draw the guest's colour is on screen
        let (plain, _) = draw(640, 480, 1, &Frame::None, Some(&p), &Cursor::default());
        let col = plain[240 * 640 + 320];
        assert!(
            ![0xc62828, 0xffffff, 0].contains(&col)
                && plain.iter().filter(|&&p| p == col).count() > 640 * 300
        );
        for f in [
            Frame::Missing("no answer".into()),
            Frame::Unverified,
            Frame::from_answer(Err("timeout".into())),
            Frame::from_answer(Ok((500, json!({})))),
            Frame::from_answer(Ok((401, json!({})))),
            Frame::parse(
                &json!({"mode":"domain","trust":"pink","text":"X","name":"x","verified":true}),
            ),
        ] {
            let (buf, out) = draw(640, 480, 1, &f, Some(&p), &Cursor::default());
            assert!(out.geometry.hidden && out.shown.w == 0, "{f:?}");
            assert_eq!(
                buf.iter().filter(|&&p| p == col).count(),
                0,
                "{f:?}: not one pixel of the guest"
            );
            assert_eq!(buf[0], 0xc62828, "the bar says so in red");
        }
    }

    #[test]
    fn hostile_a_vm_that_is_not_a_domain_gets_the_grey_bar_and_a_frame() {
        let (y, u, v) = solid(1920, 1080, (60, 90, 240)); // a blue picture
        let p = Pic {
            y: &y,
            u: &u,
            v: &v,
            w: 1920,
            h: 1080,
        };
        let (buf, out) = draw(640, 480, 1, &Frame::NoDomain, Some(&p), &Cursor::default());
        assert!(!out.geometry.hidden && out.shown.w > 0);
        assert_eq!(buf[0], frame::GREY_BG);
        assert_eq!(buf[240 * 640], frame::GREY_BG, "left strip");
        assert!(Frame::NoDomain.line().contains("NO DOMAIN LABEL"));
    }

    #[test]
    fn hostile_the_question_box_is_the_clients_and_the_guest_cannot_cover_it() {
        let (y, u, v) = solid(1920, 1080, (235, 128, 128));
        let p = Pic {
            y: &y,
            u: &u,
            v: &v,
            w: 1920,
            h: 1080,
        };
        let mut q = horcrux_console_client::ask::AskQueue::default();
        q.push(&json!({"t":"ask","id":"0123456789abcdef","dir":"out","kind":"clipboard","summary":"text, 4 characters","preview":"ABCD"}), std::time::Instant::now());
        let ask = q.front().unwrap();
        let (w, h) = (800usize, 600usize);
        let mut buf = vec![0u32; w * h];
        let out = compose(
            &mut buf,
            w,
            h,
            1,
            &blue(),
            Some(&p),
            &Quality::default(),
            0,
            Some(&Question {
                ask,
                who: "WORK (work)",
                more: 0,
            }),
            &Cursor::default(),
            (1920, 1080),
            &mut |_, _| {},
        );
        let (region, hit) = out.ask.expect("the box is drawn");
        // the picture starts below the box, and the box is the label colour with the buttons in it
        assert!(out.shown.y >= (region.y + region.h) as usize);
        assert_eq!(
            buf[(region.y + 1) as usize * w + region.x as usize + 1],
            BLUE
        );
        assert!(hit.allow.y >= region.y && hit.allow.y + hit.allow.h <= region.y + region.h);
        assert!(buf[hit.allow.y as usize * w + hit.allow.x as usize + 2] == 0xf5f5f5);
    }

    #[test]
    fn hostile_while_the_picture_is_hidden_nothing_that_acts_on_it_is_sent() {
        use horcrux_console_client::files::FileCmd;
        for m in [
            ToSession::Key("KeyA".into(), true),
            ToSession::Motion(1, 5, 5),
            ToSession::Button(0, true),
            ToSession::Wheel(0, 1),
            ToSession::Pad([0; 16]),
            ToSession::Clip("x".into()),
            ToSession::Files(FileCmd::List {
                req: 1,
                path: String::new(),
            }),
            ToSession::Ctl(json!({"t":"resize","width":800,"height":600,"refresh_hz":60})),
        ] {
            assert!(!allowed_when_hidden(&m), "{m:?}");
        }
        assert!(allowed_when_hidden(&ToSession::Bye));
        assert!(allowed_when_hidden(&ToSession::Ctl(
            json!({"t":"display","refresh_hz":60})
        )));
    }

    #[test]
    fn the_picture_is_not_letterboxed_into_the_frame() {
        // an exact-fit picture: its first and last pixel rows/columns are inside the strips, not under them
        let (w, h) = (645usize, 22 + 480 + 5);
        let (y, u, v) = solid(635, 480, (235, 128, 128));
        let p = Pic {
            y: &y,
            u: &u,
            v: &v,
            w: 635,
            h: 480,
        };
        let (buf, out) = draw(w, h, 1, &blue(), Some(&p), &Cursor::default());
        assert_eq!(
            (out.shown.x, out.shown.y, out.shown.w, out.shown.h),
            (5, 22, 635, 480)
        );
        assert_eq!(buf[22 * w + 5], 0xffffff);
        assert_eq!(buf[(22 + 479) * w + 5 + 634], 0xffffff);
    }
}

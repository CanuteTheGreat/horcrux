//! Guest-to-host messages. Header: `len:u32 le` (payload bytes), `type:u8`, three zero bytes.

pub const HEADER_LEN: usize = 8;
pub const MAX_PAYLOAD: u32 = 16 * 1024 * 1024;
pub const MAX_TITLE_BYTES: usize = 256;
pub const MAX_APPID_BYTES: usize = 64;
pub const MIN_SIDE: u32 = 1;
pub const MAX_SIDE: u32 = 8192;
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Toplevel,
    Popup,
    Tooltip,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Create {
        id: u32,
        kind: Kind,
        parent: u32,
        x: i32,
        y: i32,
    },
    Title {
        id: u32,
        text: String,
    },
    Resize {
        id: u32,
        w: u32,
        h: u32,
    },
    Frame {
        id: u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        data: Vec<u8>,
    },
    Destroy {
        id: u32,
    },
    AppId {
        id: u32,
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    TooLarge,
    NonZeroPad,
    UnknownType(u8),
    Malformed(&'static str),
}

/// Check a header before reading or allocating the payload. Returns (payload length, type).
pub fn parse_header(h: &[u8; HEADER_LEN]) -> Result<(usize, u8), ProtoError> {
    let len = u32::from_le_bytes([h[0], h[1], h[2], h[3]]);
    if len > MAX_PAYLOAD {
        return Err(ProtoError::TooLarge);
    }
    if h[5] != 0 || h[6] != 0 || h[7] != 0 {
        return Err(ProtoError::NonZeroPad);
    }
    match h[4] {
        1..=6 => Ok((len as usize, h[4])),
        t => Err(ProtoError::UnknownType(t)),
    }
}

/// Valid size of a window or a picture rectangle.
pub fn size_ok(w: u32, h: u32) -> bool {
    (MIN_SIDE..=MAX_SIDE).contains(&w)
        && (MIN_SIDE..=MAX_SIDE).contains(&h)
        && (w as u64) * (h as u64) <= MAX_PIXELS
}

struct Rd<'a>(&'a [u8]);
impl<'a> Rd<'a> {
    fn u32(&mut self) -> Result<u32, ProtoError> {
        let (a, r) = self
            .0
            .split_first_chunk::<4>()
            .ok_or(ProtoError::Malformed("short"))?;
        self.0 = r;
        Ok(u32::from_le_bytes(*a))
    }
    fn i32(&mut self) -> Result<i32, ProtoError> {
        Ok(self.u32()? as i32)
    }
    fn u8(&mut self) -> Result<u8, ProtoError> {
        let (a, r) = self.0.split_first().ok_or(ProtoError::Malformed("short"))?;
        self.0 = r;
        Ok(*a)
    }
    fn done(&self) -> Result<(), ProtoError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(ProtoError::Malformed("trailing bytes"))
        }
    }
}

/// Parse one payload of the given (already validated) type. Any deviation is an error; the caller closes the connection.
pub fn parse_message(ty: u8, payload: &[u8]) -> Result<Msg, ProtoError> {
    let mut r = Rd(payload);
    let id = r.u32()?;
    if id == 0 {
        return Err(ProtoError::Malformed("id 0"));
    }
    match ty {
        1 => {
            let kind = match r.u8()? {
                0 => Kind::Toplevel,
                1 => Kind::Popup,
                2 => Kind::Tooltip,
                _ => return Err(ProtoError::Malformed("kind")),
            };
            let parent = r.u32()?;
            let (x, y) = (r.i32()?, r.i32()?);
            r.done()?;
            Ok(Msg::Create {
                id,
                kind,
                parent,
                x,
                y,
            })
        }
        2 | 6 => {
            let max = if ty == 2 {
                MAX_TITLE_BYTES
            } else {
                MAX_APPID_BYTES
            };
            let b = r.0;
            if b.len() > max {
                return Err(ProtoError::Malformed("text too long"));
            }
            let text = std::str::from_utf8(b)
                .map_err(|_| ProtoError::Malformed("utf8"))?
                .to_owned();
            if ty == 6
                && !text
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            {
                return Err(ProtoError::Malformed("appid characters"));
            }
            Ok(if ty == 2 {
                Msg::Title { id, text }
            } else {
                Msg::AppId { id, text }
            })
        }
        3 => {
            let (w, h) = (r.u32()?, r.u32()?);
            r.done()?;
            if !size_ok(w, h) {
                return Err(ProtoError::Malformed("size"));
            }
            Ok(Msg::Resize { id, w, h })
        }
        4 => {
            let (x, y, w, h) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
            if !size_ok(w, h) {
                return Err(ProtoError::Malformed("rect size"));
            }
            if r.0.len() as u64 != (w as u64) * (h as u64) * 4 {
                return Err(ProtoError::Malformed("data length"));
            }
            Ok(Msg::Frame {
                id,
                x,
                y,
                w,
                h,
                data: r.0.to_vec(),
            })
        }
        5 => {
            r.done()?;
            Ok(Msg::Destroy { id })
        }
        t => Err(ProtoError::UnknownType(t)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hdr(len: u32, ty: u8, pad: [u8; 3]) -> [u8; 8] {
        let l = len.to_le_bytes();
        [l[0], l[1], l[2], l[3], ty, pad[0], pad[1], pad[2]]
    }

    #[test]
    fn a_huge_length_is_refused_before_any_allocation() {
        assert_eq!(
            parse_header(&hdr(u32::MAX, 4, [0; 3])),
            Err(ProtoError::TooLarge)
        );
        assert_eq!(
            parse_header(&hdr(MAX_PAYLOAD + 1, 4, [0; 3])),
            Err(ProtoError::TooLarge)
        );
        assert_eq!(
            parse_header(&hdr(MAX_PAYLOAD, 4, [0; 3])),
            Ok((MAX_PAYLOAD as usize, 4))
        );
    }

    #[test]
    fn unknown_types_and_dirty_padding_close_the_connection() {
        for t in [0u8, 7, 8, 255] {
            assert_eq!(
                parse_header(&hdr(0, t, [0; 3])),
                Err(ProtoError::UnknownType(t))
            );
        }
        assert_eq!(
            parse_header(&hdr(0, 5, [0, 1, 0])),
            Err(ProtoError::NonZeroPad)
        );
    }

    fn frame(id: u32, x: u32, y: u32, w: u32, h: u32, n: usize) -> Vec<u8> {
        let mut v = vec![];
        for a in [id, x, y, w, h] {
            v.extend(a.to_le_bytes());
        }
        v.extend(vec![0xAB; n]);
        v
    }

    #[test]
    fn a_frame_must_carry_exactly_w_h_4_bytes() {
        assert!(parse_message(4, &frame(1, 0, 0, 2, 2, 16)).is_ok());
        for n in [0usize, 15, 17, 1000] {
            assert!(parse_message(4, &frame(1, 0, 0, 2, 2, n)).is_err(), "{n}");
        }
    }

    #[test]
    fn hostile_sizes_are_refused_without_overflow() {
        for (w, h) in [(0, 1), (1, 0), (8193, 1), (1, 8193), (u32::MAX, u32::MAX)] {
            assert!(
                parse_message(4, &frame(1, 0, 0, w, h, 0)).is_err(),
                "{w}x{h}"
            );
            let mut v = vec![];
            for a in [1u32, w, h] {
                v.extend(a.to_le_bytes());
            }
            assert!(parse_message(3, &v).is_err(), "{w}x{h}");
        }
    }

    #[test]
    fn id_zero_truncated_and_trailing_bytes_are_refused() {
        assert!(parse_message(5, &0u32.to_le_bytes()).is_err());
        assert!(parse_message(5, &[1, 0, 0]).is_err());
        assert!(parse_message(5, &[1, 0, 0, 0, 9]).is_err());
        assert_eq!(parse_message(5, &[7, 0, 0, 0]), Ok(Msg::Destroy { id: 7 }));
    }

    #[test]
    fn titles_are_capped_and_must_be_utf8_and_appids_plain() {
        let mut t = 1u32.to_le_bytes().to_vec();
        t.extend(vec![b'a'; MAX_TITLE_BYTES]);
        assert!(parse_message(2, &t).is_ok());
        t.push(b'a');
        assert!(parse_message(2, &t).is_err());
        let mut bad = 1u32.to_le_bytes().to_vec();
        bad.extend([0xff, 0xfe]);
        assert!(parse_message(2, &bad).is_err());
        let mut app = 1u32.to_le_bytes().to_vec();
        app.extend(b"org.gnome.Gedit");
        assert!(parse_message(6, &app).is_ok());
        let mut app = 1u32.to_le_bytes().to_vec();
        app.extend(b"a b/../c");
        assert!(parse_message(6, &app).is_err());
    }

    #[test]
    fn create_kinds() {
        let mut c = 3u32.to_le_bytes().to_vec();
        c.push(2);
        for a in [3i32, -5, 9] {
            c.extend(a.to_le_bytes());
        }
        assert_eq!(
            parse_message(1, &c),
            Ok(Msg::Create {
                id: 3,
                kind: Kind::Tooltip,
                parent: 3,
                x: -5,
                y: 9
            })
        );
        c[4] = 3;
        assert!(parse_message(1, &c).is_err());
    }

    /// Never panics on any short or random input.
    #[test]
    fn no_panic_on_garbage() {
        let mut s = 0x1234_5678u32;
        for _ in 0..20000 {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            let n = (s >> 24) as usize % 40;
            let b: Vec<u8> = (0..n)
                .map(|i| (s.rotate_left(i as u32) >> 3) as u8)
                .collect();
            for t in 1..=6 {
                let _ = parse_message(t, &b);
            }
        }
    }
}

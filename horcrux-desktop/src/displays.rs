//! A decoder and its latest picture for each negotiated guest display.
use crate::I420;
use horcrux_media::decoder::{Config, Decoder, Picture};
use serde_json::Value;

#[derive(Default)]
struct Display {
    decoder: Option<Decoder>,
    picture: Option<I420>,
}

#[derive(Default)]
pub struct Displays {
    views: Vec<Display>,
    layout: Vec<Value>,
    selected: usize,
}

impl Displays {
    pub fn new(primary: Decoder) -> Self {
        Self {
            views: vec![Display {
                decoder: Some(primary),
                picture: None,
            }],
            ..Default::default()
        }
    }

    pub fn apply_layout(&mut self, monitors: &[Value]) {
        let monitors = &monitors[..monitors
            .len()
            .min(horcrux_console_client::session::MAX_MONITORS)];
        self.views
            .resize_with(monitors.len().max(1), Display::default);
        for (index, view) in self.views.iter_mut().enumerate() {
            if self.layout.get(index) != monitors.get(index)
                && (index != 0 || !self.layout.is_empty())
            {
                *view = Display::default();
            }
        }
        self.layout = monitors.to_vec();
        if self.selected >= self.views.len() {
            self.selected = 0;
        }
    }

    pub fn count(&self) -> usize {
        self.views.len()
    }

    pub fn selected(&self) -> u16 {
        self.selected as u16
    }

    pub fn next(&mut self) {
        if self.count() > 1 {
            self.selected = (self.selected + 1) % self.count();
        }
    }

    pub fn picture(&self) -> Option<&I420> {
        self.views.get(self.selected)?.picture.as_ref()
    }

    pub fn decode(
        &mut self,
        index: u16,
        data: &[u8],
        cfg: impl FnOnce() -> Config,
    ) -> Result<bool, String> {
        let Some(view) = self.views.get_mut(usize::from(index)) else {
            return Ok(false);
        };
        if view.decoder.is_none() {
            view.decoder = Some(Decoder::open(&cfg())?);
        }
        view.decoder.as_mut().unwrap().decode(data, |picture| {
            view.picture = Some(copy_picture(picture));
        })
    }
}

pub fn copy_picture(p: Picture<'_>) -> I420 {
    let (w, h) = (p.width, p.height);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let copy = |src: &[u8], stride: usize, width: usize, height: usize| {
        let mut pixels = vec![0; width * height];
        for row in 0..height {
            pixels[row * width..(row + 1) * width]
                .copy_from_slice(&src[row * stride..row * stride + width]);
        }
        pixels
    };
    (
        copy(p.y, p.y_stride, w, h),
        copy(p.u, p.u_stride, cw, ch),
        copy(p.v, p.v_stride, cw, ch),
        w,
        h,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn switches_and_returns_to_first_display_on_removal() {
        let mut views = Displays::default();
        let first = json!({"x": 0, "width": 800});
        let second = json!({"x": 800, "width": 1024});
        views.apply_layout(&[first.clone(), second]);
        views.next();
        assert_eq!(views.selected(), 1);
        views.next();
        assert_eq!(views.selected(), 0);
        views.next();
        views.apply_layout(&[first]);
        assert_eq!(views.count(), 1);
        assert_eq!(views.selected(), 0);
    }
}

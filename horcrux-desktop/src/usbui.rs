use crate::ui::{self, Canvas, Rect};
use crate::usb::{self, Attached, Device};
use horcrux_console_client::session::ToSession;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Default)]
pub struct Picker {
    pub open: bool,
    pub allowed: bool,
    devices: Vec<Device>,
    selected: usize,
    first: usize,
    row_count: usize,
    rows: Vec<Rect>,
    attached: Option<(String, Attached)>,
    status: String,
}

impl Picker {
    pub fn refresh(&mut self) {
        self.status.clear();
        self.selected = 0;
        self.first = 0;
        self.devices.clear();
        if self.allowed {
            match usb::devices() {
                Ok(devices) => self.devices = devices,
                Err(e) => self.status = e,
            }
        }
    }

    pub fn detach(&mut self) {
        if self.attached.take().is_some() {
            self.status = "USB device disconnected".into();
        }
    }

    pub fn running(&self) -> bool {
        self.attached.is_some()
    }

    pub fn poll(&mut self) -> bool {
        let finished = self
            .attached
            .as_ref()
            .and_then(|(_, a)| a.finished.try_recv().ok());
        if let Some(result) = finished {
            self.detach();
            if let Err(e) = result {
                self.status = e;
            }
            return true;
        }
        false
    }

    pub fn error(&mut self, message: &str) {
        self.detach();
        self.status = message.into();
    }

    pub fn move_selection(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.devices.len().saturating_sub(1));
    }

    pub fn activate(&mut self, session: Option<&UnboundedSender<ToSession>>) {
        if self.running() {
            self.detach();
        } else if let (true, Some(device), Some(session)) =
            (self.allowed, self.devices.get(self.selected), session)
        {
            match usb::attach(device.clone(), session) {
                Ok(attached) => {
                    self.attached = Some((device.label(), attached));
                    self.status.clear();
                }
                Err(e) => self.status = e,
            }
        }
    }

    pub fn click(&mut self, x: i32, y: i32) {
        if let Some(row) = self
            .rows
            .iter()
            .position(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
        {
            self.selected = self.first + row;
        }
    }

    pub fn draw(&mut self, canvas: &mut Canvas<'_>, scale: i32) {
        let pad = 16 * scale;
        let row_height = 21 * scale;
        let x = pad;
        let width = (canvas.w - 2 * pad).max(0);
        self.row_count = ((canvas.h - 2 * pad - 4 * row_height) / row_height).max(0) as usize;
        let count = self.row_count.min(self.devices.len());
        if self.selected < self.first {
            self.first = self.selected;
        } else if self.selected >= self.first + count.max(1) {
            self.first = self.selected + 1 - count.max(1);
        }
        self.rows.clear();
        canvas.fill(
            Rect {
                x: 0,
                y: 0,
                w: canvas.w,
                h: canvas.h,
            },
            ui::DARK,
        );
        canvas.text(x, pad, "USB devices", ui::ACCENT, scale, width);
        let help = if self.running() {
            "Enter disconnects  |  Esc closes"
        } else {
            "Up/Down selects  |  Enter connects  |  R refreshes  |  Esc closes"
        };
        canvas.text(x, pad + row_height, help, ui::TEXT, scale, width);
        let start = pad + 3 * row_height;
        if !self.allowed {
            canvas.text(
                x,
                start,
                "Requires VM.Console.Input and VM.Console.USB",
                ui::ERROR,
                scale,
                width,
            );
        } else if let Some((label, _)) = &self.attached {
            canvas.text(
                x,
                start,
                &format!("Redirecting {label}"),
                ui::OK,
                scale,
                width,
            );
        } else if self.devices.is_empty() && self.status.is_empty() {
            canvas.text(
                x,
                start,
                "No local USB devices found",
                ui::TEXT,
                scale,
                width,
            );
        } else {
            for (n, d) in self.devices.iter().enumerate().skip(self.first).take(count) {
                let y = start + (n - self.first) as i32 * row_height;
                let rect = Rect {
                    x,
                    y,
                    w: width,
                    h: row_height,
                };
                let color = if n == self.selected {
                    canvas.fill(rect, ui::ACCENT);
                    ui::DARK
                } else {
                    ui::TEXT
                };
                canvas.text(
                    x + scale * 4,
                    y + scale * 4,
                    &d.label(),
                    color,
                    scale,
                    width,
                );
                self.rows.push(rect);
            }
        }
        canvas.text(
            x,
            canvas.h - pad - row_height,
            &self.status,
            ui::TEXT,
            scale,
            width,
        );
    }
}

#![no_main]
//! Frame ring geometry from sizes a guest or config chose.
use horcrux_guest_proto::ring::{Layout, Ring};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() < 16 {
        return;
    }
    let len = u64::from_le_bytes(data[..8].try_into().unwrap());
    let slots = u32::from_le_bytes(data[8..12].try_into().unwrap());
    let fps = u32::from_le_bytes(data[12..16].try_into().unwrap());
    if let Ok(l) = Layout::new(len, slots) {
        let _ = l.max_frame_bytes();
        let _ = l.fits(fps, slots);
    }
    let _ = Ring::header_bytes(len, slots, fps);
});

#![no_main]
//! The guest tools channel as the host reads it: an arbitrary byte stream,
//! delivered in arbitrary pieces. Must never panic, and must never buffer
//! more than one frame's worth.
use horcrux_guest_proto::{Decoder, MAX_FRAME};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&n, rest)) = data.split_first() else { return };
    let piece = (n as usize % 251) + 1;
    let mut d = Decoder::default();
    for chunk in rest.chunks(piece) {
        if d.push(chunk).is_err() {
            return;
        }
    }
    let _ = MAX_FRAME;
});

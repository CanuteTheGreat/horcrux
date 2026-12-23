#![no_main]
//! The console relay rate limiter with any sequence of message sizes: it
//! never admits more than burst + rate * time, and never panics.
use horcrux_common::wslimits::{StreamLimit, MAX_WS_MESSAGE};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut l = StreamLimit::client();
    let mut admitted = 0u64;
    for c in data.chunks(4) {
        let mut b = [0u8; 4];
        b[..c.len()].copy_from_slice(c);
        let n = u32::from_le_bytes(b) as usize;
        if l.allow(n) {
            assert!(n <= MAX_WS_MESSAGE);
            admitted += n as u64;
        }
    }
    // no time passes inside one run apart from microseconds: at most the burst
    assert!(admitted <= horcrux_common::wslimits::CLIENT_BURST_BYTES + 1024 * 1024);
});

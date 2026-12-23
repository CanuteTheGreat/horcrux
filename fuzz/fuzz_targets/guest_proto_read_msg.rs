#![no_main]
//! The blocking reader over arbitrary bytes (a serial/socket peer).
use horcrux_guest_proto::read_msg;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut r = data;
    for _ in 0..64 {
        if read_msg(&mut r).is_err() {
            break;
        }
    }
});

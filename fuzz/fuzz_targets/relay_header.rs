#![no_main]
//! The relay's handoff header: anything is refused unless it is exactly what
//! the API sends, and a header that parses re-encodes to the same bytes.
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(kind) = horcrux_relay::parse_header(data) {
        assert_eq!(&horcrux_relay::header(kind)[..], data);
    }
});

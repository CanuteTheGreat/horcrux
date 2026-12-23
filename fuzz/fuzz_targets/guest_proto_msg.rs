#![no_main]
//! One message of any kind with any payload: decode must not panic, and what
//! decodes must encode and decode again to the same message.
use horcrux_guest_proto::Msg;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&k, p)) = data.split_first() else { return };
    if let Ok(m) = Msg::decode(k, p) {
        let (k2, p2) = m.encode();
        let again = Msg::decode(k2, &p2).expect("an encoded message decodes");
        assert_eq!(m, again);
    }
});

#![no_main]
//! The first line an untrusted end (the USB VM's agent or a domain's agent) sends to the host's USB relay: it must never panic, and anything it
//! accepts is exactly `HXU1 ` plus 32 lowercase hex digits and an end of line. What it accepts is then offered to the pairing table, whose
//! answers must follow the rules (wrong CID, twice, unknown token) whatever the bytes.
use horcrux_svcvm::relay::{parse_hello, PairError, Pairing, Side};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut p: Pairing<u8> = Pairing::new();
    p.expect(&"ab".repeat(16), 11, 1010, 100);
    match parse_hello(data) {
        Ok(h) => {
            assert_eq!(data.len(), 5 + 32 + 1);
            assert!(h.token.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)));
            // a CID that is neither the USB VM's nor the domain's never pairs
            assert_eq!(p.offer(&h.token, Side::Domain, 77, 0, 1), Err(if h.token == "ab".repeat(16) { PairError::WrongCid } else { PairError::UnknownToken }));
        }
        Err(_) => {}
    }
});

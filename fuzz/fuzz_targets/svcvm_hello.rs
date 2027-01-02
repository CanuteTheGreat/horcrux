#![no_main]
//! The two short lines the host reads from untrusted ends of a forwarding (the USB VM's export reply, the domain's answer), and the byte-at-a-time line reader:
//! never a panic, a reply that is accepted has exactly the documented shape, and the line reader never consumes a byte after the newline.
use horcrux_svcvm::relay::*;
use libfuzzer_sys::fuzz_target;
use std::io::Read;

fuzz_target!(|data: &[u8]| {
    if let Ok(t) = std::str::from_utf8(data) {
        if let Ok(x) = parse_export_reply(t) {
            assert!(x.devid > 0 && x.devid <= 0x7fff_ffff && matches!(x.speed, 1 | 2 | 3 | 5 | 6));
            assert_eq!(t, format!(r#"{{"ok":true,"devid":{},"speed":{}}}"#, x.devid, x.speed));
        }
        if let Err(e) = parse_domain_answer(t) {
            assert!(e.len() <= 60 && e.chars().all(|c| c.is_ascii() && !c.is_control()));
        }
    }
    let mut c = std::io::Cursor::new(data.to_vec());
    if let Ok(line) = read_line_exact(&mut c, LINE_MAX) {
        let mut rest = vec![];
        c.read_to_end(&mut rest).unwrap();
        assert_eq!(line.len() + 1 + rest.len(), data.len());
    }
});

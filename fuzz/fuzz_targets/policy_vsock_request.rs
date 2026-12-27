#![no_main]
//! A service request as a hostile guest sends it over vsock: one header line, then payload bytes. Parsing must not panic,
//! and anything accepted must satisfy the invariants the delivery code relies on.
use horcrux_policy::broker::{parse_header, parse_request, Request, MAX_FILE, MAX_TEXT};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let split = data
        .iter()
        .position(|b| *b == b'\n')
        .map(|i| i + 1)
        .unwrap_or(data.len());
    let (line, payload) = data.split_at(split);
    let _ = parse_header(line);
    match parse_request(line, payload) {
        Ok(Request::Copy { text, .. }) => assert!(text.len() <= MAX_TEXT && !text.contains('\0')),
        Ok(Request::File { name, data, .. }) => {
            assert!(data.len() <= MAX_FILE);
            assert!(
                !name.contains('/')
                    && !name.contains('\\')
                    && !name.contains('\0')
                    && name != "."
                    && name != ".."
                    && name.len() <= 255
            );
        }
        Ok(Request::Url { url, .. }) => {
            assert!(url.starts_with("http://") || url.starts_with("https://"))
        }
        Err(_) => {}
    }
});

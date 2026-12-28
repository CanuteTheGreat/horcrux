#![no_main]
//! The root helper's request parser: any bytes. It must never panic, never accept a frame above the bound, and a request that
//! parses must survive a round trip unchanged (what the parser accepts is exactly what the helper would act on).
use horcrux_helper::proto::{parse_frame_body, read_frame, Request, MAX_FRAME};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(req) = parse_frame_body(data) {
        assert!(data.len() <= MAX_FRAME);
        let again = serde_json::to_vec(&req).unwrap();
        let back: Request = parse_frame_body(&again).expect("a parsed request re-parses");
        assert_eq!(back, req);
    }
    // the same bytes as a framed stream (length header first)
    let mut s: &[u8] = data;
    let _ = read_frame(&mut s);
});

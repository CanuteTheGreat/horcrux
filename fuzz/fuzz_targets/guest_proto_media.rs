#![no_main]
//! Media byte streams: Annex B video, Ogg/Opus audio.
use horcrux_guest_proto::{h264_is_keyframe, AudSplitter, OggReader};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = h264_is_keyframe(data);
    let mut a = AudSplitter::default();
    let mut o = OggReader::default();
    for c in data.chunks(97) {
        let _ = a.push(c);
        let _ = o.push(c);
    }
    let _ = a.take_pending();
});

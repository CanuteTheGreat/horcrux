#![no_main]
//! File transfer names and paths from the guest: whatever is accepted must
//! be a plain relative path (no `..`, no absolute path, no separators in a
//! name, no drive letter).
use horcrux_guest_proto::{parse_file_data, safe_file_name, safe_rel_path};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = parse_file_data(data);
    let Ok(s) = std::str::from_utf8(data) else { return };
    if safe_file_name(s) {
        assert!(!s.contains('/') && !s.contains('\\') && s != ".." && s != ".");
        assert!(!s.contains(':'));
    }
    if safe_rel_path(s) {
        assert!(!s.starts_with('/'));
        assert!(s.split('/').all(|p| p != ".."));
        assert!(!s.contains('\\') && !s.contains(':'));
    }
});

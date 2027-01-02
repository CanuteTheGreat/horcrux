//! Window titles as the host shows them: `[LABEL] title`, with nothing in the title that can reorder, hide or fake text.

pub const MAX_TITLE_CHARS: usize = 120;

fn bad(c: char) -> bool {
    c.is_control() // C0, DEL, C1
        || matches!(c as u32,
            0x061C | 0x200B..=0x200F | 0x2028..=0x2029 | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x2069 | 0xFEFF | 0xFFF9..=0xFFFB)
}

/// Remove control, bidirectional, zero-width and separator characters and cut at 120 characters.
pub fn clean(raw: &str) -> String {
    raw.chars()
        .filter(|c| !bad(*c))
        .take(MAX_TITLE_CHARS)
        .collect()
}

/// The title the host sets. The label comes from the signed record; it is cleaned too. A guest title cannot close the prefix early:
/// it is cleaned first and the prefix is always first.
pub fn window_title(label: &str, raw: &str) -> String {
    format!("[{}] {}", clean(label).to_uppercase(), clean(raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_and_bidi_are_removed() {
        let raw = "a\u{0}b\u{1b}[31mc\u{202e}d\u{2066}e\u{2069}f\u{200f}g\u{85}h\ni\u{2028}j\u{feff}k\u{7f}";
        let c = clean(raw);
        assert_eq!(c, "ab[31mcdefghijk");
        assert!(!c.chars().any(bad));
    }

    #[test]
    fn length_is_cut_in_characters_not_bytes() {
        assert_eq!(clean(&"é".repeat(500)).chars().count(), MAX_TITLE_CHARS);
    }

    #[test]
    fn the_prefix_is_always_first_and_a_fake_prefix_stays_text() {
        let t = window_title("work", "\u{202e}[PERSONAL] bank");
        assert_eq!(t, "[WORK] [PERSONAL] bank");
        assert!(t.starts_with("[WORK] "));
    }

    #[test]
    fn a_hostile_label_cannot_smuggle_controls() {
        assert_eq!(window_title("wo\u{202e}rk\n", "x"), "[WORK] x");
    }
}

//! Typing text as W3C key codes on a US layout (the guest applies its own
//! layout to the codes, as with a physical US keyboard).

/// W3C key codes (and Shift) that type `text` on a US layout.
pub fn text_keys(text: &str) -> Result<Vec<(String, bool)>, String> {
    const PLAIN: &str = "`1234567890-=[]\\;',./";
    const SHIFTED: &str = "~!@#$%^&*()_+{}|:\"<>?";
    const CODES: [&str; 21] = [
        "Backquote",
        "Digit1",
        "Digit2",
        "Digit3",
        "Digit4",
        "Digit5",
        "Digit6",
        "Digit7",
        "Digit8",
        "Digit9",
        "Digit0",
        "Minus",
        "Equal",
        "BracketLeft",
        "BracketRight",
        "Backslash",
        "Semicolon",
        "Quote",
        "Comma",
        "Period",
        "Slash",
    ];
    text.chars()
        .map(|c| match c {
            'a'..='z' => Ok((format!("Key{}", c.to_ascii_uppercase()), false)),
            'A'..='Z' => Ok((format!("Key{c}"), true)),
            ' ' => Ok(("Space".into(), false)),
            '\n' => Ok(("Enter".into(), false)),
            '\t' => Ok(("Tab".into(), false)),
            _ => {
                if let Some(i) = PLAIN.chars().position(|p| p == c) {
                    Ok((CODES[i].into(), false))
                } else if let Some(i) = SHIFTED.chars().position(|p| p == c) {
                    Ok((CODES[i].into(), true))
                } else {
                    Err(format!("cannot type {c:?}"))
                }
            }
        })
        .collect()
}

/// Phone keyboards' "smart" punctuation, typed as its plain form.
pub fn plain(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{2018}' | '\u{2019}' => "'",
        '\u{201c}' | '\u{201d}' => "\"",
        '\u{2013}' | '\u{2014}' => "-",
        '\u{2026}' => "...",
        '\u{a0}' => " ",
        _ => return None,
    })
}

/// Key codes (and Shift) for text from an on-screen keyboard: smart
/// punctuation becomes plain, characters a US layout cannot type are
/// skipped and counted (the web client does the same).
pub fn soft_keys(text: &str) -> (Vec<(String, bool)>, usize) {
    let mut keys = Vec::new();
    let mut skipped = 0;
    for c in text.chars() {
        let s = plain(c).map(String::from).unwrap_or_else(|| c.to_string());
        match text_keys(&s) {
            Ok(k) => keys.extend(k),
            Err(_) => skipped += 1,
        }
    }
    (keys, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_keyboard_text() {
        let (k, skipped) = soft_keys("it\u{2019}s \u{e9}");
        let codes: Vec<&str> = k.iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(codes, ["KeyI", "KeyT", "Quote", "KeyS", "Space"]);
        assert_eq!(skipped, 1);
    }
}

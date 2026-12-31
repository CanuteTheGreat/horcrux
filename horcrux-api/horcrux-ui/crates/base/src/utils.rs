use std::collections::HashMap;

/// Parse a string of "key=value" pairs separated by newlines or commas
pub fn parse_key_value_pairs(input: &str) -> HashMap<String, String> {
    input
        .lines()
        .flat_map(|line| line.split(','))
        .filter_map(|pair| {
            let parts: Vec<&str> = pair.splitn(2, '=').collect();
            if parts.len() == 2 {
                Some((parts[0].trim().to_string(), parts[1].trim().to_string()))
            } else {
                None
            }
        })
        .collect()
}

/// Format a HashMap as "key=value" pairs separated by newlines
pub fn format_key_value_pairs(map: &HashMap<String, String>) -> String {
    map.iter()
        .map(|(k, v)| format!("{}={}", k, v))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parse HTTP headers from a string format "Header-Name: value"
pub fn parse_headers(input: &str) -> HashMap<String, String> {
    input
        .lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.splitn(2, ':').collect();
            if parts.len() == 2 {
                Some((parts[0].trim().to_string(), parts[1].trim().to_string()))
            } else {
                None
            }
        })
        .collect()
}

/// Format headers as "Header-Name: value" pairs separated by newlines
pub fn format_headers(headers: &HashMap<String, String>) -> String {
    headers
        .iter()
        .map(|(k, v)| format!("{}: {}", k, v))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Unix seconds as `YYYY-MM-DD HH:MM:SS UTC` (the tooltip of every shown time,
/// and the fallback when there is no browser).
pub fn format_utc(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| secs.to_string())
}

/// The ONE formatter for a point in time shown to a person: the browser's
/// time zone and clock style (12 or 24 hour, date order) with the zone named
/// (`12/22/2026, 5:30:00 PM PST`). Outside a browser (unit tests) it is UTC.
pub fn format_local(secs: i64) -> String {
    #[cfg(target_arch = "wasm32")]
    {
        use js_sys::{Date, Object, Reflect};
        use wasm_bindgen::JsValue;
        let opts = Object::new();
        for (k, v) in [
            ("year", "numeric"),
            ("month", "2-digit"),
            ("day", "2-digit"),
            ("hour", "numeric"),
            ("minute", "2-digit"),
            ("second", "2-digit"),
            ("timeZoneName", "short"),
        ] {
            let _ = Reflect::set(&opts, &JsValue::from_str(k), &JsValue::from_str(v));
        }
        let d = Date::new(&JsValue::from_f64(secs as f64 * 1000.0));
        if let Some(s) = d.to_locale_string("default", &opts).as_string() {
            if !s.is_empty() && !s.contains("Invalid") {
                return s;
            }
        }
    }
    format_utc(secs)
}

/// Unix seconds in the browser's zone (see `format_local`).
pub fn format_unix_secs(secs: i64) -> String {
    format_local(secs)
}

/// An RFC 3339 timestamp in the browser's zone; unparseable input is shown
/// as-is rather than hidden.
pub fn format_rfc3339(ts: &str) -> String {
    rfc3339_secs(ts)
        .map(format_local)
        .unwrap_or_else(|| ts.to_string())
}

/// Epoch seconds of an RFC 3339 timestamp.
pub fn rfc3339_secs(ts: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|t| t.timestamp())
}

/// A time on a page: `<time datetime=... title="... UTC">` with the browser's
/// zone as text, so the UTC value is one hover away. `0` or less shows `-`.
#[leptos::component]
pub fn Time(secs: i64) -> impl leptos::IntoView {
    use leptos::*;
    if secs <= 0 {
        return view! { <span>"-"</span> }.into_view();
    }
    let utc = format_utc(secs);
    let iso = chrono::DateTime::from_timestamp(secs, 0)
        .map(|t| t.to_rfc3339())
        .unwrap_or_default();
    view! { <time class="hx-time" datetime=iso title=utc>{format_local(secs)}</time> }.into_view()
}

/// Options for a `<select>`: the node's own list plus the current value, so a
/// value the list lacks is still shown and selectable (never a blank select).
pub fn choices_with_current(mut list: Vec<String>, current: &str) -> Vec<String> {
    if !current.is_empty() && !list.iter().any(|v| v == current) {
        list.push(current.to_string());
        list.sort();
    }
    list
}

/// Split a command line into argv the way a POSIX shell would for quoting:
/// whitespace separates words, single quotes keep everything literal,
/// double quotes allow `\\"` and `\\\\` escapes, and a bare backslash escapes
/// the next character. No expansion of any kind happens.
pub fn split_command(input: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => cur.push(c),
                        None => return Err("Command has an unclosed ' quote".to_string()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(e @ ('"' | '\\')) => cur.push(e),
                            Some(e) => {
                                cur.push('\\');
                                cur.push(e);
                            }
                            None => return Err("Command has an unclosed \" quote".to_string()),
                        },
                        Some(c) => cur.push(c),
                        None => return Err("Command has an unclosed \" quote".to_string()),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(e) = chars.next() {
                    cur.push(e);
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        out.push(cur);
    }
    Ok(out)
}

/// "25 GbE", "2.5 GbE", "100 Mb/s"; "link down / unknown" without a speed.
pub fn nic_speed_label(speed_mbps: Option<u64>) -> String {
    match speed_mbps {
        None => "link down / unknown".to_string(),
        Some(m) if m >= 1000 && m.is_multiple_of(1000) => format!("{} GbE", m / 1000),
        Some(m) if m >= 1000 => format!("{:.1} GbE", m as f64 / 1000.0),
        Some(m) => format!("{} Mb/s", m),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_timestamps_readably() {
        assert_eq!(
            format_rfc3339("2026-10-16T15:00:39+00:00"),
            "2026-10-16 15:00:39 UTC"
        );
        assert_eq!(
            format_rfc3339("2026-10-16T08:00:39-07:00"),
            "2026-10-16 15:00:39 UTC"
        );
        assert_eq!(format_rfc3339("garbage"), "garbage");
        assert_eq!(format_unix_secs(1792162839), "2026-10-16 15:00:39 UTC");
    }

    #[test]
    fn select_choices_always_include_the_current_value() {
        let got = choices_with_current(vec!["Europe/Berlin".into()], "Etc/UTC");
        assert_eq!(got, vec!["Etc/UTC", "Europe/Berlin"]);
        assert_eq!(choices_with_current(vec!["a".into()], "a"), vec!["a"]);
        assert!(choices_with_current(vec![], "").is_empty());
    }
}

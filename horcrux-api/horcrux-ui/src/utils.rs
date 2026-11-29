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

/// `2026-11-19 13:53:00 +01:00`: a time shown in the browser's own zone, always with
/// its UTC offset (never a bare clock time, never UTC that the reader has to convert).
pub fn format_in_zone<Tz: chrono::TimeZone>(d: &chrono::DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    d.format("%Y-%m-%d %H:%M:%S %:z").to_string()
}

/// Render an RFC 3339 timestamp in the browser's local time (`format_in_zone`);
/// unparseable input is shown as-is rather than hidden.
pub fn format_rfc3339(ts: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(ts)
        .map(|t| format_in_zone(&t.with_timezone(&chrono::Local)))
        .unwrap_or_else(|_| ts.to_string())
}

/// Render Unix epoch seconds in the browser's local time (`format_in_zone`).
pub fn format_unix_secs(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|t| format_in_zone(&t.with_timezone(&chrono::Local)))
        .unwrap_or_else(|| secs.to_string())
}

/// Like `format_unix_secs` without the seconds: `2026-11-19 13:53 +01:00`.
pub fn format_unix_minutes(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M %:z")
                .to_string()
        })
        .unwrap_or_else(|| secs.to_string())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_timestamps_readably() {
        let t = chrono::DateTime::from_timestamp(1792162839, 0).unwrap();
        let pdt = chrono::FixedOffset::west_opt(7 * 3600).unwrap();
        assert_eq!(
            format_in_zone(&t.with_timezone(&pdt)),
            "2026-10-16 08:00:39 -07:00"
        );
        assert_eq!(format_in_zone(&t), "2026-10-16 15:00:39 +00:00");
        // the browser's zone (here: the test host's), whatever zone the input carried
        let local = format_in_zone(&t.with_timezone(&chrono::Local));
        assert_eq!(format_rfc3339("2026-10-16T15:00:39+00:00"), local);
        assert_eq!(format_rfc3339("2026-10-16T08:00:39-07:00"), local);
        assert_eq!(format_rfc3339("garbage"), "garbage");
        assert_eq!(format_unix_secs(1792162839), local);
        assert_eq!(format_unix_minutes(1792162839), format!("{}{}", &local[..16], &local[19..]));
    }

    #[test]
    fn select_choices_always_include_the_current_value() {
        let got = choices_with_current(vec!["Europe/Berlin".into()], "Etc/UTC");
        assert_eq!(got, vec!["Etc/UTC", "Europe/Berlin"]);
        assert_eq!(choices_with_current(vec!["a".into()], "a"), vec!["a"]);
        assert!(choices_with_current(vec![], "").is_empty());
    }
}

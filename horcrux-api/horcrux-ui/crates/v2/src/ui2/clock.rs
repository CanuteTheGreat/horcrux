//! Time the way the browser shows it: its own zone and its own 12 or 24 hour clock (`Intl`), never a fixed 24 h string.
//! Times arrive from the API as unix seconds or ISO-8601 with offset and are only formatted here.

use js_sys::{Array, Date, Intl, Object, Reflect};
use wasm_bindgen::JsValue;

fn fmt(opts: &[(&str, &str)], ms: f64) -> String {
    let o = Object::new();
    for (k, v) in opts {
        let _ = Reflect::set(&o, &JsValue::from_str(k), &JsValue::from_str(v));
    }
    let f = Intl::DateTimeFormat::new(&Array::new(), &o);
    f.format()
        .call1(&JsValue::NULL, &Date::new(&JsValue::from_f64(ms)))
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default()
}

/// "2:52 pm" or "14:52": hour and minute in the browser's clock style.
pub fn time(ts_secs: i64) -> String {
    fmt(
        &[("hour", "numeric"), ("minute", "2-digit")],
        ts_secs as f64 * 1000.0,
    )
}

/// "Dec 22, 2:52 pm".
pub fn date_time(ts_secs: i64) -> String {
    fmt(
        &[
            ("month", "short"),
            ("day", "numeric"),
            ("hour", "numeric"),
            ("minute", "2-digit"),
        ],
        ts_secs as f64 * 1000.0,
    )
}

/// "Dec 22".
pub fn day(ts_secs: i64) -> String {
    fmt(
        &[("month", "short"), ("day", "numeric")],
        ts_secs as f64 * 1000.0,
    )
}

/// Today's date for headers: "Tuesday, Dec 22".
pub fn today() -> String {
    fmt(
        &[("weekday", "long"), ("month", "short"), ("day", "numeric")],
        Date::now(),
    )
}

/// Unix seconds now, from the browser clock.
pub fn now() -> i64 {
    (Date::now() / 1000.0) as i64
}

/// Seconds since the epoch of an ISO-8601 string with offset (`2026-12-22T15:04:05Z`); `None` when it does not parse.
pub fn parse_iso(s: &str) -> Option<i64> {
    let ms = Date::parse(s);
    if ms.is_nan() {
        None
    } else {
        Some((ms / 1000.0) as i64)
    }
}

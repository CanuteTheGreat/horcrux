//! Cross-site request protection for cookie sessions and websockets.
//!
//! * `csrf_token(session)` is derived from the signing secret and the session
//!   id; it is handed to the client at login and must come back in the
//!   `X-CSRF-Token` header on every state-changing request that is
//!   authenticated by the session cookie. Bearer tokens and API keys are not
//!   cookie-borne, so they are not affected.
//! * `origin_allowed` rejects a browser request whose `Origin` names another
//!   site. Applied to websocket upgrades by `ws_origin_guard`.
use axum::{
    extract::Request,
    http::{header, HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;

/// The token a cookie session must echo in `X-CSRF-Token`.
pub fn csrf_token(secret: &str, session_id: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(b"horcrux-csrf-v1:");
    mac.update(session_id.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Methods that must not change state and so need no token.
pub fn is_safe_method(m: &Method) -> bool {
    matches!(*m, Method::GET | Method::HEAD | Method::OPTIONS)
}

pub fn csrf_ok(secret: &str, session_id: &str, headers: &HeaderMap) -> bool {
    let Some(got) = headers.get("x-csrf-token").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let want = csrf_token(secret, session_id);
    got.as_bytes().ct_eq(want.as_bytes()).into()
}

fn host_of_origin(origin: &str) -> Option<&str> {
    let rest = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))?;
    let h = rest.split('/').next()?;
    (!h.is_empty()).then_some(h)
}

/// Extra origins (comma separated, e.g. a reverse proxy's public name).
fn extra_origins() -> Vec<String> {
    std::env::var("HORCRUX_ALLOWED_ORIGINS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().trim_end_matches('/').to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// `Origin` absent (not a browser cross-site request) or the same host the
/// request was sent to, or an operator-listed origin. Over HTTP/2 (every browser
/// on TLS) there is no `Host` header: the request's authority (`:authority`,
/// `uri_authority`) names the host then.
pub fn origin_allowed(headers: &HeaderMap, uri_authority: Option<&str>) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let origin_l = origin.trim_end_matches('/').to_ascii_lowercase();
    if extra_origins().contains(&origin_l) {
        return true;
    }
    let Some(oh) = host_of_origin(&origin_l) else {
        return false;
    };
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or(uri_authority)
        .map(str::to_ascii_lowercase);
    host.as_deref() == Some(oh)
}

pub fn forbidden(code: &str, msg: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        axum::Json(serde_json::json!({"error": code, "message": msg})),
    )
        .into_response()
}

fn is_ws_upgrade(headers: &HeaderMap) -> bool {
    headers
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

/// Layer for the whole app: websocket upgrades from another origin are refused.
pub async fn ws_origin_guard(req: Request, next: Next) -> Response {
    if is_ws_upgrade(req.headers())
        && !origin_allowed(req.headers(), req.uri().authority().map(|a| a.as_str()))
    {
        return forbidden("origin_not_allowed", "cross-origin websocket refused");
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        m
    }

    #[test]
    fn token_depends_on_secret_and_session() {
        assert_eq!(csrf_token("s", "a"), csrf_token("s", "a"));
        assert_ne!(csrf_token("s", "a"), csrf_token("s", "b"));
        assert_ne!(csrf_token("s", "a"), csrf_token("t", "a"));
        assert_ne!(csrf_token("s", "a"), "a");
    }

    #[test]
    fn csrf_header_checked() {
        let t = csrf_token("s", "sid");
        assert!(csrf_ok("s", "sid", &h(&[("x-csrf-token", &t)])));
        assert!(!csrf_ok("s", "sid", &h(&[])));
        assert!(!csrf_ok("s", "sid", &h(&[("x-csrf-token", "sid")])));
        assert!(!csrf_ok("s", "other", &h(&[("x-csrf-token", &t)])));
    }

    #[test]
    fn origin_rules() {
        assert!(origin_allowed(&h(&[("host", "a:8006")]), None));
        assert!(origin_allowed(
            &h(&[("host", "a:8006"), ("origin", "https://a:8006")]),
            None
        ));
        assert!(!origin_allowed(
            &h(&[("host", "a:8006"), ("origin", "https://evil.example")]),
            None
        ));
        assert!(!origin_allowed(
            &h(&[("host", "a:8006"), ("origin", "null")]),
            None
        ));
        assert!(!origin_allowed(&h(&[("origin", "https://a")]), None));
        // HTTP/2: no Host header, the authority of the request stands in for it
        assert!(origin_allowed(
            &h(&[("origin", "https://a:8006")]),
            Some("a:8006")
        ));
        assert!(!origin_allowed(
            &h(&[("origin", "https://evil.example")]),
            Some("a:8006")
        ));
        assert!(!origin_allowed(
            &h(&[("origin", "https://a")]),
            Some("a:8006")
        ));
    }

    #[test]
    fn safe_methods() {
        assert!(is_safe_method(&Method::GET));
        assert!(!is_safe_method(&Method::POST));
        assert!(!is_safe_method(&Method::DELETE));
    }
}

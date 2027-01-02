//! One engine, one socket: request helpers on top of `horcrux_common::runtime_socket::request`.
use super::OpError;
use crate::proto::EngineKind;
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

/// An answer above this is refused (a list of images of a big host is a few MiB at most).
const LIMIT: u64 = 16 << 20;

pub struct Api {
    sock: PathBuf,
    pub kind: EngineKind,
}

/// Percent-encode everything but unreserved characters (and `/` when `keep_slash`), for a path segment or a query value.
pub fn enc(s: &str, keep_slash: bool) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~')
            || (keep_slash && b == b'/')
        {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

impl Api {
    pub fn new(sock: PathBuf, kind: EngineKind) -> Api {
        Api { sock, kind }
    }

    /// (status, body) of one request. A transport error is a failure of the operation.
    pub fn raw(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        secs: u64,
    ) -> Result<(u16, Vec<u8>), OpError> {
        let body = body.map(|b| serde_json::to_vec(b).unwrap_or_default());
        horcrux_common::runtime_socket::request(
            &self.sock,
            method,
            path,
            body.as_deref(),
            Duration::from_secs(secs),
            LIMIT,
        )
        .map_err(|e| {
            OpError::failed(format!(
                "{}: {e}{}",
                self.kind.name(),
                super::down_hint(self.kind, &e)
            ))
        })
    }

    /// A request that must answer 2xx; the JSON body (`Null` when empty or not JSON).
    pub fn json(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        secs: u64,
    ) -> Result<Value, OpError> {
        let (code, data) = self.raw(method, path, body, secs)?;
        if !(200..300).contains(&code) {
            return Err(self.error(code, &data));
        }
        Ok(serde_json::from_slice(&data).unwrap_or(Value::Null))
    }

    pub fn error(&self, code: u16, data: &[u8]) -> OpError {
        let v: Value = serde_json::from_slice(data).unwrap_or(Value::Null);
        let msg = v["message"]
            .as_str()
            .or_else(|| v["error"].as_str())
            .map(str::to_string)
            .unwrap_or_else(|| String::from_utf8_lossy(&data[..data.len().min(300)]).into_owned());
        OpError::failed(format!("{}: HTTP {code}: {}", self.kind.name(), msg.trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::enc;
    #[test]
    fn encoding() {
        assert_eq!(enc("a b&c+d", false), "a%20b%26c%2Bd");
        assert_eq!(enc("ns/app:1@sha256:x", true), "ns/app%3A1%40sha256%3Ax");
        assert_eq!(enc("x\r\nHost: y", false), "x%0D%0AHost%3A%20y");
    }
}

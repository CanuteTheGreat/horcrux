//! Finding a Horcrux node on the network: a read-only `GET /api/version`
//! (the node answers it without login) over TLS that accepts any
//! certificate. No credentials are sent, and only an answer that looks like
//! a Horcrux node counts; any other web server, and any failure, is `None`.
use crate::addr::{self, Addr, NODE_PORT};
use crate::net::AsyncStream;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A node that answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// `https://host:port` as the clients store it.
    pub address: String,
    pub version: String,
}

/// The most of a response that is read; `/api/version` is a few dozen bytes.
const MAX_RESPONSE: usize = 8 * 1024;

/// The version out of a raw HTTP response, only when it is a 200 whose JSON
/// body is an object with a `version` that looks like a release number
/// (starts with a digit, digits letters `.` `-` `+` `_` `~` `:` only, at most
/// 64 characters). The node's answer is exactly `{"version": "..."}`; a
/// page or an API that is not that is not a node.
pub fn parse_version_response(raw: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text.split_once("\r\n\r\n")?;
    let status = head.lines().next()?;
    let mut it = status.split_whitespace();
    if !it.next()?.starts_with("HTTP/1.") || it.next()? != "200" {
        return None;
    }
    // chunk-size lines surround a chunked body: the JSON object is what lies
    // between the first '{' and the last '}'
    let json = &body[body.find('{')?..=body.rfind('}')?];
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let obj = v.as_object()?;
    if obj.keys().any(|k| k != "version" && k != "product") {
        return None;
    }
    if let Some(p) = obj.get("product") {
        if !p.as_str()?.eq_ignore_ascii_case("horcrux") {
            return None;
        }
    }
    let ver = obj.get("version")?.as_str()?;
    let ok = ver.len() <= 64
        && ver.starts_with(|c: char| c.is_ascii_digit())
        && ver
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-+_~:".contains(c));
    ok.then(|| ver.to_string())
}

/// One attempt on `host:port`.
async fn ask(host: &str, url_host: &str, port: u16, tls: bool) -> Option<String> {
    let tcp = tokio::net::TcpStream::connect((host, port)).await.ok()?;
    let mut s: Box<dyn AsyncStream> = if tls {
        Box::new(addr::connect_any_cert(host, tcp).await?)
    } else {
        Box::new(tcp)
    };
    let req = format!(
        "GET /api/version HTTP/1.1\r\nHost: {url_host}:{port}\r\nAccept: application/json\r\nConnection: close\r\nUser-Agent: horcrux-console-probe\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.ok()?;
    let mut buf = Vec::new();
    // read to the end of the answer (Connection: close), at most MAX_RESPONSE
    let _ = (&mut s)
        .take(MAX_RESPONSE as u64)
        .read_to_end(&mut buf)
        .await;
    parse_version_response(&buf)
}

/// Is a Horcrux node at `input` (host or host:port, typed as for
/// [`addr::parse`])? Without a port 8006 and then the standard port are
/// tried, both at once. The whole call takes at most `timeout_ms` (clamped
/// to 100..3000 ms).
pub async fn probe(input: &str, timeout_ms: u64) -> Option<Found> {
    let a = addr::parse(input).ok()?;
    let within = Duration::from_millis(timeout_ms.clamp(100, 3000));
    let attempt = async {
        let (own, std) = match a.port {
            Some(p) => (try_port(&a, p).await, None),
            None => {
                let (o, s) =
                    tokio::join!(try_port(&a, NODE_PORT), try_port(&a, a.port_or_default()));
                (o, Some(s))
            }
        };
        own.or_else(|| std.flatten())
    };
    tokio::time::timeout(within, attempt).await.ok().flatten()
}

async fn try_port(a: &Addr, port: u16) -> Option<Found> {
    let version = ask(&a.host, &a.url_host(), port, a.tls).await?;
    let a = Addr {
        port: Some(port),
        ..a.clone()
    };
    Some(Found {
        address: a.node(),
        version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn http(status: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[test]
    fn a_node_answer_is_recognised() {
        let r = http("200 OK", r#"{"version":"0.2.45"}"#);
        assert_eq!(parse_version_response(&r).as_deref(), Some("0.2.45"));
        let r = http("200 OK", r#"{"version":"0.2.45-r1","product":"Horcrux"}"#);
        assert_eq!(parse_version_response(&r).as_deref(), Some("0.2.45-r1"));
        // chunked framing around the same body
        let r = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n14\r\n{\"version\":\"1.0.0\"}\r\n0\r\n\r\n";
        assert_eq!(parse_version_response(r).as_deref(), Some("1.0.0"));
    }

    #[test]
    fn anything_else_is_not_a_node() {
        for r in [
            http("404 Not Found", r#"{"version":"1.0"}"#),
            http("200 OK", "<html>hello</html>"),
            http("200 OK", ""),
            http("200 OK", r#"{"version":1}"#),
            http("200 OK", r#"{"version":"latest"}"#),
            http("200 OK", r#"{"version":""}"#),
            http("200 OK", r#"{"name":"x"}"#),
            http("200 OK", r#"{"version":"1.2.3","other":true}"#),
            http("200 OK", r#"{"version":"1.2.3","product":"nginx"}"#),
            http("200 OK", r#"["version"]"#),
            http("200 OK", &format!(r#"{{"version":"1{}"}}"#, "0".repeat(70))),
            b"SSH-2.0-OpenSSH\r\n".to_vec(),
            Vec::new(),
        ] {
            assert_eq!(
                parse_version_response(&r),
                None,
                "{:?}",
                String::from_utf8_lossy(&r)
            );
        }
    }

    #[tokio::test]
    async fn a_closed_port_is_none_and_fast() {
        let t = std::time::Instant::now();
        assert_eq!(probe("127.0.0.1:1", 1000).await, None);
        assert!(t.elapsed() < Duration::from_secs(4));
        assert_eq!(probe("", 1000).await, None);
        assert_eq!(probe("not a host", 1000).await, None);
    }

    /// A TLS server (throw-away certificate) answering every connection
    /// with `answer`; its port.
    async fn tls_server(answer: Vec<u8>) -> u16 {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};
        let ck = rcgen::generate_simple_self_signed(vec!["probe-test".to_string()]).unwrap();
        let (cert, key) = (ck.cert.der().to_vec(), ck.signing_key.serialize_der());
        let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert)],
            PrivateKeyDer::try_from(key).unwrap(),
        )
        .unwrap();
        let acc = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                if let Ok((s, _)) = l.accept().await {
                    let (acc, answer) = (acc.clone(), answer.clone());
                    tokio::spawn(async move {
                        if let Ok(mut t) = acc.accept(s).await {
                            let mut req = [0u8; 1024];
                            let n = t.read(&mut req).await.unwrap_or(0);
                            assert!(req[..n].starts_with(b"GET /api/version HTTP/1.1"));
                            let _ = t.write_all(&answer).await;
                            let _ = t.shutdown().await;
                        }
                    });
                }
            }
        });
        port
    }

    #[tokio::test]
    async fn finds_a_node_behind_an_untrusted_certificate() {
        let p = tls_server(http("200 OK", r#"{"version":"0.2.45"}"#)).await;
        let f = probe(&format!("127.0.0.1:{p}"), 3000).await.unwrap();
        assert_eq!(f.version, "0.2.45");
        assert_eq!(f.address, format!("https://127.0.0.1:{p}"));
    }

    #[tokio::test]
    async fn another_web_server_is_not_a_node() {
        let p = tls_server(http("200 OK", "<html>router login</html>")).await;
        assert_eq!(probe(&format!("127.0.0.1:{p}"), 3000).await, None);
    }
}

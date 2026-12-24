//! The node address as people type it ("10.0.0.5", "node.lan:8006",
//! "[fd00::1]", "HTTPS://Node/ ") made into the one form every client
//! stores, pins certificates under and connects to: `https://host[:port]`.
//!
//! * no scheme means https; plain http only when the user typed `http://`
//!   (never a silent downgrade);
//! * an explicit port is kept as typed; without one, [`resolve`] tries the
//!   node's own port 8006 first and then the standard one (443 / 80);
//! * IPv6 literals are bracketed and written in their short form;
//! * the host is lower-case, a path, query, fragment and trailing slash
//!   are dropped.
//!
//! Errors are sentences for the person at the keyboard.
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

/// The port a Horcrux node listens on.
pub const NODE_PORT: u16 = 8006;

/// A cleaned-up address. `host` is lower-case, without brackets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addr {
    pub tls: bool,
    pub host: String,
    pub port: Option<u16>,
}

impl Addr {
    /// `host` as it goes into a URL (IPv6 in brackets).
    pub fn url_host(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        }
    }

    /// The stored form: `https://host[:port]`.
    pub fn node(&self) -> String {
        let scheme = if self.tls { "https" } else { "http" };
        match self.port {
            Some(p) => format!("{scheme}://{}:{p}", self.url_host()),
            None => format!("{scheme}://{}", self.url_host()),
        }
    }

    /// The port to connect to (the scheme's standard one when none was given).
    pub fn port_or_default(&self) -> u16 {
        self.port.unwrap_or(if self.tls { 443 } else { 80 })
    }
}

const SAY: &str = "Enter the node's address, for example 192.168.1.20 or node.example.com:8006";

/// Clean up what was typed. Does not touch the network: an address without
/// a port stays without one (see [`resolve`]).
pub fn parse(input: &str) -> Result<Addr, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err(SAY.into());
    }
    let (tls, rest) = match input.split_once("://") {
        Some((scheme, rest)) => match scheme.to_ascii_lowercase().as_str() {
            "https" => (true, rest),
            "http" => (false, rest),
            _ => return Err("Only https:// or http:// addresses can be used here".into()),
        },
        None => (true, input),
    };
    // a path, query or fragment after the address is not part of it
    let rest = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .trim();
    if rest.is_empty() {
        return Err(SAY.into());
    }
    if rest.contains('@') {
        return Err("Enter only the node's address, without a user name or password".into());
    }
    if rest.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("The address has a space or an odd character in it".into());
    }

    let (host, port) = if let Some(r) = rest.strip_prefix('[') {
        let (h, after) = r
            .split_once(']')
            .ok_or("The address has a '[' without a closing ']'")?;
        let port = match after {
            "" => None,
            a => Some(
                a.strip_prefix(':')
                    .ok_or("Nothing may follow the ']' but a port")?,
            ),
        };
        (host_v6(h)?, port)
    } else if rest.matches(':').count() > 1 {
        // a bare IPv6 address: any ':' belongs to it, so it carries no port
        (host_v6(rest)?, None)
    } else {
        match rest.split_once(':') {
            Some((h, p)) => (host_name(h)?, Some(p)),
            None => (host_name(rest)?, None),
        }
    };
    let port = port.map(port_of).transpose()?;
    Ok(Addr { tls, host, port })
}

fn host_v6(h: &str) -> Result<String, String> {
    h.parse::<Ipv6Addr>()
        .map(|a| a.to_string())
        .map_err(|_| format!("\"{h}\" is not a valid IPv6 address"))
}

fn host_name(h: &str) -> Result<String, String> {
    let h = h.trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return Err(SAY.into());
    }
    if h.parse::<std::net::Ipv4Addr>().is_ok() {
        return Ok(h);
    }
    // all digits and dots but not four numbers: a mistyped IPv4 address
    if h.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return Err(format!("\"{h}\" is not a valid IPv4 address"));
    }
    let ok = h.len() <= 253
        && h.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        });
    if ok {
        Ok(h)
    } else {
        Err(format!("\"{h}\" is not a valid host name"))
    }
}

fn port_of(p: &str) -> Result<u16, String> {
    match p.parse::<u16>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(format!(
            "\"{p}\" is not a port: use a number from 1 to 65535"
        )),
    }
}

/// The stored form of what was typed, without probing: `https://host[:port]`.
pub fn normalize(input: &str) -> Result<String, String> {
    parse(input).map(|a| a.node())
}

/// Accepts any certificate: the probe only asks whether something speaks
/// TLS on the port. A wrong or unknown certificate still counts as an
/// answer, so the trust prompt can show it later.
#[derive(Debug)]
pub(crate) struct AnyCert(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AnyCert {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &rustls::pki_types::CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &rustls::pki_types::CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// A TLS handshake over `tcp` that accepts any certificate.
pub(crate) async fn connect_any_cert(
    host: &str,
    tcp: tokio::net::TcpStream,
) -> Option<tokio_rustls::client::TlsStream<tokio::net::TcpStream>> {
    let p = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(p.clone())
        .with_safe_default_protocol_versions()
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCert(p)))
        .with_no_client_auth();
    let name = match host.parse::<IpAddr>() {
        Ok(ip) => rustls::pki_types::ServerName::IpAddress(ip.into()),
        Err(_) => rustls::pki_types::ServerName::try_from(host.to_string()).ok()?,
    };
    tokio_rustls::TlsConnector::from(Arc::new(cfg))
        .connect(name, tcp)
        .await
        .ok()
}

/// Does something answer on `host:port`: a TCP connection, and for https a
/// completed TLS handshake (any certificate).
async fn answers(host: &str, port: u16, tls: bool, within: Duration) -> bool {
    let attempt = async {
        let tcp = tokio::net::TcpStream::connect((host, port)).await.ok()?;
        if !tls {
            return Some(());
        }
        connect_any_cert(host, tcp).await.map(|_| ())
    };
    matches!(tokio::time::timeout(within, attempt).await, Ok(Some(())))
}

/// The address to use: what was typed, with the port found when none was
/// typed. Port 8006 (the node's own) is tried first, then 443 (80 for a
/// typed `http://`); both are tried at once so the wait is one timeout
/// (`connect_timeout_ms`, at most 5 s), and 8006 wins when both answer.
/// An explicit port is used as typed, without any probe.
pub async fn resolve(input: &str, connect_timeout_ms: u64) -> Result<String, String> {
    let mut a = parse(input)?;
    if a.port.is_some() {
        return Ok(a.node());
    }
    let within = Duration::from_millis(connect_timeout_ms.clamp(1000, 5000));
    let std_port = a.port_or_default();
    let (own, std) = tokio::join!(
        answers(&a.host, NODE_PORT, a.tls, within),
        answers(&a.host, std_port, a.tls, within)
    );
    a.port = if own {
        Some(NODE_PORT)
    } else if std {
        Some(std_port)
    } else {
        return Err(format!(
            "Nothing answered at {} on port {NODE_PORT} or {std_port}. Check the address, that the node is on, and that this device can reach it",
            a.url_host()
        ));
    };
    Ok(a.node())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> String {
        normalize(s).unwrap_or_else(|e| panic!("{s:?}: {e}"))
    }

    #[test]
    fn ipv4_with_and_without_port() {
        assert_eq!(n("192.0.2.230"), "https://192.0.2.230");
        assert_eq!(n("192.0.2.230:8006"), "https://192.0.2.230:8006");
        assert_eq!(n(" 192.0.2.230:9443/ "), "https://192.0.2.230:9443");
    }

    #[test]
    fn ipv6_is_bracketed() {
        assert_eq!(n("fd00::1"), "https://[fd00::1]");
        assert_eq!(n("[fd00::1]"), "https://[fd00::1]");
        assert_eq!(n("[fd00::1]:8006"), "https://[fd00::1]:8006");
        assert_eq!(n("[FD00:0:0:0:0:0:0:1]:443"), "https://[fd00::1]:443");
        assert_eq!(n("https://[fd00::1]/ui"), "https://[fd00::1]");
        assert_eq!(parse("fd00::1").unwrap().host, "fd00::1");
    }

    #[test]
    fn names_with_and_without_port() {
        assert_eq!(n("node"), "https://node");
        assert_eq!(n("host:8006"), "https://host:8006");
        assert_eq!(n("Node.Example.COM"), "https://node.example.com");
        assert_eq!(n("node.example.com.:8006"), "https://node.example.com:8006");
        assert_eq!(n("host:8006/path?x=1#f"), "https://host:8006");
    }

    #[test]
    fn scheme_is_https_unless_http_was_typed() {
        assert_eq!(n("https://host:8006"), "https://host:8006");
        assert_eq!(n("HTTPS://host"), "https://host");
        assert_eq!(n("http://host:8006"), "http://host:8006");
        assert_eq!(n("http://host"), "http://host");
        assert!(parse("host").unwrap().tls);
        assert!(!parse("http://host").unwrap().tls);
        assert_eq!(parse("http://host").unwrap().port_or_default(), 80);
        assert_eq!(parse("host").unwrap().port_or_default(), 443);
    }

    #[test]
    fn normalizing_twice_changes_nothing() {
        for s in ["10.0.0.1", "[fd00::1]:8006", "http://h:1", "Host:8006/"] {
            let once = n(s);
            assert_eq!(n(&once), once);
        }
    }

    #[test]
    fn garbage_gets_plain_words() {
        for bad in [
            "",
            "   ",
            "https://",
            "/",
            "ftp://host",
            "host:",
            "host:0",
            "host:99999",
            "host:abc",
            "[fd00::1",
            "[fd00::1]x",
            "[nope]:8006",
            "1.2.3",
            "999.1.1.1",
            "a b",
            "user@host",
            "host..name",
            "-host",
            "ho!st",
            "::::",
        ] {
            let e = parse(bad).expect_err(bad);
            for jargon in [
                "URL",
                "parse",
                "Parse",
                "scheme",
                "RelativeUrl",
                "InvalidIp",
            ] {
                assert!(!e.contains(jargon), "{bad:?}: {e}");
            }
            assert!(e.len() > 10, "{bad:?}: {e}");
        }
    }

    async fn listen() -> (tokio::net::TcpListener, u16) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p = l.local_addr().unwrap().port();
        (l, p)
    }

    #[tokio::test]
    async fn an_explicit_port_is_not_probed() {
        // nothing listens on port 1: the answer is still the typed address
        assert_eq!(
            resolve("127.0.0.1:1", 1000).await.unwrap(),
            "https://127.0.0.1:1"
        );
    }

    #[tokio::test]
    async fn nothing_answering_is_said_in_words() {
        // 8006 and 443 are free on a build host that is not a node
        if tokio::net::TcpStream::connect(("127.0.0.1", NODE_PORT))
            .await
            .is_ok()
            || tokio::net::TcpStream::connect(("127.0.0.1", 443))
                .await
                .is_ok()
        {
            return;
        }
        let e = resolve("127.0.0.1", 1000).await.unwrap_err();
        assert!(e.starts_with("Nothing answered at 127.0.0.1"), "{e}");
    }

    #[tokio::test]
    async fn plain_http_probe_finds_a_listener() {
        // http:// typed: a bare TCP answer is enough, and the scheme stays http
        let (l, p) = listen().await;
        let _keep = l;
        let a = Addr {
            tls: false,
            host: "127.0.0.1".into(),
            port: None,
        };
        assert!(answers(&a.host, p, false, Duration::from_secs(2)).await);
        assert!(!answers(&a.host, 1, false, Duration::from_secs(2)).await);
    }

    #[tokio::test]
    async fn a_certificate_error_still_counts_as_an_answer() {
        // a TLS server with a throw-away certificate nobody trusts
        let port = tls_server().await;
        assert!(answers("127.0.0.1", port, true, Duration::from_secs(3)).await);
        // a port that accepts TCP but does not speak TLS does not
        let (l, p) = listen().await;
        tokio::spawn(async move {
            loop {
                if let Ok((mut s, _)) = l.accept().await {
                    use tokio::io::AsyncWriteExt;
                    let _ = s.write_all(b"HTTP/1.1 400 no\r\n\r\n").await;
                }
            }
        });
        assert!(!answers("127.0.0.1", p, true, Duration::from_secs(2)).await);
    }

    /// Start a TLS server (self-signed certificate, nobody trusts it) and
    /// return its port.
    async fn tls_server() -> u16 {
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
        let (l, p) = listen().await;
        tokio::spawn(async move {
            loop {
                if let Ok((s, _)) = l.accept().await {
                    let acc = acc.clone();
                    tokio::spawn(async move {
                        let _ = acc.accept(s).await;
                    });
                }
            }
        });
        p
    }
}

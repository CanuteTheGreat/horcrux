//! Talking to the node: TLS (the node's CA or a pinned certificate),
//! login, the console status and ticket API, and the API WebSocket that
//! carries the offer/answer (the web client's protocol).
use crate::Options;
use futures::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde_json::{json, Value};
use sha2::Digest;
use std::sync::{Arc, Mutex};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Accepts exactly one certificate (by SHA-256 of its DER), and records
/// what it saw so a refusal can name the fingerprint.
#[derive(Debug)]
struct Pinned {
    want: Option<Vec<u8>>,
    seen: Arc<Mutex<Option<String>>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fp = sha2::Sha256::digest(end_entity.as_ref()).to_vec();
        if let Ok(mut s) = self.seen.lock() {
            *s = Some(hex::encode(&fp));
        }
        match &self.want {
            Some(w) if *w == fp => Ok(ServerCertVerified::assertion()),
            _ => Err(rustls::Error::General(
                "certificate fingerprint does not match".into(),
            )),
        }
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub struct Tls {
    pub config: Arc<rustls::ClientConfig>,
    seen: Arc<Mutex<Option<String>>>,
}

impl Tls {
    /// The fingerprint the node presented (after a failed handshake).
    pub fn seen(&self) -> Option<String> {
        self.seen.lock().ok().and_then(|s| s.clone())
    }
}

pub fn tls(s: &Options) -> Result<Tls, String> {
    let p = provider();
    let builder = rustls::ClientConfig::builder_with_provider(p.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    let seen = Arc::new(Mutex::new(None));
    let config = if !s.ca_file.is_empty() || !s.ca_pem.is_empty() {
        let (pem, what) = if s.ca_pem.is_empty() {
            (
                std::fs::read(&s.ca_file).map_err(|e| format!("{}: {e}", s.ca_file))?,
                s.ca_file.as_str(),
            )
        } else {
            (s.ca_pem.clone(), "node CA")
        };
        let mut roots = rustls::RootCertStore::empty();
        for c in rustls_pemfile::certs(&mut pem.as_slice()) {
            roots
                .add(c.map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        }
        if roots.is_empty() {
            return Err(format!("{what}: no certificate"));
        }
        builder.with_root_certificates(roots).with_no_client_auth()
    } else {
        let want = (!s.cert_sha256.is_empty())
            .then(|| hex::decode(s.cert_sha256.replace(':', "").to_ascii_lowercase()))
            .transpose()
            .map_err(|e| e.to_string())?;
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned {
                want,
                seen: seen.clone(),
                provider: p,
            }))
            .with_no_client_auth()
    };
    Ok(Tls {
        config: Arc::new(config),
        seen,
    })
}

/// Posts to the resume endpoints: the resume grant is the credential, no
/// token is sent (the node that issued it may be gone).
/// The longest one API call (login, VM list, ticket, ...) may take.
pub const HTTP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone)]
pub struct Resumer {
    pub base: String,
    pub http: reqwest::Client,
}

impl Resumer {
    /// POST `/api/console/resume/<what>`; errors carry the HTTP status
    /// (0 = no answer).
    pub async fn post(&self, what: &str, body: Value) -> Result<Value, (u16, String)> {
        let r = self
            .http
            .post(format!("{}/api/console/resume/{what}", self.base))
            .timeout(std::time::Duration::from_secs(25))
            .json(&body)
            .send()
            .await
            .map_err(|e| (0, e.to_string()))?;
        let st = r.status();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if !st.is_success() {
            let msg = v["message"]
                .as_str()
                .or_else(|| v["error"].as_str())
                .map(str::to_string)
                .unwrap_or_else(|| st.to_string());
            return Err((st.as_u16(), msg));
        }
        Ok(v)
    }
}

pub struct Api {
    pub base: String,
    pub http: reqwest::Client,
    pub token: String,
    tls: Arc<rustls::ClientConfig>,
}

pub(crate) fn host_port(base: &str) -> Result<(String, u16, bool), String> {
    let a = crate::addr::parse(base)?;
    Ok((a.url_host(), a.port_or_default(), a.tls))
}

impl Api {
    /// Use an API token (or a ticket from an earlier login) instead of a
    /// password; the first call shows whether the node accepts it.
    pub fn with_token(s: &Options, t: &Tls, token: &str) -> Result<Api, String> {
        let http = reqwest::Client::builder()
            .use_preconfigured_tls((*t.config).clone())
            .user_agent(concat!("horcrux-console/", env!("CARGO_PKG_VERSION")))
            // a node on a starved disk can answer slowly, never "not at all": every
            // HTTP call ends with an error the app can show and retry
            .connect_timeout(std::time::Duration::from_millis(
                s.connect_timeout_ms.max(1000),
            ))
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Api {
            base: crate::addr::normalize(&s.node)?,
            http,
            token: token.to_string(),
            tls: t.config.clone(),
        })
    }

    pub async fn login(s: &Options, t: &Tls, password: &str) -> Result<Api, String> {
        let http = reqwest::Client::builder()
            .use_preconfigured_tls((*t.config).clone())
            .user_agent(concat!("horcrux-console/", env!("CARGO_PKG_VERSION")))
            // a node on a starved disk can answer slowly, never "not at all": every
            // HTTP call ends with an error the app can show and retry
            .connect_timeout(std::time::Duration::from_millis(
                s.connect_timeout_ms.max(1000),
            ))
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(|e| e.to_string())?;
        // the address as typed (no scheme, no port ...) made into the node's
        // https://host:port, finding the port when none was typed
        let base = crate::addr::resolve(&s.node, s.connect_timeout_ms).await?;
        let r = http
            .post(format!("{base}/api/auth/login"))
            .json(&json!({"username": s.user, "password": password}))
            .send()
            .await
            .map_err(|e| match t.seen() {
                Some(fp) if s.ca_file.is_empty() && s.ca_pem.is_empty() => format!(
                    "the node's certificate is not trusted (SHA-256 {fp}); check it on the node and set cert_sha256, or set ca_file ({e})"
                ),
                _ => format!("login: {e}"),
            })?;
        let status = r.status();
        let v: Value = r.json().await.map_err(|e| format!("login: {e}"))?;
        if !status.is_success() {
            return Err(format!("login refused: {status} {v}"));
        }
        let token = v
            .get("ticket")
            .or_else(|| v.get("token"))
            .and_then(Value::as_str)
            .ok_or("login answer has no ticket")?
            .to_string();
        Ok(Api {
            base,
            http,
            token,
            tls: t.config.clone(),
        })
    }

    pub async fn get(&self, path: &str) -> Result<Value, String> {
        let r = self
            .http
            .get(format!("{}/api{path}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let st = r.status();
        let v: Value = r.json().await.map_err(|e| e.to_string())?;
        if !st.is_success() {
            return Err(format!("GET {path}: {st} {v}"));
        }
        Ok(v)
    }

    /// `GET /api<path>` with the HTTP status kept: `(status, body)` for any answer, an error only when none came.
    pub async fn get_status(&self, path: &str) -> Result<(u16, Value), String> {
        let r = self
            .http
            .get(format!("{}/api{path}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let st = r.status().as_u16();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        Ok((st, v))
    }

    /// `POST /api<path>` with the HTTP status kept (see [`Api::get_status`]).
    pub async fn post_status(&self, path: &str, body: Value) -> Result<(u16, Value), String> {
        let r = self
            .http
            .post(format!("{}/api{path}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let st = r.status().as_u16();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        Ok((st, v))
    }

    pub async fn post(&self, path: &str, body: Value) -> Result<Value, String> {
        let r = self
            .http
            .post(format!("{}/api{path}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let st = r.status();
        let v: Value = r.json().await.map_err(|e| e.to_string())?;
        if !st.is_success() {
            return Err(format!("POST {path}: {st} {v}"));
        }
        Ok(v)
    }

    /// `DELETE /api<path>` (answers without a body).
    pub async fn delete(&self, path: &str) -> Result<(), String> {
        let r = self
            .http
            .delete(format!("{}/api{path}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let st = r.status();
        if !st.is_success() {
            let body = r.text().await.unwrap_or_default();
            return Err(format!("DELETE {path}: {st} {body}"));
        }
        Ok(())
    }

    /// The node's address and HTTP client for the sign-in-free resume
    /// calls (`/api/console/resume/*`, cluster console C4).
    pub fn resumer(&self) -> Resumer {
        Resumer {
            base: self.base.clone(),
            http: self.http.clone(),
        }
    }

    /// The API WebSocket (console signalling), authenticated like the API.
    pub async fn signalling(&self) -> Result<Signalling, String> {
        let (host, port, tls) = host_port(&self.base)?;
        let scheme = if tls { "wss" } else { "ws" };
        let url = format!("{scheme}://{host}:{port}/api/ws");
        let req = http::Request::builder()
            .uri(&url)
            .header("Host", format!("{host}:{port}"))
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header(
                "Sec-WebSocket-Key",
                tokio_tungstenite::tungstenite::handshake::client::generate_key(),
            )
            .body(())
            .map_err(|e| e.to_string())?;
        let tcp = TcpStream::connect((host.as_str(), port))
            .await
            .map_err(|e| format!("{url}: {e}"))?;
        let _ = tcp.set_nodelay(true);
        let stream: Box<dyn AsyncStream> = if tls {
            let name = ServerName::try_from(host.clone()).map_err(|e| e.to_string())?;
            let s = tokio_rustls::TlsConnector::from(self.tls.clone())
                .connect(name, tcp)
                .await
                .map_err(|e| format!("{url}: {e}"))?;
            Box::new(s)
        } else {
            Box::new(tcp)
        };
        let (mut ws, _) = tokio_tungstenite::client_async(req, stream)
            .await
            .map_err(|e| format!("{url}: {e}"))?;
        ws.send(Message::Text(json!({"type": "console.hello"}).to_string()))
            .await
            .map_err(|e| e.to_string())?;
        loop {
            let m = ws
                .next()
                .await
                .ok_or("signalling closed")?
                .map_err(|e| e.to_string())?;
            if let Message::Text(t) = m {
                let v: Value = serde_json::from_str(&t).unwrap_or(Value::Null);
                if v["type"] == "ConsoleHello" {
                    let conn_id = v["data"]["conn_id"]
                        .as_str()
                        .ok_or("hello without conn_id")?
                        .to_string();
                    return Ok(Signalling { ws, conn_id });
                }
            }
        }
    }
}

/// The console profile that fits a VM, from its `/vms` JSON: a passed-through
/// PCI device (a GPU) means `gaming`, no video card means `console` (a
/// headless or pass-through-display VM), anything else `desktop`.
pub fn suggest_profile(vm: &Value) -> &'static str {
    let passthrough = vm["hardware"]["hostpci"]
        .as_array()
        .is_some_and(|a| !a.is_empty());
    if passthrough {
        "gaming"
    } else if vm["display"]["video"]
        .as_str()
        .is_some_and(|v| v.eq_ignore_ascii_case("none"))
    {
        "console"
    } else {
        "desktop"
    }
}

impl Api {
    /// The node's VMs the Horcrux Console can show now (running QEMU VMs
    /// whose console status says available), sorted by name, and how many
    /// other VMs the node has.
    pub async fn console_vms(&self) -> Result<(Vec<crate::VmEntry>, usize), String> {
        let all = self.get("/vms").await?;
        let all = all.as_array().cloned().unwrap_or_default();
        let candidates: Vec<&Value> = all
            .iter()
            .filter(|v| v["hypervisor"] == "qemu" && v["status"] == "running")
            .take(256)
            .collect();
        let checks = futures::future::join_all(candidates.iter().map(|v| async move {
            let id = v["id"].as_str().unwrap_or_default().to_string();
            let ok = !id.is_empty()
                && self
                    .get(&format!("/console/{id}/hxc/status"))
                    .await
                    .map(|st| st["available"] == true)
                    .unwrap_or(false);
            ok.then(|| crate::VmEntry {
                name: v["name"].as_str().unwrap_or(&id).to_string(),
                suggested: suggest_profile(v).to_string(),
                id,
            })
        }))
        .await;
        let mut vms: Vec<crate::VmEntry> = checks.into_iter().flatten().collect();
        vms.sort_by_key(|v| v.name.to_lowercase());
        let hidden = all.len() - vms.len();
        Ok((vms, hidden))
    }
}

pub trait AsyncStream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> AsyncStream for T {}

pub struct Signalling {
    pub ws: tokio_tungstenite::WebSocketStream<Box<dyn AsyncStream>>,
    pub conn_id: String,
}

impl Signalling {
    /// Send the offer with the ticket; the node's answer (session id, SDP).
    pub async fn offer(&mut self, ticket: &str, sdp: &str) -> Result<(String, String), String> {
        let d = self.offer_data(ticket, sdp).await?;
        Ok((
            d["session"].as_str().unwrap_or_default().to_string(),
            d["sdp"].as_str().ok_or("answer without SDP")?.to_string(),
        ))
    }

    /// The whole `ConsoleAnswer` data: session, sdp, resume grant, node.
    pub async fn offer_data(&mut self, ticket: &str, sdp: &str) -> Result<Value, String> {
        self.ws
            .send(Message::Text(
                json!({"type": "console.offer", "ticket": ticket, "sdp": sdp}).to_string(),
            ))
            .await
            .map_err(|e| e.to_string())?;
        loop {
            let m = self
                .ws
                .next()
                .await
                .ok_or("signalling closed")?
                .map_err(|e| e.to_string())?;
            if let Message::Text(t) = m {
                let v: Value = serde_json::from_str(&t).unwrap_or(Value::Null);
                match v["type"].as_str() {
                    Some("ConsoleAnswer") => return Ok(v["data"].clone()),
                    Some("ConsoleError") => {
                        return Err(v["data"]["message"]
                            .as_str()
                            .unwrap_or("refused")
                            .to_string())
                    }
                    _ => {}
                }
            }
        }
    }
}

/// One way to reach the node's relay, from a ticket's ICE servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnServer {
    pub transport: horcrux_turn::client::Transport,
    /// `host:port` (IPv6 in brackets).
    pub host_port: String,
    /// The host alone (TLS server name).
    pub host: String,
    pub username: String,
    pub credential: String,
}

/// Every relay URL of a ticket's ICE servers: `turn:` over UDP (the
/// default) or TCP, `turns:` over TLS. Unknown schemes and transports are
/// skipped.
pub fn turn_servers(ice_servers: &Value) -> Vec<TurnServer> {
    use horcrux_turn::client::Transport;
    let mut v = Vec::new();
    for s in ice_servers.as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let (Some(user), Some(cred)) = (s["username"].as_str(), s["credential"].as_str()) else {
            continue;
        };
        let urls: Vec<&str> = match &s["urls"] {
            Value::String(u) => vec![u.as_str()],
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        for u in urls {
            let (tls, rest) = if let Some(r) = u.strip_prefix("turns:") {
                (true, r)
            } else if let Some(r) = u.strip_prefix("turn:") {
                (false, r)
            } else {
                continue;
            };
            let (hp, q) = rest.split_once('?').unwrap_or((rest, ""));
            let tcp = q.contains("transport=tcp");
            if !q.is_empty() && !tcp && !q.contains("transport=udp") {
                continue;
            }
            let transport = match (tls, tcp) {
                (true, _) => Transport::Tls,
                (false, true) => Transport::Tcp,
                (false, false) => Transport::Udp,
            };
            if tls && q.contains("transport=udp") {
                continue;
            }
            let default_port = if tls { 5349 } else { 3478 };
            let (host, host_port) = if let Some(r) = hp.strip_prefix('[') {
                let Some((h, after)) = r.split_once(']') else {
                    continue;
                };
                let port = after.strip_prefix(':').unwrap_or("");
                let port = if port.is_empty() {
                    default_port.to_string()
                } else {
                    port.to_string()
                };
                (h.to_string(), format!("[{h}]:{port}"))
            } else {
                match hp.rsplit_once(':') {
                    Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
                        (h.to_string(), hp.to_string())
                    }
                    _ => (hp.to_string(), format!("{hp}:{default_port}")),
                }
            };
            if host.is_empty() {
                continue;
            }
            v.push(TurnServer {
                transport,
                host_port,
                host,
                username: user.to_string(),
                credential: cred.to_string(),
            });
        }
    }
    v
}

/// Host candidates (`ip:port`) in an SDP.
pub fn candidates(sdp: &str) -> Vec<std::net::SocketAddr> {
    sdp.lines()
        .filter_map(|l| l.trim().strip_prefix("a=candidate:"))
        .filter_map(|c| {
            let f: Vec<&str> = c.split_whitespace().collect();
            (f.len() >= 6 && f[2].eq_ignore_ascii_case("udp"))
                .then(|| format!("{}:{}", f[4], f[5]).parse().ok())?
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_suggestion_follows_the_hardware() {
        use serde_json::json;
        // a passed-through device wins, even without a video card
        let gpu = json!({"hardware": {"hostpci": [{"host": "0000:01:00.0"}]}});
        assert_eq!(suggest_profile(&gpu), "gaming");
        let both = json!({"hardware": {"hostpci": [{}]}, "display": {"video": "none"}});
        assert_eq!(suggest_profile(&both), "gaming");
        // no video card
        assert_eq!(
            suggest_profile(&json!({"display": {"video": "none"}})),
            "console"
        );
        assert_eq!(
            suggest_profile(&json!({"display": {"video": "None"}})),
            "console"
        );
        // ordinary VMs
        assert_eq!(
            suggest_profile(&json!({"display": {"video": "std"}})),
            "desktop"
        );
        assert_eq!(
            suggest_profile(&json!({"hardware": {"hostpci": []}})),
            "desktop"
        );
        // missing or odd fields
        assert_eq!(suggest_profile(&json!({})), "desktop");
        assert_eq!(suggest_profile(&json!(null)), "desktop");
        assert_eq!(
            suggest_profile(&json!({"hardware": {"hostpci": "x"}, "display": 3})),
            "desktop"
        );
    }

    /// What users type, and what the client must make of it (host, port, tls).
    #[test]
    fn typed_addresses_reach_a_host_and_port() {
        type Want = Option<(&'static str, u16, bool)>;
        let cases: &[(&str, Want)] = &[
            ("192.0.2.230:8006", Some(("192.0.2.230", 8006, true))),
            ("host:8006", Some(("host", 8006, true))),
            ("https://host:8006", Some(("host", 8006, true))),
            ("http://host:8006", Some(("host", 8006, false))),
            ("[fd00::1]:8006", Some(("[fd00::1]", 8006, true))),
            ("HOST.Example:8006/", Some(("host.example", 8006, true))),
            ("  host:8006/x/y  ", Some(("host", 8006, true))),
            ("fd00::1", Some(("[fd00::1]", 443, true))), // no port: 443 until the probe says
        ];
        let mut bad = Vec::new();
        for (input, want) in cases {
            let got = host_port(input).ok();
            let got = got.as_ref().map(|(h, p, t)| (h.as_str(), *p, *t));
            eprintln!("host_port({input:?}) = {:?}", host_port(input));
            if got != *want {
                bad.push(*input);
            }
        }
        assert!(bad.is_empty(), "wrong for {bad:?}");
    }

    #[test]
    fn parses_ticket_relay_and_answer_candidates() {
        use horcrux_turn::client::Transport;
        let v = json!([{"urls": ["turn:10.0.0.1:3478?transport=tcp", "turn:10.0.0.1:3478?transport=udp",
                                 "turns:node.example:443?transport=tcp", "turns:[2001:db8::1]", "stun:10.0.0.1",
                                 "turn:10.0.0.1:3478?transport=sctp"],
                        "username": "u", "credential": "p"}]);
        let got: Vec<(Transport, String, String)> = turn_servers(&v)
            .into_iter()
            .map(|t| (t.transport, t.host_port, t.host))
            .collect();
        assert_eq!(
            got,
            vec![
                (Transport::Tcp, "10.0.0.1:3478".into(), "10.0.0.1".into()),
                (Transport::Udp, "10.0.0.1:3478".into(), "10.0.0.1".into()),
                (
                    Transport::Tls,
                    "node.example:443".into(),
                    "node.example".into()
                ),
                (
                    Transport::Tls,
                    "[2001:db8::1]:5349".into(),
                    "2001:db8::1".into()
                ),
            ]
        );
        assert_eq!(turn_servers(&v)[0].username, "u");
        assert!(turn_servers(&json!([])).is_empty());
        assert!(turn_servers(&json!([{"urls": "turn:h:1"}])).is_empty());
        let sdp = "v=0\r\na=candidate:1 1 udp 2130706431 10.77.0.1 61200 typ host\r\na=candidate:2 1 tcp 1 10.77.0.1 9 typ host\r\n";
        assert_eq!(candidates(sdp), vec!["10.77.0.1:61200".parse().unwrap()]);
        assert_eq!(
            host_port("https://n.example:8006/").unwrap(),
            ("n.example".into(), 8006, true)
        );
    }

    #[test]
    fn tls_needs_a_trust_anchor_or_reports_the_fingerprint() {
        let s = Options {
            node: "https://x".into(),
            vm: "v".into(),
            ..Default::default()
        };
        let t = tls(&s).unwrap();
        assert!(t.seen().is_none());
        let bad = Options {
            ca_file: "/nonexistent.pem".into(),
            ..s
        };
        assert!(tls(&bad).is_err());
    }
}

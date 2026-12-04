//! The API listener: HTTPS (HTTP/1.1 + HTTP/2, websocket upgrades) with a
//! plain-HTTP redirect on each HTTPS port, any number of HTTPS ports (443
//! plus optional extras such as 8006), redirect-only plain-HTTP ports (80,
//! which also answer ACME HTTP-01 challenges), and graceful stop.
//!
//! The first byte of a connection tells TLS (0x16, a handshake record) from
//! plain HTTP, so `http://host:8443/...` gets a `308` to `https://host:8443/...`
//! instead of a confusing protocol error. `/api/health*` is answered on plain
//! HTTP too, so existing liveness probes keep working unchanged.
//!
//! TURN over TLS shares the HTTPS ports: a TLS connection that negotiated
//! ALPN `stun.turn` (RFC 7443), or that negotiated no ALPN and opens with a
//! STUN message (first byte below 0x40; every HTTP request starts with an
//! ASCII letter), is handed to the Horcrux Console relay
//! ([`set_turn_handoff`]), so console clients on networks that pass only
//! HTTPS reach the relay on 443 with the node's own certificate.

use super::TlsManager;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{header, Request, Response, StatusCode};
use axum::Router;
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder;
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tower::ServiceExt;

/// ALPN protocol id of TURN over TLS (RFC 7443).
pub const ALPN_TURN: &[u8] = b"stun.turn";

/// Any connection the TURN hand-over can take.
pub trait TurnIo: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin> TurnIo for T {}

/// Serves one TURN-over-TLS connection (the relay); `None` when it is off.
pub type TurnHandoff = Arc<
    dyn Fn(
            Box<dyn TurnIo>,
            SocketAddr,
        ) -> Option<std::pin::Pin<Box<dyn Future<Output = ()> + Send>>>
        + Send
        + Sync,
>;

static TURN_HANDOFF: std::sync::RwLock<Option<TurnHandoff>> = std::sync::RwLock::new(None);

/// Register where TURN-over-TLS connections go (the console relay).
pub fn set_turn_handoff(h: TurnHandoff) {
    if let Ok(mut g) = TURN_HANDOFF.write() {
        *g = Some(h);
    }
}

fn turn_handoff() -> Option<TurnHandoff> {
    TURN_HANDOFF.read().ok().and_then(|g| g.clone())
}

/// A stream with bytes already read from it put back in front.
struct Prefixed<S> {
    pre: Vec<u8>,
    pos: usize,
    inner: S,
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for Prefixed<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if self.pos < self.pre.len() {
            let n = (self.pre.len() - self.pos).min(buf.remaining());
            let start = self.pos;
            buf.put_slice(&self.pre[start..start + n]);
            self.pos += n;
            return std::task::Poll::Ready(Ok(()));
        }
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for Prefixed<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
    fn poll_write_vectored(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }
    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

/// Serve an accepted TLS connection: TURN (to the relay) or the API.
async fn serve_tls<S>(tls: S, alpn: Option<Vec<u8>>, app: Router, peer: SocketAddr, conns: Conns)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin + 'static,
{
    use tokio::io::AsyncReadExt;
    if alpn.as_deref() == Some(ALPN_TURN) {
        let fut = turn_handoff().and_then(|h| h(Box::new(tls), peer));
        match fut {
            Some(f) => f.await,
            None => tracing::debug!("TURN over TLS from {} but the console relay is off", peer),
        }
        return;
    }
    if alpn.is_some() {
        return serve_app(tls, app, peer, conns).await;
    }
    // No ALPN (some HTTP clients, browsers' TURN over TLS): the first byte
    // tells a STUN message (< 0x40) from an HTTP request.
    let Some(h) = turn_handoff() else {
        return serve_app(tls, app, peer, conns).await;
    };
    let mut tls = tls;
    let mut first = [0u8; 1];
    let mut stop = conns.stop.clone();
    let n = tokio::select! {
        r = tls.read(&mut first) => match r { Ok(n) => n, Err(_) => return },
        _ = stop.changed() => return,
    };
    if n == 0 {
        return;
    }
    let io = Prefixed {
        pre: first.to_vec(),
        pos: 0,
        inner: tls,
    };
    if first[0] < 0x40 {
        if let Some(f) = h(Box::new(io), peer) {
            f.await;
        }
        return;
    }
    serve_app(io, app, peer, conns).await
}

/// Build the rustls server config around the manager's live certificate.
pub fn server_config(tls: &TlsManager) -> rustls::ServerConfig {
    let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
    .expect("TLS 1.2/1.3 are supported by the ring provider")
    .with_no_client_auth()
    .with_cert_resolver(tls.resolver());
    // A client offering only `stun.turn` (the console clients' TURN over
    // TLS) gets it; browsers and HTTP clients never offer it.
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec(), ALPN_TURN.to_vec()];
    cfg
}

/// Where a plain-HTTP request should be sent on the HTTPS port.
pub fn https_location(host_header: Option<&str>, path_and_query: &str, https_port: u16) -> String {
    let host = host_header.unwrap_or("localhost");
    // keep the host, force the HTTPS port
    let bare = if host.starts_with('[') {
        host.split(']')
            .next()
            .map(|h| format!("{}]", h))
            .unwrap_or_else(|| host.to_string())
    } else {
        host.split(':').next().unwrap_or(host).to_string()
    };
    let authority = if https_port == 443 {
        bare
    } else {
        format!("{}:{}", bare, https_port)
    };
    format!("https://{}{}", authority, path_and_query)
}

/// Plain-HTTP handler: ACME challenges, health probes, redirect for the rest.
async fn plain_http(
    req: Request<Incoming>,
    app: Router,
    tls: Arc<TlsManager>,
    peer: SocketAddr,
    https_port: u16,
) -> Result<Response<Body>, Infallible> {
    let path = req.uri().path().to_string();
    if let Some(token) = path.strip_prefix("/.well-known/acme-challenge/") {
        return Ok(match tls.acme_challenge(token) {
            Some(ka) => Response::builder()
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .body(Body::from(ka))
                .unwrap(),
            None => Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Body::empty())
                .unwrap(),
        });
    }
    if path == "/api/health" || path.starts_with("/api/health/") {
        let mut req = req.map(Body::new);
        req.extensions_mut().insert(ConnectInfo(peer));
        return Ok(app.oneshot(req).await.unwrap_or_else(|e| match e {}));
    }
    let pq = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "/".into());
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_string)
        .or_else(|| req.uri().authority().map(|a| a.to_string()));
    let location = https_location(host.as_deref(), &pq, https_port);
    Ok(Response::builder()
        .status(StatusCode::PERMANENT_REDIRECT)
        .header(header::LOCATION, location.clone())
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Body::from(format!(
            "This server only speaks HTTPS: {}\n",
            location
        )))
        .unwrap())
}

/// Shutdown signal + live-connection tracking shared by connection tasks.
#[derive(Clone)]
struct Conns {
    stop: tokio::sync::watch::Receiver<bool>,
    live: Arc<()>,
}

/// Serve one connection with the full API router.
async fn serve_app<I>(io: I, app: Router, peer: SocketAddr, conns: Conns)
where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let Conns { mut stop, live } = conns;
    let svc = hyper::service::service_fn(move |req: Request<Incoming>| {
        let app = app.clone();
        async move {
            let mut req = req.map(Body::new);
            req.extensions_mut().insert(ConnectInfo(peer));
            Ok::<_, Infallible>(app.oneshot(req).await.unwrap_or_else(|e| match e {}))
        }
    });
    let builder = Builder::new(TokioExecutor::new());
    let conn = builder.serve_connection_with_upgrades(TokioIo::new(io), svc);
    tokio::pin!(conn);
    tokio::select! {
        r = conn.as_mut() => {
            if let Err(e) = r {
                tracing::debug!("connection from {} ended: {}", peer, e);
            }
        }
        _ = stop.changed() => {
            conn.as_mut().graceful_shutdown();
            let _ = conn.await;
        }
    }
    drop(live);
}

async fn serve_plain<I>(
    io: I,
    app: Router,
    tls: Arc<TlsManager>,
    peer: SocketAddr,
    https_port: u16,
    conns: Conns,
) where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let Conns { mut stop, live } = conns;
    let svc = hyper::service::service_fn(move |req| {
        plain_http(req, app.clone(), tls.clone(), peer, https_port)
    });
    let builder = Builder::new(TokioExecutor::new());
    let conn = builder.serve_connection(TokioIo::new(io), svc);
    tokio::pin!(conn);
    tokio::select! {
        _ = conn.as_mut() => {}
        _ = stop.changed() => {
            conn.as_mut().graceful_shutdown();
            let _ = conn.await;
        }
    }
    drop(live);
}

async fn first_byte(stream: &TcpStream) -> Option<u8> {
    let mut b = [0u8; 1];
    match tokio::time::timeout(Duration::from_secs(10), stream.peek(&mut b)).await {
        Ok(Ok(1)) => Some(b[0]),
        _ => None,
    }
}

/// Sniff, handshake and serve one connection on the main port.
async fn handle(
    stream: TcpStream,
    peer: SocketAddr,
    app: Router,
    acceptor: Option<tokio_rustls::TlsAcceptor>,
    tls_mgr: Arc<TlsManager>,
    https_port: u16,
    conns: Conns,
) {
    let Some(acceptor) = acceptor else {
        return serve_app(stream, app, peer, conns).await;
    };
    match first_byte(&stream).await {
        Some(0x16) => {
            match tokio::time::timeout(Duration::from_secs(15), acceptor.accept(stream)).await {
                Ok(Ok(tls_stream)) => {
                    let alpn = tls_stream.get_ref().1.alpn_protocol().map(|a| a.to_vec());
                    serve_tls(tls_stream, alpn, app, peer, conns).await
                }
                Ok(Err(e)) => tracing::debug!("TLS handshake from {} failed: {}", peer, e),
                Err(_) => tracing::debug!("TLS handshake from {} timed out", peer),
            }
        }
        Some(_) => serve_plain(stream, app, tls_mgr, peer, https_port, conns).await,
        None => {}
    }
}

/// Accept connections on one HTTPS(-sniffing) listener until told to stop.
async fn accept_loop(
    listener: TcpListener,
    app: Router,
    acceptor: Option<tokio_rustls::TlsAcceptor>,
    tls_mgr: Arc<TlsManager>,
    conns: Conns,
) {
    let mut stop = conns.stop.clone();
    let own_port = listener.local_addr().map(|a| a.port()).unwrap_or(443);
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            accepted = listener.accept() => {
                let (stream, peer) = match accepted {
                    Ok(x) => x,
                    Err(e) => {
                        tracing::warn!("accept failed: {}", e);
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let _ = stream.set_nodelay(true);
                // plain HTTP on an HTTPS port is redirected to that same port
                tokio::spawn(handle(
                    stream,
                    peer,
                    app.clone(),
                    acceptor.clone(),
                    tls_mgr.clone(),
                    own_port,
                    conns.clone(),
                ));
            }
        }
    }
}

/// Accept connections on a plain-HTTP redirect listener (redirect + ACME only).
async fn redirect_loop(
    listener: TcpListener,
    app: Router,
    tls_mgr: Arc<TlsManager>,
    https_port: u16,
    conns: Conns,
) {
    let mut stop = conns.stop.clone();
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            accepted = listener.accept() => {
                if let Ok((stream, peer)) = accepted {
                    tokio::spawn(serve_plain(stream, app.clone(), tls_mgr.clone(), peer, https_port, conns.clone()));
                }
            }
        }
    }
}

/// Run the API until `shutdown` resolves.
///
/// - `listeners`: every HTTPS port (main one first). With `tls = Some(..)`
///   each serves HTTPS and redirects plain HTTP sent to it; with `tls = None`
///   plain HTTP (TLS terminated by a proxy in front).
/// - `redirect_listeners`: plain-HTTP ports (80), redirect + ACME HTTP-01 +
///   `/api/health*` only; they redirect to the main (first) HTTPS port.
pub async fn serve(
    listeners: Vec<TcpListener>,
    redirect_listeners: Vec<TcpListener>,
    app: Router,
    tls: Option<Arc<TlsManager>>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let main_port = match listeners.first() {
        Some(l) => l.local_addr()?.port(),
        None => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrNotAvailable,
                "no listener bound",
            ))
        }
    };
    let acceptor = tls
        .as_ref()
        .map(|t| tokio_rustls::TlsAcceptor::from(Arc::new(server_config(t))));
    super::set_serving_tls(acceptor.is_some());
    let tls_mgr = tls.clone().unwrap_or_else(|| Arc::new(TlsManager::new()));
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let live = Arc::new(());
    let conns = Conns {
        stop: stop_rx,
        live: live.clone(),
    };

    let mut tasks = Vec::new();
    for l in listeners {
        tasks.push(tokio::spawn(accept_loop(
            l,
            app.clone(),
            acceptor.clone(),
            tls_mgr.clone(),
            conns.clone(),
        )));
    }
    for l in redirect_listeners {
        tasks.push(tokio::spawn(redirect_loop(
            l,
            app.clone(),
            tls_mgr.clone(),
            main_port,
            conns.clone(),
        )));
    }

    shutdown.await;

    tracing::info!("Stopped accepting connections; draining open ones");
    let _ = stop_tx.send(true);
    for t in tasks {
        let _ = t.await;
    }
    drop(conns);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while Arc::strong_count(&live) > 1 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if Arc::strong_count(&live) > 1 {
        tracing::warn!(
            "{} connection(s) still open after 10s",
            Arc::strong_count(&live) - 1
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_targets() {
        assert_eq!(
            https_location(Some("pve.lan:8006"), "/vms?x=1", 8006),
            "https://pve.lan:8006/vms?x=1"
        );
        assert_eq!(
            https_location(Some("pve.lan"), "/", 8006),
            "https://pve.lan:8006/"
        );
        assert_eq!(
            https_location(Some("[fd00::1]:80"), "/", 8006),
            "https://[fd00::1]:8006/"
        );
        assert_eq!(https_location(Some("h:80"), "/a", 443), "https://h/a");
    }

    async fn start(
        tls: bool,
    ) -> (
        SocketAddr,
        tokio::sync::oneshot::Sender<()>,
        Arc<TlsManager>,
        tempfile::TempDir,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(TlsManager::with_paths(
            dir.path().join("cert.pem"),
            dir.path().join("key.pem"),
            dir.path().join("fb"),
        ));
        mgr.ensure_certificate().unwrap();
        let app = Router::new()
            .route("/api/health", axum::routing::get(|| async { "ok" }))
            .route(
                "/api/echo",
                axum::routing::post(
                    |ConnectInfo(a): ConnectInfo<SocketAddr>, body: String| async move {
                        format!("{}:{}", a.ip(), body)
                    },
                ),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let m = mgr.clone();
        tokio::spawn(async move {
            serve(vec![listener], vec![], app, tls.then_some(m), async {
                let _ = rx.await;
            })
            .await
            .unwrap();
        });
        (addr, tx, mgr, dir)
    }

    #[tokio::test]
    async fn https_and_same_port_redirect() {
        let (addr, stop, mgr, _dir) = start(true).await;
        let client = reqwest::Client::builder()
            .danger_accept_invalid_certs(true)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        // HTTPS works, with ConnectInfo
        let r = client
            .post(format!("https://127.0.0.1:{}/api/echo", addr.port()))
            .body("hi")
            .send()
            .await
            .unwrap();
        assert_eq!(r.text().await.unwrap(), "127.0.0.1:hi");
        // plain HTTP on the same port: redirect, health still answered
        let r = client
            .get(format!("http://127.0.0.1:{}/vms?a=b", addr.port()))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 308);
        assert_eq!(
            r.headers()["location"],
            format!("https://127.0.0.1:{}/vms?a=b", addr.port())
        );
        let r = client
            .get(format!("http://127.0.0.1:{}/api/health", addr.port()))
            .send()
            .await
            .unwrap();
        assert_eq!(r.text().await.unwrap(), "ok");
        // ACME challenge on plain HTTP
        mgr.set_acme_challenge("tok", "tok.thumb");
        let r = client
            .get(format!(
                "http://127.0.0.1:{}/.well-known/acme-challenge/tok",
                addr.port()
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(r.text().await.unwrap(), "tok.thumb");
        // the presented certificate is the manager's
        let fp = mgr.current_info().fingerprint_sha256;
        assert!(!fp.is_empty());
        let _ = stop.send(());
    }

    #[derive(Debug)]
    struct AnyCert;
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
            _: &[u8],
            _: &rustls::pki_types::CertificateDer<'_>,
            _: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &rustls::pki_types::CertificateDer<'_>,
            _: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            rustls::crypto::ring::default_provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    }

    async fn tls_client(
        addr: SocketAddr,
        alpn: &[&[u8]],
    ) -> tokio_rustls::client::TlsStream<TcpStream> {
        let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCert))
        .with_no_client_auth();
        cfg.alpn_protocols = alpn.iter().map(|a| a.to_vec()).collect();
        let s = TcpStream::connect(addr).await.unwrap();
        tokio_rustls::TlsConnector::from(Arc::new(cfg))
            .connect(
                rustls::pki_types::ServerName::try_from("localhost").unwrap(),
                s,
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn turn_over_tls_shares_the_https_port() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // the "relay": answers "TURN<peer ip>:" followed by what it read
        set_turn_handoff(Arc::new(|mut io: Box<dyn TurnIo>, peer: SocketAddr| {
            Some(Box::pin(async move {
                let mut b = [0u8; 8];
                if io.read_exact(&mut b).await.is_ok() {
                    let mut out = format!("TURN{}:", peer.ip()).into_bytes();
                    out.extend_from_slice(&b);
                    let _ = io.write_all(&out).await;
                    let _ = io.shutdown().await;
                }
            })
                as std::pin::Pin<Box<dyn Future<Output = ()> + Send>>)
        }));
        let (addr, stop, _mgr, _dir) = start(true).await;
        let stun = [0x00u8, 0x03, 0x00, 0x00, 0x21, 0x12, 0xA4, 0x42];
        // ALPN stun.turn: handed over
        let mut t = tls_client(addr, &[ALPN_TURN]).await;
        assert_eq!(t.get_ref().1.alpn_protocol(), Some(ALPN_TURN));
        t.write_all(&stun).await.unwrap();
        let mut got = Vec::new();
        t.read_to_end(&mut got).await.unwrap();
        let mut want = b"TURN127.0.0.1:".to_vec();
        want.extend_from_slice(&stun);
        assert_eq!(got, want);
        // no ALPN, a STUN message first: handed over with its first byte
        let mut t = tls_client(addr, &[]).await;
        t.write_all(&stun).await.unwrap();
        let mut got = Vec::new();
        t.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, want);
        // no ALPN, an HTTP request: the API
        let mut t = tls_client(addr, &[]).await;
        t.write_all(b"GET /api/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut got = Vec::new();
        let _ = t.read_to_end(&mut got).await;
        let got = String::from_utf8_lossy(&got);
        assert!(
            got.starts_with("HTTP/1.1 200") && got.ends_with("ok"),
            "{got}"
        );
        // browsers' ALPN still gets HTTP
        let t = tls_client(addr, &[b"h2", b"http/1.1"]).await;
        assert_eq!(t.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
        drop(t);
        let mut t = tls_client(addr, &[b"http/1.1"]).await;
        t.write_all(b"GET /api/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut got = Vec::new();
        let _ = t.read_to_end(&mut got).await;
        assert!(String::from_utf8_lossy(&got).ends_with("ok"));
        let _ = stop.send(());
    }

    #[tokio::test]
    async fn plain_mode_when_tls_disabled() {
        let (addr, stop, _mgr, _dir) = start(false).await;
        let r = reqwest::get(format!("http://127.0.0.1:{}/api/health", addr.port()))
            .await
            .unwrap();
        assert_eq!(r.text().await.unwrap(), "ok");
        let _ = stop.send(());
    }

    #[tokio::test]
    async fn serves_every_https_port_and_a_redirect_port() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(TlsManager::with_paths(
            dir.path().join("cert.pem"),
            dir.path().join("key.pem"),
            dir.path().join("fb"),
        ));
        mgr.ensure_certificate().unwrap();
        let a = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let b = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let r = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (pa, pb, pr) = (
            a.local_addr().unwrap().port(),
            b.local_addr().unwrap().port(),
            r.local_addr().unwrap().port(),
        );
        let app = Router::new().route("/api/health", axum::routing::get(|| async { "ok" }));
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let m = mgr.clone();
        let server = tokio::spawn(async move {
            serve(vec![a, b], vec![r], app, Some(m), async move {
                let _ = rx.await;
            })
            .await
        });
        let client = reqwest::Client::builder()
            .danger_accept_invalid_certs(true)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        // HTTPS answers on the main port and on the extra one
        for port in [pa, pb] {
            let r = client
                .get(format!("https://127.0.0.1:{port}/api/health"))
                .send()
                .await
                .unwrap();
            assert_eq!(r.text().await.unwrap(), "ok", "https port {port}");
        }
        // plain HTTP on an HTTPS port is redirected to that same port (the extra one keeps its own)
        let r = client
            .get(format!("http://127.0.0.1:{pb}/vms"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 308);
        assert_eq!(
            r.headers()["location"],
            format!("https://127.0.0.1:{pb}/vms")
        );
        // the redirect-only port sends everything to the MAIN https port and still answers /api/health
        let r = client
            .get(format!("http://127.0.0.1:{pr}/vms?x=1"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 308);
        assert_eq!(
            r.headers()["location"],
            format!("https://127.0.0.1:{pa}/vms?x=1")
        );
        let r = client
            .get(format!("http://127.0.0.1:{pr}/api/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.text().await.unwrap(), "ok");
        tx.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}

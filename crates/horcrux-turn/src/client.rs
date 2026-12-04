//! Minimal TURN client (RFC 8656) over UDP, TCP or TLS: allocate with
//! long-term credentials, permissions, channel binding, refresh, and
//! ChannelData / Send-indication framing. Used by every Horcrux console
//! client (through horcrux-console-client) to reach a node through its
//! relay, and by the relay's own tests. Over TCP and TLS the messages are
//! framed as RFC 8656 section 3.1 says (ChannelData padded to 4 bytes);
//! the relayed address is UDP in every case.
use crate::stun::{self, attr, method, Builder, Class, Message};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{mpsc, Mutex};

/// How the client reaches the relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Udp,
    Tcp,
    Tls,
}

impl Transport {
    pub fn name(self) -> &'static str {
        match self {
            Transport::Udp => "udp",
            Transport::Tcp => "tcp",
            Transport::Tls => "tls",
        }
    }
}

/// ALPN protocol id of TURN over TLS (RFC 7443).
pub const ALPN_TURN: &[u8] = b"stun.turn";

/// A connected stream to the relay: frames in, frames out.
struct Stream {
    tx: mpsc::Sender<Vec<u8>>,
    rx: Mutex<mpsc::Receiver<Vec<u8>>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    local: SocketAddr,
}

impl Drop for Stream {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

enum Conn {
    Udp(UdpSocket),
    Stream(Stream),
}

pub struct TurnClient {
    conn: Conn,
    pub transport: Transport,
    pub server: SocketAddr,
    username: String,
    realm: String,
    nonce: String,
    key: [u8; 16],
    pub relayed: Option<SocketAddr>,
    pub mapped: Option<SocketAddr>,
    pub lifetime: u32,
}

fn io_err(s: impl Into<String>) -> io::Error {
    io::Error::other(s.into())
}

fn stream_conn<S>(s: S, local: SocketAddr) -> Stream
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (mut rd, mut wr) = tokio::io::split(s);
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(1024);
    let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>(1024);
    let writer = tokio::spawn(async move {
        while let Some(b) = out_rx.recv().await {
            if wr.write_all(&b).await.is_err() {
                break;
            }
        }
    });
    let reader = tokio::spawn(async move {
        let mut buf: Vec<u8> = Vec::with_capacity(16384);
        let mut chunk = vec![0u8; 16384];
        loop {
            let n = match rd.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            buf.extend_from_slice(&chunk[..n]);
            while let Some(len) = stun::stream_frame_len(&buf) {
                if len > 65536 + 24 {
                    return;
                }
                if buf.len() < len {
                    break;
                }
                let frame: Vec<u8> = buf.drain(..len).collect();
                if in_tx.send(frame).await.is_err() {
                    return;
                }
            }
        }
    });
    Stream {
        tx: out_tx,
        rx: Mutex::new(in_rx),
        tasks: vec![writer, reader],
        local,
    }
}

impl TurnClient {
    /// A client that talks to the relay over UDP.
    pub async fn new(server: SocketAddr, username: &str) -> io::Result<Self> {
        let bind: SocketAddr = if server.is_ipv4() {
            "0.0.0.0:0".parse().expect("addr")
        } else {
            "[::]:0".parse().expect("addr")
        };
        Ok(Self::with_conn(
            Conn::Udp(UdpSocket::bind(bind).await?),
            Transport::Udp,
            server,
            username,
        ))
    }

    /// A client that talks to the relay over a TCP connection.
    pub async fn new_tcp(
        server: SocketAddr,
        username: &str,
        timeout: Duration,
    ) -> io::Result<Self> {
        let s = tokio::time::timeout(timeout, TcpStream::connect(server))
            .await
            .map_err(|_| {
                io::Error::new(io::ErrorKind::TimedOut, "relay TCP connect timed out")
            })??;
        let _ = s.set_nodelay(true);
        let local = s.local_addr()?;
        Ok(Self::with_conn(
            Conn::Stream(stream_conn(s, local)),
            Transport::Tcp,
            server,
            username,
        ))
    }

    /// A client that talks to the relay over TLS (`config` decides which
    /// certificate is trusted; ALPN `stun.turn` is offered so a node that
    /// shares the port with HTTPS hands the connection to its relay).
    pub async fn new_tls(
        server: SocketAddr,
        server_name: &str,
        config: Arc<rustls::ClientConfig>,
        username: &str,
        timeout: Duration,
    ) -> io::Result<Self> {
        let mut cfg = (*config).clone();
        cfg.alpn_protocols = vec![ALPN_TURN.to_vec()];
        let name = rustls::pki_types::ServerName::try_from(server_name.to_string())
            .map_err(|e| io_err(format!("relay name {server_name:?}: {e}")))?;
        let connect = async {
            let s = TcpStream::connect(server).await?;
            let _ = s.set_nodelay(true);
            let local = s.local_addr()?;
            let t = tokio_rustls::TlsConnector::from(Arc::new(cfg))
                .connect(name, s)
                .await?;
            Ok::<_, io::Error>((t, local))
        };
        let (t, local) = tokio::time::timeout(timeout, connect).await.map_err(|_| {
            io::Error::new(io::ErrorKind::TimedOut, "relay TLS connect timed out")
        })??;
        Ok(Self::with_conn(
            Conn::Stream(stream_conn(t, local)),
            Transport::Tls,
            server,
            username,
        ))
    }

    fn with_conn(conn: Conn, transport: Transport, server: SocketAddr, username: &str) -> Self {
        TurnClient {
            conn,
            transport,
            server,
            username: username.to_string(),
            realm: String::new(),
            nonce: String::new(),
            key: [0; 16],
            relayed: None,
            mapped: None,
            lifetime: 0,
        }
    }

    /// The client's own address of its connection to the relay.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        match &self.conn {
            Conn::Udp(s) => s.local_addr(),
            Conn::Stream(s) => Ok(s.local),
        }
    }

    /// The UDP socket of a UDP client (tests that look at datagram sources).
    pub fn udp_socket(&self) -> Option<&UdpSocket> {
        match &self.conn {
            Conn::Udp(s) => Some(s),
            Conn::Stream(_) => None,
        }
    }

    /// Send one message (STUN or ChannelData) to the relay.
    pub async fn send_raw(&self, b: &[u8]) -> io::Result<()> {
        match &self.conn {
            Conn::Udp(s) => s.send_to(b, self.server).await.map(|_| ()),
            Conn::Stream(s) => {
                s.tx.send(b.to_vec()).await.map_err(|_| {
                    io::Error::new(io::ErrorKind::BrokenPipe, "relay connection closed")
                })
            }
        }
    }

    /// Next message from the relay (one datagram or one stream frame).
    pub async fn recv_raw(&self, buf: &mut [u8]) -> io::Result<usize> {
        match &self.conn {
            Conn::Udp(s) => s.recv_from(buf).await.map(|(n, _)| n),
            Conn::Stream(s) => {
                let f = s.rx.lock().await.recv().await.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::ConnectionAborted, "relay connection closed")
                })?;
                let n = f.len().min(buf.len());
                buf[..n].copy_from_slice(&f[..n]);
                Ok(n)
            }
        }
    }

    /// Send a request and wait for its answer. Over UDP it retransmits at
    /// 250 ms, 500 ms, 1 s ...; over a stream it sends once and waits up
    /// to 10 s. Messages that are not the answer are dropped.
    pub async fn transact(&self, req: &[u8]) -> io::Result<Message> {
        let txid: [u8; 12] = req[8..20].try_into().expect("txid");
        if let Conn::Stream(_) = &self.conn {
            self.send_raw(req).await?;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            let mut buf = vec![0u8; 65600];
            loop {
                let n = tokio::time::timeout_at(deadline, self.recv_raw(&mut buf))
                    .await
                    .map_err(|_| {
                        io::Error::new(io::ErrorKind::TimedOut, "no answer from the relay")
                    })??;
                if let Ok(m) = Message::parse(&buf[..n]) {
                    if m.txid == txid {
                        return Ok(m);
                    }
                }
            }
        }
        let Conn::Udp(socket) = &self.conn else {
            unreachable!()
        };
        let mut wait = Duration::from_millis(250);
        let mut buf = vec![0u8; 65536];
        for _ in 0..6 {
            socket.send_to(req, self.server).await?;
            let deadline = tokio::time::Instant::now() + wait;
            loop {
                let r = tokio::time::timeout_at(deadline, socket.recv_from(&mut buf)).await;
                let Ok(Ok((n, _))) = r else { break };
                if let Ok(m) = Message::parse(&buf[..n]) {
                    if m.txid == txid {
                        return Ok(m);
                    }
                }
            }
            wait *= 2;
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "no answer from the relay",
        ))
    }

    fn authed(&self, b: Builder) -> Vec<u8> {
        b.attr(attr::USERNAME, self.username.as_bytes())
            .attr(attr::REALM, self.realm.as_bytes())
            .attr(attr::NONCE, self.nonce.as_bytes())
            .integrity(&self.key)
            .fingerprint()
    }

    fn error_code(m: &Message) -> Option<u16> {
        m.get(attr::ERROR_CODE)
            .filter(|v| v.len() >= 4)
            .map(|v| v[2] as u16 * 100 + v[3] as u16)
    }

    /// Allocate a relayed address; `password` from the node's ticket.
    pub async fn allocate(&mut self, password: &str) -> io::Result<SocketAddr> {
        let first = Builder::request(method::ALLOCATE)
            .u32(attr::REQUESTED_TRANSPORT, 17 << 24)
            .fingerprint();
        let r = self.transact(&first).await?;
        if r.class != Class::Error || Self::error_code(&r) != Some(401) {
            return Err(io_err("relay did not ask for credentials"));
        }
        self.realm = r.get_str(attr::REALM).unwrap_or_default();
        self.nonce = r.get_str(attr::NONCE).unwrap_or_default();
        self.key = stun::long_term_key(&self.username, &self.realm, password);
        let req = self
            .authed(Builder::request(method::ALLOCATE).u32(attr::REQUESTED_TRANSPORT, 17 << 24));
        let r = self.transact(&req).await?;
        if r.class != Class::Success {
            return Err(io_err(format!(
                "allocate refused: {:?}",
                Self::error_code(&r)
            )));
        }
        if !r.check_integrity(&self.key) {
            return Err(io_err("relay answer failed the integrity check"));
        }
        let relayed = r
            .get_xor_addr(attr::XOR_RELAYED_ADDRESS)
            .ok_or_else(|| io_err("no relayed address"))?;
        self.relayed = Some(relayed);
        self.mapped = r.get_xor_addr(attr::XOR_MAPPED_ADDRESS);
        self.lifetime = r.get_u32(attr::LIFETIME).unwrap_or(0);
        Ok(relayed)
    }

    /// Run an authenticated request; returns the error code on refusal.
    pub async fn request(&mut self, b: Builder) -> io::Result<Result<Message, u16>> {
        let req = self.authed(b);
        let r = self.transact(&req).await?;
        if r.class == Class::Success {
            Ok(Ok(r))
        } else {
            Ok(Err(Self::error_code(&r).unwrap_or(0)))
        }
    }

    pub async fn create_permission(&mut self, peer: SocketAddr) -> io::Result<Result<(), u16>> {
        let b = Builder::request(method::CREATE_PERMISSION).xor_addr(attr::XOR_PEER_ADDRESS, peer);
        Ok(self.request(b).await?.map(|_| ()))
    }

    pub async fn channel_bind(&mut self, ch: u16, peer: SocketAddr) -> io::Result<Result<(), u16>> {
        let b = Builder::request(method::CHANNEL_BIND)
            .attr(attr::CHANNEL_NUMBER, &[(ch >> 8) as u8, ch as u8, 0, 0])
            .xor_addr(attr::XOR_PEER_ADDRESS, peer);
        Ok(self.request(b).await?.map(|_| ()))
    }

    pub async fn refresh(&mut self, lifetime: u32) -> io::Result<Result<(), u16>> {
        let b = Builder::request(method::REFRESH).u32(attr::LIFETIME, lifetime);
        Ok(self.request(b).await?.map(|_| ()))
    }

    pub async fn send_channel(&self, ch: u16, data: &[u8]) -> io::Result<()> {
        let pad = self.transport != Transport::Udp;
        self.send_raw(&stun::channel_data(ch, data, pad)).await
    }

    pub async fn send_indication(&self, peer: SocketAddr, data: &[u8]) -> io::Result<()> {
        let b = Builder::new(method::SEND, Class::Indication, rand::random())
            .xor_addr(attr::XOR_PEER_ADDRESS, peer)
            .attr(attr::DATA, data)
            .build();
        self.send_raw(&b).await
    }

    /// Next relayed datagram: (peer, payload). Channel data maps back to
    /// the peer through `peer_of`.
    pub async fn recv(
        &self,
        timeout: Duration,
        peer_of: impl Fn(u16) -> Option<SocketAddr>,
    ) -> io::Result<Option<(SocketAddr, Vec<u8>)>> {
        let mut buf = vec![0u8; 65600];
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let r = tokio::time::timeout_at(deadline, self.recv_raw(&mut buf)).await;
            let Ok(r) = r else { return Ok(None) };
            let n = r?;
            let b = &buf[..n];
            if let Some((ch, d)) = stun::parse_channel_data(b) {
                if let Some(p) = peer_of(ch) {
                    return Ok(Some((p, d.to_vec())));
                }
                continue;
            }
            if let Ok(m) = Message::parse(b) {
                if (m.method, m.class) == (method::DATA, Class::Indication) {
                    if let (Some(p), Some(d)) =
                        (m.get_xor_addr(attr::XOR_PEER_ADDRESS), m.get(attr::DATA))
                    {
                        return Ok(Some((p, d.to_vec())));
                    }
                }
            }
        }
    }
}

//! The console session: str0m as the offering, ICE-controlling peer (the
//! node is ICE-lite), direct UDP and/or the node's relay (TURN over UDP,
//! TCP or TLS, credentials from the ticket), the web client's data channels.
use crate::net::{self, Api};
use crate::Options;
use horcrux_turn::client::{Transport, TurnClient};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::mpsc as smpsc;
use std::time::{Duration, Instant};
use str0m::change::SdpAnswer;
use str0m::channel::{ChannelConfig, ChannelId, Reliability};
use str0m::media::{Direction, KeyframeRequestKind, MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

/// Input and control towards the node.
#[derive(Debug, Clone)]
pub enum ToSession {
    Key(String, bool),
    /// 1: absolute (guest pixels), 2: relative (raw motion).
    Motion(u8, i32, i32),
    Button(u32, bool),
    Wheel(i32, i32),
    Pad([u8; 16]),
    /// Text for the guest's clipboard (`clip` channel).
    Clip(String),
    Ctl(Value),
    /// File/drive transfer (C5).
    Files(crate::files::FileCmd),
    Usb(crate::usb::Request),
    Keyframe,
    Bye,
}

/// What the session hands to the window / headless runner.
#[derive(Debug)]
pub enum FromSession {
    /// An H.264 access unit and when its last packet arrived.
    Frame(Vec<u8>, Instant),
    /// An Opus packet of the guest's audio (only with `Options::audio`).
    Audio(Vec<u8>, Instant),
    Ctl(Value),
    /// A `cursor` channel message (shape or position, the web client's JSON).
    Cursor(Value),
    /// A `clip` channel message (`{"t":"text","text":...}`).
    Clip(Value),
    /// A file transfer or print job event (C5).
    File(crate::files::FileEvent),
    Connected,
    Closed(String),
}

/// Microphone wire format: 10 ms of 16 kHz mono signed PCM (little endian),
/// preceded by a wrapping little-endian u32 sequence number.
pub const MIC_RATE: u32 = 16_000;
pub const MIC_SAMPLES: usize = MIC_RATE as usize / 100;
pub type MicPacket = (Instant, [i16; MIC_SAMPLES]);

pub struct Started {
    pub mic: mpsc::Sender<MicPacket>,
    pub to: mpsc::UnboundedSender<ToSession>,
    pub from: smpsc::Receiver<FromSession>,
    pub session: String,
    pub path: &'static str,
    /// The node that runs the session (in a cluster, the guest's node).
    pub node: String,
    /// How the relay is reached (`udp`, `tcp`, `tls`), when it is used.
    pub relay_transport: Option<&'static str>,
}

/// Every address `target` resolves to, IPv4 first. A node's ICE-lite
/// candidates and its router's port forward are IPv4 unless the owner set
/// up IPv6 on purpose, while a dual-stack name (a DDNS name with an AAAA
/// record the router does not forward) resolves to IPv6 first on IPv6-capable
/// phones: taking the first address then gave an IPv6 host candidate that
/// no pair could ever match (the node ended the session at once, "no
/// possible pairs") and a relay connection that never opened.
async fn resolve_ordered(
    target: impl tokio::net::ToSocketAddrs,
) -> std::io::Result<Vec<SocketAddr>> {
    Ok(order_v4_first(
        tokio::net::lookup_host(target).await?.collect(),
    ))
}

fn order_v4_first(mut addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    addrs.sort_by_key(|a| a.is_ipv6()); // stable: the resolver's order within a family
    let mut seen = std::collections::HashSet::new();
    addrs.retain(|a| seen.insert(*a)); // dedup non-adjacent repeats too, keeping first occurrence
    addrs
}

/// Connect to the relay over one transport and allocate.
async fn allocate_one(
    t: net::TurnServer,
    tls: Option<std::sync::Arc<rustls::ClientConfig>>,
) -> Result<(TurnClient, SocketAddr), String> {
    let what = format!("relay {} over {}", t.host_port, t.transport.name());
    let servers = resolve_ordered(t.host_port.as_str())
        .await
        .map_err(|e| format!("{what}: {e}"))?;
    let connect = Duration::from_secs(5);
    // UDP has no connection to fail: the first (IPv4) address. TCP and TLS
    // try each address in turn, so a name whose IPv6 address the node's
    // router does not forward still reaches the relay over IPv4.
    let mut c = None;
    let mut last = String::new();
    for server in servers
        .into_iter()
        .take(if t.transport == Transport::Udp { 1 } else { 4 })
    {
        let r = match t.transport {
            Transport::Udp => TurnClient::new(server, &t.username).await,
            Transport::Tcp => TurnClient::new_tcp(server, &t.username, connect).await,
            Transport::Tls => {
                let cfg = tls
                    .clone()
                    .ok_or_else(|| format!("{what}: no TLS settings"))?;
                TurnClient::new_tls(server, &t.host, cfg, &t.username, connect).await
            }
        };
        match r {
            Ok(x) => {
                c = Some(x);
                break;
            }
            Err(e) => last = format!("{server}: {e}"),
        }
    }
    let mut c = c.ok_or_else(|| format!("{what}: {last}"))?;
    let relayed = c
        .allocate(&t.credential)
        .await
        .map_err(|e| format!("{what}: {e}"))?;
    Ok((c, relayed))
}

/// How long a working TCP/TLS relay waits for UDP to answer too (UDP is
/// preferred: no head-of-line blocking).
const UDP_GRACE: Duration = Duration::from_millis(1500);

/// An allocation on the node's relay: every advertised transport is tried
/// at once; UDP wins when it answers, else TCP, else TLS (TLS on the HTTPS
/// port passes networks that block everything but HTTPS).
async fn allocate_relay(
    servers: Vec<net::TurnServer>,
    tls: Option<std::sync::Arc<rustls::ClientConfig>>,
) -> Option<(TurnClient, SocketAddr)> {
    use futures::stream::{FuturesUnordered, StreamExt};
    let rank = |t: Transport| match t {
        Transport::Udp => 0,
        Transport::Tcp => 1,
        Transport::Tls => 2,
    };
    let mut pending: FuturesUnordered<_> = servers
        .into_iter()
        .map(|t| {
            let tls = tls.clone();
            let tr = t.transport;
            async move { (tr, allocate_one(t, tls).await) }
        })
        .collect();
    let mut best: Option<(TurnClient, SocketAddr)> = None;
    let mut deadline: Option<tokio::time::Instant> = None;
    loop {
        let next = match deadline {
            Some(d) => match tokio::time::timeout_at(d, pending.next()).await {
                Ok(n) => n,
                Err(_) => break,
            },
            None => pending.next().await,
        };
        let Some((tr, r)) = next else { break };
        match r {
            Ok(c) => {
                tracing::info!("relay allocation over {}: {}", tr.name(), c.1);
                if best
                    .as_ref()
                    .map(|(b, _)| rank(tr) < rank(b.transport))
                    .unwrap_or(true)
                {
                    best = Some(c);
                }
                if tr == Transport::Udp {
                    break;
                }
                deadline.get_or_insert(tokio::time::Instant::now() + UDP_GRACE);
            }
            Err(e) => tracing::warn!("relay allocation failed: {e}"),
        }
    }
    best
}

/// The labels and delivery of the web client's channels.
const CHANNELS: [(&str, bool, bool); 9] = [
    ("ctl", true, true),
    ("keys", true, true),
    ("input", false, false),
    ("cursor", true, true),
    ("clip", true, true),
    ("pad", false, false),
    ("console", true, true),
    ("files", true, true),
    ("audio_in", false, false),
];

fn local_ip_towards(peer: IpAddr) -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind(if peer.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })
    .ok()?;
    s.connect(SocketAddr::new(peer, 9)).ok()?;
    s.local_addr().ok().map(|a| a.ip())
}

/// 13-byte motion message of the `input` channel.
pub fn motion_bytes(kind: u8, seq: u32, x: i32, y: i32) -> Vec<u8> {
    let mut b = Vec::with_capacity(13);
    b.push(kind);
    b.extend_from_slice(&seq.to_le_bytes());
    b.extend_from_slice(&x.to_le_bytes());
    b.extend_from_slice(&y.to_le_bytes());
    b
}

/// The session's resume grant and its expiry (unix s), renewed by the
/// node over `ctl` while the session runs (cluster console, C4).
type Grant = std::sync::Arc<std::sync::Mutex<Option<(String, i64)>>>;

/// One WebRTC connection to the node that runs the guest, before its
/// event loop starts.
struct Link {
    rtc: Rtc,
    sock: UdpSocket,
    turn: Option<(TurnClient, SocketAddr)>,
    peers: HashMap<u16, SocketAddr>,
    video: Mid,
    audio: Option<Mid>,
    ids: HashMap<String, ChannelId>,
    session: String,
    node: String,
    path: &'static str,
    relay_only: bool,
    relay_transport: Option<&'static str>,
}

fn note_grant(grant: &Grant, answer: &Value) {
    if let (Some(g), Some(exp)) = (
        answer["grant"].as_str(),
        answer["grant_expires_at"]
            .as_i64()
            .or_else(|| answer["expires_at"].as_i64()),
    ) {
        if let Ok(mut m) = grant.lock() {
            *m = Some((g.to_string(), exp));
        }
    }
}

pub async fn start(s: &Options, api: &Api) -> Result<Started, String> {
    let vm = &s.vm;
    let st = api.get(&format!("/console/{vm}/hxc/status")).await?;
    if st["available"] == false {
        return Err(st["reason"]
            .as_str()
            .unwrap_or("console not available for this VM")
            .to_string());
    }
    let mut sig = api.signalling().await?;
    let mut body = json!({"conn_id": sig.conn_id});
    if !s.profile.is_empty() {
        body["profile"] = json!(s.profile);
    }
    if s.view_only {
        body["view_only"] = json!(true);
    }
    let t = api.post(&format!("/console/{vm}/hxc/ticket"), body).await?;
    let ticket = t["ticket"]
        .as_str()
        .ok_or("ticket answer has no ticket")?
        .to_string();
    let grant: Grant = Default::default();
    let g2 = grant.clone();
    let link = connect(s, &t, |sdp| async move {
        let a = sig.offer_data(&ticket, &sdp).await?;
        note_grant(&g2, &a);
        Ok((a, sig))
    })
    .await?;
    let (link, sig) = link;
    let (to_tx, to_rx) = mpsc::unbounded_channel();
    let (mic, mic_rx) = mpsc::channel(4);
    let (from_tx, from_rx) = smpsc::channel();
    let session = link.session.clone();
    let path = link.path;
    let node = link.node.clone();
    let relay_transport = link.relay_transport;
    tokio::spawn(supervise(
        s.clone(),
        api.resumer(),
        link,
        grant,
        to_rx,
        mic_rx,
        from_tx,
        sig,
    ));
    Ok(Started {
        mic,
        to: to_tx,
        from: from_rx,
        session,
        path,
        node,
        relay_transport,
    })
}

/// Build this side of a connection for ticket answer `t`, hand the offer
/// to `offer` (which returns the node's answer data and a value to keep),
/// apply the answer.
async fn connect<K, F, Fut>(s: &Options, t: &Value, offer: F) -> Result<(Link, K), String>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<(Value, K), String>>,
{
    let relay_only = t["ice_transport_policy"] == "relay";
    let node_host = reqwest::Url::parse(&s.node)
        .ok()
        .and_then(|u| u.host_str().map(String::from))
        .ok_or("node URL has no host")?;
    let node_ip: IpAddr = resolve_ordered((node_host.as_str(), 0))
        .await
        .map_err(|e| format!("{node_host}: {e}"))?
        .first()
        .ok_or("node host does not resolve")?
        .ip();

    let mut rtc = Rtc::builder()
        .clear_codecs()
        .enable_h264(true)
        .enable_opus(s.audio, false)
        .set_stats_interval(Some(Duration::from_secs(1)))
        // a whole file-transfer window (the node's default 1 MiB) plus
        // control traffic; str0m's default is 128 KiB
        .set_sctp_max_buffered_amount(2 * 1024 * 1024)
        .build(Instant::now());
    // direct path: one UDP socket on the interface towards the node
    let lip = local_ip_towards(node_ip).ok_or("no route to the node")?;
    let sock = UdpSocket::bind(SocketAddr::new(lip, 0))
        .await
        .map_err(|e| e.to_string())?;
    let local = sock.local_addr().map_err(|e| e.to_string())?;
    if !relay_only {
        rtc.add_local_candidate(Candidate::host(local, "udp").map_err(|e| e.to_string())?);
    }
    // relay path: an allocation on the node's relay
    let servers = net::turn_servers(&t["ice_servers"]);
    let tls = if servers.iter().any(|t| t.transport == Transport::Tls) {
        net::tls(s).ok().map(|t| t.config)
    } else {
        None
    };
    let turn: Option<(TurnClient, SocketAddr)> = allocate_relay(servers, tls).await;
    if let Some((_, relayed)) = turn.as_ref() {
        rtc.add_local_candidate(
            Candidate::relayed(*relayed, local, "udp").map_err(|e| e.to_string())?,
        );
    }
    if relay_only && turn.is_none() {
        return Err("the node asks for its relay, and the relay allocation failed".into());
    }

    let mut api_sdp = rtc.sdp_api();
    let video = api_sdp.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
    let audio = s
        .audio
        .then(|| api_sdp.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None));
    let mut ids: HashMap<String, ChannelId> = HashMap::new();
    for (label, ordered, reliable) in CHANNELS {
        if label == "audio_in" && !(s.microphone && t["input"] == true && t["microphone"] == true) {
            continue;
        }
        let id = api_sdp.add_channel_with_config(ChannelConfig {
            label: label.into(),
            ordered,
            reliability: if reliable {
                Reliability::Reliable
            } else {
                Reliability::MaxRetransmits { retransmits: 0 }
            },
            ..Default::default()
        });
        ids.insert(label.into(), id);
    }
    let (offer_sdp, pending) = api_sdp.apply().ok_or("nothing to offer")?;
    let (a, keep) = offer(offer_sdp.to_sdp_string()).await?;
    let session = a["session"].as_str().unwrap_or_default().to_string();
    let answer_sdp = a["sdp"].as_str().ok_or("answer without SDP")?.to_string();
    let node = a["node"]
        .as_str()
        .or_else(|| t["node"].as_str())
        .unwrap_or_default()
        .to_string();
    let answer = SdpAnswer::from_sdp_string(&answer_sdp).map_err(|e| format!("bad answer: {e}"))?;
    rtc.sdp_api()
        .accept_answer(pending, answer)
        .map_err(|e| format!("answer: {e}"))?;

    // relay permissions and channels for the node's candidates
    let mut peers: HashMap<u16, SocketAddr> = HashMap::new();
    let mut turn = turn;
    let relay_transport = turn.as_ref().map(|(c, _)| c.transport.name());
    if let Some((c, _)) = turn.as_mut() {
        for (i, peer) in net::candidates(&answer_sdp).into_iter().enumerate() {
            let ch = 0x4000 + i as u16;
            if matches!(c.create_permission(peer).await, Ok(Ok(())))
                && matches!(c.channel_bind(ch, peer).await, Ok(Ok(())))
            {
                peers.insert(ch, peer);
            }
        }
    }
    let path = if relay_only {
        "relay"
    } else if turn.is_some() {
        "direct+relay"
    } else {
        "direct"
    };
    Ok((
        Link {
            rtc,
            sock,
            turn,
            peers,
            video,
            audio,
            ids,
            session,
            node,
            path,
            relay_only,
            relay_transport,
        },
        keep,
    ))
}

/// Reasons `run` ends with that are the user's own doing (no resume).
fn user_ended(reason: &str) -> bool {
    reason == "closed by the user" || reason == "closed"
}

/// Run the session; when it is lost (the guest's node failed, the guest
/// moved), re-establish it with the resume grant on whichever node runs
/// the guest now: `ctl` `{"t":"reconnecting","reason"}` while it tries,
/// `{"t":"resumed","session","node"}` when it is back. Ends with
/// `Closed` when the user closes it or it cannot come back.
#[allow(clippy::too_many_arguments)]
async fn supervise(
    s: Options,
    res: net::Resumer,
    mut link: Link,
    grant: Grant,
    mut to: mpsc::UnboundedReceiver<ToSession>,
    mut mic: mpsc::Receiver<MicPacket>,
    from: smpsc::Sender<FromSession>,
    sig: net::Signalling,
) {
    let timeout = Duration::from_millis(s.connect_timeout_ms);
    let print_dir: crate::files::PrintDir =
        std::sync::Arc::new(std::sync::Mutex::new(if s.print_dir.is_empty() {
            std::env::temp_dir().join("horcrux-console-print")
        } else {
            std::path::PathBuf::from(&s.print_dir)
        }));
    let reason = loop {
        let reason = run(
            link,
            &mut to,
            &mut mic,
            from.clone(),
            timeout,
            grant.clone(),
            &print_dir,
        )
        .await;
        if user_ended(&reason) || grant.lock().map(|g| g.is_none()).unwrap_or(true) {
            break reason;
        }
        if from
            .send(FromSession::Ctl(
                json!({"t": "reconnecting", "reason": reason}),
            ))
            .is_err()
        {
            break "closed".into();
        }
        match resume(&s, &res, &grant, &mut to).await {
            Ok(l) => {
                let _ = from.send(FromSession::Ctl(
                    json!({"t": "resumed", "session": l.session, "node": l.node, "path": l.path}),
                ));
                link = l;
            }
            Err(e) => break e,
        }
    };
    // keep the signalling socket until the session ends
    drop(sig);
    let _ = from.send(FromSession::Closed(reason));
}

/// Buy a new ticket with the grant and connect, retrying (backing off to
/// 5 s) until it works, the grant expires, or the node refuses it.
async fn resume(
    s: &Options,
    res: &net::Resumer,
    grant: &Grant,
    to: &mut mpsc::UnboundedReceiver<ToSession>,
) -> Result<Link, String> {
    let mut wait = Duration::from_secs(1);
    let mut last = String::new();
    loop {
        // input typed while the guest is away is dropped; a bye ends it
        while let Ok(m) = to.try_recv() {
            if matches!(m, ToSession::Bye) {
                return Err("closed by the user".into());
            }
        }
        let (g, exp) = grant
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .ok_or("no resume grant")?;
        if chrono_now() > exp {
            return Err(format!(
                "the session could not be re-established in time ({last})"
            ));
        }
        match res
            .post("ticket", json!({"grant": g, "resume": true}))
            .await
        {
            Ok(t) => {
                let ticket = t["ticket"].as_str().unwrap_or_default().to_string();
                let r2 = res.clone();
                match connect(s, &t, |sdp| async move {
                    r2.post("offer", json!({"ticket": ticket, "sdp": sdp}))
                        .await
                        .map(|a| (a, ()))
                        .map_err(|(_, m)| m)
                })
                .await
                {
                    Ok((l, ())) => return Ok(l),
                    Err(e) => last = e,
                }
            }
            // refused or revoked grant, the guest is gone or was stopped
            Err((403, m)) | Err((404, m)) | Err((409, m)) => return Err(m),
            Err((_, m)) => last = m,
        }
        tokio::time::sleep(wait).await;
        wait = (wait.mul_f32(1.5)).min(Duration::from_secs(5));
    }
}

fn chrono_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

async fn run(
    link: Link,
    to: &mut mpsc::UnboundedReceiver<ToSession>,
    mic: &mut mpsc::Receiver<MicPacket>,
    from: smpsc::Sender<FromSession>,
    connect_timeout: Duration,
    grant: Grant,
    print_dir: &crate::files::PrintDir,
) -> String {
    let mut files = crate::files::FileClient::new(print_dir.clone());
    let r = run_link(link, to, mic, &from, connect_timeout, grant, &mut files).await;
    for e in files.fail_all(&format!("the connection ended ({r})")) {
        let _ = from.send(FromSession::File(e));
    }
    r
}

async fn run_link(
    link: Link,
    to: &mut mpsc::UnboundedReceiver<ToSession>,
    mic: &mut mpsc::Receiver<MicPacket>,
    from: &smpsc::Sender<FromSession>,
    connect_timeout: Duration,
    grant: Grant,
    files: &mut crate::files::FileClient,
) -> String {
    let Link {
        mut rtc,
        sock,
        mut turn,
        peers,
        video,
        audio,
        ids,
        relay_only,
        ..
    } = link;
    let local = sock.local_addr().ok();
    let ch_of_peer: HashMap<SocketAddr, u16> = peers.iter().map(|(c, p)| (*p, *c)).collect();
    let mut open: HashMap<ChannelId, String> = HashMap::new();
    let mut seq: u32 = 0;
    let mut mic_seq = 0u32;
    let mut mic_allowed = false;
    let mut buf = vec![0u8; 65536];
    let mut tbuf = vec![0u8; 65536];
    let started = Instant::now();
    let mut connected = false;
    let mut refresh_at = Instant::now() + Duration::from_secs(240);
    // messages for a channel that is not open yet wait here (the hello with
    // the refresh rate is sent before the ctl channel is up)
    let mut pending: Vec<(String, bool, Vec<u8>)> = Vec::new();
    let send = |rtc: &mut Rtc,
                open: &HashMap<ChannelId, String>,
                pending: &mut Vec<(String, bool, Vec<u8>)>,
                label: &str,
                binary: bool,
                data: &[u8]| {
        if let Some((id, _)) = open.iter().find(|(_, l)| l.as_str() == label) {
            // earlier messages of this channel still waiting go first
            let queued = pending.iter().any(|(l, _, _)| l == label);
            if let Some(mut c) = rtc.channel(*id) {
                if !queued && !matches!(c.write(binary, data), Ok(false)) {
                    return;
                }
                // full SCTP buffer: kept and retried, never lost
                pending.push((label.to_string(), binary, data.to_vec()));
                return;
            }
        }
        // input state is only worth its latest value; control messages all
        if label == "ctl" || label == "files" || pending.len() < 64 {
            pending.push((label.to_string(), binary, data.to_vec()));
        }
    };
    let mut usb_allowed = false;
    let mut usb: Option<(ChannelId, crate::usb::Port)> = None;
    let mut usb_open = false;
    let mut usb_pending = None::<Vec<u8>>;
    let usb_error = |msg: &str| {
        let _ = from.send(FromSession::Ctl(json!({"t":"usb-error","message":msg})));
    };
    loop {
        let timeout = loop {
            match rtc.poll_output() {
                Ok(Output::Timeout(t)) => break t,
                Ok(Output::Transmit(t)) => {
                    let via_relay = turn.as_ref().map(|(_, r)| *r == t.source).unwrap_or(false);
                    if via_relay {
                        if let (Some((c, _)), Some(ch)) =
                            (turn.as_ref(), ch_of_peer.get(&t.destination))
                        {
                            let _ = c.send_channel(*ch, &t.contents).await;
                        } else if let Some((c, _)) = turn.as_ref() {
                            let _ = c.send_indication(t.destination, &t.contents).await;
                        }
                    } else {
                        let _ = sock.send_to(&t.contents, t.destination).await;
                    }
                }
                Ok(Output::Event(e)) => match e {
                    Event::Connected => {
                        connected = true;
                        let _ = from.send(FromSession::Connected);
                    }
                    Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                        return "connection lost".into();
                    }
                    Event::MediaData(d) if d.mid == video => {
                        if !d.contiguous {
                            if let Some(s) = rtc.direct_api().stream_rx_by_mid(video, None) {
                                s.request_keyframe(KeyframeRequestKind::Pli);
                            }
                        }
                        if from
                            .send(FromSession::Frame(d.data.to_vec(), Instant::now()))
                            .is_err()
                        {
                            return "closed".into();
                        }
                    }
                    Event::MediaData(d) if Some(d.mid) == audio => {
                        if from
                            .send(FromSession::Audio(d.data.to_vec(), Instant::now()))
                            .is_err()
                        {
                            return "closed".into();
                        }
                    }
                    Event::ChannelOpen(id, label) => {
                        if label == "usb" {
                            usb_open |= usb.as_ref().is_some_and(|(ch, _)| *ch == id);
                            continue;
                        }
                        let mut keep = Vec::new();
                        for (l, b, d) in pending.drain(..) {
                            if l == label {
                                if let Some(mut c) = rtc.channel(id) {
                                    let _ = c.write(b, &d);
                                }
                            } else {
                                keep.push((l, b, d));
                            }
                        }
                        pending = keep;
                        open.insert(id, label);
                    }
                    Event::ChannelClose(id) if usb.as_ref().is_some_and(|(ch, _)| *ch == id) => {
                        usb = None;
                        usb_open = false;
                        usb_pending = None;
                    }
                    Event::ChannelData(d) => {
                        if let Some((id, port)) = usb.as_ref().filter(|(id, _)| *id == d.id) {
                            if !d.binary
                                || d.data.is_empty()
                                || d.data.len() > crate::usb::CHUNK
                                || port.send.try_send(d.data.to_vec()).is_err()
                            {
                                rtc.direct_api().close_data_channel(*id);
                                usb = None;
                                usb_open = false;
                                usb_pending = None;
                                usb_error("USB channel received invalid data or became congested");
                            }
                            continue;
                        }
                        let label = open.get(&d.id).map(String::as_str).unwrap_or("");
                        if label == "files" {
                            let (out, ev) = files.message(&d.data, d.binary);
                            for o in out {
                                match o {
                                    crate::files::Out::Text(t) => send(
                                        &mut rtc,
                                        &open,
                                        &mut pending,
                                        "files",
                                        false,
                                        t.as_bytes(),
                                    ),
                                    crate::files::Out::Data(b) => {
                                        send(&mut rtc, &open, &mut pending, "files", true, &b)
                                    }
                                }
                            }
                            for e in ev {
                                let _ = from.send(FromSession::File(e));
                            }
                            continue;
                        }
                        if let Ok(v) = serde_json::from_slice::<Value>(&d.data) {
                            if label == "ctl" && v["t"] == "hello" {
                                mic_allowed = v["microphone"] == true;
                            }
                            if label == "ctl" && v["t"] == "grant" {
                                note_grant(
                                    &grant,
                                    &json!({"grant": v["grant"], "expires_at": v["expires_at"]}),
                                );
                            }
                            if label == "ctl" && v["t"] == "hello" {
                                usb_allowed = v["usb"].as_bool() == Some(true);
                            }
                            let m = match label {
                                "ctl" => FromSession::Ctl(v),
                                "cursor" => FromSession::Cursor(v),
                                "clip" => FromSession::Clip(v),
                                _ => continue,
                            };
                            let _ = from.send(m);
                        }
                    }
                    _ => {}
                },
                Err(e) => return format!("webrtc: {e}"),
            }
        };
        if !rtc.is_alive() {
            return "connection closed".into();
        }
        if !connected && started.elapsed() > connect_timeout {
            return "no media connection (timeout)".into();
        }
        if let Some((id, _)) = &usb {
            if usb_open {
                if let Some(data) = usb_pending.take() {
                    match rtc.channel(*id).map(|mut ch| ch.write(true, &data)) {
                        Some(Ok(true)) => continue,
                        Some(Ok(false)) => usb_pending = Some(data),
                        _ => {
                            rtc.direct_api().close_data_channel(*id);
                            usb = None;
                            usb_open = false;
                        }
                    }
                }
            }
        }
        let wait = timeout
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(100));
        let turn_conn = turn.as_ref().map(|(c, _)| c);
        tokio::select! {
            data = async {
                match &mut usb {
                    Some((_, port)) if usb_open && usb_pending.is_none() => port.recv.recv().await,
                    _ => std::future::pending().await,
                }
            } => {
                match data {
                    Some(data) if !data.is_empty() && data.len() <= crate::usb::CHUNK => usb_pending = Some(data),
                    _ => {
                        if let Some((id, _)) = usb.take() {
                            rtc.direct_api().close_data_channel(id);
                        }
                        usb_open = false;
                    }
                }
            }
            r = sock.recv_from(&mut buf) => {
                if let (Ok((n, src)), Some(dst)) = (r, local) {
                    if let Ok(contents) = buf[..n].try_into() {
                        let _ = rtc.handle_input(Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source: src, destination: dst, contents }));
                    }
                }
            }
            r = async { match turn_conn { Some(c) => c.recv_raw(&mut tbuf).await, None => std::future::pending().await } } => {
                if let Err(e) = &r {
                    if turn.as_ref().map(|(c, _)| c.transport != Transport::Udp).unwrap_or(false) {
                        // a TCP/TLS relay connection that closed ends the relay path
                        tracing::warn!("relay connection: {e}");
                        if relay_only || !connected {
                            return format!("relay connection lost: {e}");
                        }
                        turn = None;
                        continue;
                    }
                }
                if let (Ok(n), Some((_, relayed))) = (r, turn.as_ref()) {
                    let b = &tbuf[..n];
                    let got = horcrux_turn::stun::parse_channel_data(b)
                        .and_then(|(ch, d)| peers.get(&ch).map(|p| (*p, d.to_vec())))
                        .or_else(|| {
                            let m = horcrux_turn::stun::Message::parse(b).ok()?;
                            (m.method == horcrux_turn::stun::method::DATA && m.class == horcrux_turn::stun::Class::Indication)
                                .then(|| Some((m.get_xor_addr(horcrux_turn::stun::attr::XOR_PEER_ADDRESS)?, m.get(horcrux_turn::stun::attr::DATA)?.to_vec())))?
                        });
                    if let Some((peer, data)) = got {
                        if let Ok(contents) = data.as_slice().try_into() {
                            let _ = rtc.handle_input(Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source: peer, destination: *relayed, contents }));
                        }
                    }
                }
            }
            m = to.recv() => {
                let Some(m) = m else { return "closed".into() };
                match m {
                    ToSession::Key(code, down) => send(&mut rtc, &open, &mut pending, "keys", false, json!({"t": if down {"down"} else {"up"}, "code": code}).to_string().as_bytes()),
                    ToSession::Button(b, down) => send(&mut rtc, &open, &mut pending, "keys", false, json!({"t": "btn", "b": b, "down": down}).to_string().as_bytes()),
                    ToSession::Wheel(dx, dy) => send(&mut rtc, &open, &mut pending, "keys", false, json!({"t": "wheel", "dx": dx, "dy": dy}).to_string().as_bytes()),
                    ToSession::Motion(k, x, y) => { seq = seq.wrapping_add(1); send(&mut rtc, &open, &mut pending, "input", true, &motion_bytes(k, seq, x, y)) }
                    ToSession::Pad(b) => send(&mut rtc, &open, &mut pending, "pad", true, &b),
                    ToSession::Clip(text) => send(&mut rtc, &open, &mut pending, "clip", false, json!({"t": "text", "text": text}).to_string().as_bytes()),
                    ToSession::Ctl(v) => send(&mut rtc, &open, &mut pending, "ctl", false, v.to_string().as_bytes()),
                    ToSession::Files(c) => {
                        let (out, ev) = files.command(c);
                        for o in out {
                            match o {
                                crate::files::Out::Text(t) => send(&mut rtc, &open, &mut pending, "files", false, t.as_bytes()),
                                crate::files::Out::Data(b) => send(&mut rtc, &open, &mut pending, "files", true, &b),
                            }
                        }
                        for e in ev {
                            let _ = from.send(FromSession::File(e));
                        }
                    }
                    ToSession::Usb(request) => {
                        if let Some(port) = request.take() {
                            if usb_allowed && usb.is_none() {
                                let id = rtc.direct_api().create_data_channel(ChannelConfig {
                                    label: "usb".into(),
                                    ordered: true,
                                    reliability: Reliability::Reliable,
                                    negotiated: None,
                                    protocol: String::new(),
                                });
                                usb = Some((id, port));
                            } else {
                                usb_error(if usb_allowed {
                                    "Disconnect the current USB device first"
                                } else {
                                    "This session does not allow USB redirection"
                                });
                            }
                        }
                    }
                    ToSession::Keyframe => {
                        if let Some(s) = rtc.direct_api().stream_rx_by_mid(video, None) {
                            s.request_keyframe(KeyframeRequestKind::Pli);
                        }
                    }
                    ToSession::Bye => {
                        send(&mut rtc, &open, &mut pending, "ctl", false, br#"{"t":"bye"}"#);
                        // let the bye leave before closing
                        let end = Instant::now() + Duration::from_millis(200);
                        while Instant::now() < end {
                            match rtc.poll_output() {
                                Ok(Output::Transmit(t)) => { let _ = sock.send_to(&t.contents, t.destination).await; }
                                Ok(Output::Timeout(_)) | Err(_) => break,
                                _ => {}
                            }
                        }
                        rtc.disconnect();
                        if let Some((c, _)) = turn.as_mut() {
                            // release the relay allocation now
                            let _ = tokio::time::timeout(Duration::from_secs(2), c.refresh(0)).await;
                        }
                        return "closed by the user".into();
                    }
                }
            }
            Some((at, samples)) = mic.recv() => {
                if mic_allowed && at.elapsed() < Duration::from_millis(50) {
                    if let Some(mut channel) = ids.get("audio_in").filter(|id| open.contains_key(id))
                        .and_then(|id| rtc.channel(*id))
                    {
                        let mut data = [0; 4 + MIC_SAMPLES * 2];
                        data[..4].copy_from_slice(&mic_seq.to_le_bytes());
                        for (i, sample) in samples.iter().enumerate() {
                            data[4 + i * 2..6 + i * 2].copy_from_slice(&sample.to_le_bytes());
                        }
                        // Real-time data is dropped when the channel is busy.
                        if channel.buffered_amount() < data.len() * 3 {
                            let _ = channel.write(true, &data);
                        }
                        mic_seq = mic_seq.wrapping_add(1);
                    }
                }
            }
            _ = tokio::time::sleep(wait) => {}
        }
        if Instant::now() >= refresh_at {
            refresh_at = Instant::now() + Duration::from_secs(240);
            if let Some((c, _)) = turn.as_mut() {
                let _ = c.refresh(600).await;
            }
        }
        // messages that waited for room in an open channel, in order
        if !pending.is_empty() {
            let mut keep = Vec::new();
            let mut blocked: Vec<String> = Vec::new();
            for (l, b, d) in pending.drain(..) {
                let id = open.iter().find(|(_, x)| **x == l).map(|(id, _)| *id);
                let sent = !blocked.contains(&l)
                    && id
                        .and_then(|id| rtc.channel(id))
                        .map(|mut c| !matches!(c.write(b, &d), Ok(false)))
                        .unwrap_or(false);
                if !sent {
                    if id.is_some() {
                        blocked.push(l.clone());
                    }
                    keep.push((l, b, d));
                }
            }
            pending = keep;
        }
        if let Err(e) = rtc.handle_input(Input::Timeout(Instant::now())) {
            return format!("webrtc: {e}");
        }
        let _ = ids.len();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn dual_stack_names_try_ipv4_first() {
        let a = |s: &str| s.parse::<std::net::SocketAddr>().unwrap();
        let got = super::order_v4_first(vec![
            a("[2001:db8::1]:443"),
            a("192.0.2.7:443"),
            a("[2001:db8::2]:443"),
            a("192.0.2.8:443"),
            a("192.0.2.7:443"),
        ]);
        assert_eq!(
            got,
            vec![
                a("192.0.2.7:443"),
                a("192.0.2.8:443"),
                a("[2001:db8::1]:443"),
                a("[2001:db8::2]:443")
            ]
        );
        // an IPv6-only node stays reachable
        assert_eq!(
            super::order_v4_first(vec![a("[2001:db8::1]:443")]),
            vec![a("[2001:db8::1]:443")]
        );
    }

    use super::*;

    #[test]
    fn motion_layout_matches_the_web_client() {
        let b = motion_bytes(2, 7, -3, 1000);
        assert_eq!(b.len(), 13);
        assert_eq!(b[0], 2);
        assert_eq!(u32::from_le_bytes(b[1..5].try_into().unwrap()), 7);
        assert_eq!(i32::from_le_bytes(b[5..9].try_into().unwrap()), -3);
        assert_eq!(i32::from_le_bytes(b[9..13].try_into().unwrap()), 1000);
    }
}

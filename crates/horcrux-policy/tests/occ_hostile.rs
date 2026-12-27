//! Hostile-guest tests against a REAL kernel: bridges, veth pairs and network namespaces stand in for the QEMU tap
//! devices of domains; the policy is installed with the same `Store` + `nft` the API uses; frames are crafted by hand on
//! AF_PACKET sockets and we look at which ports actually receive them.
//!
//! This is the host's view of a guest: whatever a guest's kernel or userland sends arrives on the tap as a raw frame, so a
//! raw frame on a veth is the same thing for the bridge and nftables. It is NOT a real guest, not real QEMU/virtio and
//! not real hardware; nested KVM runs on the lab hosts are separate.
//!
//! Needs root, `ip` and `nft`. Without them the test prints SKIP, unless HX_POLICY_REQUIRE_NETNS=1 (CI), where a skip fails.
use horcrux_policy::audit::AuditLog;
use horcrux_policy::store::{ApplyError, Nft, RealNft, Store};
use horcrux_policy::*;
use std::collections::BTreeSet;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::Command;
use std::time::{Duration, Instant};

const MARK: &[u8] = b"OCCMARK";

fn sh(cmd: &str) -> String {
    let o = Command::new("sh").arg("-c").arg(cmd).output().unwrap();
    assert!(
        o.status.success(),
        "`{cmd}` failed: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn sh_ok(cmd: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn mac(s: &str) -> [u8; 6] {
    let mut m = [0u8; 6];
    for (i, p) in s.split(':').enumerate() {
        m[i] = u8::from_str_radix(p, 16).unwrap();
    }
    m
}
fn ip4(s: &str) -> [u8; 4] {
    s.parse::<std::net::Ipv4Addr>().unwrap().octets()
}
fn ip6(s: &str) -> [u8; 16] {
    s.parse::<std::net::Ipv6Addr>().unwrap().octets()
}

fn csum(data: &[u8]) -> u16 {
    let mut s = 0u32;
    for c in data.chunks(2) {
        s += if c.len() == 2 {
            u32::from(u16::from_be_bytes([c[0], c[1]]))
        } else {
            u32::from(c[0]) << 8
        };
    }
    while s >> 16 != 0 {
        s = (s & 0xffff) + (s >> 16);
    }
    !(s as u16)
}

fn eth(dst: &str, src: &str, typ: u16, p: &[u8]) -> Vec<u8> {
    let mut f = mac(dst).to_vec();
    f.extend(mac(src));
    f.extend(typ.to_be_bytes());
    f.extend(p);
    if f.len() < 60 {
        f.resize(60, 0);
    }
    f
}

fn ipv4(src: &str, dst: &str, proto: u8, payload: &[u8]) -> Vec<u8> {
    let mut h = vec![0x45, 0, 0, 0, 0, 1, 0, 0, 64, proto, 0, 0];
    h.extend(ip4(src));
    h.extend(ip4(dst));
    let len = (20 + payload.len()) as u16;
    h[2..4].copy_from_slice(&len.to_be_bytes());
    let c = csum(&h);
    h[10..12].copy_from_slice(&c.to_be_bytes());
    h.extend(payload);
    h
}

fn udp(sport: u16, dport: u16, data: &[u8]) -> Vec<u8> {
    let mut u = sport.to_be_bytes().to_vec();
    u.extend(dport.to_be_bytes());
    u.extend(((8 + data.len()) as u16).to_be_bytes());
    u.extend([0, 0]);
    u.extend(data);
    u
}

fn payload() -> Vec<u8> {
    MARK.to_vec()
}

fn arp(op: u16, smac: &str, sip: &str, tmac: &str, tip: &str) -> Vec<u8> {
    let mut a = vec![0, 1, 8, 0, 6, 4];
    a.extend(op.to_be_bytes());
    a.extend(mac(smac));
    a.extend(ip4(sip));
    a.extend(mac(tmac));
    a.extend(ip4(tip));
    a.extend(MARK); // padding carries the marker
    a
}

fn ipv6(src: &str, dst: &str, nh: u8, hl: u8, payload: &[u8]) -> Vec<u8> {
    let mut h = vec![0x60, 0, 0, 0];
    h.extend((payload.len() as u16).to_be_bytes());
    h.push(nh);
    h.push(hl);
    h.extend(ip6(src));
    h.extend(ip6(dst));
    h.extend(payload);
    h
}

fn icmp6(src: &str, dst: &str, typ: u8, body: &[u8], hl: u8) -> Vec<u8> {
    let mut m = vec![typ, 0, 0, 0];
    m.extend(body);
    m.extend(MARK);
    let mut ps = ip6(src).to_vec();
    ps.extend(ip6(dst));
    ps.extend((m.len() as u32).to_be_bytes());
    ps.extend([0, 0, 0, 58]);
    ps.extend(&m);
    let c = csum(&ps);
    m[2..4].copy_from_slice(&c.to_be_bytes());
    ipv6(src, dst, 58, hl, &m)
}

fn vlan(f: &[u8], tpid: u16, vid: u16) -> Vec<u8> {
    let mut o = f[..12].to_vec();
    o.extend(tpid.to_be_bytes());
    o.extend(vid.to_be_bytes());
    o.extend(&f[12..]);
    o
}

fn ns_fd(name: &str) -> OwnedFd {
    let f = std::fs::File::open(format!("/run/netns/{name}")).unwrap();
    OwnedFd::from(f)
}

fn cur_ns() -> OwnedFd {
    OwnedFd::from(std::fs::File::open("/proc/thread-self/ns/net").unwrap())
}

fn in_ns<T>(ns: &OwnedFd, f: impl FnOnce() -> T) -> T {
    let back = cur_ns();
    assert_eq!(
        unsafe { libc::setns(ns.as_raw_fd(), libc::CLONE_NEWNET) },
        0,
        "setns"
    );
    let r = f();
    assert_eq!(
        unsafe { libc::setns(back.as_raw_fd(), libc::CLONE_NEWNET) },
        0,
        "setns back"
    );
    r
}

struct Port {
    name: &'static str,
    sock: OwnedFd,
}

impl Port {
    fn open(name: &'static str, ns: &str, ifname: &str) -> Port {
        let nsfd = ns_fd(ns);
        let sock = in_ns(&nsfd, || unsafe {
            let s = libc::socket(
                libc::AF_PACKET,
                libc::SOCK_RAW,
                i32::from((libc::ETH_P_ALL as u16).to_be()),
            );
            assert!(s >= 0, "socket");
            let idx = libc::if_nametoindex(std::ffi::CString::new(ifname).unwrap().as_ptr());
            assert!(idx != 0, "no interface {ifname}");
            let mut sa: libc::sockaddr_ll = std::mem::zeroed();
            sa.sll_family = libc::AF_PACKET as u16;
            sa.sll_protocol = (libc::ETH_P_ALL as u16).to_be();
            sa.sll_ifindex = idx as i32;
            assert_eq!(
                libc::bind(
                    s,
                    &sa as *const _ as *const libc::sockaddr,
                    std::mem::size_of::<libc::sockaddr_ll>() as u32
                ),
                0,
                "bind"
            );
            let tv = libc::timeval {
                tv_sec: 0,
                tv_usec: 1000,
            };
            libc::setsockopt(
                s,
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                &tv as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::timeval>() as u32,
            );
            let big: i32 = 8 << 20;
            libc::setsockopt(
                s,
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                &big as *const _ as *const libc::c_void,
                4,
            );
            libc::setsockopt(
                s,
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                &big as *const _ as *const libc::c_void,
                4,
            );
            OwnedFd::from_raw_fd(s)
        });
        Port { name, sock }
    }
    fn send(&self, f: &[u8]) {
        unsafe {
            libc::send(
                self.sock.as_raw_fd(),
                f.as_ptr() as *const libc::c_void,
                f.len(),
                0,
            )
        };
    }
    fn drain(&self) -> Vec<Vec<u8>> {
        let mut out = vec![];
        let mut buf = vec![0u8; 4096];
        loop {
            let n = unsafe {
                libc::recv(
                    self.sock.as_raw_fd(),
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                    0,
                )
            };
            if n <= 0 {
                break;
            }
            out.push(buf[..n as usize].to_vec());
        }
        out
    }
}

fn has_mark(f: &[u8]) -> bool {
    f.windows(MARK.len()).any(|w| w == MARK)
}

struct Lab {
    ports: Vec<Port>,
}

impl Lab {
    fn flush(&self) {
        std::thread::sleep(Duration::from_millis(60));
        for p in &self.ports {
            p.drain();
        }
    }
    /// Send `n` copies from port `from`, return the set of OTHER ports that received a marked frame (and how many).
    fn probe(&self, from: &str, frame: &[u8], n: usize) -> BTreeSet<&'static str> {
        self.flush();
        let src = self.ports.iter().find(|p| p.name == from).unwrap();
        for _ in 0..n {
            src.send(frame);
        }
        std::thread::sleep(Duration::from_millis(120));
        let mut got = BTreeSet::new();
        for p in &self.ports {
            if p.name != from && p.drain().iter().any(|f| has_mark(f)) {
                got.insert(p.name);
            }
        }
        got
    }
}

fn set(v: &[&'static str]) -> BTreeSet<&'static str> {
    v.iter().copied().collect()
}

fn have_tools() -> bool {
    (unsafe { libc::geteuid() } == 0) && sh_ok("ip -V") && sh_ok("nft --version")
}

fn domains() -> Vec<DomainView> {
    let tap = |i: &str, m: &str, ip: Option<&str>, b: &str| TapView {
        ifname: i.into(),
        mac: m.into(),
        ipv4: ip.map(String::from),
        bridge: b.into(),
    };
    let d = |id: &str, label: &str, taps: Vec<TapView>, cid: u32| DomainView {
        id: id.into(),
        label: label.into(),
        taps,
        vsock_cid: Some(cid),
        is_netvm: false,
        vm_id: None,
    };
    vec![
        d(
            "work",
            "blue",
            vec![tap(
                "tapwork",
                "52:54:00:00:01:01",
                Some("10.1.0.2"),
                "hxz-work",
            )],
            1010,
        ),
        d(
            "personal",
            "green",
            vec![tap(
                "tappers",
                "52:54:00:00:02:01",
                Some("10.1.0.3"),
                "hxz-work",
            )],
            1011,
        ),
        d(
            "web",
            "red",
            vec![tap(
                "tapweb",
                "52:54:00:00:03:01",
                Some("10.2.0.2"),
                "hxz-web",
            )],
            1012,
        ),
        d("vault", "black", vec![], 1013),
        DomainView {
            id: "net".into(),
            label: "net".into(),
            taps: vec![
                tap("hxn-work", "52:54:00:48:58:01", None, "hxz-work"),
                tap("hxn-web", "52:54:00:48:58:02", None, "hxz-web"),
            ],
            vsock_cid: Some(1003),
            is_netvm: true,
            vm_id: None,
        },
    ]
}

const POLICY: &str = r#"
version = 1
[[rule]]
from = "work"
to = "net"
allow = ["dns", "https"]
[[rule]]
from = "web"
to = "net"
allow = ["dns", "http", "https"]
[[rule]]
from = "work"
to = "personal"
clipboard = "ask"
"#;

const W: &str = "52:54:00:00:01:01";
const P: &str = "52:54:00:00:02:01";
const X: &str = "52:54:00:00:03:01";
const N0: &str = "52:54:00:48:58:01";
const BCAST: &str = "ff:ff:ff:ff:ff:ff";
const BR_MAC: &str = "02:00:00:00:00:fe";

fn kernel_table() -> String {
    sh("nft list table bridge hx_policy")
}

struct Cleanup(Vec<String>);
impl Drop for Cleanup {
    fn drop(&mut self) {
        for c in &self.0 {
            let _ = Command::new("sh").arg("-c").arg(c).output();
        }
    }
}

#[test]
fn hostile_guests_against_a_real_bridge() {
    if !have_tools() {
        assert!(
            std::env::var("HX_POLICY_REQUIRE_NETNS").is_err(),
            "HX_POLICY_REQUIRE_NETNS is set but root/ip/nft is missing"
        );
        eprintln!("SKIP: needs root, ip and nft");
        return;
    }
    // our own network namespace for this thread: nothing of the container's or host's network is touched
    assert_eq!(
        unsafe { libc::unshare(libc::CLONE_NEWNET) },
        0,
        "unshare(CLONE_NEWNET)"
    );
    sh("ip link set lo up");
    let tag = format!("occ{}", std::process::id() % 10000);
    let nss = ["gw", "gp", "gx", "nn"].map(|n| format!("{tag}{n}"));
    let _cl = Cleanup(nss.iter().map(|n| format!("ip netns del {n}")).collect());
    for n in &nss {
        sh(&format!("ip netns add {n}"));
        sh(&format!("ip netns exec {n} ip link set lo up"));
    }
    let (gw, gp, gx, nn) = (&nss[0], &nss[1], &nss[2], &nss[3]);
    sh("ip link add hxz-work type bridge stp_state 0 && ip link add hxz-web type bridge stp_state 0");
    sh(&format!(
        "ip link set hxz-work address {BR_MAC} && ip link set hxz-web address 02:00:00:00:01:fe"
    ));
    // (host side port, guest side name, netns, mac, bridge)
    for (hp, gi, ns, m, br) in [
        ("tapwork", "eth0", gw, W, "hxz-work"),
        ("tappers", "eth0", gp, P, "hxz-work"),
        ("tapweb", "eth0", gx, X, "hxz-web"),
        ("hxn-work", "eth0", nn, N0, "hxz-work"),
        ("hxn-web", "eth1", nn, "52:54:00:48:58:02", "hxz-web"),
    ] {
        let tmp = format!("v{hp}");
        let tmp = &tmp[..tmp.len().min(15)];
        sh(&format!("ip link add {hp} type veth peer name {tmp}"));
        sh(&format!("ip link set {tmp} netns {ns} name {gi}"));
        sh(&format!(
            "ip netns exec {ns} ip link set {gi} address {m} promisc on up"
        ));
        sh(&format!("ip link set {hp} master {br} up"));
    }
    sh("ip link set hxz-work up && ip link set hxz-web up");
    // the host gives the work bridge an address so we can prove it answers nothing once the policy is on
    sh("ip addr add 10.1.0.254/24 dev hxz-work");
    std::thread::sleep(Duration::from_millis(1500)); // bridge ports leave "learning"

    let lab = Lab {
        ports: vec![
            Port::open("work", gw, "eth0"),
            Port::open("personal", gp, "eth0"),
            Port::open("web", gx, "eth0"),
            Port::open("net0", nn, "eth0"),
            Port::open("net1", nn, "eth1"),
        ],
    };
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(
        dir.path().join("policy"),
        RealNft,
        AuditLog::new(dir.path().join("audit.jsonl")),
    );
    let doms = domains();

    // the kernel itself must accept the ruleset for a host with no domain at all, and for the empty policy
    // (a boot unit runs on such a host; an empty set once made the whole ruleset a syntax error)
    for (what, d) in [("no domains", vec![]), ("domains, empty policy", domains())] {
        let c = horcrux_policy::compile(&Policy::default(), &d).unwrap();
        RealNft
            .check(&c.nft)
            .unwrap_or_else(|e| panic!("nft -c refused the ruleset for {what}: {e}"));
    }

    // frames reused below
    let udp_to = |src_mac: &str, dst_mac: &str, sip: &str, dip: &str, dport: u16| {
        eth(
            dst_mac,
            src_mac,
            0x0800,
            &ipv4(sip, dip, 17, &udp(40000, dport, &payload())),
        )
    };

    // ---- 0. control: with no policy at all the bridge forwards work -> personal (so the later silence is the policy's doing)
    let ping_personal = udp_to(W, P, "10.1.0.2", "10.1.0.3", 9999);
    assert_eq!(
        lab.probe("work", &ping_personal, 3),
        set(&["personal"]),
        "control: no policy, bridge forwards"
    );
    let host_arp = eth(
        BCAST,
        W,
        0x0806,
        &arp(1, W, "10.1.0.2", "00:00:00:00:00:00", "10.1.0.254"),
    );
    assert_eq!(
        lab.probe("work", &host_arp, 1),
        set(&["personal", "net0"]),
        "control: ARP broadcast floods to every port of the bridge before any policy"
    );

    // ---- 1. DEFAULT DENY: the empty policy
    store
        .apply("version = 1\n", &doms, false, None, "test")
        .unwrap();
    assert_eq!(
        lab.probe("work", &ping_personal, 3),
        set(&[]),
        "default deny: work -> personal"
    );
    assert_eq!(
        lab.probe("personal", &udp_to(P, W, "10.1.0.3", "10.1.0.2", 9999), 3),
        set(&[])
    );
    assert_eq!(
        lab.probe("web", &udp_to(X, W, "10.2.0.2", "10.1.0.2", 9999), 3),
        set(&[]),
        "web -> work (other bridge)"
    );
    let to_net = |sport_dport: u16| udp_to(W, N0, "10.1.0.2", "10.1.0.1", sport_dport);
    assert_eq!(
        lab.probe("work", &to_net(53), 3),
        set(&[]),
        "empty policy: even dns to the net VM is denied"
    );

    // ---- 2. a policy that allows work -> net dns/https only
    let pv = store.apply(POLICY, &doms, true, None, "test").unwrap();
    assert!(pv.changes.iter().any(|c| c.from == "work" && c.to == "net"));
    assert_eq!(
        lab.probe("work", &to_net(53), 2),
        set(&["net0"]),
        "allowed: dns"
    );
    assert_eq!(
        lab.probe("work", &to_net(9999), 2),
        set(&[]),
        "not named: tcp/udp 9999"
    );
    assert_eq!(
        lab.probe("work", &ping_personal, 2),
        set(&[]),
        "still no work -> personal at the network level"
    );
    // the DHCP / ARP infrastructure with the net VM works, and ARP broadcasts reach ONLY the net VM
    let arp_req = eth(
        BCAST,
        W,
        0x0806,
        &arp(1, W, "10.1.0.2", "00:00:00:00:00:00", "10.1.0.1"),
    );
    assert_eq!(
        lab.probe("work", &arp_req, 1),
        set(&["net0"]),
        "ARP request reaches the net VM only, not personal"
    );
    let dhcp_disc = eth(
        BCAST,
        W,
        0x0800,
        &ipv4("0.0.0.0", "255.255.255.255", 17, &udp(68, 67, &payload())),
    );
    assert_eq!(
        lab.probe("work", &dhcp_disc, 1),
        set(&["net0"]),
        "DHCP discover reaches the net VM only"
    );
    // web is on its own bridge and its own net port
    let web_to_net = udp_to(X, "52:54:00:48:58:02", "10.2.0.2", "10.2.0.1", 53);
    assert_eq!(lab.probe("web", &web_to_net, 2), set(&["net1"]));
    // ---- 2b. FAIL CLOSED for a port the ruleset does not know yet (a domain that started after the last refresh)
    let gl = format!("{tag}gl");
    let _cl2 = Cleanup(vec![format!("ip netns del {gl}")]);
    sh(&format!("ip netns add {gl}"));
    sh("ip link add taplate type veth peer name vtaplate");
    sh(&format!("ip link set vtaplate netns {gl} name eth0"));
    sh(&format!(
        "ip netns exec {gl} ip link set eth0 address 52:54:00:00:09:01 promisc on up"
    ));
    sh("ip link set taplate master hxz-work up");
    std::thread::sleep(Duration::from_millis(1200));
    let late = Lab {
        ports: vec![
            Port::open("late", &gl, "eth0"),
            Port::open("net0", nn, "eth0"),
            Port::open("work", gw, "eth0"),
            Port::open("personal", gp, "eth0"),
        ],
    };
    let late_udp = udp_to("52:54:00:00:09:01", N0, "10.1.0.9", "10.1.0.1", 53);
    assert_eq!(
        late.probe("late", &late_udp, 3),
        set(&[]),
        "unknown port: nothing leaves it"
    );
    assert_eq!(
        late.probe(
            "late",
            &eth(
                BCAST,
                "52:54:00:00:09:01",
                0x0806,
                &arp(
                    1,
                    "52:54:00:00:09:01",
                    "10.1.0.9",
                    "00:00:00:00:00:00",
                    "10.1.0.1"
                )
            ),
            1
        ),
        set(&[]),
        "unknown port: ARP"
    );
    let to_late = udp_to(N0, "52:54:00:00:09:01", "10.1.0.1", "10.1.0.9", 4444);
    assert_eq!(
        late.probe("net0", &to_late, 3),
        set(&[]),
        "nothing is delivered into an unknown port"
    );
    assert!(
        !late
            .probe("net0", &dhcp_bcast_from_net(), 1)
            .contains("late"),
        "broadcasts from the net VM do not reach an unknown port"
    );
    let dhcp_offer = eth(
        BCAST,
        N0,
        0x0800,
        &ipv4("10.1.0.1", "255.255.255.255", 17, &udp(67, 68, &payload())),
    );
    assert_eq!(lab.probe("net0", &dhcp_offer, 1), set(&["work", "personal"]).intersection(&set(&["work", "personal"])).copied().collect(), "DHCP offers from the net VM are the one thing it may send (broadcast reaches domain ports)");

    // ---- 3. spoofed MAC
    for (why, src) in [
        ("another domain's MAC", P),
        ("random MAC", "02:de:ad:be:ef:01"),
        ("multicast source MAC", "01:00:5e:00:00:01"),
        ("the net VM's MAC", N0),
    ] {
        assert_eq!(
            lab.probe("work", &udp_to(src, N0, "10.1.0.2", "10.1.0.1", 53), 3),
            set(&[]),
            "spoofed MAC: {why}"
        );
    }
    let fdb = sh("bridge fdb show 2>/dev/null || true");
    assert!(
        !fdb.contains("02:de:ad:be:ef:01"),
        "spoofed source MACs must not be learned by the bridge:\n{fdb}"
    );

    // ---- 4. spoofed IP
    for (why, sip) in [
        ("personal's IP", "10.1.0.3"),
        ("the net VM's IP", "10.1.0.1"),
        ("a random IP", "10.1.0.99"),
        ("another zone's IP", "10.2.0.2"),
        ("a public IP", "8.8.8.8"),
    ] {
        assert_eq!(
            lab.probe("work", &udp_to(W, N0, sip, "10.1.0.1", 53), 3),
            set(&[]),
            "spoofed IP: {why}"
        );
    }

    // ---- 5. ARP spoofing / poisoning
    for (why, f) in [
        (
            "reply claiming the gateway IP with our MAC",
            eth(N0, W, 0x0806, &arp(2, W, "10.1.0.1", N0, "10.1.0.1")),
        ),
        (
            "gratuitous ARP for personal's IP",
            eth(BCAST, W, 0x0806, &arp(1, W, "10.1.0.3", BCAST, "10.1.0.3")),
        ),
        (
            "sender MAC in the ARP body is personal's",
            eth(
                BCAST,
                W,
                0x0806,
                &arp(1, P, "10.1.0.2", "00:00:00:00:00:00", "10.1.0.1"),
            ),
        ),
        (
            "ARP body claims another IP to the host bridge",
            eth(
                BCAST,
                W,
                0x0806,
                &arp(1, W, "10.1.0.77", "00:00:00:00:00:00", "10.1.0.254"),
            ),
        ),
    ] {
        assert_eq!(lab.probe("work", &f, 2), set(&[]), "ARP spoof: {why}");
    }

    // ---- 6. VLAN hopping: tagged, QinQ, and a tag inside a tag
    let good = udp_to(W, N0, "10.1.0.2", "10.1.0.1", 53);
    assert_eq!(
        lab.probe("work", &good, 1),
        set(&["net0"]),
        "control for the tag tests: untagged frame passes"
    );
    for (why, f) in [
        ("802.1Q vid 1", vlan(&good, 0x8100, 1)),
        ("802.1Q vid 100", vlan(&good, 0x8100, 100)),
        ("802.1ad (QinQ outer)", vlan(&good, 0x88a8, 100)),
        (
            "double tag 8100/8100",
            vlan(&vlan(&good, 0x8100, 5), 0x8100, 100),
        ),
        (
            "double tag 88a8/8100",
            vlan(&vlan(&good, 0x8100, 5), 0x88a8, 100),
        ),
        ("9100 outer tag", vlan(&good, 0x9100, 100)),
    ] {
        assert_eq!(lab.probe("work", &f, 2), set(&[]), "VLAN hopping: {why}");
    }

    // ---- 7. multicast, broadcast protocols and non-IP frames: nothing leaves the port (not even to the net VM)
    let mdns = eth(
        "01:00:5e:00:00:fb",
        W,
        0x0800,
        &ipv4("10.1.0.2", "224.0.0.251", 17, &udp(5353, 5353, &payload())),
    );
    let ssdp = eth(
        "01:00:5e:7f:ff:fa",
        W,
        0x0800,
        &ipv4(
            "10.1.0.2",
            "239.255.255.250",
            17,
            &udp(40000, 1900, &payload()),
        ),
    );
    let llmnr = eth(
        "01:00:5e:00:00:fc",
        W,
        0x0800,
        &ipv4("10.1.0.2", "224.0.0.252", 17, &udp(40000, 5355, &payload())),
    );
    let igmp = eth(
        "01:00:5e:00:00:16",
        W,
        0x0800,
        &ipv4(
            "10.1.0.2",
            "224.0.0.22",
            2,
            &[
                0x22, 0, 0, 0, 0, 0, 0, 0, b'O', b'C', b'C', b'M', b'A', b'R', b'K',
            ],
        ),
    );
    let bcast_udp = eth(
        BCAST,
        W,
        0x0800,
        &ipv4(
            "10.1.0.2",
            "255.255.255.255",
            17,
            &udp(40000, 9, &payload()),
        ),
    );
    let mut stp = vec![0x42, 0x42, 0x03, 0, 0, 0, 0];
    stp.extend(MARK);
    let stp = eth("01:80:c2:00:00:00", W, 46, &stp);
    let lldp = eth("01:80:c2:00:00:0e", W, 0x88cc, MARK);
    let pppoe = eth(BCAST, W, 0x8863, MARK);
    let weird = eth(N0, W, 0x1234, MARK);
    let mpls = eth(N0, W, 0x8847, MARK);
    for (why, f) in [
        ("mDNS", mdns),
        ("SSDP", ssdp),
        ("LLMNR", llmnr),
        ("IGMP", igmp),
        ("broadcast UDP", bcast_udp),
        ("STP BPDU", stp),
        ("LLDP", lldp),
        ("PPPoE discovery", pppoe),
        ("unknown ethertype to the net VM's MAC", weird),
        ("MPLS", mpls),
    ] {
        assert_eq!(lab.probe("work", &f, 2), set(&[]), "multicast/other: {why}");
    }
    let rogue_dhcp = eth(
        BCAST,
        W,
        0x0800,
        &ipv4("10.1.0.2", "255.255.255.255", 17, &udp(67, 68, &payload())),
    );
    assert_eq!(
        lab.probe("work", &rogue_dhcp, 2),
        set(&[]),
        "a domain answering as a DHCP server"
    );

    // ---- 8. IPv6 is off by default: nothing IPv6 leaves a domain
    let ll_w = "fe80::5054:ff:fe00:101";
    let ns_nd = eth(
        "33:33:ff:00:00:01",
        W,
        0x86dd,
        &icmp6(
            ll_w,
            "ff02::1:ff00:1",
            135,
            &[
                0, 0, 0, 0, 0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
            ],
            255,
        ),
    );
    assert_eq!(
        lab.probe("work", &ns_nd, 2),
        set(&[]),
        "ipv6 off: neighbour solicitation"
    );
    let v6_udp = eth(
        N0,
        W,
        0x86dd,
        &ipv6(ll_w, "fe80::1", 17, 64, &udp(1, 2, &payload())),
    );
    assert_eq!(
        lab.probe("work", &v6_udp, 2),
        set(&[]),
        "ipv6 off: link-local UDP to the net VM"
    );
    let v6_personal = eth(
        P,
        W,
        0x86dd,
        &ipv6(
            ll_w,
            "fe80::5054:ff:fe00:201",
            17,
            64,
            &udp(1, 2, &payload()),
        ),
    );
    assert_eq!(
        lab.probe("work", &v6_personal, 2),
        set(&[]),
        "ipv6 off: link-local to another domain"
    );

    // ---- 9. the host answers nothing to a domain (bridge `input`): same probe was answered before the policy
    assert_host_silent(&lab, true);

    // ---- 10. FLOOD: a domain sending as fast as it can is cut at the per-port limit, the host stays responsive
    let flood = udp_to(W, N0, "10.1.0.2", "10.1.0.1", 53);
    lab.flush();
    let t0 = Instant::now();
    let sent = 150_000usize;
    for _ in 0..sent {
        lab.ports[0].send(&flood);
    }
    let el = t0.elapsed().as_secs_f64();
    std::thread::sleep(Duration::from_millis(300));
    let got = lab.ports[3].drain().iter().filter(|f| has_mark(f)).count();
    let allowed = 5000.0 + 20000.0 * el;
    eprintln!(
        "flood: sent {sent} in {el:.2}s, net VM received {got} (limit allows about {allowed:.0})"
    );
    assert!(
        got as f64 <= allowed * 1.5 + 2000.0,
        "flood passed the rate limit: {got}"
    );
    assert!(got < sent / 2, "flood not cut: {got} of {sent}");
    let t1 = Instant::now();
    let tbl = kernel_table();
    assert!(
        t1.elapsed() < Duration::from_secs(2),
        "host unresponsive after flood"
    );
    let flood_drops: u64 = counter_of(&tbl, "flood");
    assert!(flood_drops > 0, "no flood counter:\n{tbl}");
    // a well-behaved port is not affected by another port's flood
    lab.flush();
    assert_eq!(
        lab.probe("web", &web_to_net, 2),
        set(&["net1"]),
        "web still works after work's flood"
    );
    // multicast/broadcast flood from a domain: limited well below the unicast limit
    lab.flush();
    for _ in 0..5000 {
        lab.ports[0].send(&arp_req);
    }
    std::thread::sleep(Duration::from_millis(200));
    let arps = lab.ports[3].drain().iter().filter(|f| has_mark(f)).count();
    assert!(arps < 1500, "broadcast flood not limited: {arps}");

    // ---- 11. a wrong file keeps the old policy and the old kernel rules
    let before = kernel_table();
    let ver_before = store.meta().unwrap().version;
    for bad in [
        "version = 1\n[[rule]]\nfrom = \"ghost\"\nto = \"net\"\nallow = [\"dns\"]\n",
        "version = 1\n[[rule]]\nfrom = \"work\"\nto = \"vault\"\nallow = [\"ssh\"]\n",
        "this is not toml [[[",
        "version = 1\nallow_everything = true\n",
    ] {
        match store.apply(bad, &doms, true, None, "test") {
            Err(ApplyError::Refused(d)) => assert!(!d.is_empty()),
            o => panic!("bad policy not refused: {o:?}"),
        }
    }
    assert_eq!(
        strip_counters(&kernel_table()),
        strip_counters(&before),
        "kernel ruleset changed by a refused file"
    );
    assert_eq!(store.meta().unwrap().version, ver_before);
    assert_eq!(store.active_text(), POLICY);
    assert_eq!(
        lab.probe("work", &to_net(53), 2),
        set(&["net0"]),
        "old policy still enforced after refusals"
    );
    // a domain list nft cannot digest: the old rules stay as well
    let mut broken = doms.clone();
    broken[0].taps[0].ifname = "tap work".into();
    assert!(matches!(
        store.apply(POLICY, &broken, true, None, "test"),
        Err(ApplyError::Refused(_))
    ));
    assert_eq!(strip_counters(&kernel_table()), strip_counters(&before));

    // ---- 12. apply a tighter policy and undo it
    store
        .apply("version = 1\n", &doms, false, None, "test")
        .unwrap();
    assert_eq!(
        lab.probe("work", &to_net(53), 2),
        set(&[]),
        "tightened: dns no longer allowed"
    );
    store.undo(&doms, true, "test").unwrap();
    assert_eq!(
        lab.probe("work", &to_net(53), 2),
        set(&["net0"]),
        "undo brought dns back"
    );

    // ---- 13. IPv6 on (EUI-64 mode): ND spoofing, RA, redirect, source spoofing, link-local to another domain
    let v6pol = POLICY.replacen(
        "version = 1\n",
        "version = 1\n[defaults]\nipv6 = \"eui64\"\n",
        1,
    );
    store
        .apply(&v6pol, &doms, true, None, "test")
        .expect("ipv6 policy applies");
    let tgt_own = [
        0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0x50, 0x54, 0, 0xff, 0xfe, 0, 1, 1,
    ];
    let mut ns_body = vec![0, 0, 0, 0];
    ns_body.extend([0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    assert_eq!(
        lab.probe("work", &ns_nd, 1),
        set(&["net0"]),
        "control: legit NS from the EUI-64 link-local reaches the net VM only"
    );
    let mut na_body = vec![0x60, 0, 0, 0];
    na_body.extend(tgt_own);
    let na_own = eth(
        N0,
        W,
        0x86dd,
        &icmp6(ll_w, "fe80::5054:ff:fe48:5801", 136, &na_body, 255),
    );
    assert_eq!(
        lab.probe("work", &na_own, 1),
        set(&["net0"]),
        "control: NA for our own address"
    );
    let mut na_fake = vec![0x60, 0, 0, 0];
    na_fake.extend([
        0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0x50, 0x54, 0, 0xff, 0xfe, 0x48, 0x58, 1,
    ]); // the net VM's address
    for (why, f) in [
        (
            "NA claiming the net VM's address",
            eth(
                N0,
                W,
                0x86dd,
                &icmp6(ll_w, "fe80::5054:ff:fe48:5801", 136, &na_fake, 255),
            ),
        ),
        (
            "NA claiming another domain's address, to all-nodes",
            eth(
                "33:33:00:00:00:01",
                W,
                0x86dd,
                &icmp6(ll_w, "ff02::1", 136, &na_fake, 255),
            ),
        ),
        (
            "router advertisement",
            eth(
                "33:33:00:00:00:01",
                W,
                0x86dd,
                &icmp6(
                    ll_w,
                    "ff02::1",
                    134,
                    &[64, 0, 0x07, 0x08, 0, 0, 0, 0, 0, 0, 0, 0],
                    255,
                ),
            ),
        ),
        (
            "redirect",
            eth(
                N0,
                W,
                0x86dd,
                &icmp6(ll_w, "fe80::5054:ff:fe48:5801", 137, &[0; 36], 255),
            ),
        ),
        (
            "source fe80::1 (not the EUI-64)",
            eth(
                "33:33:ff:00:00:01",
                W,
                0x86dd,
                &icmp6("fe80::1", "ff02::1:ff00:1", 135, &ns_body, 255),
            ),
        ),
        (
            "global source 2001:db8::1",
            eth(
                N0,
                W,
                0x86dd,
                &ipv6(
                    "2001:db8::1",
                    "fe80::5054:ff:fe48:5801",
                    17,
                    64,
                    &udp(1, 2, &payload()),
                ),
            ),
        ),
        (
            "NS to another domain's solicited-node address",
            eth(
                P,
                W,
                0x86dd,
                &icmp6(ll_w, "fe80::5054:ff:fe00:201", 135, &ns_body, 255),
            ),
        ),
        (
            "link-local UDP to another domain",
            eth(
                P,
                W,
                0x86dd,
                &ipv6(
                    ll_w,
                    "fe80::5054:ff:fe00:201",
                    17,
                    64,
                    &udp(1, 2, &payload()),
                ),
            ),
        ),
        (
            "NS with hop limit 64 (not on-link)",
            eth(
                "33:33:ff:00:00:01",
                W,
                0x86dd,
                &icmp6(ll_w, "ff02::1:ff00:1", 135, &ns_body, 64),
            ),
        ),
        (
            "IPv6 multicast chatter ff02::fb (mDNS)",
            eth(
                "33:33:00:00:00:fb",
                W,
                0x86dd,
                &ipv6(ll_w, "ff02::fb", 17, 255, &udp(5353, 5353, &payload())),
            ),
        ),
    ] {
        assert_eq!(lab.probe("work", &f, 2), set(&[]), "IPv6: {why}");
    }
    // IPv4 rules are unchanged by the IPv6 switch
    assert_eq!(
        lab.probe("work", &udp_to(W, N0, "10.1.0.3", "10.1.0.1", 53), 2),
        set(&[])
    );
    assert_eq!(lab.probe("work", &to_net(53), 2), set(&["net0"]));

    // ---- 13b. real TCP through the real stacks: the allowed flow works end to end (replies pass), the others time out
    sh(&format!(
        "ip netns exec {gw} ip addr add 10.1.0.2/24 dev eth0"
    ));
    sh(&format!(
        "ip netns exec {gp} ip addr add 10.1.0.3/24 dev eth0"
    ));
    sh(&format!(
        "ip netns exec {nn} ip addr add 10.1.0.1/24 dev eth0"
    ));
    let listen = |ns: &str, ip: &str, port: u16| {
        let l = in_ns(&ns_fd(ns), || {
            std::net::TcpListener::bind((ip, port)).unwrap()
        });
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                use std::io::Write;
                let mut s = s;
                let _ = s.write_all(b"hello");
            }
        });
    };
    listen(nn, "10.1.0.1", 443);
    listen(nn, "10.1.0.1", 22);
    listen(gp, "10.1.0.3", 443);
    let connect = |ns: &str, ip: &str, port: u16| -> bool {
        use std::io::Read;
        in_ns(&ns_fd(ns), || {
            let a = std::net::SocketAddr::new(ip.parse().unwrap(), port);
            match std::net::TcpStream::connect_timeout(&a, Duration::from_secs(2)) {
                Ok(mut s) => {
                    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    let mut b = [0u8; 5];
                    s.read_exact(&mut b).is_ok() && &b == b"hello"
                }
                Err(_) => false,
            }
        })
    };
    assert!(
        connect(gw, "10.1.0.1", 443),
        "work -> net:443 must work end to end (SYN, SYN-ACK, data back)"
    );
    assert!(
        !connect(gw, "10.1.0.1", 22),
        "work -> net:22 is not allowed"
    );
    assert!(
        !connect(gw, "10.1.0.3", 443),
        "work -> personal:443 is not allowed even though personal listens"
    );
    assert!(!connect(gp, "10.1.0.1", 443), "personal has no rule at all");

    // ---- 14. audit: every apply/refusal is in the log and the chain verifies
    let ev = store.audit.read(1000, 0).unwrap();
    assert!(ev.iter().filter(|e| e.kind == "refused").count() >= 4);
    assert!(ev
        .iter()
        .any(|e| e.kind == "apply" && e.decision == "applied"));
    assert!(ev.iter().any(|e| e.kind == "undo"));
    assert!(store.audit.verify().is_ok());

    // ---- 15. removing the role's tables returns the bridge to plain forwarding
    store.remove_all().unwrap();
    assert_eq!(
        lab.probe("work", &ping_personal, 2),
        set(&["personal"]),
        "after removal the plain bridge forwards again"
    );
}

fn dhcp_bcast_from_net() -> Vec<u8> {
    eth(
        BCAST,
        N0,
        0x0800,
        &ipv4("10.1.0.1", "255.255.255.255", 17, &udp(67, 68, &payload())),
    )
}

fn assert_host_silent(lab: &Lab, _after_policy: bool) {
    // ARP who-has for the host's bridge address, and an ICMP echo to the bridge MAC
    let f = eth(
        BCAST,
        W,
        0x0806,
        &arp(1, W, "10.1.0.2", "00:00:00:00:00:00", "10.1.0.254"),
    );
    let echo = eth(
        BR_MAC,
        W,
        0x0800,
        &ipv4(
            "10.1.0.2",
            "10.1.0.254",
            1,
            &[
                8, 0, 0, 0, 0, 1, 0, 1, b'O', b'C', b'C', b'M', b'A', b'R', b'K',
            ],
        ),
    );
    lab.flush();
    lab.ports[0].send(&f);
    lab.ports[0].send(&echo);
    std::thread::sleep(Duration::from_millis(300));
    let replies: Vec<_> = lab.ports[0]
        .drain()
        .into_iter()
        .filter(|r| r.len() >= 14 && r[6..12] == mac(BR_MAC))
        .collect();
    assert!(
        replies.is_empty(),
        "the host answered a domain: {} frame(s)",
        replies.len()
    );
}

fn counter_of(table: &str, comment: &str) -> u64 {
    for l in table.lines() {
        if l.contains(&format!("comment \"{comment}\"")) {
            if let Some(i) = l.find("counter packets ") {
                return l[i + 16..]
                    .split_whitespace()
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
            }
        }
    }
    0
}

fn strip_counters(t: &str) -> String {
    let mut out = String::new();
    for l in t.lines() {
        let mut l = l.to_string();
        while let Some(i) = l.find("counter packets ") {
            let rest = &l[i + 16..];
            let j = rest.find(" bytes ").map(|k| k + 7).unwrap_or(0);
            let tail = &rest[j..];
            let tail = tail.trim_start_matches(|c: char| c.is_ascii_digit());
            l = format!("{}counter{}", &l[..i], tail);
        }
        out.push_str(&l);
        out.push('\n');
    }
    out
}

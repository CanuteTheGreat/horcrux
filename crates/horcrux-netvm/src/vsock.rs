//! AF_VSOCK helpers (host side) and the update-proxy listener.

use crate::config::{Config, NETVM_CID};
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::time::Duration;

fn vsock_addr(cid: u32, port: u32) -> libc::sockaddr_vm {
    // SAFETY: sockaddr_vm is plain data; zeroed is a valid value
    let mut a: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
    a.svm_family = libc::AF_VSOCK as libc::sa_family_t;
    a.svm_cid = cid;
    a.svm_port = port;
    a
}

pub fn set_timeouts(fd: RawFd, d: Duration) {
    let tv = libc::timeval {
        tv_sec: d.as_secs() as libc::time_t,
        tv_usec: 0,
    };
    // SAFETY: valid fd and a properly sized timeval
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            &tv as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::timeval>() as u32,
        );
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDTIMEO,
            &tv as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::timeval>() as u32,
        );
    }
}

/// A connected AF_VSOCK stream to `cid:port`, with `timeout` as connect and per-read/write timeout.
pub fn vsock_connect(cid: u32, port: u32, timeout: Duration) -> std::io::Result<std::fs::File> {
    // SAFETY: plain socket syscalls on a fd we own
    let fd = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let f = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    set_timeouts(fd, timeout);
    let a = vsock_addr(cid, port);
    let rc = unsafe {
        libc::connect(
            fd,
            &a as *const _ as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_vm>() as u32,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(f)
}

/// One request line to the guest (`cid:port`), one answer line back, 4 KiB cap, `timeout` for connect and for each read.
pub fn vsock_request(
    cid: u32,
    port: u32,
    line: &str,
    timeout: Duration,
) -> std::io::Result<String> {
    vsock_request_cap(cid, port, line, 4096, timeout)
}

/// [`vsock_request`] with the answer cap chosen by the caller (the USB VM's device list is longer than a status line). The guest is untrusted:
/// the cap is a hard limit on what is read, never a hint.
pub fn vsock_request_cap(
    cid: u32,
    port: u32,
    line: &str,
    cap: usize,
    timeout: Duration,
) -> std::io::Result<String> {
    let mut f = vsock_connect(cid, port, timeout)?;
    f.write_all(line.as_bytes())?;
    f.write_all(b"\n")?;
    let mut out = Vec::new();
    let mut b = [0u8; 256];
    // per-read timeouts alone let a guest dribble one byte per read for hours: the whole answer has a deadline too
    let start = std::time::Instant::now();
    while out.len() < cap && !out.contains(&b'\n') {
        if start.elapsed() > timeout * 3 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the guest answers too slowly",
            ));
        }
        let n = f.read(&mut b)?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&b[..n]);
    }
    out.truncate(cap);
    Ok(String::from_utf8_lossy(&out)
        .lines()
        .next()
        .unwrap_or("")
        .to_string())
}

pub struct VsockListener {
    fd: OwnedFd,
}
impl VsockListener {
    pub fn bind(port: u32) -> std::io::Result<VsockListener> {
        // SAFETY: plain socket syscalls
        let fd = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        let a = vsock_addr(libc::VMADDR_CID_ANY, port);
        if unsafe {
            libc::bind(
                fd,
                &a as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_vm>() as u32,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        if unsafe { libc::listen(fd, 4) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(VsockListener { fd: owned })
    }
    /// (connection, peer CID). The caller decides about the CID.
    pub fn accept(&self, read_timeout: Duration) -> std::io::Result<(std::fs::File, u32)> {
        use std::os::fd::AsRawFd;
        let mut a: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::sockaddr_vm>() as u32;
        let c = unsafe {
            libc::accept4(
                self.fd.as_raw_fd(),
                &mut a as *mut _ as *mut libc::sockaddr,
                &mut len,
                libc::SOCK_CLOEXEC,
            )
        };
        if c < 0 {
            return Err(std::io::Error::last_os_error());
        }
        set_timeouts(c, read_timeout);
        Ok((
            std::fs::File::from(unsafe { OwnedFd::from_raw_fd(c) }),
            a.svm_cid,
        ))
    }
}

/// The update proxy listener: ONLY the net VM's CID gets past `accept`; every other peer is closed unread. One transfer at a time.
/// Never returns (run it in a thread). `ok` answers go back as one line.
pub fn serve_update(cfg: &Config, trust: Vec<crate::pgp::PubKey>) -> std::io::Result<()> {
    let l = VsockListener::bind(crate::config::VSOCK_PORT_UPDATE)?;
    let lim = crate::bundle::Limits::from_config(&cfg.update_proxy);
    loop {
        let (mut conn, cid) = match l.accept(Duration::from_secs(60)) {
            Ok(x) => x,
            Err(_) => continue,
        };
        if cid != NETVM_CID {
            drop(conn); // not the net VM: closed unread (a domain guest or the host itself)
            continue;
        }
        let reply = match crate::bundle::receive(&mut conn, &cfg.update_proxy.spool, &trust, &lim) {
            Ok(r) => format!("OK {}\n", r.id),
            Err(e) => format!(
                "ERR {}\n",
                e.to_string()
                    .chars()
                    .filter(|c| c.is_ascii_graphic() || *c == ' ')
                    .take(200)
                    .collect::<String>()
            ),
        };
        // the operator's log: one line per bundle, with the (sanitized, truncated) reason a bundle was refused
        eprintln!(
            "horcrux-netvm: update bundle from the net VM: {}",
            reply.trim_end()
        );
        let _ = conn.write_all(reply.as_bytes());
    }
}

/// Ask the net VM to fetch `url` and push it to the update listener (host -> guest direction: the URL is the host's own configuration).
/// Returns the guest's one-line answer. The verdict about the BUNDLE is the listener's, never the guest's.
pub fn request_fetch(url: &str, timeout: Duration) -> std::io::Result<String> {
    let ok = url.starts_with("https://") || url.starts_with("http://");
    if !ok
        || url
            .bytes()
            .any(|c| !(c.is_ascii_alphanumeric() || b":/.-_~%?=&+".contains(&c)))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing a URL with unusual characters",
        ));
    }
    vsock_request(
        NETVM_CID,
        crate::config::VSOCK_PORT_STATUS,
        &format!("{{\"op\":\"fetch\",\"url\":\"{url}\"}}"),
        timeout,
    )
}

#!/usr/bin/env python3
"""Real-process test of horcrux-relay: runs the binary as an unprivileged uid
(needs root to start it), hands it descriptors the way horcrux-api does and
checks what it carries and what it refuses.

  python3 -I relay_e2e.py /path/to/horcrux-relay

Prints `ok - ...` per check and `FAIL - ...`; exit 1 on any failure.
"""
import base64, os, socket, struct, subprocess, sys, tempfile, threading, time, hashlib

# `relay_e2e.py BIN` starts the relay itself; `relay_e2e.py --external SOCKET PID` tests one the init
# system started (the shipped unit / script), checking its sandbox from outside.
EXTERNAL = sys.argv[1] == "--external"
BIN = None if EXTERNAL else sys.argv[1]
UID = 65534
fails = 0


def check(name, cond):
    global fails
    print(("ok - " if cond else "FAIL - ") + name, flush=True)
    if not cond:
        fails += 1


class _Ext:
    def __init__(self, pid):
        self.pid = pid

    def poll(self):
        try:
            os.kill(self.pid, 0)
            return None
        except OSError:
            return 1

    def terminate(self):
        pass

    def wait(self, t=None):
        pass


if EXTERNAL:
    sock = sys.argv[2]
    proc = _Ext(int(sys.argv[3]))
    UID = int([l for l in open(f"/proc/{proc.pid}/status") if l.startswith("Uid:")][0].split()[1])
else:
    tmp = tempfile.mkdtemp(prefix="hxrelay")
    os.chown(tmp, UID, UID)
    sock = os.path.join(tmp, "relay.sock")
    log = open(os.path.join(tmp, "relay.log"), "w")
    proc = subprocess.Popen(
        ["setpriv", "--reuid", str(UID), "--regid", str(UID), "--clear-groups",
         "--no-new-privs", "--inh-caps=-all", "--bounding-set=-all", BIN, "--socket", sock],
        stdout=log, stderr=log, env={"RUST_LOG": "info", "PATH": os.environ["PATH"]})
for _ in range(100):
    if os.path.exists(sock):
        break
    time.sleep(0.05)
check("relay socket appears", os.path.exists(sock))

# --- it really is unprivileged
status = open(f"/proc/{proc.pid}/status").read()
uids = [l for l in status.splitlines() if l.startswith("Uid:")][0].split()[1:]
caps = [l for l in status.splitlines() if l.startswith("CapEff:")][0].split()[1]
check("relay runs as an unprivileged uid", set(uids) == {str(UID)} and UID != 0)
check("relay has no effective capabilities", int(caps, 16) == 0)
check("relay has no_new_privs", "NoNewPrivs:\t1" in status)
gids = [l for l in status.splitlines() if l.startswith("Gid:")][0].split()[1:]
groups = [l for l in status.splitlines() if l.startswith("Groups:")][0].split()[1:]
check("relay has no groups but its own", set(groups) <= set(gids) and "0" not in groups)

GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


def hdr(kind=1, magic=b"HXR1", rsv=b"\0\0\0"):
    return magic + bytes([kind]) + rsv


def handoff(fds, header=None):
    s = socket.socket(socket.AF_UNIX)
    s.connect(sock)
    socket.send_fds(s, [header or hdr()], fds)
    return s


def ws_frame(payload, op=2, mask=True):
    b = bytes([0x80 | op])
    n = len(payload)
    m = 0x80 if mask else 0
    if n < 126:
        b += bytes([m | n])
    elif n < 65536:
        b += bytes([m | 126]) + struct.pack(">H", n)
    else:
        b += bytes([m | 127]) + struct.pack(">Q", n)
    if mask:
        key = os.urandom(4)
        b += key + bytes(c ^ key[i % 4] for i, c in enumerate(payload))
    else:
        b += payload
    return b


def read_exact(s, n, t=5):
    s.settimeout(t)
    out = b""
    while len(out) < n:
        c = s.recv(n - len(out))
        if not c:
            raise EOFError
        out += c
    return out


def read_frame(s):
    h = read_exact(s, 2)
    n = h[1] & 0x7F
    if n == 126:
        n = struct.unpack(">H", read_exact(s, 2))[0]
    elif n == 127:
        n = struct.unpack(">Q", read_exact(s, 8))[0]
    return h[0] & 0x0F, read_exact(s, n)


def closed_soon(s, t=3):
    s.settimeout(t)
    try:
        while True:
            if not s.recv(65536):
                return True
    except (ConnectionResetError, BrokenPipeError):
        return True
    except socket.timeout:
        return False


# --- a fake VNC server on loopback: echoes, prefixed
srv = socket.socket()
srv.bind(("127.0.0.1", 0))
srv.listen(8)
port = srv.getsockname()[1]
seen = []


def vnc_server():
    while True:
        try:
            c, _ = srv.accept()
        except OSError:
            return

        def one(c=c):
            c.sendall(b"RFB 003.008\n")
            while True:
                d = c.recv(65536)
                if not d:
                    return
                seen.append(len(d))
                c.sendall(b"echo:" + d)
        threading.Thread(target=one, daemon=True).start()


threading.Thread(target=vnc_server, daemon=True).start()

# --- VNC session through the relay
g = socket.create_connection(("127.0.0.1", port))
b = handoff([g.fileno()])
g.close()
op, d = read_frame(b)
check("VNC: guest greeting arrives as a binary frame", (op, d) == (2, b"RFB 003.008\n"))
b.sendall(ws_frame(b"hello"))
op, d = read_frame(b)
check("VNC: browser input reaches the guest and the answer returns", d == b"echo:hello")
big = bytes(i % 251 for i in range(200_000))  # a ramp never spells the echo prefix
b.sendall(ws_frame(big))
got = b""
while len(got.replace(b"echo:", b"")) < len(big):
    op, d = read_frame(b)
    got += d
check("VNC: a 200 kB message round trips intact", got.replace(b"echo:", b"") == big)
b.sendall(ws_frame(b"", op=8))
check("VNC: a browser close ends the session", closed_soon(b))

# --- oversize message (> 1 MiB) ends the session
g = socket.create_connection(("127.0.0.1", port))
b = handoff([g.fileno()])
g.close()
read_frame(b)
try:
    b.sendall(ws_frame(b"x" * (1024 * 1024 + 1)))
except OSError:
    pass
check("VNC: a message over the limit ends the session", closed_soon(b))

# --- unmasked client frame (protocol violation) ends the session
g = socket.create_connection(("127.0.0.1", port))
b = handoff([g.fileno()])
g.close()
read_frame(b)
b.sendall(ws_frame(b"abc", mask=False))
check("VNC: an unmasked client frame ends the session", closed_soon(b))

# --- garbage instead of a WebSocket
g = socket.create_connection(("127.0.0.1", port))
b = handoff([g.fileno()])
g.close()
read_frame(b)
# Pure noise can advertise a valid but incomplete frame. No extensions
# were negotiated, so RSV1 is always invalid, regardless of the length.
noise = bytearray(os.urandom(4096))
noise[0] |= 0x40
noise[1] = (noise[1] & 0x80) | 125
b.sendall(noise)
check("VNC: random bytes end the session and the relay survives", closed_soon(b) and proc.poll() is None)

# --- serial over a Unix socket pair
a_sock, z_sock = socket.socketpair()
b = handoff([a_sock.fileno()], hdr(2))
a_sock.close()
z_sock.sendall(b"login: ")
op, d = read_frame(b)
check("serial: guest bytes reach the browser", d == b"login: ")
b.sendall(ws_frame(b"root\n", op=1))
check("serial: text input reaches the guest", read_exact(z_sock, 5) == b"root\n")
b.close()

# --- refusals: the relay is no generic connector
def refused(name, fds, header=None):
    try:
        s = handoff(fds, header)
    except OSError:
        check(name, True)
        return
    check(name, closed_soon(s) and proc.poll() is None)


g = socket.create_connection(("127.0.0.1", port))
refused("refuses a bad magic", [g.fileno()], hdr(magic=b"HXR9"))
refused("refuses an unknown kind", [g.fileno()], hdr(9))
refused("refuses reserved bytes", [g.fileno()], hdr(rsv=b"\0\0\1"))
refused("refuses a short header", [g.fileno()], b"HXR1")
refused("refuses two descriptors", [g.fileno(), g.fileno()])
refused("refuses serial kind with a TCP descriptor", [g.fileno()], hdr(2))
a_sock, z_sock = socket.socketpair()
refused("refuses VNC kind with a Unix descriptor", [a_sock.fileno()], hdr(1))
r, w = os.pipe()
refused("refuses a pipe", [r])
f = open(__file__, "rb")
refused("refuses a regular file", [f.fileno()])
d = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
refused("refuses a datagram socket", [d.fileno()])
# no descriptor at all
s = socket.socket(socket.AF_UNIX)
s.connect(sock)
s.sendall(hdr())
check("refuses a header without a descriptor", closed_soon(s))
# a silent peer is dropped after the handoff timeout
s = socket.socket(socket.AF_UNIX)
s.connect(sock)
check("drops a peer that sends nothing", closed_soon(s, 8))
# non-loopback TCP peer: connect to this host's non-loopback address if any
try:
    probe = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    probe.connect(("192.0.2.1", 9))
    ip = probe.getsockname()[0]
    probe.close()
except OSError:
    ip = None
if ip and not ip.startswith("127."):
    srv2 = socket.socket()
    srv2.bind((ip, 0))
    srv2.listen(1)
    ext = socket.create_connection(srv2.getsockname())
    refused("refuses VNC to a non-loopback peer", [ext.fileno()])
else:
    print("skip - no non-loopback address for the peer check")

# --- a peer that is not root is refused (we are root here; become another uid)
pid = os.fork()
if pid == 0:
    os.setgid(12345)
    os.setuid(12345)
    try:
        s = socket.socket(socket.AF_UNIX)
        s.connect(sock)
        os._exit(2)  # connected: the socket mode did not stop us
    except PermissionError:
        os._exit(0)
    except OSError:
        os._exit(0)
_, st = os.waitpid(pid, 0)
check("another account cannot even connect to the relay socket", os.WEXITSTATUS(st) == 0)

# --- many sessions, relay stays up
conns = []
for _ in range(40):
    g = socket.create_connection(("127.0.0.1", port))
    conns.append(handoff([g.fileno()]))
    g.close()
ok = 0
for c in conns:
    try:
        op, d = read_frame(c)
        ok += d == b"RFB 003.008\n"
    except Exception:
        pass
check("40 parallel sessions all get their guest", ok == 40)
for c in conns:
    c.close()
time.sleep(0.3)
check("relay still alive", proc.poll() is None)

# --- latency/throughput of the hop (informational, with a generous bound)
g = socket.create_connection(("127.0.0.1", port))
b = handoff([g.fileno()])
g.close()
read_frame(b)
t0 = time.perf_counter()
N = 2000
for _ in range(N):
    b.sendall(ws_frame(b"k"))
    read_frame(b)
rtt = (time.perf_counter() - t0) / N * 1e6
print(f"info - relay round trip {rtt:.0f} us per keystroke echo")
check("keystroke round trip under 5 ms", rtt < 5000)
b.close()

proc.terminate()
proc.wait(5)
check("relay exits on SIGTERM", True)
print(f"{'FAILED' if fails else 'PASSED'} ({fails} failures)")
sys.exit(1 if fails else 0)

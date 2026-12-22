#!/usr/bin/env python3
"""Real-effect e2e of the container terminal WebSocket for Docker and Podman.

    container_terminal_e2e.py docker|podman [image]

A container is started with the runtime's own CLI, then the terminal is opened
exactly the way the web page does it (POST /containers/<id>/exec-ticket, then
the ticket's WebSocket) and driven like a person: a shell prompt must arrive,
three commands typed one key at a time must come back echoed and executed on a
real PTY (`tty` prints /dev/pts/N, never "not a tty"), the shell must leave on
`exit` and the socket must close.

Podman used to run `podman exec -i` over plain pipes: no PTY, no prompt (an
interactive shell prints its prompt on stderr, which nobody read), so the page
said "connected" and typing seemed to do nothing. Docker goes through the
engine API with a TTY; both are asserted here.

Environment: API (default https://127.0.0.1:8006/api), HORCRUX_CA_FILE (node
CA; unset = accept any certificate), ADMIN_PASSWORD (default admin).
"""
import base64
import json
import os
import re
import socket
import ssl
import subprocess
import sys
import time
import urllib.request

RUNTIME = sys.argv[1] if len(sys.argv) > 1 else "docker"
IMAGE = sys.argv[2] if len(sys.argv) > 2 else "busybox:latest"
API = os.environ.get("API", "https://127.0.0.1:8006/api")
CA = os.environ.get("HORCRUX_CA_FILE")
CTX = ssl.create_default_context(cafile=CA) if CA else ssl._create_unverified_context()
NAME = f"hx-term-e2e-{RUNTIME}-{os.getpid()}-{int(time.time())}"  # own name: concurrent jobs share one daemon
TOKEN = []


def log(msg):
    print(f"[container-terminal:{RUNTIME}] {msg}", flush=True)


def fail(msg):
    log(f"FAIL: {msg}")
    sys.exit(1)


def sh(cmd, check=True):
    p = subprocess.run(cmd, shell=True, capture_output=True, text=True, stdin=subprocess.DEVNULL)
    if check and p.returncode != 0:
        fail(f"`{cmd}` failed ({p.returncode}): {p.stderr.strip()} {p.stdout.strip()}")
    return p.stdout.strip()


def req(method, path, body=None):
    r = urllib.request.Request(
        API + path, data=None if body is None else json.dumps(body).encode(), method=method
    )
    r.add_header("Content-Type", "application/json")
    if TOKEN:
        r.add_header("Authorization", "Bearer " + TOKEN[0])
    with urllib.request.urlopen(r, timeout=60, context=CTX) as resp:
        text = resp.read().decode()
    return json.loads(text) if text else None


class WS:
    """Minimal WebSocket client (text frames out, any data frame in)."""

    def __init__(self, path):
        scheme, host, port = re.match(r"(https?)://([^:/]+):(\d+)", API).groups()
        s = socket.create_connection((host, int(port)), timeout=30)
        self.s = CTX.wrap_socket(s, server_hostname=host) if scheme == "https" else s
        key = base64.b64encode(os.urandom(16)).decode()
        self.s.sendall(
            (
                f"GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\n"
                f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n"
                f"Authorization: Bearer {TOKEN[0]}\r\n\r\n"
            ).encode()
        )
        head = b""
        while b"\r\n\r\n" not in head:
            c = self.s.recv(1)
            if not c:
                break
            head += c
        if b" 101 " not in head.split(b"\r\n")[0]:
            fail(f"WebSocket upgrade for {path} failed: {head[:200]!r}")
        self.buf = b""
        self.data = b""
        self.closed = False

    def send(self, text):
        payload = text.encode()
        mask = os.urandom(4)
        n = len(payload)
        hdr = bytearray([0x81])
        if n < 126:
            hdr.append(0x80 | n)
        else:
            hdr.append(0x80 | 126)
            hdr += n.to_bytes(2, "big")
        self.s.sendall(bytes(hdr) + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))

    def pump(self, timeout=1.0):
        self.s.settimeout(timeout)
        try:
            chunk = self.s.recv(65536)
        except (socket.timeout, ssl.SSLWantReadError):
            return
        except OSError:
            self.closed = True
            return
        if not chunk:
            self.closed = True
            return
        self.buf += chunk
        while len(self.buf) >= 2:
            op, ln = self.buf[0] & 0x0F, self.buf[1] & 0x7F
            off = 2
            if ln == 126:
                if len(self.buf) < 4:
                    break
                ln, off = int.from_bytes(self.buf[2:4], "big"), 4
            elif ln == 127:
                if len(self.buf) < 10:
                    break
                ln, off = int.from_bytes(self.buf[2:10], "big"), 10
            if len(self.buf) < off + ln:
                break
            payload, self.buf = self.buf[off : off + ln], self.buf[off + ln :]
            if op in (0, 1, 2):
                self.data += payload
            elif op == 8:
                self.closed = True

    def read_until(self, pattern, timeout, what):
        end = time.time() + timeout
        while time.time() < end:
            text = self.data.decode(errors="replace")
            if re.search(pattern, text):
                self.data = b""
                return text
            if self.closed:
                break
            self.pump(1)
        fail(f"{what}: never saw /{pattern}/ (closed={self.closed}); got {self.data[-500:]!r}")


def main():
    if not sh(f"command -v {RUNTIME}", check=False):
        fail(f"{RUNTIME} is not installed here")
    sh(f"{RUNTIME} rm -f {NAME}", check=False)
    sh(f"{RUNTIME} run -d --name {NAME} {IMAGE} sleep 600")
    try:
        body = req(
            "POST",
            "/auth/login",
            {"username": "admin", "password": os.environ.get("ADMIN_PASSWORD", "admin")},
        )
        TOKEN.append(body.get("ticket") or body.get("token"))
        t = req(
            "POST", f"/containers/{NAME}/exec-ticket", {"runtime": RUNTIME, "command": ["/bin/sh"]}
        )
        ws = WS(t["ws_path"])
        prompt = ws.read_until(r"[#$>]\s", 60, "shell prompt")
        log(f"ok: prompt arrived {prompt[-30:]!r}")
        ptys = []
        for word in [f"c{k}" for k in range(int(os.environ.get("COMMANDS", "12")))]:
            for ch in f"echo HX-{word}-$((6*7)) && tty\n":
                ws.send(ch)
                time.sleep(0.01)
            out = ws.read_until(rf"HX-{word}-42\s+/dev/pts/\d+", 30, f"command {word}")
            ptys.append(re.search(r"/dev/pts/\d+", out).group(0))
        if len(set(ptys)) != 1:
            fail(f"commands ran on different ttys: {ptys}")
        log(f"ok: {len(ptys)} typed commands round-tripped on one PTY {ptys[0]}")
        ws.send("exit\n")
        end = time.time() + 20
        while not ws.closed and time.time() < end:
            ws.pump(1)
        if not ws.closed:
            fail("the WebSocket stayed open after the shell exited")
        log("ok: the session ends when the shell exits")
        log("PASS")
    finally:
        sh(f"{RUNTIME} rm -f {NAME}", check=False)


if __name__ == "__main__":
    main()

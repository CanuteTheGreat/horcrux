#!/usr/bin/env python3
"""Lab reproduction of the DRM-master takeover (guest tools holding /dev/dri/card0
before the display server): reboot a real Debian GNOME guest N times with a Horcrux console client
connected (the host side of the guest-tools virtio-serial port: answers the
agent's Hello with HostHello + StartVideo, like the node does for a viewer)
and count how often the login screen comes up.

  hx_gnome_reboot.py prep  OVERLAY AGENT_BIN            install the agent into an overlay
  hx_gnome_reboot.py boots OVERLAY LABEL N [--gpu qxl|virtio] [--out DIR]

A boot is "login_ok" when, within 120 s of the shell on the serial console:
gdm is active, a gnome-shell of the gdm user runs, the journal has no
"No GPUs found"/EBUSY line, and the screen is not black. Per boot it also
restarts the display manager with the client attached, and switches to the
classic console (client leaves, a VNC-style screendump, client returns).
Results: OUT/LABEL.json and OUT/LABEL-bootN-*.png
"""
import json, os, socket, struct, subprocess, sys, threading, time, re, shutil, http.server, functools

W = os.environ.get("HXR_DIR", "/w")
RUN = os.environ.get("HXR_RUN", W)
PW = os.environ.get("HXR_PY", "/opt/pwv/bin/python")  # python with Pillow


def frame(k, payload=b""):
    return struct.pack("<I", len(payload) + 1) + bytes([k]) + payload


class Client(threading.Thread):
    """The console viewer's side of the guest-tools port."""

    def __init__(self, path):
        super().__init__(daemon=True)
        self.path = path
        self.sock = None
        self.hellos = 0
        self.packets = 0
        self.last_packet = 0.0
        self.status = {}
        self.caps = {}
        self.attached = True
        self.lock = threading.Lock()
        self.stop_flag = False
        self.host_sent = 0.0
        self.gop = []

    def send(self, k, payload=b""):
        try:
            self.sock.sendall(frame(k, payload))
        except Exception:
            pass

    def start_video(self):
        sv = {"codec": "h264", "fps": 30, "bitrate_kbps": 4000, "max_bitrate_kbps": 12000,
              "keyframe_interval_frames": 120, "low_delay": True, "chroma": "420"}
        self.send(0x10, json.dumps(sv).encode())

    def decode(self, png):
        """The picture the viewer would show: decode the stream since the last keyframe."""
        raw = os.path.join(RUN, "stream.h264")
        with open(raw, "wb") as f:
            f.write(b"".join(list(self.gop)))
        subprocess.run(["ffmpeg", "-v", "error", "-y", "-i", raw, "-update", "1", "-fps_mode", "passthrough", png],
                       capture_output=True, timeout=60)
        return os.path.exists(png)

    def detach(self):
        """Classic console: the viewer leaves the tools (video stops)."""
        self.attached = False
        self.send(STOP_VIDEO)

    def attach(self):
        self.attached = True
        self.start_video()

    def run(self):
        while not self.stop_flag:
            try:
                s = socket.socket(socket.AF_UNIX)
                s.connect(self.path)
                self.sock = s
                buf = b""
                while True:
                    d = s.recv(1 << 16)
                    if not d:
                        break
                    buf += d
                    while len(buf) >= 5:
                        n = struct.unpack("<I", buf[:4])[0]
                        if len(buf) < 4 + n:
                            break
                        k, p = buf[4], buf[5:4 + n]
                        buf = buf[4 + n:]
                        if k == 0x01:  # HELLO
                            self.hellos += 1
                            try:
                                self.caps = json.loads(p).get("caps", {})
                            except Exception:
                                pass
                            # like the node: answer a first Hello with HostHello; the agent answers that
                            # with a second Hello, which is when the viewer's StartVideo goes out
                            if time.time() - self.host_sent > 3:
                                self.host_sent = time.time()
                                self.send(0x02, json.dumps({"v": 1, "clipboard_max_bytes": 1 << 20}).encode())
                            elif self.attached:
                                self.start_video()
                        elif k == 0x20 or k == 0x21:
                            pass
                        elif k == 0x12 or k == 0x13:
                            pass
                        if k == 0x14 or k == 0x15:
                            pass
                        # VIDEO = ? read from the proto constants below
                        if k == VIDEO:
                            self.packets += 1
                            self.last_packet = time.time()
                            if p[0] == 1:
                                self.gop = []
                            if len(self.gop) < 600:
                                self.gop.append(bytes(p[20:]))
                        elif k == VIDEO_STATUS:
                            try:
                                self.status = json.loads(p)
                            except Exception:
                                pass
            except Exception:
                time.sleep(0.5)
            time.sleep(0.5)


def kinds():
    src = open(os.environ.get("HXR_PROTO", os.path.join(W, "proto.rs"))).read()  # crates/horcrux-guest-proto/src/lib.rs
    g = lambda n: int(re.search(r"pub const %s: u8 = (0x[0-9a-fA-F]+)" % n, src).group(1), 16)
    return g("VIDEO"), g("VIDEO_STATUS"), g("START_VIDEO"), g("STOP_VIDEO")


VIDEO, VIDEO_STATUS, START_VIDEO, STOP_VIDEO = kinds()


class Serial:
    def __init__(self, path):
        self.s = socket.socket(socket.AF_UNIX)
        for _ in range(100):
            try:
                self.s.connect(path)
                break
            except OSError:
                time.sleep(0.2)
        self.buf = ""
        self.lock = threading.Lock()
        threading.Thread(target=self._rd, daemon=True).start()

    def _rd(self):
        while True:
            try:
                d = self.s.recv(65536)
            except OSError:
                return
            if not d:
                return
            with self.lock:
                self.buf += d.decode("utf8", "replace")

    def clear(self):
        with self.lock:
            self.buf = ""

    def text(self):
        with self.lock:
            return self.buf

    def send(self, t):
        self.s.sendall(t.encode())

    def wait(self, pat, timeout):
        end = time.time() + timeout
        while time.time() < end:
            if re.search(pat, self.text()):
                return True
            time.sleep(0.2)
        return False

    def shell(self, timeout=180):
        """Get a root prompt (the image autologs in on ttyS0 or asks for root)."""
        end = time.time() + timeout
        while time.time() < end:
            t = self.text()[-300:].rstrip("\r\n ")
            if re.search(r"root@\S+:[^\n]*#$", t):
                return True
            if t.endswith("Password:"):
                self.clear()
                self.send("hxci\n")
            elif t.endswith("login:"):
                self.clear()
                self.send("root\n")
            else:
                self.send("\n")
            time.sleep(2)
        return False

    def run(self, cmd, timeout=60):
        tag = "HXR%d" % int(time.time() * 1000)
        self.clear()
        self.send("%s; echo %s_$((6*7))\n" % (cmd, tag))
        end = time.time() + timeout
        while time.time() < end:
            m = re.search(tag + r"_42", self.text().split("\n", 1)[-1] if False else self.text())
            t = self.text()
            # the echo of our own line contains "$((6*7))", the result "42"
            if re.search(tag + "_42\r?\n", t):
                return t.split(tag + "_42")[0]
            time.sleep(0.2)
        return None


def qmp(path, cmd, args=None):
    s = socket.socket(socket.AF_UNIX)
    s.connect(path)
    f = s.makefile("rw")
    f.readline()
    f.write(json.dumps({"execute": "qmp_capabilities"}) + "\n")
    f.flush()
    f.readline()
    f.write(json.dumps({"execute": cmd, "arguments": args or {}}) + "\n")
    f.flush()
    while True:
        r = json.loads(f.readline())
        if "return" in r or "error" in r:
            s.close()
            return r


def qemu(overlay, gpu, extra=()):
    for p in ("ser.sock", "qmp.sock", "hx.sock"):
        try:
            os.unlink(os.path.join(RUN, p))
        except OSError:
            pass
    vga = ["-vga", "qxl"] if gpu == "qxl" else ["-device", "virtio-vga"]
    argv = ["qemu-system-x86_64", "-enable-kvm", "-cpu", "host", "-smp", "2", "-m", os.environ.get("HXR_MEM", "2560"), "-machine", "q35",
            "-drive", f"file={overlay},if=virtio,format=qcow2", *vga, "-display", "none",
            "-vnc", "none",
            "-serial", f"unix:{RUN}/ser.sock,server=on,wait=off",
            "-qmp", f"unix:{RUN}/qmp.sock,server=on,wait=off",
            "-netdev", "user,id=n0", "-device", "virtio-net-pci,netdev=n0",
            "-device", "virtio-serial-pci",
            "-chardev", f"socket,id=hx,path={RUN}/hx.sock,server=on,wait=off",
            "-device", "virtserialport,chardev=hx,name=org.horcrux.console.0",
            "-smbios", "type=11,value=io.systemd.credential:firstboot.locale=C.UTF-8",
            "-smbios", "type=11,value=io.systemd.credential:firstboot.keymap=us",
            "-smbios", "type=11,value=io.systemd.credential:firstboot.timezone=UTC",
            "-smbios", "type=11,value=io.systemd.credential:passwd.plaintext-password.root=hxci",
            "-smbios", "type=11,value=io.systemd.credential:system.hostname=hxg-deb",
            "-device", "usb-ehci", "-device", "usb-kbd", "-device", "usb-tablet", *extra]
    return subprocess.Popen(argv, stdout=open(os.path.join(RUN, "qemu.log"), "w"), stderr=subprocess.STDOUT)


def shot(name, out):
    ppm = os.path.join(RUN, "s.ppm")
    try:
        os.unlink(ppm)
    except OSError:
        pass
    r = qmp(os.path.join(RUN, "qmp.sock"), "screendump", {"filename": ppm})
    time.sleep(0.5)
    if not os.path.exists(ppm):
        return {"error": str(r)}
    code = r"""
import sys
from PIL import Image, ImageStat
im=Image.open(sys.argv[1]).convert('RGB'); im.save(sys.argv[2])
g=im.convert('L'); px=list(g.getdata()); n=len(px)
lit=sum(1 for p in px if p>24)/n
cols=len(set(im.resize((160,120)).getdata()))
print(im.size[0],im.size[1],round(lit,4),cols)
"""
    o = subprocess.run([PW, "-c", code, ppm, os.path.join(out, name + ".png")], capture_output=True, text=True).stdout.split()
    if len(o) != 4:
        return {"error": "analyze"}
    return {"w": int(o[0]), "h": int(o[1]), "lit": float(o[2]), "colors": int(o[3])}


def prep(overlay, agent):
    subprocess.run(["cp", agent, os.path.join(W, "serve", "agent")], check=True)
    os.chmod(os.path.join(W, "serve", "agent"), 0o755)
    h = http.server.ThreadingHTTPServer(("0.0.0.0", 8099), functools.partial(http.server.SimpleHTTPRequestHandler, directory=os.path.join(W, "serve")))
    threading.Thread(target=h.serve_forever, daemon=True).start()
    q = qemu(overlay, "qxl")
    ser = Serial(os.path.join(RUN, "ser.sock"))
    assert ser.shell(240), "no shell: " + ser.text()[-500:]
    unit = open(os.path.join(W, "serve", "unit")).read().replace("\n", "\\n")
    cmd = ("systemctl stop horcrux-guest-agent 2>/dev/null; command -v curl >/dev/null || (apt-get update -q >/dev/null 2>&1; apt-get install -y -q curl >/dev/null 2>&1); "
           "curl -sf -o /usr/bin/horcrux-guest-agent http://10.0.2.2:8099/agent && chmod 755 /usr/bin/horcrux-guest-agent && "
           "curl -sf -o /etc/systemd/system/horcrux-guest-agent.service http://10.0.2.2:8099/unit && systemctl daemon-reload && "
           "systemctl enable horcrux-guest-agent >/dev/null 2>&1; /usr/bin/horcrux-guest-agent --help 2>&1 | head -1; ls -la /usr/bin/horcrux-guest-agent; systemctl is-enabled horcrux-guest-agent")
    out = ser.run(cmd, 300)
    print(out)
    ser.send("sync; systemctl poweroff\n")
    q.wait(timeout=120)
    print("prep done", overlay)


def probe(ser, cl, out, tag, hx_wait=120):
    """Is the login screen up? Polls up to hx_wait s."""
    end = time.time() + hx_wait
    res = {}
    while time.time() < end:
        o = ser.run("gdm=$(systemctl is-active gdm3 2>/dev/null || systemctl is-active display-manager); "
                    "sh_=$(pgrep -c gnome-shell); "
                    "bad=$(journalctl -b --no-pager -t gnome-shell 2>/dev/null | grep -c -E 'No GPUs foun[d]|Failed to open gp[u]'); "
                    "echo RESULT gdm=${gdm:-none} shells=${sh_:-0} bad=${bad:-0}", 40) or ""
        m = re.findall(r"RESULT gdm=(\S+) shells=(\d+) bad=(\d+)", o)
        res = {"gdm": m[-1][0], "shells": int(m[-1][1]), "bad": int(m[-1][2])} if m else {"gdm": "?", "shells": -1, "bad": -1}
        if res["gdm"] == "active" and res["shells"] > 0 and res["bad"] == 0:
            break
        if res["bad"] > 0 and res["gdm"] in ("failed", "activating") and time.time() > end - hx_wait + 40:
            break
        time.sleep(4)
    # the greeter needs a few seconds after gnome-shell starts to draw: poll the
    # guest's screen and (when a viewer is attached) the picture the viewer would
    # show until both are a real picture, at most 45 s
    t_end = time.time() + 45
    while True:
        res.update(shot(tag, out))
        pic_ok = res.get("lit", 0) > 0.05 and res.get("colors", 0) > 40
        stream_needed = cl.attached
        stream_ok = True
        if stream_needed:
            png = os.path.join(out, tag + "-stream.png")
            res.pop("stream", None)
            try:
                if os.path.exists(png):
                    os.unlink(png)
                if cl.decode(png):
                    code = r"""
import sys
from PIL import Image
im=Image.open(sys.argv[1]).convert('RGB'); g=im.convert('L'); px=list(g.getdata()); n=len(px)
print(round(sum(1 for p in px if p>24)/n,4), len(set(im.resize((160,120)).getdata())))
"""
                    o = subprocess.run([PW, "-c", code, png], capture_output=True, text=True).stdout.split()
                    res["stream"] = {"lit": float(o[0]), "colors": int(o[1])}
            except Exception as e:  # noqa: BLE001
                res["stream_error"] = str(e)
            sv = res.get("stream") or {}
            stream_ok = sv.get("lit", 0) > 0.05 and sv.get("colors", 0) > 40
        if (pic_ok and stream_ok) or time.time() > t_end:
            break
        time.sleep(3)
    res["frames"] = cl.packets
    res["capture"] = cl.status.get("capture")
    st_ = res.get("stream") or {}
    res["stream_ok"] = st_.get("lit", 0) > 0.05 and st_.get("colors", 0) > 40
    res["ok"] = (res.get("gdm") == "active" and res.get("shells", 0) > 0 and res.get("bad") == 0
                 and res.get("lit", 0) > 0.05 and res.get("colors", 0) > 40)
    return res


def boots(overlay, label, n, gpu, out):
    os.makedirs(out, exist_ok=True)
    work = os.path.join(W, label + ".qcow2")
    subprocess.run(["qemu-img", "create", "-q", "-f", "qcow2", "-b", overlay, "-F", "qcow2", work], check=True)
    cl = Client(os.path.join(RUN, "hx.sock"))
    q = qemu(work, gpu)
    time.sleep(1)
    cl.start()
    ser = Serial(os.path.join(RUN, "ser.sock"))
    results = []
    for i in range(1, n + 1):
        t0 = time.time()
        r = {"boot": i}
        cl.packets = 0
        if i > 1:
            ser.clear()
            ser.send("\nreboot\n")
            time.sleep(8)
        if not ser.shell(240):
            r["error"] = "no serial shell"
            results.append(r)
            continue
        r["boot_s"] = round(time.time() - t0)
        # client attached across the reboot (the agent said hello after it)
        r["login"] = probe(ser, cl, out, f"{label}-boot{i}-login")
        # greeter -> restarted display manager with the client attached
        ser.run("systemctl restart gdm3 || systemctl restart display-manager", 90)
        time.sleep(4)
        r["gdm_restart"] = probe(ser, cl, out, f"{label}-boot{i}-restart", 90)
        if i <= 3:
            # classic console and back: the viewer leaves the tools, a VNC-style
            # screendump shows the display, the viewer returns
            cl.detach()
            time.sleep(3)
            r["classic"] = probe(ser, cl, out, f"{label}-boot{i}-classic", 60)
            ser.run("systemctl restart gdm3 || systemctl restart display-manager", 90)
            time.sleep(4)
            cl.attach()
            time.sleep(4)
            r["back"] = probe(ser, cl, out, f"{label}-boot{i}-back", 90)
        r["ok"] = r["login"]["ok"]
        results.append(r)
        print(json.dumps(r), flush=True)
    summary = {"label": label, "gpu": gpu, "boots": n, "login_ok": sum(1 for r in results if r.get("ok")),
               "restart_ok": sum(1 for r in results if r.get("gdm_restart", {}).get("ok")),
               "back_ok": sum(1 for r in results if r.get("back", {}).get("ok")),
               "results": results}
    json.dump(summary, open(os.path.join(out, label + ".json"), "w"), indent=1)
    print("SUMMARY", label, summary["login_ok"], "/", n, "restart", summary["restart_ok"], "back", summary["back_ok"], flush=True)
    cl.stop_flag = True
    q.terminate()
    q.wait(timeout=30)


if __name__ == "__main__":
    a = sys.argv[1:]
    if a[0] == "prep":
        prep(a[1], a[2])
    else:
        gpu = a[a.index("--gpu") + 1] if "--gpu" in a else "qxl"
        out = a[a.index("--out") + 1] if "--out" in a else os.path.join(W, "out")
        boots(a[1], a[2], int(a[3]), gpu, out)

"""Horcrux Console C5: USB redirection through the native desktop client
(horcrux-console, run headless), for the guest e2e.

    from hx_console_usb_native import desktop_usb_e2e
    desktop_usb_e2e(check, results, out_dir, base_url, vm_id, bin_path, image,
                    gexec, admin_password, stats=session_stats_fn)

There is no physical USB device on a CI runner, so the device is made by a
second QEMU, the "helper machine": a snapshot of the guest test image booted
directly (user networking) with an xHCI controller and QEMU's emulated FTDI
serial adapter (`usb-serial`, 0403:6001) whose serial line is a unix socket
this test reads and writes. The helper's own kernel sees a real USB device
(libusb finds it in /dev/bus/usb). The native client, a static musl build of
horcrux-console, is copied into the helper through its guest agent and run
there, headless, with `--usb 0403:6001` against the node (the runner's own
address, reached through QEMU's NAT). So the path under test is the real one:

  target VM (hxg-deb, node's QEMU usb-redir) <- node <- WebRTC `usb` channel
  <- client core (usbredir host) <- libusb <- helper kernel <- emulated FTDI
  <- chardev socket (this test)

Proven: the target enumerates 0403:6001 and binds ftdi_sio (/dev/ttyUSB0);
bytes written to /dev/ttyUSB0 in the target arrive on the helper's chardev
socket, bytes sent into that socket are read from /dev/ttyUSB0 in the
target; detaching (the client ending) takes the device out of the target.

The caller owns the target VM (running, guest agent, a console user with
VM.Console.USB) and passes:

  check(cond, what, fatal=True)   the e2e's own assertion function
  results                         dict the e2e dumps as its JSON result
  out_dir                         scratch folder for logs
  base_url                        node URL, e.g. https://127.0.0.1:8006
                                  (the node listens on every address)
  vm_id                           the target VM
  bin_path                        horcrux-console built for
                                  x86_64-unknown-linux-musl (static)
  image                           the Debian test image of the guest e2e
                                  (HXG_LINUX_IMAGE); the helper boots a
                                  snapshot of it
  gexec(vm_id, path, args)        guest-exec in the target through the node
  admin_password                  password of the console user ("admin")
  stats()                         optional: the node's numbers of the
                                  target's console session (usb_devices,
                                  usb_bytes_in, usb_bytes_out)
"""
import base64
import hashlib
import json
import os
import re
import shutil
import socket
import ssl
import subprocess
import threading
import time
import urllib.parse

VID_PID = "0403:6001"
SYS_SHELL = "/bin/sh"


def _fingerprint(base_url):
    u = urllib.parse.urlparse(base_url)
    der = ssl.PEM_cert_to_DER_cert(ssl.get_server_certificate((u.hostname, u.port or 443)))
    return hashlib.sha256(der).hexdigest()


def _host_ip():
    """The runner's own address on its default route (the node listens on
    every address; the helper reaches it through QEMU's NAT)."""
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect(("192.0.2.1", 9))
        return s.getsockname()[0]
    finally:
        s.close()


class Qga:
    """QEMU guest agent over its UNIX socket (one connection per call)."""

    def __init__(self, path):
        self.path = path

    def __call__(self, cmd, args=None, timeout=60):
        s = socket.socket(socket.AF_UNIX)
        s.settimeout(timeout)
        s.connect(self.path)
        try:
            f = s.makefile("rw")
            sid = int(time.time() * 1000) % 1000000
            f.write(json.dumps({"execute": "guest-sync", "arguments": {"id": sid}}) + "\n")
            f.flush()
            while True:
                r = json.loads(f.readline())
                if r.get("return") == sid:
                    break
            f.write(json.dumps({"execute": cmd, "arguments": args or {}}) + "\n")
            f.flush()
            r = json.loads(f.readline())
        finally:
            s.close()
        if "error" in r:
            raise RuntimeError(f"{cmd}: {r['error']}")
        return r["return"]

    def exec(self, path, argv, wait=120):
        pid = self("guest-exec", {"path": path, "arg": argv, "capture-output": True})["pid"]
        end = time.time() + wait
        while time.time() < end:
            st = self("guest-exec-status", {"pid": pid})
            if st.get("exited"):
                dec = lambda k: base64.b64decode(st.get(k, "") or "").decode(errors="replace")  # noqa: E731
                return st.get("exitcode"), dec("out-data"), dec("err-data")
            time.sleep(0.5)
        raise RuntimeError(f"{path} {argv}: still running after {wait} s")

    def sh(self, script, wait=120):
        return self.exec(SYS_SHELL, ["-c", script], wait=wait)

    def put(self, local, remote, chunk=1 << 20):
        h = self("guest-file-open", {"path": remote, "mode": "wb"})
        with open(local, "rb") as f:
            while True:
                b = f.read(chunk)
                if not b:
                    break
                w = self("guest-file-write", {"handle": h, "buf-b64": base64.b64encode(b).decode()}, timeout=120)
                if w.get("count") != len(b):
                    raise RuntimeError(f"short write {w} of {len(b)}")
        self("guest-file-close", {"handle": h}, timeout=120)


class Helper:
    """The helper machine: a QEMU with an emulated FTDI adapter."""

    def __init__(self, image, work):
        self.work = work
        self.qga_sock = os.path.join(work, "qga.sock")
        self.ftdi_sock = os.path.join(work, "ftdi.sock")
        self.log = os.path.join(work, "helper.log")
        overlay = os.path.join(work, "helper.qcow2")
        subprocess.run(["qemu-img", "create", "-q", "-f", "qcow2", "-b", image, "-F", "qcow2", overlay], check=True)
        kvm = os.access("/dev/kvm", os.W_OK)
        self.proc = subprocess.Popen([
            "qemu-system-x86_64", "-machine", "q35" + (",accel=kvm" if kvm else ""),
            "-cpu", "host" if kvm else "max", "-m", "1024", "-smp", "2",
            "-drive", f"file={overlay},if=virtio,format=qcow2,cache=unsafe",
            "-netdev", "user,id=n0", "-device", "virtio-net-pci,netdev=n0",
            "-device", "virtio-serial-pci",
            "-chardev", f"socket,id=qga,path={self.qga_sock},server=on,wait=off",
            "-device", "virtserialport,chardev=qga,name=org.qemu.guest_agent.0",
            "-device", "qemu-xhci,id=xhci",
            "-chardev", f"socket,id=ftdi,path={self.ftdi_sock},server=on,wait=off",
            "-device", "usb-serial,chardev=ftdi,bus=xhci.0",
            "-display", "none", "-vga", "std", "-serial", f"file:{self.log}",
            "-smbios", "type=11,value=io.systemd.credential:firstboot.locale=C.UTF-8",
            "-smbios", "type=11,value=io.systemd.credential:firstboot.keymap=us",
            "-smbios", "type=11,value=io.systemd.credential:firstboot.timezone=UTC",
            "-smbios", "type=11,value=io.systemd.credential:system.hostname=hxg-usbhelper",
        ], stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)
        self.qga = Qga(self.qga_sock)
        self.ftdi = None

    def wait_agent(self, secs):
        end = time.time() + secs
        while time.time() < end:
            if self.proc.poll() is not None:
                raise RuntimeError("the helper QEMU exited")
            try:
                if os.path.exists(self.qga_sock):
                    self.qga("guest-ping", timeout=5)
                    return True
            except (OSError, RuntimeError, ValueError):
                pass
            time.sleep(2)
        return False

    def connect_serial(self):
        """The test's end of the emulated adapter's serial line (connected
        before anything is written: QEMU drops bytes nobody reads)."""
        for _ in range(100):
            if os.path.exists(self.ftdi_sock):
                break
            time.sleep(0.2)
        s = socket.socket(socket.AF_UNIX)
        s.connect(self.ftdi_sock)
        s.settimeout(1)
        self.ftdi = s
        self.rx = bytearray()
        self._rx_lock = threading.Lock()

        def reader():
            while True:
                try:
                    b = s.recv(4096)
                except socket.timeout:
                    continue
                except OSError:
                    return
                if not b:
                    return
                with self._rx_lock:
                    self.rx += b
        threading.Thread(target=reader, daemon=True).start()

    def received(self):
        with self._rx_lock:
            return bytes(self.rx)

    def stop(self):
        try:
            if self.ftdi:
                self.ftdi.close()
        except OSError:
            pass
        if self.proc.poll() is None:
            self.proc.kill()
            try:
                self.proc.wait(timeout=20)
            except subprocess.TimeoutExpired:
                pass


def desktop_usb_e2e(check, results, out_dir, base_url, vm_id, bin_path, image, gexec, admin_password,
                    stats=None, agent_secs=300, attach_secs=120):
    name = "desktop-usb"
    work = os.path.join(out_dir, "desktop-usb")
    shutil.rmtree(work, ignore_errors=True)
    os.makedirs(work)
    t0 = time.time()
    helper = Helper(image, work)
    try:
        check(helper.wait_agent(agent_secs),
              f"{name}: the helper machine (emulated FTDI adapter on an xHCI controller) is up with its guest agent "
              f"in {time.time() - t0:.0f} s", )
        helper.connect_serial()
        q = helper.qga
        # the helper's own kernel sees the adapter: a real USB device for libusb
        rc, out, err = q.sh("for i in $(seq 60); do grep -q 6001 /sys/bus/usb/devices/*/idProduct 2>/dev/null && break; sleep 1; done; "
                            "for d in /sys/bus/usb/devices/*; do [ -f $d/idVendor ] && echo $d $(cat $d/idVendor):$(cat $d/idProduct) $(cat $d/speed); done; "
                            "ls -l /dev/bus/usb/*/ 2>&1 | head; id -u")
        check("0403:6001" in out, f"{name}: the helper's kernel enumerated the emulated adapter ({out.strip()[-300:]!r} {err[-100:]!r})")
        # the client: a static binary, copied in through the guest agent
        t1 = time.time()
        q.put(bin_path, "/root/horcrux-console")
        want = hashlib.sha256(open(bin_path, "rb").read()).hexdigest()
        rc, out, err = q.sh("chmod +x /root/horcrux-console && sha256sum /root/horcrux-console && /root/horcrux-console --version")
        check(want in out, f"{name}: the static client binary is in the helper, byte-identical, in {time.time() - t1:.0f} s "
                           f"({out.strip()[-120:]!r} {err[-100:]!r})")
        addr = _host_ip()
        port = urllib.parse.urlparse(base_url).port or 443
        node = f"https://{addr}:{port}"
        fp = _fingerprint(base_url)
        # run it headless and keep it running (it ends when the stop file exists)
        cmd = (f"cd /root && rm -f stop out.json err.log && HXC_USB_TRACE=1 HORCRUX_PASSWORD='{admin_password}' HOME=/root "
               f"setsid nohup /root/horcrux-console --headless --no-decode --node {node} --user admin --vm {vm_id} "
               f"--cert-sha256 {fp} --warmup-secs 1 --usb {VID_PID} --usb-timeout-secs {attach_secs} "
               f"--hold-secs 900 --hold-stop-file /root/stop > out.json 2> err.log < /dev/null & echo started")
        rc, out, err = q.sh(cmd)
        check("started" in out, f"{name}: the desktop client started in the helper ({out!r} {err!r})")

        def tgt(script, wait=60):
            return gexec(vm_id, SYS_SHELL, ["-c", script], wait)

        def tgt_out(script, wait=60):
            r = tgt(script, wait)
            return (r.get("stdout") or "") + (r.get("stderr") or "")

        # the target enumerates the device the node plugged in
        t2 = time.time()
        found = ""
        end = t2 + attach_secs
        while time.time() < end:
            found = tgt_out("for d in /sys/bus/usb/devices/*; do [ \"$(cat $d/idVendor 2>/dev/null):$(cat $d/idProduct 2>/dev/null)\" = "
                            f"{VID_PID} ] && echo $d; done")
            if found.strip():
                break
            rc, o, e = q.sh("tail -5 /root/err.log")
            if "usb" in o and ('"t":"detached"' in o or '"t":"refused"' in o):
                break
            time.sleep(2)
        if not found.strip():
            rc, o, e = q.sh("tail -30 /root/err.log; cat /root/out.json | tail -5")
            print("---- helper client log\n" + o, flush=True)
            print("---- raw target answer", tgt(f"for d in /sys/bus/usb/devices/*; do echo $d $(cat $d/idVendor 2>&1) $(cat $d/idProduct 2>&1); done"), flush=True)
            print("---- target dmesg / usb\n" + tgt_out("dmesg | grep -iE 'usb|xhci|ftdi' | tail -30; ls -l /sys/bus/usb/devices/; lsmod | grep -iE 'usb|ftdi|xhci'; uname -r"), flush=True)
        check(bool(found.strip()), f"{name}: the target VM enumerates {VID_PID} after the native client redirected it "
                                   f"({time.time() - t2:.1f} s; {found.strip()!r})")
        results["desktop_usb_attach_s"] = round(time.time() - t2, 1)
        # the guest's FTDI driver binds and makes a serial port
        info = tgt_out("modprobe ftdi_sio 2>&1; for i in $(seq 60); do [ -e /dev/ttyUSB0 ] && break; sleep 0.5; done; "
                       "ls -l /dev/ttyUSB0 2>&1; dmesg | grep -iE 'ftdi|ttyUSB|usb 1-|usb [0-9]+-[0-9]+:' | tail -8")
        if re.search(r"^c\S+ .* /dev/ttyUSB0$", info, re.M) is None:
            rc, o, e = q.sh("tail -60 /root/err.log")
            print("---- helper client trace\n" + o[-6000:], flush=True)
        check(re.search(r"^c\S+ .* /dev/ttyUSB0$", info, re.M) is not None,
              f"{name}: ftdi_sio bound and /dev/ttyUSB0 exists in the target ({info.strip()[-300:]!r})")
        nonce = os.urandom(4).hex()
        # target -> adapter: bytes the target writes to /dev/ttyUSB0 arrive on the helper's serial line
        out_msg = f"hxusb-to-host-{nonce}"
        w = tgt_out(f"stty -F /dev/ttyUSB0 115200 raw -echo -hupcl 2>&1; printf '%s' '{out_msg}' > /dev/ttyUSB0; echo rc=$?")
        got = b""
        end = time.time() + 30
        while time.time() < end:
            got = helper.received()
            if out_msg.encode() in got:
                break
            time.sleep(0.3)
        check(out_msg.encode() in got,
              f"{name}: bytes written to /dev/ttyUSB0 in the target arrive on the adapter's serial line in the helper "
              f"({got[-80:]!r}; {w.strip()[-80:]!r})")
        # adapter -> target
        in_msg = f"hxusb-to-guest-{nonce}"
        tgt_out("rm -f /tmp/ftdi.in; setsid nohup sh -c 'stty -F /dev/ttyUSB0 115200 raw -echo -hupcl; "
                f"timeout 40 head -c {len(in_msg)} /dev/ttyUSB0 > /tmp/ftdi.in' > /dev/null 2>&1 < /dev/null & echo bg")
        time.sleep(3)
        helper.ftdi.sendall(in_msg.encode())
        read = ""
        end = time.time() + 40
        while time.time() < end:
            read = tgt_out("cat /tmp/ftdi.in 2>/dev/null")
            if read.strip() == in_msg:
                break
            time.sleep(1)
        check(read.strip() == in_msg,
              f"{name}: bytes sent into the adapter's serial line in the helper are read from /dev/ttyUSB0 in the target ({read!r})")
        # a larger exchange keeps the bytes in order (bulk transfers of many packets)
        blob = hashlib.sha256(nonce.encode()).hexdigest() * 24  # 1536 bytes
        before = len(helper.received())
        tgt_out(f"printf '%s' '{blob}' > /dev/ttyUSB0; echo done")
        end = time.time() + 30
        while time.time() < end and blob.encode() not in helper.received()[before:]:
            time.sleep(0.3)
        check(blob.encode() in helper.received()[before:],
              f"{name}: a {len(blob)} byte write arrives complete and in order")
        if stats:
            st = stats() or {}
            check(st.get("usb_devices") == 1 and st.get("usb_bytes_in", 0) > 0 and st.get("usb_bytes_out", 0) > 0,
                  f"{name}: the node counts the device ({st.get('usb_devices')} device, {st.get('usb_bytes_in')} B in, "
                  f"{st.get('usb_bytes_out')} B out)")
        # detach: the client ends, the node unplugs the device from the target
        rc, o, e = q.sh("touch /root/stop; for i in $(seq 60); do pidof horcrux-console >/dev/null || break; sleep 1; done; "
                        "tail -c 3000 /root/out.json; echo ---; tail -5 /root/err.log")
        last = [ln for ln in o.splitlines() if ln.startswith("{")]
        rep = {}
        try:
            rep = json.loads(last[-1]) if last else {}
        except ValueError:
            pass
        usb = rep.get("usb") or {}
        dev = (usb.get("devices") or [{}])[0]
        results["desktop_usb_report"] = usb
        check(usb.get("allowed") is True and dev.get("connected") is True and not dev.get("error"),
              f"{name}: the client's report says the device connected ({dev}; {usb.get('error')})")
        gone = False
        end = time.time() + 60
        while time.time() < end:
            left = tgt_out("for d in /sys/bus/usb/devices/*; do [ \"$(cat $d/idVendor 2>/dev/null):$(cat $d/idProduct 2>/dev/null)\" = "
                           f"{VID_PID} ] && echo $d; done")
            if not left.strip():
                gone = True
                break
            time.sleep(2)
        check(gone, f"{name}: when the client ends the node takes the device out of the target ({left.strip()!r})")
        results["desktop_usb_total_secs"] = round(time.time() - t0, 1)
    finally:
        try:
            with open(os.path.join(out_dir, "desktop-usb-helper.log"), "w") as f:
                f.write(open(helper.log, errors="replace").read()[-20000:])
        except OSError:
            pass
        helper.stop()

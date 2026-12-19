"""Redirect a QEMU USB disk from a disposable desktop-client VM.

The device is local to the client VM. The Horcrux guest must enumerate it,
read its data, and lose it when the session closes.
"""
import base64
import hashlib
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import time
from urllib.parse import urlsplit

import hx_qga
from hx_console_files_native import _fingerprint


VID_PID = "46f4:0001"
PASSWORD = "Hxc-usb-e2e-pass-1"


def _lsusb(client_exec, vid_pid):
    try:
        return client_exec(f"lsusb -d {vid_pid}")
    except AssertionError:
        return None


def _disk_args(work):
    (work / "disk.raw").write_bytes(DISK_BYTES)
    return ["-drive", f"if=none,id=usb-drive,file={work}/disk.raw,format=raw",
            "-device", "usb-storage,drive=usb-drive,bus=client-usb.0,serial=HXCONSOLE"]


DISK_BYTES = os.urandom(64 * 1024)
DISK = {
    "name": "USB disk", "vid_pid": VID_PID, "qemu": _disk_args, "result": "usb_disk",
    "effect": "reads its bytes",
    "guest": """disk=$(lsblk -ndo NAME,TRAN | awk '$2 == "usb" {print $1; exit}')
test -n "$disk"
dd if="/dev/$disk" bs=1024 count=64 status=none | sha256sum""",
    "expect": lambda seen: hashlib.sha256(DISK_BYTES).hexdigest() in seen,
}


# A virtual camera made by the client VM's own kernel (dummy_hcd + FunctionFS):
# a USB device whose interfaces are the USB video class (VideoControl and
# VideoStreaming), so the redirection sees what a UVC webcam presents, with no
# host hardware. (dummy_hcd cannot allocate the isochronous endpoint of the
# configfs uvc function, and QEMU has no UVC device model.)
WEBCAM_VID_PID = "1d6b:0104"
FFS_DESCRIPTORS = r"""
import os, struct, sys, time
def intf(num, sub):
    return struct.pack("<BBBBBBBBB", 9, 4, num, 0, 0, 0x0e, sub, 0, 1)
descs = intf(0, 1) + intf(1, 2)
blob = struct.pack("<IIIII", 3, 20 + 2 * len(descs), 3, 2, 2) + descs + descs
text = "Horcrux Test Camera".encode() + b"\0"
strings = struct.pack("<IIII", 2, 16 + 2 + len(text), 1, 1) + struct.pack("<H", 0x0409) + text
ep0 = os.open("/dev/hxffs/ep0", os.O_RDWR)
os.write(ep0, blob)
os.write(ep0, strings)
open("/tmp/hxffs.ready", "w").close()
while True:
    os.read(ep0, 4096)
"""
WEBCAM_SETUP = r"""
echo 'blacklist uvcvideo' > /etc/modprobe.d/hx-no-uvc.conf
command -v python3 >/dev/null || { echo 'python3 missing in the client VM'; exit 1; }
modprobe dummy_hcd
modprobe libcomposite
modprobe usb_f_fs
mountpoint -q /sys/kernel/config || mount -t configfs none /sys/kernel/config
g=/sys/kernel/config/usb_gadget/hxcam
mkdir -p $g && cd $g
echo 0x1d6b > idVendor; echo 0x0104 > idProduct
mkdir -p strings/0x409 configs/c.1/strings/0x409 functions/ffs.cam
echo HXCAM01 > strings/0x409/serialnumber
echo Horcrux > strings/0x409/manufacturer
echo "Horcrux Test Camera" > strings/0x409/product
echo "Video" > configs/c.1/strings/0x409/configuration
ln -s functions/ffs.cam configs/c.1/
mkdir -p /dev/hxffs
mount -t functionfs cam /dev/hxffs
rm -f /tmp/hxffs.ready
cat > /tmp/hxffs.py <<'PY'
""" + FFS_DESCRIPTORS + r"""PY
nohup python3 /tmp/hxffs.py > /tmp/hxffs.log 2>&1 &
for i in $(seq 1 50); do test -e /tmp/hxffs.ready && break; sleep 0.2; done
test -e /tmp/hxffs.ready || { cat /tmp/hxffs.log; exit 1; }
ls /sys/class/udc > UDC
"""
WEBCAM = {
    "name": "webcam", "vid_pid": WEBCAM_VID_PID, "qemu": lambda work: [], "result": "usb_webcam",
    "client_setup": WEBCAM_SETUP, "wait": 60,
    "effect": "it keeps its USB video class interfaces",
    "guest": r"""lsusb -d 1d6b:0104 -v 2>/dev/null | grep -E 'bInterfaceClass +14 Video' | sort -u""",
    "expect": lambda seen: "14 Video" in seen,
}


# A QEMU CCID smart-card reader with an emulated card (three self-signed
# certificates in an NSS database), local to the client VM. The Horcrux guest
# reaches the reader through the USB channel, and its own pcscd sees the card.
SMARTCARD_VID_PID = "08e6:4433"


def _card_args(work):
    db = work / "nssdb"
    db.mkdir()
    noise = work / "noise"
    noise.write_bytes(os.urandom(2048))
    subprocess.run(["certutil", "-N", "-d", f"sql:{db}", "--empty-password"], check=True)
    for i in (1, 2, 3):
        subprocess.run(["certutil", "-S", "-d", f"sql:{db}", "-s", f"CN=Horcrux test card {i}",
                        "-n", f"cert{i}", "-x", "-t", "CT,C,C", "-v", "12", "-z", str(noise),
                        "-k", "rsa", "-g", "2048"], check=True, stdout=subprocess.DEVNULL)
    return ["-device", "usb-ccid,bus=client-usb.0",
            "-device", f"ccid-card-emulated,backend=certificates,db=sql:{db},"
                       "cert1=cert1,cert2=cert2,cert3=cert3"]


SMARTCARD = {
    "name": "smart card reader", "vid_pid": SMARTCARD_VID_PID, "qemu": _card_args,
    "result": "usb_smartcard", "wait": 60,
    "effect": "the guest's pcscd sees the reader with a card inserted",
    "guest": r"""systemctl restart pcscd
sleep 2
timeout 8 pcsc_scan 2>&1 | grep -E 'Reader 0|Card inserted|ATR' | head -5 || true""",
    "expect": lambda seen: "Card inserted" in seen,
}


def eventually(probe, seconds, what):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = probe()
        if result:
            return result
        time.sleep(0.5)
    raise AssertionError(what)


def refused(browser, vm, call, admin, login_context, open_console, privilege):
    suffix = "in" if privilege.endswith("Input") else "usb"
    role, user = f"HxcUsb{suffix}", f"hxcusb{suffix}"
    call("POST", "/roles", {"name": role, "privileges": ["VM.Audit", "VM.Console", privilege]}, token=admin)
    call("POST", "/users", {"username": user, "password": PASSWORD,
                            "email": f"{user}@example.test"}, token=admin)
    call("POST", "/acl", {"path": f"/vms/{vm}", "subject_type": "user",
                          "subject": user, "role": role}, token=admin)
    ctx = login_context(browser, user, PASSWORD)
    try:
        page = open_console(ctx, vm, user)
        page.wait_for_function("window.hxc.hello?.usb === false")
        page.evaluate("""() => {
            window.testUsb = window.hxc.pc.createDataChannel("usb", {ordered: true});
            window.testUsb.onmessage = () => { window.unexpectedUsb = true; };
        }""")
        page.wait_for_function("window.testUsb.readyState === 'closed'", timeout=15000)
        assert not page.evaluate("window.unexpectedUsb === true")
    finally:
        ctx.close()


def desktop_usb_e2e(check, results, out, base, vm, desktop, image, gexec, kind=None):
    """Redirect one device local to a disposable desktop-client VM into `vm`.

    `kind` is None for the USB disk or a Kind with the QEMU arguments and
    scripts that create the device (webcam, smart card)."""
    kind = kind or DISK
    vid_pid = kind["vid_pid"]
    port = urlsplit(base).port or 443
    pin = _fingerprint(base)
    # Keep QMP and QGA socket paths short. The backing image remains read-only.
    with tempfile.TemporaryDirectory(prefix="hxc-usb-") as tmp:
        work = Path(tmp)
        share = work / "share"
        share.mkdir()
        shutil.copyfile(desktop, share / "horcrux-console")
        (share / "horcrux-console").chmod(0o755)
        # The runner builds the client against its own (newer) glibc than the Debian client VM
        # has (run 14377: GLIBC_2.43 not found). Ship the runner's shared libraries, including
        # the dynamic loader, and start the client through that loader so it never meets the
        # guest's older libc.
        lib = share / "lib"
        lib.mkdir()
        loader = None
        listing = subprocess.run(["ldd", str(desktop)], check=True, capture_output=True,
                                 text=True).stdout
        for line in listing.splitlines():
            for word in line.split():
                if word.startswith("/") and Path(word).is_file():
                    shutil.copy(Path(word).resolve(), lib / Path(word).name)
                    if Path(word).name.startswith("ld-linux"):
                        loader = Path(word).name
        assert loader, f"no dynamic loader in the ldd output of {desktop}: {listing}"
        overlay = work / "client.qcow2"
        subprocess.run(["qemu-img", "create", "-q", "-f", "qcow2", "-F", "qcow2", "-b",
                        str(Path(image).resolve()), str(overlay)], check=True)
        qga = str(work / "qga")
        with open(Path(out) / "usb-client-qemu.log", "w") as log:
            qemu = subprocess.Popen([
                "qemu-system-x86_64", "-machine", "q35,accel=kvm", "-cpu", "host",
                "-m", "1024", "-smp", "2", "-display", "none", "-monitor", "none",
                "-serial", "stdio",
                "-drive", f"file={overlay},if=virtio,format=qcow2",
                "-netdev", "user,id=net", "-device", "virtio-net-pci,netdev=net",
                "-virtfs", f"local,path={share},mount_tag=hx-test,security_model=none,readonly=on",
                "-device", "qemu-xhci,id=client-usb",
                *kind["qemu"](work),
                "-device", "virtio-serial-pci",
                "-chardev", f"socket,id=ga,path={qga},server=on,wait=off",
                "-device", "virtserialport,chardev=ga,name=org.qemu.guest_agent.0",
            ], stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT)
            try:
                def agent_ready():
                    if qemu.poll() is not None:
                        raise AssertionError("the desktop client VM exited")
                    try:
                        hx_qga.call(qga, "guest-ping", timeout=2)
                        return True
                    except (OSError, RuntimeError):
                        return False

                eventually(agent_ready, 180, "desktop client guest agent did not start")

                def client_exec(script, timeout=60):
                    code, stdout, stderr = hx_qga.run(qga, "/bin/sh", ["-ec", script], timeout=timeout)
                    if code:
                        raise AssertionError(f"desktop client VM command failed ({code}): {stdout} {stderr}")
                    return stdout.strip()

                client_exec("mkdir -p /mnt/hx-test; mount -t 9p -o trans=virtio,version=9p2000.L,ro hx-test /mnt/hx-test")
                if kind.get("client_setup"):
                    client_exec(kind["client_setup"], timeout=120)
                client_lsusb = eventually(lambda: _lsusb(client_exec, vid_pid), 30,
                                          f"client VM does not enumerate {vid_pid}")
                fields = client_lsusb.split()
                device = f"{int(fields[1])}-{int(fields[3].rstrip(':'))}"
                check(vid_pid in client_lsusb, f"client VM enumerates the {kind['name']} ({client_lsusb})")
                check(gexec(vm, "/bin/sh", ["-c", f"command -v lsusb && ! lsusb -d {vid_pid}"])["exit_code"] == 0,
                      f"the Horcrux guest starts without the {kind['name']}")

                argv = [f"/mnt/hx-test/lib/{loader}", "--library-path", "/mnt/hx-test/lib",
                        "/mnt/hx-test/horcrux-console", "--headless",
                        "--node", f"https://10.0.2.2:{port}", "--user", "admin", "--vm", vm,
                        "--cert-sha256", pin, "--usb-device", device, "--hold-secs", "40"]
                start = hx_qga.call(qga, "guest-exec", {
                    "path": "/bin/sh", "arg": ["-ec", "HORCRUX_PASSWORD=admin exec " + shlex.join(argv)],
                    "capture-output": True,
                })
                pid = start["pid"]

                def alive():
                    status = hx_qga.call(qga, "guest-exec-status", {"pid": pid}, timeout=10)
                    if status.get("exited"):
                        stderr = base64.b64decode(status.get("err-data", "")).decode(errors="replace")
                        raise AssertionError(f"desktop console exited early ({status['exitcode']}): {stderr}")
                    return True

                def check_guest_disk():
                    alive()
                    result = gexec(vm, "/bin/sh", ["-ec", f"lsusb -d {vid_pid}\n" + kind["guest"]], timeout=15)
                    last.update(result)
                    return result["stdout"] if result["exit_code"] == 0 and kind["expect"](result["stdout"]) else None

                last = {}
                try:
                    seen = eventually(check_guest_disk, kind.get("wait", 35),
                                      f"{kind['name']} did not enumerate in the Horcrux guest")
                except AssertionError as e:
                    raise AssertionError(f"{e} (last probe: {last})") from None
                check(vid_pid in seen and kind["expect"](seen),
                      f"the Horcrux guest enumerates the redirected {kind['name']} and {kind['effect']} ({seen.strip()})")
                results[kind["result"]] = seen.strip()
                def client_exited():
                    status = hx_qga.call(qga, "guest-exec-status", {"pid": pid}, timeout=10)
                    if not status.get("exited"):
                        return False
                    for fd in ("out", "err"):
                        (Path(out) / f"usb-client.{fd}").write_bytes(base64.b64decode(status.get(f"{fd}-data", "")))
                    check(status["exitcode"] == 0, "the desktop console closed cleanly")
                    return True

                eventually(client_exited, 55, "desktop console did not close")
                eventually(lambda: gexec(vm, "/bin/sh", ["-c", f"! lsusb -d {vid_pid}"], timeout=5)["exit_code"] == 0,
                           40, f"{kind['name']} remained connected after the client exited")
                check(True, f"closing the desktop console disconnects the guest {kind['name']}")
            finally:
                qemu.terminate()
                try:
                    qemu.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    qemu.kill()
                    qemu.wait()

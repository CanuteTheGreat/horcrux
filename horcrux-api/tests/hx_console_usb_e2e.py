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


def desktop_usb_e2e(check, results, out, base, vm, desktop, image, gexec):
    port = urlsplit(base).port or 443
    pin = _fingerprint(base)
    # Keep QMP and QGA socket paths short. The backing image remains read-only.
    with tempfile.TemporaryDirectory(prefix="hxc-usb-") as tmp:
        work = Path(tmp)
        share = work / "share"
        share.mkdir()
        shutil.copyfile(desktop, share / "horcrux-console")
        (share / "horcrux-console").chmod(0o755)
        raw = os.urandom(64 * 1024)
        (work / "disk.raw").write_bytes(raw)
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
                "-drive", f"if=none,id=usb-drive,file={work}/disk.raw,format=raw",
                "-device", "usb-storage,drive=usb-drive,bus=client-usb.0,serial=HXCONSOLE",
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
                client_lsusb = client_exec(f"lsusb -d {VID_PID}")
                fields = client_lsusb.split()
                device = f"{int(fields[1])}-{int(fields[3].rstrip(':'))}"
                check("QEMU USB HARDDRIVE" in client_lsusb, f"client VM enumerates the USB disk ({client_lsusb})")
                check(gexec(vm, "/bin/sh", ["-c", f"command -v lsusb && ! lsusb -d {VID_PID}"])["exit_code"] == 0,
                      "the Horcrux guest starts without the USB disk")

                argv = ["/mnt/hx-test/horcrux-console", "--headless",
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
                    result = gexec(vm, "/bin/sh", ["-ec", f"""
                        lsusb -d {VID_PID}
                        disk=$(lsblk -ndo NAME,TRAN | awk '$2 == "usb" {{print $1; exit}}')
                        test -n "$disk"
                        dd if="/dev/$disk" bs=1024 count=64 status=none | sha256sum
                    """], timeout=5)
                    return result["stdout"] if result["exit_code"] == 0 else None

                seen = eventually(check_guest_disk, 35, "USB disk did not enumerate in the Horcrux guest")
                check(VID_PID in seen and hashlib.sha256(raw).hexdigest() in seen,
                      f"the Horcrux guest enumerates the redirected USB disk and reads its bytes ({seen.strip()})")
                results["usb_disk"] = seen.strip()
                def client_exited():
                    status = hx_qga.call(qga, "guest-exec-status", {"pid": pid}, timeout=10)
                    if not status.get("exited"):
                        return False
                    for fd in ("out", "err"):
                        (Path(out) / f"usb-client.{fd}").write_bytes(base64.b64decode(status.get(f"{fd}-data", "")))
                    check(status["exitcode"] == 0, "the desktop console closed cleanly")
                    return True

                eventually(client_exited, 55, "desktop console did not close")
                eventually(lambda: gexec(vm, "/bin/sh", ["-c", f"! lsusb -d {VID_PID}"], timeout=5)["exit_code"] == 0,
                           40, "USB device remained connected after the client exited")
                check(True, "closing the desktop console disconnects the guest USB disk")
            finally:
                qemu.terminate()
                try:
                    qemu.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    qemu.kill()
                    qemu.wait()

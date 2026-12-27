"""Wait until the Alpine test guest has booted, by the guest's own word.

The console e2e drivers used to sleep a fixed 40 s after starting the VM and
then type `root`. On a loaded CI host Alpine needs longer (run 62679 and a
local repeat on a busy host: the serial log still showed ISOLINUX `boot:`
when the keystrokes were typed), so the keystrokes reached a guest that was
not listening and the first "logged in" check failed. Input that is typed
before the guest reads its keyboard is not lost by the console; the test must
not send it. The guest's serial console prints `login:` once init is done,
so wait for that line and fail with the serial tail when it never comes.
"""
import glob
import os
import time


def serial_log(vm_id):
    found = glob.glob(f"/tmp/hxc-*/vms/{vm_id}.serial.log")
    return max(found, key=os.path.getmtime) if found else None


def wait_guest_login(vm_id, timeout=None, settle=3.0):
    """Block until the VM's serial log shows a login prompt; returns seconds waited."""
    timeout = timeout or int(os.environ.get("HXC_ALPINE_BOOT_MAX", "900"))
    start = time.time()
    text = ""
    while time.time() - start < timeout:
        p = serial_log(vm_id)
        if p:
            try:
                with open(p, "rb") as f:
                    text = f.read().decode(errors="replace")
            except OSError:
                text = ""
            if "login:" in text:
                time.sleep(settle)
                waited = time.time() - start
                print(f"ok - guest {vm_id} booted: login prompt on the serial console {waited:.0f} s after waiting began", flush=True)
                return waited
        time.sleep(0.5)
    raise SystemExit(f"FAIL guest {vm_id} showed no login prompt in {timeout} s; serial log tail: {text[-400:]!r}")


def qmp_socket(vm_id):
    for pid in os.listdir("/proc"):
        if not pid.isdigit():
            continue
        try:
            argv = open(f"/proc/{pid}/cmdline", "rb").read().split(b"\0")
        except OSError:
            continue
        if argv and b"qemu-system" in argv[0] and any(vm_id.encode() in a for a in argv):
            argv = [a.decode(errors="replace") for a in argv]
            for i, a in enumerate(argv[:-1]):
                if a == "-qmp" and argv[i + 1].startswith("unix:"):
                    return argv[i + 1][len("unix:"):].split(",")[0]
    return None


def guest_picture_hash(vm_id, out_dir):
    """Hash of the guest's own framebuffer (QMP screendump), independent of any console stream."""
    import hashlib
    import json
    import socket
    sock = qmp_socket(vm_id)
    if not sock:
        return None
    path = f"{out_dir}/qmp-shot-{time.monotonic_ns()}.ppm"
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(30)
    try:
        s.connect(sock)
        f = s.makefile("rw")
        f.readline()
        for cmd in ({"execute": "qmp_capabilities"}, {"execute": "screendump", "arguments": {"filename": path}}):
            f.write(json.dumps(cmd) + "\n")
            f.flush()
            while True:
                line = json.loads(f.readline())
                if "return" in line or "error" in line:
                    break
            if "error" in line:
                return None
        with open(path, "rb") as fh:
            return hashlib.sha1(fh.read()).hexdigest()
    except (OSError, ValueError):
        return None
    finally:
        s.close()
        try:
            os.unlink(path)
        except OSError:
            pass

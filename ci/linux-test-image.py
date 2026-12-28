#!/usr/bin/env python3
"""Debian test image for Horcrux Console CI (C2b, Linux guest path).

    linux-test-image.py OUT.qcow2

Downloads Debian's official `nocloud` image (root logs in on the serial
console without a password; checksum from Debian's SHA512SUMS), boots it
once under QEMU with user-mode NAT, installs FFmpeg (the guest tools'
capture/encode backend), the QEMU guest agent and CUPS (the guest tools'
Horcrux printer, C5) from Debian's mirror and
powers it off. The Horcrux guest tools are deliberately NOT installed: the
e2e proves that the node installs their .deb through the guest agent.

Env: HXL_RELEASE (default trixie), HXL_DEBIAN_NUM (13), HXL_MIRROR
(https://cloud.debian.org/images/cloud), HXL_CACHE (download cache dir,
default next to OUT). HXL_MOBILE=1 adds a headless X11 server, xrandr and xclip.
HXL_PACKAGES replaces the whole apt list (default: FFmpeg, QEMU guest agent, CUPS, ...).
HXL_GNOME=1 adds a real GNOME desktop (gdm3 + gnome-shell, graphical.target,
12 GiB disk) and leaves tty1 to GDM: the guest where the greeter, the
Wayland/X11 session and the console capture have to coexist.
"""
import hashlib
import os
import socket
import subprocess
import sys
import threading
import time
import urllib.request

REL = os.environ.get("HXL_RELEASE", "trixie")
NUM = os.environ.get("HXL_DEBIAN_NUM", "13")
MIRROR = os.environ.get("HXL_MIRROR", "https://cloud.debian.org/images/cloud")
NAME = f"debian-{NUM}-nocloud-amd64.qcow2"
# throwaway test VM without a network in the e2e; its console logs root in
PASSWORD = "hxci"


def fetch(url, timeout=600):
    req = urllib.request.Request(url, headers={"User-Agent": "horcrux-ci/1.0"})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return r.read()


def main(out):
    t0 = time.time()
    cache = os.environ.get("HXL_CACHE") or os.path.dirname(os.path.abspath(out))
    os.makedirs(cache, exist_ok=True)
    base = f"{MIRROR}/{REL}/latest"
    sums = fetch(f"{base}/SHA512SUMS").decode()
    want = next((ln.split()[0] for ln in sums.splitlines() if ln.strip().endswith(NAME)), None)
    if not want:
        raise SystemExit(f"FAIL {NAME} not in {base}/SHA512SUMS")
    src = os.path.join(cache, NAME)
    have = hashlib.sha512(open(src, "rb").read()).hexdigest() if os.path.exists(src) else ""
    if have != want:
        data = fetch(f"{base}/{NAME}", 1200)
        if hashlib.sha512(data).hexdigest() != want:
            raise SystemExit("FAIL checksum of the downloaded Debian image")
        open(src + ".part", "wb").write(data)
        os.replace(src + ".part", src)
    print(f"ok - {NAME} ({want[:16]}...)", flush=True)
    work = out + ".part"
    subprocess.run(["qemu-img", "convert", "-O", "qcow2", src, work], check=True)
    subprocess.run(["qemu-img", "resize", "-q", work, "12G" if os.environ.get("HXL_GNOME") == "1" else "8G"], check=True)
    ser = out + ".serial.sock"
    log = out + ".serial.log"
    for p in (ser, log):
        if os.path.exists(p):
            os.unlink(p)
    kvm = os.access("/dev/kvm", os.W_OK)
    q = subprocess.Popen([
        "qemu-system-x86_64", "-machine", "q35" + (",accel=kvm" if kvm else ""),
        "-cpu", "host" if kvm else "max", "-m", "1536", "-smp", "2",
        "-drive", f"file={work},if=virtio,format=qcow2,cache=unsafe",
        "-netdev", "user,id=n0", "-device", "virtio-net-pci,netdev=n0",
        "-chardev", f"socket,id=s0,path={ser},server=on,wait=off,logfile={log}", "-serial", "chardev:s0",
        "-display", "none", "-vga", "std",
        # systemd credentials over SMBIOS: systemd-firstboot (trixie's
        # nocloud image runs it on the first boot) takes its answers from
        # here instead of prompting on the console
        "-smbios", "type=11,value=io.systemd.credential:firstboot.locale=C.UTF-8",
        "-smbios", "type=11,value=io.systemd.credential:firstboot.keymap=us",
        "-smbios", "type=11,value=io.systemd.credential:firstboot.timezone=UTC",
        "-smbios", f"type=11,value=io.systemd.credential:passwd.plaintext-password.root={PASSWORD}",
        "-smbios", "type=11,value=io.systemd.credential:system.hostname=hxg-deb",
    ], stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)
    for _ in range(50):
        if os.path.exists(ser):
            break
        time.sleep(0.2)
    s = socket.socket(socket.AF_UNIX)
    s.connect(ser)

    def drain():
        while True:
            try:
                if not s.recv(4096):
                    return
            except OSError:
                return
    threading.Thread(target=drain, daemon=True).start()

    def text():
        return open(log, errors="replace").read()

    def wait(marker, secs):
        end = time.time() + secs
        while time.time() < end:
            if marker in text():
                return True
            if q.poll() is not None:
                return False
            time.sleep(1)
        return False

    def send(line):
        for ch in line:
            s.send(ch.encode())
            time.sleep(0.01)

    if not wait("login:", 300):
        q.kill()
        raise SystemExit("FAIL no login prompt on the serial console: " + text()[-1500:])
    # the first "login:" can show up (or the typed login can be swallowed) while the
    # guest is still starting its services (run 13086: root + the apt line were lost and
    # the 15 min apt wait ran out), so log in until a probe command is answered
    for _ in range(6):
        send("\x03\nroot\n")
        if wait("Password:", 15):
            send(PASSWORD + "\n")
        time.sleep(3)
        send("echo HXL_$((40+1))_UP\n")
        if wait("HXL_41_UP", 30):
            break
        time.sleep(10)
    else:
        q.kill()
        raise SystemExit("FAIL no root shell on the serial console: " + text()[-1500:])
    # one marker per step; the arithmetic keeps the echo of the command
    # itself from matching
    gnome = os.environ.get("HXL_GNOME") == "1"
    gnome_packages = (" gdm3 gnome-shell gnome-session gnome-settings-daemon xwayland mesa-vulkan-drivers"
                      " libgl1-mesa-dri adwaita-icon-theme fonts-dejavu-core dbus-x11") if gnome else ""
    mobile_packages = " xserver-xorg-core xserver-xorg-video-dummy x11-xserver-utils xclip" if os.environ.get("HXL_MOBILE") == "1" else ""
    mobile_packages += gnome_packages
    # HXL_PACKAGES replaces the default list (the Occlumency e2e needs a browser and Xvfb, not FFmpeg and CUPS)
    packages = os.environ.get("HXL_PACKAGES") or (
        "ffmpeg qemu-guest-agent cups cups-client cups-filters fdisk usbutils libusbredirhost1t64 pcscd libccid pcsc-tools" + mobile_packages)
    if gnome:
        send("export DEBIAN_FRONTEND=noninteractive; apt-get update -q >/dev/null 2>&1; apt-get install -y -q fdisk >/dev/null 2>&1; echo HXL_$((40+3))_FDISK $?\n")
        if not wait("HXL_43_FDISK 0", 300):
            q.kill()
            raise SystemExit("FAIL installing fdisk: " + text()[-1500:])
        send("r=$(findmnt -no SOURCE /); d=/dev/$(lsblk -no PKNAME $r); n=$(cat /sys/class/block/${r#/dev/}/partition); "
             "sfdisk --relocate gpt-bak-std $d && echo ', +' | sfdisk -q -N $n --no-reread --force $d && "
             "partx -u $d && resize2fs $r >/dev/null 2>&1 && df -h / | tail -1; echo HXL_$((40+5))_GROW $?\n")
        if not wait("HXL_45_GROW 0", 120):
            q.kill()
            raise SystemExit("FAIL growing the root file system: " + text()[-1500:])
    send("export DEBIAN_FRONTEND=noninteractive; apt-get update -q >/dev/null 2>&1; "
         f"apt-get install -y -q --no-install-recommends {packages} >/tmp/apt.log 2>&1; "
         "echo HXL_$((40+2))_APT $?\n")
    if not wait("HXL_42_APT 0", 1800 if gnome else 900):
        q.kill()
        raise SystemExit("FAIL apt-get install ffmpeg qemu-guest-agent cups: " + text()[-1500:])
    print("ok - guest packages installed", flush=True)
    # the image's root file system is ~3 GiB: grow it to the resized disk
    # (FFmpeg + CUPS and the e2e's files need the room)
    if not gnome:
        send("r=$(findmnt -no SOURCE /); d=/dev/$(lsblk -no PKNAME $r); n=$(cat /sys/class/block/${r#/dev/}/partition); "
             "sfdisk --relocate gpt-bak-std $d && echo ', +' | sfdisk -q -N $n --no-reread --force $d && "
             "partx -u $d && resize2fs $r >/dev/null 2>&1 && df -h / | tail -1; echo HXL_$((40+5))_GROW $?\n")
        if not wait("HXL_45_GROW 0", 120):
            q.kill()
            raise SystemExit("FAIL growing the root file system: " + text()[-1500:])
    print("ok - root file system grown: " + [l for l in text().splitlines() if l.startswith("/dev/")][-1:].__repr__(), flush=True)
    # root shell on the graphical console (tty1) so the e2e can type into it
    if gnome:
        send("systemctl set-default graphical.target; systemctl enable gdm3 >/dev/null 2>&1; echo HXL_$((40+4))_TTY $?\n")
    else:
        send("mkdir -p /etc/systemd/system/getty@tty1.service.d; printf '[Service]\\nExecStart=\\n"
         "ExecStart=-/sbin/agetty --autologin root --noclear %%I $TERM\\n' "
         ">/etc/systemd/system/getty@tty1.service.d/autologin.conf; echo HXL_$((40+4))_TTY $?\n")
    wait("HXL_44_TTY 0", 30)
    send("apt-get clean; ffmpeg -hide_banner -version | head -1; "
         "systemctl is-enabled qemu-guest-agent; echo HXL_$((40+3))_DONE\n")
    wait("HXL_43_DONE", 60)
    send("systemctl poweroff\n")
    try:
        q.wait(timeout=180)
    except subprocess.TimeoutExpired:
        q.kill()
        raise SystemExit("FAIL the guest did not power off")
    os.replace(work, out)
    for p in (ser, log):
        if os.path.exists(p):
            os.unlink(p)
    print(f"PASS Debian test image {out} in {time.time() - t0:.0f} s", flush=True)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    main(os.path.abspath(sys.argv[1]))

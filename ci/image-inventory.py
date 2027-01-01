#!/usr/bin/env python3
"""image-inventory.py ROLE IMAGE_DIR [--json OUT]: what is INSIDE an Occlumency VM image, and the rules each image must keep.
ROLE: netvm | usbvm | audiovm. Reads initrd.img (gzip'ed newc cpio, parsed here: no cpio tool needed) and vmlinuz of the directory, prints every file with its size,
the sizes of the parts, and fails when the image has something its VM does not need: a login of any kind (login, getty, sshd, ssh, passwd/shadow with a real account),
kernel modules, and for the USB VM and the audio VM any network tool or network configuration (ip, udhcpc, wget, nc, telnet ...), any disk tool, and the other VM's
programs (no sound program in the USB VM, no USB program in the audio VM). The kernel's own configuration is checked by tools/kernel/check-fragment.py in the build.
With --busybox-exact (the image build workflow): the busybox BINARY itself must contain exactly the applets the image links and nothing else (`busybox --list`; the shell's second name
`ash` is allowed when `sh` is linked). A stage3's full busybox has ~400 applets (getty, login, wget, nc ...) that work as `busybox getty` although nothing links them; that is what this refuses.
Without the flag (the lab, which installs the PUBLISHED packages, some of which are older than the rule) the number of applets in the binary is only printed.
Run: python3 -I ci/image-inventory.py usbvm /tmp/img [--busybox-exact]"""
import gzip, json, os, re, struct, subprocess, sys, tempfile

ALLOWED = {  # executables of OUR making (and the only ones that may be named hx-*)
    "netvm": {"hx-netvm-agent"},
    "usbvm": {"hx-usb-agent"},
    "audiovm": {"hx-audio-agent"},
}
NEVER = {"login", "getty", "agetty", "mingetty", "sshd", "ssh", "su", "sudo", "passwd", "shadow", "telnetd", "dropbear"}
NEVER_SVC = {"ip", "ifconfig", "route", "udhcpc", "udhcpd", "wget", "curl", "nc", "netcat", "telnet", "ping", "traceroute", "nft", "iptables", "dnsmasq",
             "mkfs", "mke2fs", "fdisk", "parted", "mdadm", "lvm", "cryptsetup", "modprobe", "insmod", "depmod"}
SOUND = {"aplay", "amixer", "arecord", "libasound.so.2", "hx-audio-agent", "alsa"}
USB = {"hx-usb-agent", "lsusb", "usbutils"}


def newc(data):
    out, o = [], 0
    while True:
        if data[o:o + 6] != b"070701":
            raise SystemExit("not a newc cpio archive")
        f = [int(data[o + 6 + 8 * i:o + 14 + 8 * i], 16) for i in range(13)]
        mode, size, namesize = f[1], f[6], f[11]
        name = data[o + 110:o + 110 + namesize - 1].decode()
        o += 110 + namesize
        o = (o + 3) & ~3
        body = data[o:o + size]
        o = (o + size + 3) & ~3
        if name == "TRAILER!!!":
            return out
        out.append((name.lstrip("./") or ".", mode, size, body))


def busybox_applets(ents):
    """the applets compiled into the image's bin/busybox: run it with --list (it is a static x86-64 program; the build and the lab run on x86-64). None when it cannot be run."""
    for n, m, s, b in ents:
        if n in ("bin/busybox", "usr/bin/busybox") and (m & 0o170000) == 0o100000:
            with tempfile.TemporaryDirectory() as t:
                f = os.path.join(t, "busybox")
                open(f, "wb").write(b)
                os.chmod(f, 0o700)
                try:
                    return set(subprocess.run([f, "--list"], capture_output=True, text=True, timeout=30, check=True).stdout.split())
                except (OSError, subprocess.SubprocessError):
                    return None
    return None


def main():
    a = [x for x in sys.argv[1:] if not x.startswith("--")]
    role, d = a[0], a[1]
    assert role in ALLOWED, role
    ents = newc(gzip.open(os.path.join(d, "initrd.img")).read())
    kernel = os.path.getsize(os.path.join(d, "vmlinuz")) if os.path.exists(os.path.join(d, "vmlinuz")) else 0
    initrd = os.path.getsize(os.path.join(d, "initrd.img"))
    files = [(n, m, s) for n, m, s, _ in ents if (m & 0o170000) == 0o100000]
    links = [(n, b.decode()) for n, m, s, b in ents if (m & 0o170000) == 0o120000]
    bad = []
    # programs and libraries: executables and the busybox applet links. A data file (etc/passwd, etc/hx-image-version) is judged by what is in it, not by its name.
    names = {os.path.basename(n) for n, m, _ in files if m & 0o111} | {os.path.basename(n) for n, _ in links}
    for n in sorted(names & NEVER):
        bad.append(f"{n}: a login or account tool has no place in the {role} image")
    for n, m, s, b in ents:
        if n in ("etc/shadow", "etc/gshadow") or re.search(r"\.ko(\.|$)", n):
            bad.append(f"{n}: no password file and no kernel module in the image")
        if n == "etc/passwd":
            for line in b.decode().splitlines():
                u = line.split(":")
                if len(u) > 6 and u[0] != "nobody" and not u[6].endswith(("nologin", "false")):
                    bad.append(f"etc/passwd: account {u[0]} has a shell ({u[6]})")
                if len(u) > 1 and u[1] not in ("x", "*", "!"):
                    bad.append(f"etc/passwd: account {u[0]} has a password field")
    linked = {os.path.basename(n) for n, t in links if t == "busybox"}
    binary = busybox_applets(ents)
    if "--busybox-exact" in sys.argv and role != "netvm":
        if binary is None:
            bad.append("bin/busybox cannot be run with --list: the applets in it are not known")
        else:
            extra = binary - linked - ({"ash"} if "sh" in linked else set())
            if extra:
                bad.append(f"the busybox binary carries {len(extra)} applets that nothing links and the VM does not use (build it with only the applets it needs): {' '.join(sorted(extra)[:12])}{' ...' if len(extra) > 12 else ''}")
            if linked - binary:
                bad.append(f"linked applets missing in the busybox binary: {' '.join(sorted(linked - binary))}")
    own = {n for n in names if n.startswith("hx-")}
    if own - ALLOWED[role]:
        bad.append(f"programs of ours that do not belong to the {role} image: {sorted(own - ALLOWED[role])}")
    if not ALLOWED[role] <= own:
        bad.append(f"the {role} image lacks its own agent {sorted(ALLOWED[role] - own)}")
    if role != "netvm":
        for n in sorted(names & NEVER_SVC):
            bad.append(f"{n}: the {role} image has no network device, no disk and no module loader: nothing here needs it")
        other = SOUND if role == "usbvm" else USB
        for n in sorted(x for x in names if x in other or any(x.startswith(o + ".") for o in other)):
            bad.append(f"{n}: belongs to the other service VM")
        if not os.path.exists(os.path.join(d, "vmlinuz")):
            bad.append("no vmlinuz: the image carries its own kernel")
        if not any(n == "init" for n, _, _ in files):
            bad.append("no /init")
    print(f"{role} image: initrd.img {initrd} bytes (unpacked {sum(s for _, _, s in files)}), vmlinuz {kernel} bytes, {len(files)} files, {len(links)} links")
    for n, m, s in sorted(files, key=lambda x: -x[2])[:int(os.environ.get("INVENTORY_TOP", "400"))]:
        print(f"  {s:>10}  {n}{'  (executable)' if m & 0o111 else ''}")
    print("  applets of busybox: " + " ".join(sorted(linked)))
    print(f"  applets in the busybox binary: {len(binary) if binary is not None else 'unknown'}" + ("" if binary is None or not (binary - linked - {"ash"}) else "  (more than are linked: the image was built with a full busybox)"))
    if "--json" in sys.argv:
        out = sys.argv[sys.argv.index("--json") + 1]
        json.dump({"role": role, "initrd_bytes": initrd, "kernel_bytes": kernel, "unpacked_bytes": sum(s for _, _, s in files), "files": len(files),
                   "executables": sorted(os.path.basename(n) for n, m, s in files if m & 0o111 and not n.startswith(("lib", "usr/lib"))),
                   "applets": sorted(linked), "busybox_binary_applets": sorted(binary) if binary is not None else None}, open(out, "w"), indent=1)
    if bad:
        print("INVENTORY FAIL:\n  " + "\n  ".join(bad))
        sys.exit(1)
    print(f"INVENTORY OK: nothing in the {role} image that its VM does not need")


main()

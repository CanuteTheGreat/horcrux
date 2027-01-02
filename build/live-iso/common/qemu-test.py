#!/usr/bin/env python3
"""QEMU test for a live/installer ISO: guided installer (serial TUI + VGA TUI), unattended install,
reboot, and security/web assertions on the INSTALLED system.

  qemu-test.py --iso X.iso --project horcrux --mode uefi --media usb --flow auto|tui|tui-vga \
               [--fs ext4|xfs|zfs] [--zfs-raid single|mirror] [--ssh-password-opt-in] --out DIR

flows
  auto     GRUB entry "Automated install" + an answer file on a volume labelled <PROJECT>-ANSWERS
           (root_password_hash + ssh key), unattended, powers off.
  tui      GRUB entry "Install (serial console)": the curses installer is driven over the serial
           line with scripted keystrokes (expect-style; a small VT100 emulator reads the screen).
  fallback "Automated install" entry WITHOUT an answer file: must refuse (no default install) and start the
           guided installer on the VGA console instead (cheap: boots, checks, no install).
  tui-vga  default GRUB entry, VGA console only: keystrokes through QMP send-key, PNG screenshots of
           every installer screen (docs/ISO-INSTALL.md) via QMP screendump.

Asserts on the installed system: password root login over SSH is refused (unless the run opts in),
the configured key is accepted, the web UI answers on the chosen IP (QEMU forwards to that guest
address), plus file system / host name / time zone / ZFS mirror state.
Python stdlib + qemu + openssh-client (+ sshpass, mke2fs) only.
Exit 0 = every step passed; evidence (serial logs, screens/, PNGs, result.json) goes to --out.
"""
import init_cmds
import argparse, json, os, re, shutil, socket, ssl, struct, subprocess, uuid, sys, tempfile, threading, time, urllib.error, urllib.request, zlib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import headless_gates as HG
import bootwait
import udisks_gate as UG
import login_text as LT
import tui_walk as TW

PROJECTS = {
    "horcrux": dict(svc="horcrux-api", port=443, web_user="hxadmin", pam="horcrux", admin_group="horcrux-admin",   # the web UI signs in SYSTEM users (PAM): the installer-created user
                     health=["/api/health", "/"], pwfile="/var/lib/horcrux/initial-admin-password", old_pw="horcrux",
                    seedfile="/etc/horcrux/admin-password",
                    services=["horcrux-api"], forward=False, dbfiles=[], logdirs=["/var/log/horcrux"]),
    "patronus": dict(svc="patronus-web", port=443, web_user="pxadmin", pam="patronus", admin_group="patronus-admin", health=["/login"], pwfile="/var/lib/patronus/initial-admin-password", old_pw="patronus",
                     seedfile="/var/lib/patronus/initial-admin-password",
                     services=["patronus-firewall", "patronus-applyd", "patronus-web"], forward=True,
                     dbfiles=["/var/lib/patronus/config.db"], dbuser="patronus", logdirs=["/var/log/patronus"]),
}
def installer_profile():
    """The project's installer profile (project/overlay/etc/live-installer/profile.toml of this tree): the screens the text flow meets.
    A profile that cannot be read is an ERROR, never `{}`: the key walk then silently leaves out the optional screens (Patronus' bonds/VLANs page) and
    types every following key into the wrong screen, so the guided install is never confirmed and nothing is written (found 2026-12-27: a harness started
    from a copy of common/ without project/ looked like "the arm64 guided install never writes the disk")."""
    f = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "project", "overlay", "etc", "live-installer", "profile.toml")
    try:
        import tomllib
        with open(f, "rb") as fh:
            return tomllib.load(fh)
    except (OSError, ImportError, ValueError) as e:
        raise SystemExit(f"[FAIL] installer-profile cannot read {os.path.normpath(f)} ({e}): run qemu-test.py from a full checkout "
                         "(common/ next to project/) with python >= 3.11; the walk of the guided installer depends on it")


PW = "Kx9!mQv2-tle-77Zp"          # >= 12 chars, mixed: passes the installer's strength rules
PW_DISK = "Dq4#sB8-luks-63Nw"       # the disk passphrase (xfs-luks): the installer refuses any account password equal to it (secretcheck), so it is its own secret
PW2, PW3 = "Rv7#nQ4-zeta-91Lk", "Tb3$wH8-omega-52Ud"   # console-menu password reset / factory reset
FWD_BIND = os.environ.get("QT_FWD_BIND", "127.0.0.1")     # 0.0.0.0 inside a container whose ports are published (screenshots of the web UI from outside)


def _port_free(port, bind=None):
    import socket
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 0)
        s.bind((bind or FWD_BIND, port))
        return True
    except OSError:
        return False
    finally:
        s.close()


def pick_fwd_ports():
    """Host-side hostfwd ports for this process. Fixed 1822x/1244x numbers collided
    when several QEMU guests ran on one host ('Could not set up host forwarding rule'),
    so every process takes a free random block; QT_FWD_WEB/SSH/WAN override it."""
    import random
    env = [os.environ.get(k) for k in ("QT_FWD_WEB", "QT_FWD_SSH", "QT_FWD_WAN")]
    if all(env):
        return tuple(int(x or 0) for x in env)
    rnd = random.SystemRandom()
    for _ in range(200):
        base = rnd.randrange(20000, 60000 - 8)
        web, ssh, ssh2, wan = base, base + 1, base + 2, base + 3   # ssh2 = ssh+1 (WAN sshd forward), wan = FWD_WAN
        cand = (web, ssh, ssh2, wan)
        if all(_port_free(p) for p in cand):
            return web, ssh, wan
    raise RuntimeError("no free host ports for QEMU hostfwd")


FWD_WEB, FWD_SSH, FWD_WAN = pick_fwd_ports()

# ----------------------------------------------------------------------------- architectures
import platform as _platform
HOST_ARCH = {"amd64": "x86_64", "arm64": "aarch64"}.get(_platform.machine().lower(), _platform.machine().lower())
ARCHS = {
    "x86_64": dict(qemu="qemu-system-x86_64", serial="ttyS0", bios=True, nic="virtio-net-pci", gpu=["-device", "VGA"]),
    "aarch64": dict(qemu="qemu-system-aarch64", serial="ttyAMA0", bios=False, nic="virtio-net-pci,romfile=", gpu=["-device", "virtio-gpu-pci"]),
    "riscv64": dict(qemu="qemu-system-riscv64", serial="ttyS0", bios=False, nic="virtio-net-pci,romfile=", gpu=["-device", "virtio-gpu-pci"]),
}
SLOW = 1.0


class InstallStall(Exception):
    """the installer guest went silent (see Runner.phase1)"""


INSTALL_STALL_S = 480      # a healthy install prints a progress line at least every ~30 s on KVM; 480 s of total silence is a hung guest


def T(sec):
    """a timeout in seconds, scaled for emulation speed"""
    return sec * SLOW


def boot_window():
    """how long a BOOTING guest may show no sign of life (no serial byte, QEMU disk write or CPU) before a boot wait gives up (bootwait.py). It is not a
    boot-time limit: a slow host that keeps working is waited for as long as it takes (the stall guard's own window ends a hung job)."""
    v = os.environ.get("QEMU_BOOT_STALL_SECS", "").strip()
    return float(v) if v else T(200)


# ----------------------------------------------------------------------------- stall guard (no total-time limit)
# Ron's rule: no fixed time limits on work. A stuck test must still FAIL instead of holding a runner forever, so it is stopped on EVIDENCE of no
# progress only: no new serial bytes AND no QEMU disk write AND no QEMU CPU for a whole stall window (common/stallguard.py; env QEMU_STALL_SECS,
# default 1200 s KVM / 2700 s TCG). ci-run.sh runs every harness script under `stallguard.py` (HX_STALLGUARD=1); arm_stall_guard() is the same
# guard in-process for a harness started by hand. SIGTERM (job cancelled / the wrapper's stall kill) kills every QEMU this process started.
LIVE_VMS = []


def kill_all_vms():
    for v in list(LIVE_VMS):
        try:
            if v.p.poll() is None:
                v.p.kill()
        except Exception:
            pass


# ----------------------------------------------------------------------------- guest RAM vs the job container's memory cap
# A guest as large as the container's cgroup limit is OOM-killed as soon as it has touched all of its RAM (ZFS ARC + page cache while the
# installer copies the system): the harness then only saw QEMU vanish and reported "installer-finished timeout" (daily gnome-light on the
# 6g KVM lane, runs 13121/13532: 6144 MB guest, memory.max 6 GiB, "Memory cgroup out of memory: Killed process (qemu-system-x86)").
GUEST_HEADROOM_MB = 768      # QEMU's own memory + the harness/tee processes in the same container
GUEST_FLOOR_MB = 4608        # below this the desktop + ZFS + hibernate run is not meaningful: fail with a clear message instead


def cgroup_mem_limit_mb(paths=("/sys/fs/cgroup/memory.max", "/sys/fs/cgroup/memory/memory.limit_in_bytes")):
    """this process's cgroup memory limit in MiB, or None when there is none (cgroup v2 'max', v1's huge number, no file)"""
    for p in paths:
        try:
            v = open(p).read().strip()
        except OSError:
            continue
        if v.isdigit() and int(v) < (1 << 50):
            return int(v) >> 20
        return None
    return None


def fit_guest_mem(want_mb, limit_mb, headroom_mb=GUEST_HEADROOM_MB, floor_mb=GUEST_FLOOR_MB):
    """(guest MiB, note): the wanted size when it fits under the container limit, else the largest 256 MiB multiple that does.
    Raises SystemExit when even the floor does not fit (a clear failure beats a guest killed mid-install)."""
    if not limit_mb or want_mb + headroom_mb <= limit_mb:
        return want_mb, ""
    fit = (limit_mb - headroom_mb) // 256 * 256
    if fit < floor_mb:
        raise SystemExit(f"[FAIL] guest-memory-fits-the-job-container cgroup limit {limit_mb} MiB leaves {fit} MiB for the guest (< {floor_mb} MiB): "
                         f"run this test on a lane with at least {floor_mb + headroom_mb} MiB")
    return fit, f"guest RAM {want_mb} -> {fit} MiB: the job container is capped at {limit_mb} MiB ({headroom_mb} MiB kept for QEMU + harness)"


def _vm_serial_files():
    return [v.log.name for v in list(LIVE_VMS) if getattr(v, "log", None) is not None]


def arm_stall_guard():
    import signal
    import stallguard

    def _term(*_):
        kill_all_vms()
        print("[FAIL] terminated by SIGTERM (job cancelled or stalled): test stopped, QEMU killed", flush=True)
        os._exit(124)

    try:
        signal.signal(signal.SIGTERM, _term)
    except ValueError:
        pass
    if os.environ.get("HX_STALLGUARD"):
        return None            # the stallguard.py wrapper around this process already watches it

    def _stall(info):
        errs = [v.log.name.replace("-serial.log", "-qemu.err") for v in list(LIVE_VMS) if getattr(v, "log", None) is not None]
        print(stallguard.stall_report(info, _vm_serial_files(), errs), flush=True)
        kill_all_vms()
        os._exit(124)

    g = stallguard.StallGuard(lambda: stallguard.default_window(SLOW > 1), root_pid=os.getpid(), files_fn=_vm_serial_files,
                              poll=float(os.environ.get("QEMU_STALL_POLL", 30)), cpu_pct=float(os.environ.get("QEMU_STALL_CPU_PCT", 3)), on_stall=_stall)
    g.start_thread()
    return g


arm_deadline = arm_stall_guard      # old name, kept for callers outside this tree


# ----------------------------------------------------------------------------- png / screens
def png_from_ppm(ppm_path, png_path):
    d = open(ppm_path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+(\d+)\s", d)
    w, h = int(m.group(1)), int(m.group(2))
    px = d[m.end():]
    raw = b"".join(b"\x00" + px[y * w * 3:(y + 1) * w * 3] for y in range(h))

    def ch(t, b):
        c = struct.pack(">I", len(b)) + t + b
        return c + struct.pack(">I", zlib.crc32(t + b) & 0xFFFFFFFF)
    open(png_path, "wb").write(b"\x89PNG\r\n\x1a\n" + ch(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) +
                               ch(b"IDAT", zlib.compress(raw, 6)) + ch(b"IEND", b""))


class VT:
    """Minimal VT100 screen model: enough for ncurses output (cup, cuf/cub/cuu/cud, ed, el, scroll)."""

    def __init__(self, rows=24, cols=80):
        self.rows, self.cols = rows, cols
        self.g = [[" "] * cols for _ in range(rows)]
        self.r = self.c = 0
        self.st = 0
        self.buf = ""

    def scroll(self):
        self.g.pop(0)
        self.g.append([" "] * self.cols)

    def nl(self):
        if self.r == self.rows - 1:
            self.scroll()
        else:
            self.r += 1

    def put(self, ch):
        if self.c >= self.cols:
            self.c = 0
            self.nl()
        self.g[self.r][self.c] = ch
        self.c += 1

    def feed(self, data):
        for ch in data.decode("latin-1"):
            if self.st == 0:
                if ch == "\x1b":
                    self.st = 1
                elif ch == "\r":
                    self.c = 0
                elif ch == "\n":
                    self.nl()
                elif ch == "\b":
                    self.c = max(0, self.c - 1)
                elif ch == "\t":
                    self.c = min(self.cols - 1, (self.c // 8 + 1) * 8)
                elif ch >= " " and ch != "\x7f":
                    self.put(ch)
            elif self.st == 1:
                if ch == "[":
                    self.st, self.buf = 2, ""
                elif ch in "()#":
                    self.st = 3
                else:
                    self.st = 0
            elif self.st == 3:
                self.st = 0
            elif self.st == 2:
                if "\x40" <= ch <= "\x7e":
                    self.csi(self.buf, ch)
                    self.st = 0
                else:
                    self.buf += ch

    def csi(self, p, f):
        p = p.lstrip("?>")
        a = [int(x) if x.isdigit() else 0 for x in p.split(";")] if p else []
        n = a[0] if a and a[0] else 1
        if f in "Hf":
            self.r = min(self.rows - 1, (a[0] or 1) - 1) if a else 0
            self.c = min(self.cols - 1, ((a[1] if len(a) > 1 else 0) or 1) - 1)
        elif f == "A":
            self.r = max(0, self.r - n)
        elif f == "B":
            self.r = min(self.rows - 1, self.r + n)
        elif f == "C":
            self.c = min(self.cols - 1, self.c + n)
        elif f == "D":
            self.c = max(0, self.c - n)
        elif f == "G":
            self.c = min(self.cols - 1, n - 1)
        elif f == "d":
            self.r = min(self.rows - 1, n - 1)
        elif f == "J":
            m = a[0] if a else 0
            if m == 2:
                self.g = [[" "] * self.cols for _ in range(self.rows)]
            elif m == 0:
                for x in range(self.c, self.cols):
                    self.g[self.r][x] = " "
                for y in range(self.r + 1, self.rows):
                    self.g[y] = [" "] * self.cols
            elif m == 1:
                for x in range(0, self.c + 1):
                    self.g[self.r][x] = " "
                for y in range(0, self.r):
                    self.g[y] = [" "] * self.cols
        elif f == "K":
            m = a[0] if a else 0
            rng = range(self.c, self.cols) if m == 0 else range(0, self.c + 1) if m == 1 else range(self.cols)
            for x in rng:
                self.g[self.r][x] = " "
        elif f == "X":
            for x in range(self.c, min(self.cols, self.c + n)):
                self.g[self.r][x] = " "
        elif f == "P":
            row = self.g[self.r]
            del row[self.c:self.c + n]
            row.extend([" "] * (self.cols - len(row)))
        elif f == "@":
            row = self.g[self.r]
            row[self.c:self.c] = [" "] * n
            del row[self.cols:]

    def text(self):
        return "\n".join("".join(r).rstrip() for r in self.g)


# ----------------------------------------------------------------------------- vm
LUKS_PROMPT = re.compile(rb"(?i)(enter passphrase|passphrase for|enter key|please enter (the )?(disk )?(passphrase|password))")


SOCK_MAX = 100   # sun_path holds 108 bytes (QEMU: "UNIX socket path ... is too long"); keep a margin


def sock_paths(out, name):
    """(qmp, serial) unix-socket paths for VM `name` whose files live in `out`. They sit beside the logs when that path fits; a deep CI workspace
    (/workspace/<owner>/<repo>/iso-out-<image>-<arch>/evidence/<scenario>/...) does not, so then they go to a short per-process dir under /tmp
    (named by a hash of out+name: unique per VM, nothing the test reads is lost, the logs stay in `out`)."""
    qmp, ser = f"{out}/{name}.qmp", f"{out}/{name}.serial"
    if max(len(qmp), len(ser)) <= SOCK_MAX:
        return qmp, ser
    import atexit
    import hashlib
    d = f"/tmp/hxq-{os.getpid()}"
    if not os.path.isdir(d):
        os.makedirs(d, mode=0o700, exist_ok=True)
        atexit.register(shutil.rmtree, d, True)
    h = hashlib.sha1(f"{out}/{name}".encode()).hexdigest()[:12]
    return f"{d}/{h}.qmp", f"{d}/{h}.serial"


_ACTION_FLAG = {}


def watchdog_action_supported():
    """does this QEMU know `-action watchdog=...` (QEMU 6.0+)? probed once per binary"""
    q = str(ARCHS[ARCH]["qemu"])
    if q not in _ACTION_FLAG:
        try:
            out = subprocess.run([q, "-help"], capture_output=True, text=True, timeout=30).stdout
        except (OSError, subprocess.SubprocessError):
            out = ""
        _ACTION_FLAG[q] = "-action" in out
    return _ACTION_FLAG[q]


MERGE_RX = re.compile(rb">>> (?:Installing|Emerging(?: binary)?) \((\d+) of (\d+)\) (\S+)")


def merge_progress(chunk):
    """last '>>> Installing (N of M) cat/pkg' seen in a piece of serial output -> (N, M, 'cat/pkg') or None (the installer's package update, Portage's own line)"""
    last = None
    for m in MERGE_RX.finditer(chunk):
        last = (int(m.group(1)), int(m.group(2)), m.group(3).decode("ascii", "replace"))
    return last


class VM:
    # a VM built while this is True keeps QEMU alive (paused) after a guest reset/poweroff (-no-reboot + -no-shutdown) so alive() can read the CPU
    # registers (HMP `info registers`) at the moment the guest vanished: with KVM a triple fault, a CF9/ACPI reset and a clean reboot all end as
    # "QEMU exit 0" with an empty -d cpu_reset log, only the registers tell them apart (runs 3963/3964/4033: zfs-enc hibernate resume)
    HOLD_ON_RESET = False
    LUKS_UNLOCK = None         # set to the disk passphrase when the installed root is xfs-luks (see _rd)

    def __init__(self, name, args, out):
        self.name, self.out = name, out
        self.hold, self.reset_state = bool(VM.HOLD_ON_RESET), ""
        self.luks_tail, self.luks_t, self.luks_n = b"", 0.0, 0
        self.log = open(f"{out}/{name}-serial.log", "wb")
        self.vt = VT()
        self.raw = b""
        self.merge_tail, self.merge = b"", None      # last 'Installing (N of M) pkg' line of the package update (merge_progress)
        self.snap_pred, self.snap_text, self.snap_key = None, None, ""     # snap_when(): first screen satisfying a predicate, captured in the reader thread
        self.lock = threading.Lock()
        self.qmp_path, self.ser_path = sock_paths(out, name)
        for pth in (self.qmp_path, self.ser_path):
            if os.path.exists(pth):
                os.unlink(pth)
        # The serial line is a unix socket, not `-serial stdio`: with stdio QEMU's 16550 TX stalled
        # until the next input byte whenever the guest sent a burst (curses repaints), freezing the TUI.
        # QEMU sometimes stays alive without ever creating the socket (run 784, installed boot of a swtpm run: it connected to a swtpm that was
        # already quitting after the previous VM, exit=None, and the leaked QEMU then held the hostfwd ports so every later scenario died at once).
        # So: wait up to 30 s, and on a miss kill that QEMU, restart swtpm and start it again (3 tries); never leave a stuck QEMU behind.
        full = args + ["-qmp", f"unix:{self.qmp_path},server,nowait",
                       "-chardev", f"socket,id=ser0,path={self.ser_path},server=on,wait=off", "-serial", "chardev:ser0",
                       "-display", "none",
                       "-d", "cpu_reset", "-D", f"{out}/{name}-qemu-debug.log"]     # why QEMU ended: CPU reset / triple fault dump
        self.events, self.ev_path = [], ""
        if self.hold:
            full += ["-no-shutdown"]
            # a second, events-only QMP monitor: the SHUTDOWN event carries the reason (guest-shutdown = ACPI poweroff, guest-reset = reboot/CF9
            # request turned into a shutdown by -no-reboot, guest-panic, host-qmp-quit) and is only delivered to a client connected at that moment;
            # the control socket is used by one short-lived client at a time, so it cannot hold the subscription (runs 3963/3964/4033/4243: guest
            # vanishes after the hibernate resume, registers show an idle kernel, no cpu_reset line, cause of the shutdown request unknown)
            self.ev_path = self.qmp_path[:-4] + ".ev" if self.qmp_path.endswith(".qmp") else self.qmp_path + ".ev"
            if os.path.exists(self.ev_path):
                os.unlink(self.ev_path)
            full += ["-chardev", f"socket,id=evc,path={self.ev_path},server=on,wait=off", "-mon", "chardev=evc,mode=control"]
            # run 4283 (OpenRC) QMP events: `WATCHDOG {"action": "reset"}` then `SHUTDOWN guest-reset` 5 s after the resumed guest's NIC came up, cgroup
            # oom_kill 0. The q35 iTCO watchdog is a harness-side device: no unit of this image arms it (only the test-machine payload does, and the
            # hibernate guest is not a test machine), and its default action turns a stray TCO timeout into a guest reset that -no-reboot ends as a vanished
            # guest. The action is only logged here (QEMU prints it, the event line records it, hibernate_phase prints it), so the resumed guest is
            # judged on the pool/scrub assertions and a watchdog that really fires stays visible in the log.
            if watchdog_action_supported():
                full += ["-action", "watchdog=debug"]
        self.sock = None
        self.last_rx = time.time()
        self.poke = False          # serial TUI runs: send Ctrl-L when the line has been silent (see expect_screen)
        err = ""
        for attempt in range(3):
            for pth in (self.qmp_path, self.ser_path):
                if os.path.exists(pth):
                    os.unlink(pth)
            self.p = subprocess.Popen(full, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=open(f"{out}/{name}-qemu.err", "wb"))
            LIVE_VMS.append(self)
            for _ in range(300):
                try:
                    s = socket.socket(socket.AF_UNIX)
                    s.connect(self.ser_path)
                    self.sock = s
                    break
                except OSError:
                    if self.p.poll() is not None:
                        break
                    time.sleep(0.1)
            if self.sock is not None:
                break
            rc = self.p.poll()
            try:
                err = open(f"{out}/{name}-qemu.err", "rb").read()[-600:].decode("utf-8", "replace").strip()
            except OSError:
                err = ""
            print(f"[WARN] {name}: no QEMU serial socket (attempt {attempt + 1}/3, qemu exit={rc}; stderr: {err or 'empty'})", flush=True)
            if rc is None:
                self.p.kill()
            self.p.wait()
            LIVE_VMS.remove(self)
            r = globals().get("RUNNER")
            for n, pr in (("tpm", getattr(r, "tpm_proc", None)), ("tpm2", getattr(r, "tpm_proc2", None))):
                if pr is not None and n in getattr(r, "tpm_dirs", {}):
                    if pr.poll() is None:
                        pr.terminate()
                        try:
                            pr.wait(5)
                        except Exception:
                            pr.kill()
                    r.ensure_swtpm(n)
            time.sleep(2)
        if self.sock is None:
            print(f"[FAIL] {name}-qemu-serial-socket QEMU never created its serial socket in 3 tries (stderr: {err or 'empty'})", flush=True)
            raise SystemExit(f"cannot connect to the QEMU serial socket after 3 tries (last qemu exit={self.p.poll()}; stderr: {err or 'empty'})")
        LIVE_VMS.append(self)
        threading.Thread(target=self._rd, daemon=True).start()
        if self.ev_path:
            threading.Thread(target=self._ev_rd, daemon=True).start()

    def _rd(self):
        while True:
            try:
                b = self.sock.recv(4096)
            except OSError:
                break
            if not b:
                break
            self.log.write(b)
            self.log.flush()
            self.last_rx = time.time()
            with self.lock:
                self.raw += b
                self.vt.feed(b)
                self.merge_tail = (self.merge_tail + b)[-600:]
                mp = merge_progress(self.merge_tail)
                if mp:
                    self.merge = mp
                if self.snap_pred is not None and self.snap_text is None:
                    t = self.vt.text()
                    if self.snap_pred(t):
                        self.snap_text = t
                        if self.snap_key:
                            self.send(self.snap_key)       # e.g. a space: cancels GRUB's countdown at once, in the same breath as the capture
            if VM.LUKS_UNLOCK and self.name[:1] in ("2", "3"):
                # an xfs-luks root asks for the disk passphrase at EVERY boot of the installed disk (initramfs, on the console): type it, else the
                # boot waits at the prompt and no login/ssh ever comes (lab installer-vm server-headless 2026-11-06: 'installed-boots-to-login 421s')
                win = self.luks_tail + b
                self.luks_tail = win[-120:]
                if LUKS_PROMPT.search(win) and time.time() - self.luks_t > 10:
                    self.luks_t = time.time(); self.luks_n += 1
                    threading.Timer(1.0, lambda: self.send(VM.LUKS_UNLOCK + "\r")).start()

    def _ev_rd(self):
        """record the QMP events of the events-only monitor (SHUTDOWN reason, RESET, POWERDOWN, GUEST_PANICKED, ...) with a timestamp; diagnostics only"""
        c = None
        for _ in range(100):
            try:
                c = socket.socket(socket.AF_UNIX)
                c.connect(self.ev_path)
                break
            except OSError:
                c = None
                if self.p.poll() is not None:
                    return
                time.sleep(0.2)
        if c is None:
            return
        try:
            c.settimeout(None)
            f = c.makefile("rw")
            f.readline()
            f.write(json.dumps({"execute": "qmp_capabilities"}) + "\n")
            f.flush()
            while True:
                line = f.readline()
                if not line:
                    break
                try:
                    r = json.loads(line)
                except ValueError:
                    continue
                if "event" in r:
                    self.events.append(f"{time.strftime('%H:%M:%S')} {r['event']} {json.dumps(r.get('data', {}))}")
        except Exception:
            pass

    def send(self, s):
        try:
            self.sock.sendall(s.encode() if isinstance(s, str) else s)
        except OSError:
            pass

    def screen(self):
        with self.lock:
            return self.vt.text()

    def snap_when(self, pred, key=""):
        """Arm a one-shot capture: the reader thread keeps the FIRST screen (after any chunk of serial output) for which pred(text) is true.
        Polling screen() cannot do this under slow TCG: the reader may be handed menu + countdown expiry + 'Booting ...' in one burst."""
        with self.lock:
            self.snap_text, self.snap_pred, self.snap_key = None, pred, key

    def expect_raw(self, pat, timeout, consume=True):
        rx = re.compile(pat.encode() if isinstance(pat, str) else pat)
        end = time.time() + T(timeout)
        while time.time() < end:
            with self.lock:
                m = rx.search(self.raw)
                if m:
                    if consume:
                        self.raw = self.raw[m.end():]
                    return m
            if self.p.poll() is not None and not self.raw:
                break
            time.sleep(0.25)
        return None

    def expect_screen(self, pat, timeout, progress=False):
        """wait for `pat` on the screen. `timeout` (scaled by T) is the per-step wait for ONE guest action (a prompt, a screen) and fails the named
        step. progress=True is for a wait whose length is the whole job (the install): no time limit, it ends on the match, on QEMU exiting, or when
        the stall guard (no serial/disk/CPU progress for its window) stops the test"""
        rx = re.compile(pat)
        end = float("inf") if progress else time.time() + T(timeout)
        t0 = beat = time.time()
        shown = None
        while time.time() < end:
            if rx.search(self.screen()):
                return True
            if progress and self.merge and (self.merge != shown or time.time() - beat > 600) and time.time() - beat > 60:
                # a long install says where it is: nobody takes a 5 hour package merge on a small ARM guest for a hang
                shown, beat = self.merge, time.time()
                n, m, name = self.merge
                print(f"  [install progress] package update: {n} of {m} merged ({name}), {int((time.time() - t0) / 60)} min into the install", flush=True)
            if self.p.poll() is not None:
                return bool(rx.search(self.screen()))
            if self.poke and time.time() - self.last_rx > 6:
                # QEMU's emulated 16550 sometimes stops transmitting until the next RX byte; Ctrl-L makes
                # the installer repaint and kicks the UART. Harmless in every screen.
                self.send("\x0c")
                self.last_rx = time.time()
            time.sleep(0.2)
        return False

    def alive(self):
        if self.p.poll() is not None:
            return False
        if self.hold and self._held():
            return False
        return True

    def qmp_ret(self, cmd, **kw):
        """one QMP command, skipping event lines; returns the parsed reply object"""
        s = socket.socket(socket.AF_UNIX)
        s.connect(self.qmp_path)
        s.settimeout(15)
        f = s.makefile("rw")
        try:
            f.readline()
            f.write(json.dumps({"execute": "qmp_capabilities"}) + "\n")
            f.flush()
            f.readline()
            f.write(json.dumps({"execute": cmd, "arguments": kw}) + "\n")
            f.flush()
            while True:
                line = f.readline()
                if not line:
                    return {}
                r = json.loads(line)
                if "return" in r or "error" in r:
                    return r
        finally:
            s.close()

    def _held(self):
        """QEMU is still up but the guest reset/powered off (held by -no-shutdown): read the registers, then end QEMU"""
        try:
            st = (self.qmp_ret("query-status").get("return") or {}).get("status")
        except Exception:
            return False
        if st not in ("shutdown", "guest-panicked"):
            return False
        out = [f"runstate={st}"]
        for hmp in ("info registers -a", "x/8i $rip", "info cpus"):
            try:
                o = (self.qmp_ret("human-monitor-command", **{"command-line": hmp}).get("return") or "")
            except Exception as e:
                o = f"({hmp} failed: {e!r})"
            o = "\n".join(l for l in str(o).replace("\r", "").splitlines() if not re.match(r"^(FPR|XMM|YMM|ZMM|FCW|DR\d|K\d)", l.strip()))
            out.append(f"## {hmp}\n{o}")
        self.reset_state = "\n".join(out)
        try:
            open(f"{self.out}/{self.name}-reset-state.txt", "w").write(self.reset_state)
        except OSError:
            pass
        self.p.kill()
        try:
            self.p.wait(timeout=20)
        except Exception:
            pass
        return True

    def qmp(self, cmd, **kw):
        s = socket.socket(socket.AF_UNIX)
        s.connect(self.qmp_path)
        s.settimeout(15)
        f = s.makefile("rw")
        f.readline()
        f.write(json.dumps({"execute": "qmp_capabilities"}) + "\n")
        f.flush()
        f.readline()
        f.write(json.dumps({"execute": cmd, "arguments": kw}) + "\n")
        f.flush()
        r = f.readline()
        s.close()
        return r

    def shot(self, label):
        ppm = os.path.abspath(f"{self.out}/{self.name}-{label}.ppm")
        try:
            self.qmp("screendump", filename=ppm)
            time.sleep(1)
            png_from_ppm(ppm, ppm[:-4] + ".png")
            os.unlink(ppm)
        except Exception as e:
            print("screenshot failed:", e)

    def grab(self):
        """raw PPM of the VGA screen (None on failure)"""
        ppm = os.path.abspath(f"{self.out}/{self.name}-grab.ppm")
        try:
            self.qmp("screendump", filename=ppm)
            time.sleep(0.6)
            d = open(ppm, "rb").read()
            os.unlink(ppm)
            return d
        except Exception:
            return None

    @staticmethod
    def highlight_pixels(ppm):
        """teal/cyan pixels of the whole frame: the GRUB menu's highlight bar (text or gfxterm); 0 while the screen is firmware/black"""
        m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+(\d+)\s", ppm or b"")
        if not m:
            return 0
        px = ppm[m.end():]
        return sum(1 for i in range(0, len(px) - 2, 3) if px[i] < 60 and px[i + 1] > 120 and px[i + 2] > 120)

    @staticmethod
    def cyan_pixels(ppm):
        """the installer's title is bright cyan: count such pixels (login/boot text is grey/white)"""
        m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+(\d+)\s", ppm or b"")
        if not m:
            return 0
        px = ppm[m.end():]
        w = int(m.group(1))
        if w < 1000:             # the 800x600 frame of the early boot console (before the mode switch): never the installer
            return 0
        return sum(1 for i in range(0, min(len(px), 3 * w * 40), 3) if px[i] < 90 and px[i + 1] > 150 and px[i + 2] > 150)

    def snap(self, label):
        """text snapshot of the serial screen (evidence)"""
        d = f"{self.out}/screens"
        os.makedirs(d, exist_ok=True)
        open(f"{d}/{self.name}-{label}.txt", "w").write(self.screen() + "\n")


# US-layout keys for QMP send-key
_SHIFT = {c: k for c, k in zip('!@#$%^&*()_+{}|:"<>?~', "1234567890-=[]\\;',./`")}
_PLAIN = {" ": "spc", "-": "minus", "=": "equal", "[": "bracket_left", "]": "bracket_right", "\\": "backslash", ";": "semicolon",
          "'": "apostrophe", ",": "comma", ".": "dot", "/": "slash", "`": "grave_accent", "\n": "ret", "\t": "tab"}


def qcodes(ch):
    if ch.isalpha():
        return (["shift"] if ch.isupper() else []) + [ch.lower()]
    if ch.isdigit():
        return [ch]
    if ch in _PLAIN:
        return [_PLAIN[ch]]
    if ch in _SHIFT:
        base = _SHIFT[ch]
        return ["shift", base if base.isdigit() else _PLAIN[base]]
    raise ValueError(ch)


class Kbd:
    """Send keys the same way for serial (escape sequences) and VGA (QMP send-key)."""
    SER = {"UP": "\x1b[A", "DOWN": "\x1b[B", "RIGHT": "\x1b[C", "LEFT": "\x1b[D", "TAB": "\t", "ENTER": "\r", "ESC": "\x1b", "CLEAR": "\x15", "SPACE": " ", "2": "2"}
    VGA = {"UP": ["up"], "DOWN": ["down"], "RIGHT": ["right"], "LEFT": ["left"], "TAB": ["tab"], "ENTER": ["ret"], "ESC": ["esc"],
           "CLEAR": ["ctrl", "u"], "SPACE": ["spc"], "2": ["2"]}

    def __init__(self, vm, vga):
        self.vm, self.vga = vm, vga

    def key(self, name, pause=0.4):
        if self.vga:
            self._qmp(self.VGA[name])
        else:
            self.vm.send(self.SER[name])
        time.sleep(pause)

    def text(self, s, pause=0.02):
        for ch in s:
            if self.vga:
                self._qmp(qcodes(ch))
                time.sleep(0.05)
            else:
                self.vm.send(ch)
                time.sleep(pause)
        time.sleep(0.3)

    def _qmp(self, keys):
        self.vm.qmp("send-key", keys=[{"type": "qcode", "data": k} for k in keys])


# ----------------------------------------------------------------------------- helpers
FIRMWARE = {   # (CODE, VARS) candidates per arch, first existing pair wins
    "x86_64": [("/usr/share/OVMF/OVMF_CODE_4M.fd", "/usr/share/OVMF/OVMF_VARS_4M.fd"),
               ("/usr/share/OVMF/OVMF_CODE.fd", "/usr/share/OVMF/OVMF_VARS.fd")],
    "aarch64": [("/usr/share/AAVMF/AAVMF_CODE.fd", "/usr/share/AAVMF/AAVMF_VARS.fd"),
                ("/usr/share/AAVMF/AAVMF_CODE.no-secboot.fd", "/usr/share/AAVMF/AAVMF_VARS.fd"),
                ("/usr/share/edk2/aarch64/QEMU_EFI-pflash.raw", "/usr/share/edk2/aarch64/vars-template-pflash.raw")],
    "riscv64": [("/usr/share/qemu-efi-riscv64/RISCV_VIRT_CODE.fd", "/usr/share/qemu-efi-riscv64/RISCV_VIRT_VARS.fd"),
                ("/usr/share/edk2/riscv/RISCV_VIRT_CODE.fd", "/usr/share/edk2/riscv/RISCV_VIRT_VARS.fd")],
}
ARCH = HOST_ARCH      # set from --arch in main()
# --secure-boot: off (plain OVMF) | mok (Secure Boot ON, Microsoft keys in db/KEK, the ISO's own certificate pre-enrolled in
# MokList: what a user has after enrolling it once in MokManager) | nokey (Secure Boot ON, nothing enrolled: shim must refuse
# our GRUB and open MokManager instead). Firmware with Secure Boot keys: Ubuntu's ovmf / qemu-efi-aarch64 (".ms" builds).
SECURE_BOOT = "off"
SB_ISO = ""
SB_FIRMWARE = {
    "x86_64": [("/usr/share/OVMF/OVMF_CODE_4M.secboot.fd", "/usr/share/OVMF/OVMF_VARS_4M.ms.fd"),
               ("/usr/share/OVMF/OVMF_CODE_4M.ms.fd", "/usr/share/OVMF/OVMF_VARS_4M.ms.fd")],
    "aarch64": [("/usr/share/AAVMF/AAVMF_CODE.ms.fd", "/usr/share/AAVMF/AAVMF_VARS.ms.fd")],
}
MOK_OWNER = "605dab50-e046-4300-abb6-3dd810dd8b23"     # shim's GUID, owner of MokList entries


def find_ovmf(arch=None):
    """UEFI firmware (CODE, VARS template) for the guest architecture (OVMF / AAVMF / edk2-riscv)"""
    if SECURE_BOOT != "off":
        for code, vars_ in SB_FIRMWARE.get(arch or ARCH, []):
            if os.path.exists(code) and os.path.exists(vars_):
                return code, vars_
        raise SystemExit(f"--secure-boot {SECURE_BOOT}: no Secure Boot firmware for {arch or ARCH} (apt: ovmf / qemu-efi-aarch64)")
    for code, vars_ in FIRMWARE[arch or ARCH]:
        if os.path.exists(code) and os.path.exists(vars_):
            return code, vars_
    raise SystemExit(f"no UEFI firmware found for {arch or ARCH} (apt: ovmf / qemu-efi-aarch64 / qemu-efi-riscv64)")


def pflash_vars(dst):
    """fresh writable copy of the firmware VARS; aarch64/riscv64 pflash banks must be exactly as large as CODE"""
    code, vars_ = find_ovmf()
    shutil.copy(vars_, dst)
    want = os.path.getsize(code)
    if ARCH != "x86_64" and os.path.getsize(dst) < want:
        with open(dst, "ab") as f:
            f.truncate(want)
    if SECURE_BOOT == "mok":
        sb_enroll_iso_cert(dst)


def sb_enroll_iso_cert(vars_path):
    """put the certificate the ISO ships (ENROLL_THIS_KEY_IN_MOKMANAGER.cer) into MokList of `vars_path`: the state after the
    user enrolled it once in MokManager. The test enrolls exactly what the medium carries, never a key of its own."""
    d = tempfile.mkdtemp(prefix="sbcert-")
    try:
        der, pem = os.path.join(d, "c.der"), os.path.join(d, "c.pem")
        subprocess.run(["xorriso", "-osirrox", "on", "-indev", SB_ISO, "-extract", "/ENROLL_THIS_KEY_IN_MOKMANAGER.cer", der],
                       check=True, capture_output=True)
        subprocess.run(["openssl", "x509", "-inform", "DER", "-in", der, "-out", pem], check=True, capture_output=True)
        tmp = vars_path + ".mok"
        subprocess.run(["virt-fw-vars", "-i", vars_path, "-o", tmp, "--add-mok", MOK_OWNER, pem], check=True, capture_output=True)
        os.replace(tmp, vars_path)
    finally:
        shutil.rmtree(d, ignore_errors=True)


def grub_entries(iso):
    """menu entry titles of the ISO's grub.cfg, in order (robust against the boot menu being reordered)"""
    import mmap
    with open(iso, "rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as m:
        pos = m.find(b"set default=0")
        if pos < 0:
            pos = m.find(b"menuentry \"")
        blob = m[max(0, pos - 4000): pos + 12000]
    return [t.decode(errors="replace") for t in re.findall(rb'menuentry "([^"]+)"', blob)]


def grub_index(iso, *pats):
    """index of the first menu entry whose title matches every regex in pats"""
    ents = grub_entries(iso)
    for i, t in enumerate(ents):
        if all(re.search(p, t, re.I) for p in pats):
            return i
    raise SystemExit(f"no GRUB entry matching {pats} in {ents}")


def http(port, path, method="GET", body=None, timeout=10):
    ctx = ssl.create_default_context()
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    last = None
    for scheme in ("https", "http"):
        req = urllib.request.Request(f"{scheme}://127.0.0.1:{port}{path}", method=method,
                                     data=json.dumps(body).encode() if body is not None else None,
                                     headers={"Content-Type": "application/json"})
        try:
            r = urllib.request.urlopen(req, timeout=timeout, context=ctx)
            return scheme, r.status, r.read()
        except urllib.error.HTTPError as e:
            return scheme, e.code, e.read()
        except Exception as e:
            last = e
            # Only a server that does not speak TLS (handshake rejected / connection dropped) justifies trying plain http. A timeout or a refused
            # connection on https must be reported as such: falling through to http made a slow PAM login under TCG (https timed out) read as
            # "308 This server only speaks HTTPS" (horcrux aarch64 run 4567), hiding the real cause.
            reason = getattr(e, "reason", e)
            if not isinstance(reason, (ssl.SSLError, ConnectionResetError, EOFError)) and not type(e).__name__ == "RemoteDisconnected":
                break
    return None, 0, str(last).encode()


def ssh_banner(port, timeout=6):
    """what a TCP client sees on a forwarded sshd port ('' = nothing listens behind the forward)"""
    try:
        s = socket.create_connection(("127.0.0.1", port), timeout=timeout)
        s.settimeout(timeout)
        try:
            return s.recv(64).decode(errors="replace")
        finally:
            s.close()
    except Exception:
        return ""


def ssh(port, key, cmd, extra=(), timeout=40):
    args = ["ssh", "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "ConnectTimeout=10",
            "-o", "LogLevel=ERROR", "-p", str(port)] + list(extra)
    if key:
        args += ["-i", key, "-o", "IdentitiesOnly=yes"]
    args += ["root@127.0.0.1", cmd]
    try:
        r = subprocess.run(args, capture_output=True, text=True, timeout=timeout)
        return r.returncode, r.stdout + r.stderr
    except subprocess.TimeoutExpired:
        return 255, "timeout"


def binhost_up_from_host(url="https://binhost.errant.solutions/ctg-binhost.asc"):
    """the host that runs the test can reach the binhost (else an online package test is not decidable and only the structure is checked)"""
    try:
        with urllib.request.urlopen(urllib.request.Request(url, method="HEAD"), timeout=20) as r:
            return 200 <= r.status < 300
    except Exception:
        return False


def ssh_put(port, key, local, remote, timeout=120):
    """copy a local file to the guest over the test's ssh session (stdin -> cat), for fixtures too large for a command line"""
    args = ["ssh", "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "ConnectTimeout=10", "-o", "LogLevel=ERROR", "-p", str(port)]
    if key:
        args += ["-i", key, "-o", "IdentitiesOnly=yes"]
    args += ["root@127.0.0.1", f"cat > {remote}"]
    try:
        with open(local, "rb") as f:
            r = subprocess.run(args, stdin=f, capture_output=True, timeout=timeout)
        return r.returncode, (r.stdout + r.stderr).decode(errors="replace")
    except (OSError, subprocess.TimeoutExpired) as e:
        return 255, str(e)


def load_secretcheck():
    """the installer's own in-memory password/hash comparison (liveinst/secretcheck.py), loaded without importing the package"""
    import importlib.util
    f = os.path.join(os.path.dirname(os.path.abspath(__file__)), "overlay", "usr", "lib", "live-installer", "liveinst", "secretcheck.py")
    sp = importlib.util.spec_from_file_location("hx_secretcheck", f)
    m = importlib.util.module_from_spec(sp)
    sp.loader.exec_module(m)
    return m


def shadow_reuse_gate(sh, step_fn, secret, step="no-account-password-equals-the-disk-passphrase"):
    """SECURITY GATE: the disk passphrase is ONLY for the disk. `sh(cmd)` -> (rc, out) runs as root on the installed system; `step_fn(name, ok, info)` records. Reads the installed system's /etc/shadow (over ssh as root, kept in
    memory) and FAILS when ANY account's hash verifies against the known TEST passphrase `secret` (user, root, anything), or when a
    hash cannot be checked at all. Self-tests the checker first (a known hash of `secret` must verify, a wrong one must not), so a broken
    crypt library can never turn this into a vacuous PASS. Only account NAMES go into the report, never a hash or a password."""
    sc = load_secretcheck()
    probe = subprocess.check_output(["openssl", "passwd", "-6", "-salt", "gateselft", secret]).decode().strip()
    selftest = sc.hash_verifies(secret, probe) is True and sc.hash_verifies(secret + "x", probe) is False
    rc, o = sh("getent shadow")
    reuse, unknown, locked, checked = [], [], [], []
    for line in o.splitlines():
        f = line.split(":")
        if len(f) < 2 or not f[0] or " " in f[0]:
            continue
        name, h = f[0], f[1]
        if not h or h[0] in "!*":
            locked.append(name)
            continue
        r = sc.hash_verifies(secret, h)
        (reuse if r else unknown if r is None else checked).append(name)
    ok = bool(selftest and rc == 0 and checked + reuse + locked and not reuse and not unknown)
    step_fn(step, ok, ("REUSE: " + ",".join(reuse) + " " if reuse else "") + ("UNVERIFIABLE: " + ",".join(unknown) + " " if unknown else "")
             + ("" if selftest else "GATE SELF-TEST FAILED (no crypt backend) ") + f"password hashes checked and different: {','.join(checked) or '-'}; locked: {len(locked)}")
    return ok


def load_autologin():
    """the installer's own autologin scanner (liveinst/autologin.py), loaded without importing the package"""
    import importlib.util
    f = os.path.join(os.path.dirname(os.path.abspath(__file__)), "overlay", "usr", "lib", "live-installer", "liveinst", "autologin.py")
    src = open(f).read().replace("from . import", "#")      # standalone: the scanner has no package dependencies
    mod = type(sys)("hx_autologin")
    exec(compile(src, f, "exec"), mod.__dict__)
    return mod


AUTOLOGIN_FILES = ("/etc/lightdm/lightdm.conf /etc/lightdm/lightdm.conf.d/* /etc/gdm/custom.conf /etc/gdm/daemon.conf /etc/gdm/custom.conf.d/* /etc/gdm3/custom.conf "
                   "/etc/sddm.conf /etc/sddm.conf.d/* /usr/lib/sddm/sddm.conf.d/* /etc/inittab /etc/conf.d/agetty*")


def no_autologin_config_gate(sh, step_fn, step="installed-configs-have-no-autologin"):
    """OWNER RULE (2026-11-03): no display-manager autologin by default. Reads every LightDM/GDM/SDDM/agetty config of the INSTALLED system and FAILS on any
    active autologin setting. Self-tests the scanner on known-bad samples so a broken regex can never be a vacuous PASS."""
    al = load_autologin()
    bad_samples = [("/etc/lightdm/lightdm.conf.d/x.conf", "[Seat:*]\nautologin-user=bob\n"), ("/etc/gdm/custom.conf", "[daemon]\nAutomaticLoginEnable=True\nAutomaticLogin=bob\n"),
                   ("/etc/sddm.conf", "[Autologin]\nUser=bob\n"), ("/etc/inittab", "c1:12345:respawn:/sbin/agetty --autologin bob tty1\n"),
                   ("/etc/gdm/custom.conf", "[daemon]\nTimedLoginEnable=true\nTimedLogin=bob\n")]
    good_samples = [("/etc/lightdm/lightdm.conf", "[Seat:*]\n#autologin-user=\n"), ("/etc/gdm/custom.conf", "[daemon]\nWaylandEnable=true\nAutomaticLoginEnable=false\n")]
    selftest = all(al._active_lines(p, t) for p, t in bad_samples) and not any(al._active_lines(p, t) for p, t in good_samples)
    rc, o = sh("for f in " + AUTOLOGIN_FILES + "; do [ -f \"$f\" ] && { echo \"@@@FILE $f\"; cat \"$f\"; }; done; echo @@@END; getent group autologin; true")
    hits, seen = [], []
    for chunk in o.split("@@@FILE ")[1:]:
        path, _, body = chunk.partition("\n")
        body = body.split("@@@END")[0]
        seen.append(path.strip())
        for i, line in al._active_lines(path.strip(), body):
            hits.append(f"{path.strip()}:{i}: {line.strip()[:60]}")
    members = ""
    for l in o.splitlines():
        if l.startswith("autologin:"):
            members = l.split(":")[-1]
    ok = bool(selftest and rc == 0 and not hits and not members.strip())
    step_fn(step, ok, ("AUTOLOGIN CONFIGURED: " + "; ".join(hits) + " " if hits else "") + (f"group autologin has members: {members} " if members.strip() else "")
            + ("" if selftest else "GATE SELF-TEST FAILED ") + f"scanned: {', '.join(seen) or 'none'}")
    return ok


def dm_diag(sh, dm="gdm"):
    """printed when the display manager is not up. Every section is ONE flattened [DIAG] line: ci-run.sh prints `grep -A30` after each [DIAG] line,
    so one multi-line block was cut after ~30 lines (run 39022: only the first half of the service list showed, never the DM's own state or log)."""
    def one(label, cmd, timeout=60):
        rc, o = sh(cmd, timeout=timeout)
        flat = re.sub(r"\s*\n\s*", " | ", (o or "").strip())
        print(f"[DIAG] dm-{label} (rc {rc}): {flat[:5000]}", flush=True)
    one("services", "(rc-status -s 2>&1 || systemctl --no-pager list-units --state=failed 2>&1) | head -80")
    one("runlevels", "for l in /etc/runlevels/*; do echo \"$(basename $l): $(ls $l | tr '\\n' ' ')\"; done; ls -l /etc/init.d/display-manager /etc/init.d/xdm /etc/init.d/gdm 2>&1; "
                     "cat /etc/conf.d/display-manager /etc/conf.d/xdm 2>&1 | grep -v '^#' | grep .; cat /usr/share/horcrux/desktop/display-manager 2>&1")
    one("status", f"rc-service display-manager status 2>&1; rc-service xdm status 2>&1; systemctl status {dm} --no-pager 2>&1 | head -20; pgrep -a '{dm}|gnome-shell|Xorg|Xwayland|mutter' 2>&1 | head")
    one("packages", "qlist -Iv gdm mutter gnome-shell gnome-session gnome-session-openrc gnome-extra/horcrux-gnome-defaults gui-libs/display-manager-init elogind seatd 2>&1 | head -20")
    one("logs", f"ls -l /var/log/{dm}* /var/log/Xorg* 2>&1 | head; tail -n 40 /var/log/{dm}/*.log /var/log/rc.log 2>&1 | tail -n 60; "
                f"grep -aiE '{dm}|mutter|gnome-shell|display-manager|xdm|wayland|seatd|logind|segfault|drm' /var/log/messages 2>/dev/null | tail -n 40; "
                f"journalctl -b --no-pager -u {dm} 2>/dev/null | tail -n 40")
    # try to start it by hand: the start script's own error text says why the boot did not
    one("manual-start", f"rc-service display-manager start 2>&1 | tail -n 15; sleep 10; pgrep -a '{dm}|gnome-shell' 2>&1 | head -5; "
                        f"rc-service display-manager status 2>&1; tail -n 30 /var/log/messages 2>/dev/null", timeout=120)
    one("dmesg", "dmesg 2>/dev/null | grep -aiE 'drm|simpledrm|bochs|vga|segfault|oom|killed process|gdm|gnome' | tail -n 25")


def greeter_no_session_gate(sh, step_fn, user, dm="lightdm", wait=180, step="greeter-shown-and-no-user-session-before-login"):
    """After the disk unlock the DISPLAY MANAGER'S GREETER is shown and NO session of `user` exists until somebody logs in at it. `dm` = lightdm|gdm|sddm."""
    greeter_re = {"lightdm": "lightdm-gtk-greeter|unity-greeter|slick-greeter", "gdm": "gdm-wayland-session|gdm-x-session|gnome-shell",
                  "sddm": "sddm-greeter-qt6|sddm-greeter|kwin_wayland"}[dm]
    end, o = time.time() + wait, ""
    while time.time() < end:
        rc, o = sh(f"pgrep -x {dm} >/dev/null && echo DM; (pgrep -af '{greeter_re}' | grep -v pgrep | head -2) ; true")
        if "DM" in o and re.search(greeter_re.split("|")[0].replace("-", "-"), o):
            break
        time.sleep(5)
    time.sleep(20)                       # an autologin session would be up well within this time
    rc, o2 = sh(f"echo @@S; loginctl list-sessions --no-legend; echo @@P; ps -u {user} -o pid=,comm= 2>/dev/null | head -20; echo @@L; "
                f"pgrep -u {user} -x 'xfce4-session|gnome-shell|gnome-session-binary|startxfce4|plasmashell|startplasma-wayland|startplasma-x11' | head -3; id -u {user}")
    sess = o2.split("@@S")[-1].split("@@P")[0]
    procs = o2.split("@@P")[-1].split("@@L")[0].strip()
    user_sessions = [l for l in sess.splitlines() if re.search(rf"\s{re.escape(user)}\s", " " + l + " ")]
    greeter = "DM" in o and bool(re.search(greeter_re, o))
    ok = greeter and not user_sessions and not procs
    step_fn(step, ok, f"greeter: {'shown (' + re.sub(chr(10), ' ', o.strip())[:90] + ')' if greeter else 'NOT FOUND ' + o.strip()[:80]}; sessions of {user}: {user_sessions or 'none'}; processes of {user}: {procs[:80] or 'none'}")
    # the greeter shows a login screen to anyone at the machine: its PROCESS must not run as root (lab finding 2026-11-04/05: LightDM ran it as root
    # on the Surface and on madammalkins until greeter-user=lightdm was set in [LightDM])
    rc, o3 = sh(f"echo @@U; ps -eo user=,args= | grep -E '{greeter_re}' | grep -v grep; true")
    users = greeter_process_users(o3, greeter_re)
    unpriv = greeter_user_ok(users)
    step_fn(f"{step}-greeter-process-not-root", unpriv, f"greeter process users: {sorted(users) or 'NONE FOUND'}")
    return ok and unpriv


def greeter_process_users(ps_out, greeter_re):
    """`echo @@U; ps -eo user=,args=` output -> {user: [command lines]} of the GREETER processes (first word's basename must match greeter_re)"""
    users = {}
    for ln in ps_out.split("@@U")[-1].splitlines():
        m = re.match(r"\s*(\S+)\s+(\S+)(.*)$", ln)
        if m and re.fullmatch(greeter_re, os.path.basename(m.group(2))):
            users.setdefault(m.group(1), []).append((m.group(2) + m.group(3)).strip())
    return users


def greeter_user_ok(users):
    """at least one greeter process was found and none of them is root"""
    return bool(users) and "root" not in users


def make_answer_image(path, proj, content):
    d = tempfile.mkdtemp()
    open(f"{d}/answer.toml", "w").write(content)
    subprocess.check_call(["mke2fs", "-q", "-t", "ext4", "-L", f"{proj.upper()}-ANSWERS", "-d", d, path, "8M"])
    shutil.rmtree(d)


def answer_toml(a, pubkey, pwhash):
    p = a.project
    if getattr(a, "answer_file", ""):          # a caller's own answer file (the lab's unattended-reinstall answers); __HX_TEST_PUBKEY__ = the run's key
        return open(a.answer_file).read().replace("__HX_TEST_PUBKEY__", pubkey)
    lines = ["[global]", 'keyboard = "us"', 'timezone = "Europe/Berlin"', f'hostname = "{p}-t1.test.lan"', 'email = "ops@example.test"',
             f'root_password_hash = "{pwhash}"', f'ssh_keys = ["{pubkey}"]', f"ssh_password_auth = {'true' if a.ssh_password_opt_in else 'false'}", f"console_menu_open = {'true' if a.console_open else 'false'}",
             "", "[disk]"] + ([] if a.fs_default else [f'filesystem = "{a.fs}"'])     # default run: no filesystem key = the installer's own default
    if a.fs == "xfs-luks":
        lines += [f'luks_passphrase = "{PW_DISK}"']
    if a.fs == "zfs":
        lines += [f'zfs_raid = "{a.zfs_raid}"', 'disks = ["/dev/vda", "/dev/vdb"]' if a.zfs_raid == "mirror" else 'disks = ["/dev/vda"]']
        if p == "patronus" and a.tpm == "swtpm" and not a.tpm_sb_required:
            # the QEMU guest has no Secure Boot, so the installer refuses to seal the TPM key (owner rule: no insecure auto-unlock) unless the answer file
            # explicitly accepts TPM-only binding. --tpm-sb-required leaves that out and asserts the refusal.
            lines += ['encryption = "tpm-no-secureboot"']
    else:
        lines += ['disks = ["/dev/vda"]']
    if PROJECTS[p].get("web_user"):
        lines += ["", "[user]", f'name = "{PROJECTS[p]["web_user"]}"', f'password_hash = "{pwhash}"']      # web UI = system users: the installer creates this administrator
    lines += ["", "[hardening]", "ssh = true", "sysctl = true", "",
              "[use_flags]", 'preset = "minimal"', ""]          # answer-file use_flags: Minimal preset (checked against the Portage metadata)
    if p == "horcrux":
        if getattr(a, "kernel_line", "default") != "default":
            lines += ["[system]", f'kernel_line = "{a.kernel_line}"', ""]       # kernel line opt-in (liveinst/kernelline.py)
        lines += ["[network.management]"]
        if a.static_ip:
            lines += ['mode = "static"', f'address = "{a.static_ip}/24"', 'gateway = "10.0.2.2"', 'dns = ["10.0.2.3"]']
        else:
            lines += ['mode = "dhcp"']
    else:
        lines += ["[network.wan]", 'mode = "dhcp"', "", "[network.lan]", f'address = "{a.lan_ip}/24"']
    return "\n".join(lines) + "\n"


GRUB_COUNTDOWN = rb"executed automatically in \d+s"
GRUB_BOOTING = rb"Booting `([^'\r\n]*)'"


def grub_serial_keys(vm, keys, want, tries=4, settle=1.6, quiet=30):
    """Drive the GRUB menu over the serial line: `keys[:-1]` are menu hotkeys typed while the countdown runs (e.g. 's' = the
    serial-console submenu), `keys[-1]` is the hotkey of the entry to boot (its title must match `want`). Returns (ok, detail).
    Run 2319 (uefi-usb-auto-openconsole): GRUB never saw the single 's' + '4' sent over the UART, the countdown ran out and the
    default Graphical install booted, so the automated installer never started (AUTOINSTALL-START timeout). Now:
    - a menu key is re-sent until the countdown stops (no further 'executed automatically in Ns' line within `settle` s);
    - the entry hotkey is re-sent only after `quiet` s without a single byte from GRUB (taking it redraws/clears the screen; a
      submenu has no countdown, so a lost key just leaves GRUB waiting there);
    - a "Booting `<title>'" line (GRUB prints it only when the countdown boots the default) for any other entry is final."""
    want_rx = re.compile(want.encode() if isinstance(want, str) else want)
    with vm.lock:
        vm.raw = b""                                            # countdown lines from before the first key are not evidence

    def wrong_entry(m):
        b = re.match(GRUB_BOOTING, m.group(0)) if m else None
        return b and not want_rx.search(b.group(1)), (b.group(1).decode("utf-8", "replace") if b else "")

    for k in keys[:-1]:
        for _ in range(tries):
            vm.send(k)
            m = vm.expect_raw(GRUB_COUNTDOWN + b"|" + GRUB_BOOTING, settle)
            if m is None:
                break                                           # countdown stopped: GRUB took the key
            bad, title = wrong_entry(m if re.match(GRUB_BOOTING, m.group(0)) else vm.expect_raw(GRUB_BOOTING, 0.3, consume=False))
            if bad:
                return False, f"GRUB booted '{title}' (the countdown ran out: {k!r} was never taken)"
        else:
            return False, f"GRUB countdown kept running after {tries} x {k!r}"
    k = keys[-1]
    for n in range(tries):
        end = time.time() + 15                                  # the submenu redraw is not an answer to this key: let the line go
        while time.time() < end and vm.expect_raw(rb"[\s\S]+", 0.7) is not None:   # quiet, then drop what is left
            pass
        with vm.lock:
            vm.raw = b""
        vm.send(k)
        if vm.expect_raw(rb"[\s\S]", quiet) is not None:
            m = vm.expect_raw(GRUB_BOOTING, 2, consume=False)
            bad, title = wrong_entry(m)
            if bad:
                return False, f"GRUB booted '{title}' instead of /{want}/"
            return True, f"keys {keys} taken" + (f" ({n} re-send(s) of {k!r})" if n else "")
    return False, f"GRUB silent after {tries} x {k!r}"


def qemu_gone_note(vm, default):
    """`timeout` also came back when QEMU itself had died mid-install (nightly 323143: guest soft lockup at 1190 s, then the VM was gone; the runner host was
    out of memory): name that, with the exit status, so a host fault is not read as an installer hang"""
    rc = vm.p.poll()
    if rc is None:
        return default
    why = f"killed by signal {-rc}" + (" (SIGKILL: host out-of-memory killer?)" if rc == -9 else "") if rc < 0 else f"exit status {rc}"
    return f"QEMU exited during the install ({why}); host fault, not an installer result"


def serial_tail(vm, n=12):
    """last lines of the guest's serial output, one line: a bare `timeout` told nothing about WHERE an install hung (aarch64 ZFS, run 8771)"""
    try:
        with open(vm.log.name, "rb") as f:        # the whole serial log, not vm.raw (earlier expects consumed it)
            f.seek(0, 2)
            f.seek(max(0, f.tell() - 6000))
            raw = f.read()
        lines = [re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", l).strip() for l in raw.decode(errors="replace").splitlines()]
        tail = [l for l in lines if l][-n:]
        print("--- last serial lines of the hung install ---\n" + "\n".join(tail) + "\n---", flush=True)
        try:        # a guest kernel that panicked: the line that says WHY is far above the stack dump (run 67011 shard 1: tail was only the trace)
            with open(vm.log.name, "rb") as f:
                whole = [re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", l).strip() for l in f.read().decode(errors="replace").splitlines()]
            why = [l for l in whole if re.search(r"Kernel panic|Oops|BUG:|Out of memory|oom-kill|hung_task|blocked for more than|soft lockup|rcu.*stall|Call trace|Internal error", l, re.I)]
            if why:
                print("--- kernel complaints in the serial log (first 12 of %d) ---\n" % len(why) + "\n".join(why[:12]) + "\n---", flush=True)
        except Exception:
            pass
        return " | last serial: " + " // ".join(tail)[-700:]
    except Exception as e:  # diagnostics must never mask the failure
        return f" (no serial tail: {e})"


def serial_probe(vm, wait=45):
    """Last resort when web AND ssh are silent after a reset (lab hogshead plain runs, 1 in ~10): ask the guest over the serial console.
    Enter tells whether the console menu still answers (kernel + userland alive); option 8 (Shell) then dumps network, listeners, load and
    the kernel log, so the stall is named (net down, daemon dead, guest hung) instead of guessed. Prints everything, returns a short summary."""
    try:
        with vm.lock:
            vm.raw = b""
        vm.send("\r")
        alive = vm.expect_raw("Enter an option", 15) is not None
        out = ""
        if alive:
            vm.send("8\r")
            time.sleep(2)
            cmds = ("echo DIAG-S-$((6*7)); ip -br a; ip r; ss -ltn | head -12; uptime; free -m | head -2; ps -eo stat,comm | sort | uniq -c | sort -rn | head -6; "
                    "(rc-status -c 2>/dev/null; systemctl --failed --no-legend 2>/dev/null) | head -8; dmesg 2>/dev/null | tail -12; "
                    # 2026-11-16 (gringotts j05543: guest up 5 min, 22/8443 listening, forwards dead for 180 s): was the ruleset only half loaded after the
                    # reset (a drop policy without its accept rules), did applyd/web log an error, does the web answer on the guest itself?
                    "echo NFT-RULES; nft list ruleset 2>&1 | grep -E 'table |chain |policy|dport|iifname' | head -30; "
                    # 2026-11-17 (hogshead j06220, same stall: rules fine, 22/8443 listening, local curl 303, host forwards dead 300 s): QEMU slirp may have
                    # lost the guest's ARP entry; a guest-originated packet to the gateway refreshes it. Report whether the gateway answers, the neighbour table
                    # and whether an established/related accept exists in the input chain.
                    "ping -c2 -W2 10.0.2.2 >/dev/null 2>&1; echo PING-GW-$?; "
                    # 2026-11-22 (gringotts j08032, plain, 1 of ~160 runs): the web/ssh forwards of a two-NIC guest ride the SECOND slirp stack (LAN net), whose
                    # gateway (x.x.x.2) the ping above never touched, so the probe could not refresh that stack's view of the guest. Ping the .2 peer of
                    # every global IPv4 subnet the guest has.
                    "for a in $(ip -4 -o addr show scope global | awk '{print $4}'); do g=${a%.*/*}.2; ping -c2 -W2 $g >/dev/null 2>&1; echo PING-$g-$?; done; "
                    "ip neigh | head -4 | sed 's/^/NEIGH /'; "
                    "nft list chain inet patronus input 2>&1 | grep -c 'ct state' | sed 's/^/CTRULES-/'; "
                    "echo APPLY-LOGS; tail -n 4 /var/log/patronus/*.log /var/log/horcrux/*.log 2>/dev/null | cut -c1-160; "
                    "for p in 443 8443 8006; do ss -ltn | grep -q \":$p \" && echo LOCALWEB-$p-$(curl -sk -m8 -o /dev/null -w %{http_code} https://127.0.0.1:$p/ 2>&1 | tail -c 40); done; "
                    "echo DIAG-E-$((6*7))")
            vm.send(cmds + "\r")
            m = vm.expect_raw(r"(?s)DIAG-S-42.*?DIAG-E-42", wait)
            out = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", m.group(0).decode(errors="replace")) if m else "<<no shell answer>>"
            vm.send("exit\r")
        print("--- serial probe (guest console menu %s) ---\n%s\n---" % ("answers" if alive else "SILENT", out), flush=True)
        facts = [l.strip() for l in out.splitlines() if re.match(r"\s*(lo|enp\S*|eth\S*|\d+:\d+:\d+ up|LOCALWEB-)", l) or "LISTEN" in l or "policy" in l or re.match(r"(PING-|CTRULES|NEIGH)", l.strip())][:16]
        return " [serial probe: console menu " + ("answers" if alive else "SILENT (guest hung?)") + ("; " + " // ".join(facts) if facts else "") + "]"
    except Exception as e:  # diagnostics must never mask the failure
        return f" [serial probe failed: {e}]"


def stall_diag(vm, ssh_rc, ssh_out):
    """When the guest answers neither web nor ssh after a reset (lab hogshead/gringotts, daily 12986: 'Connection timed out during banner
    exchange', no cause visible), the ssh diag is empty. Say whether QEMU is alive, how loaded the HOST is, and what the serial console
    last printed, so a stall on a slow zfs+swtpm guest can be told from a hung product."""
    bits = []
    try:
        bits.append(f"qemu {'alive' if vm.p.poll() is None else 'exited rc=' + str(vm.p.poll())}")
        bits.append("host load " + "/".join(f"{x:.1f}" for x in os.getloadavg()) + f" on {os.cpu_count()} cpu")
    except Exception as e:  # diagnostics must never mask the failure
        bits.append(f"(no host info: {e})")
    if ssh_rc != 0:
        bits.append(serial_tail(vm, 10).strip(" |"))
    return " [guest unreachable: " + "; ".join(bits)[:900] + "]"


# Every entry point (qemu-test.py main, boot-modes-test.py, zfs-enc-test.py, surface tests) builds its own args namespace: an option added to
# the CLI later (--headless-gates) must not raise AttributeError in a script that never defines it. Runner fills in what is missing.
ARG_DEFAULTS = {"headless_gates": False, "init": "openrc"}


def with_arg_defaults(a):
    for k, v in ARG_DEFAULTS.items():
        if not hasattr(a, k):
            setattr(a, k, v)
    return a


class Runner:
    def __init__(self, a):
        self.a = with_arg_defaults(a)
        self.res = {"project": a.project, "arch": a.arch, "mode": a.mode, "media": a.media, "flow": a.flow, "fs": a.fs, "steps": {}}
        self.P = PROJECTS[a.project]
        self.finished_vga = False
        self.shots = []

    def step(self, name, ok, info=""):
        self.res["steps"][name] = {"ok": bool(ok), "info": info}
        print(f"[{'PASS' if ok else 'FAIL'}] {name} {info}", flush=True)
        json.dump(self.res, open(f"{self.a.out}/result.json", "w"), indent=1)
        if not ok:
            sys.exit(1)

    def guest_ip(self, installed):
        a = self.a
        if a.project == "patronus":
            return a.lan_ip
        return (a.static_ip or "10.0.2.15") if installed else "10.0.2.15"

    def accel(self):
        """(kvm?, machine+cpu args) - KVM only when the guest arch is the host's and /dev/kvm exists"""
        kvm = os.path.exists("/dev/kvm") and ARCH == HOST_ARCH
        if ARCH == "x86_64":
            # a.cpu is a conservative x86-64-v2 model, NOT "host": binaries built with target-cpu=native passed under
            # -cpu host on the build machine and then died with "invalid opcode" on a different real CPU.
            m = "q35,accel=kvm" if kvm else "q35"
            if SECURE_BOOT != "off":    # Secure Boot OVMF keeps its variable store in SMM-protected flash
                return kvm, ["-machine", m + ",smm=on", "-global", "driver=cfi.pflash01,property=secure,value=on", "-cpu", self.a.cpu]
            return kvm, ["-machine", m, "-cpu", self.a.cpu]
        if ARCH == "aarch64":
            if kvm:
                return True, ["-machine", "virt,gic-version=host,accel=kvm", "-cpu", "host"]
            # pauth-impdef: the default QARMA5 pointer-auth emulation is the slowest part of TCG on arm64
            return False, ["-machine", "virt,gic-version=max", "-accel", "tcg,thread=multi", "-cpu", "cortex-a72"]  # generic ARMv8.0-A baseline (no SVE/LSE/pauth); KVM runs on the host CPU
        return kvm, ["-machine", "virt"] + (["-accel", "kvm", "-cpu", "host"] if kvm else ["-accel", "tcg,thread=multi", "-cpu", "rv64"])

    def start_swtpm(self, name):
        """software TPM 2.0 whose state (endorsement/owner seeds, NV) outlives every VM of this run: a key sealed during the install must unseal at each boot of the
        same 'machine'. swtpm quits when QEMU disconnects, so qemu_args() calls ensure_swtpm() before every VM: same state dir = same TPM. Returns the control socket path."""
        d = f"{self.a.out}/{name}"
        shutil.rmtree(d, ignore_errors=True)
        os.makedirs(d)
        self.tpm_dirs = getattr(self, "tpm_dirs", {})
        self.tpm_dirs[name] = d
        return self.ensure_swtpm(name)

    def ensure_swtpm(self, name):
        d = self.tpm_dirs[name]
        sock = sock_paths(d, "ctrl")[0].replace(".qmp", ".sock") if len(f"{d}/ctrl.sock") > SOCK_MAX else f"{d}/ctrl.sock"   # swtpm's unix socket has the same 108-byte limit
        self.tpm_socks = getattr(self, "tpm_socks", {})
        self.tpm_socks[name] = sock
        cur = self.tpm_proc if name == "tpm" else self.tpm_proc2
        if cur is not None and cur.poll() is None:
            return sock
        try:
            os.unlink(sock)
        except OSError:
            pass
        # 2026-11-18 daily 19748: "swtpm did not create its control socket" with no cause. Retry (a slow or briefly contended host, a
        # stale socket) and say why when it still fails: exit code + swtpm.err tail.
        why = ""
        for attempt in range(3):
            try:
                os.unlink(sock)
            except OSError:
                pass
            p = subprocess.Popen(["swtpm", "socket", "--tpm2", "--tpmstate", f"dir={d}", "--ctrl", f"type=unixio,path={sock}"],
                                 stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=open(f"{d}/swtpm.err", "ab"))
            if name == "tpm":
                self.tpm_proc = p
            else:
                self.tpm_proc2 = p
            for _ in range(150):
                if os.path.exists(sock):
                    return sock
                if p.poll() is not None:
                    break
                time.sleep(0.1)
            try:
                err = open(f"{d}/swtpm.err", "rb").read()[-300:].decode("utf-8", "replace").strip()
            except OSError:
                err = ""
            why = f"attempt {attempt + 1}: swtpm " + (f"exited rc={p.returncode}" if p.poll() is not None else "alive but no socket after 15 s") + (f" [{err}]" if err else "")
            if p.poll() is None:
                p.kill()
                p.wait()
            time.sleep(1)
        raise SystemExit(f"swtpm did not create its control socket (is swtpm installed?) {why}")

    def qemu_args(self, iso, installed, nvars):
        a, A = self.a, ARCHS[ARCH]
        kvm, mach = self.accel()
        args = [A["qemu"]] + mach + ["-smp", os.environ.get("QEMU_SMP", "2"), "-m", str(a.mem), "-drive", f"file={self.disk},if=virtio,format=qcow2"]
        if a.fs == "zfs" and a.zfs_raid == "mirror":
            args += ["-drive", f"file={self.disk2},if=virtio,format=qcow2"]
        if a.headless_gates:
            args += ["-rtc", f"base={self.rtc_base}"]     # every boot (live and installed) starts with a hardware clock MONTHS off
        nic = A["nic"]
        fault = getattr(self, "fault", "")
        # rename: the same NICs (same MACs) on other PCI slots, so the installed system sees new interface names (enp0sN)
        slot = (lambda n: f",addr=0x{0x10 + n:x}") if fault == "rename" and ARCH == "x86_64" else (lambda n: "")
        if a.project == "horcrux":
            ip = self.guest_ip(installed)
            args += ["-netdev", f"user,id=n0{self.restrict()},hostfwd=tcp:{FWD_BIND}:{FWD_WEB}-{ip}:{self.P['port']},hostfwd=tcp:{FWD_BIND}:{FWD_SSH}-{ip}:22",
                     "-device", f"{nic},netdev=n0,mac=52:54:00:00:00:01{slot(1)}"]
        else:
            # n0 = WAN (QEMU user net, DHCP), n1 = LAN (own user net; the firewall's LAN address is static)
            wan = f"hostfwd=tcp:{FWD_BIND}:{FWD_WAN}-10.0.2.15:{self.P['port']},hostfwd=tcp:{FWD_BIND}:{FWD_SSH + 1}-10.0.2.15:22"
            # swap: the two cables exchanged (the WAN card now sits on the LAN network and the other way round)
            d0, d1 = ("n1", "n0") if fault == "swap" else ("n0", "n1")
            args += ["-netdev", f"user,id=n0{self.restrict()},{wan}", "-device", f"{nic},netdev={d0},mac=52:54:00:00:00:01{slot(1)}",
                     "-netdev", f"user,id=n1,net=10.77.0.0/24,host=10.77.0.2,hostfwd=tcp:{FWD_BIND}:{FWD_WEB}-{a.lan_ip}:{self.P['port']},hostfwd=tcp:{FWD_BIND}:{FWD_SSH}-{a.lan_ip}:22",
                     "-device", f"{nic},netdev={d1},mac=52:54:00:00:00:02{slot(2)}"]
        if getattr(self, "tpm_ctrl", None):
            self.tpm_ctrl = self.ensure_swtpm("tpm2" if self.tpm_ctrl == getattr(self, "tpm_socks", {}).get("tpm2") else "tpm")
            args += ["-chardev", f"socket,id=chrtpm,path={self.tpm_ctrl}", "-tpmdev", "emulator,id=tpm0,chardev=chrtpm",
                     "-device", ("tpm-tis" if ARCH == "x86_64" else "tpm-tis-device") + ",tpmdev=tpm0"]
        gpu = A["gpu"]
        if a.flow == "gui":        # virtio-gpu at a fixed size (virtio-vga also gives a BIOS machine a VGA console)
            gpu = ["-device", ("virtio-vga" if ARCH == "x86_64" else "virtio-gpu-pci") + ",xres=1280,yres=800"]
        args += gpu + ["-no-reboot", "-device", "qemu-xhci,id=xhci"]
        if ARCH != "x86_64":
            args += ["-device", "usb-kbd,bus=xhci.0"]            # no PS/2 on virt: the VGA flows type through USB HID
        if a.flow == "gui":
            args += ["-device", "usb-tablet,bus=xhci.0"]            # absolute pointer: mouse clicks on the GUI
        if a.mode == "uefi":
            code, _ = find_ovmf()
            args += ["-drive", f"if=pflash,format=raw,readonly=on,file={code}", "-drive", f"if=pflash,format=raw,file={nvars}"]
        if iso:
            if a.media == "usb":
                args += ["-drive", f"if=none,id=stick,file={iso},format=raw,readonly=on", "-device", "usb-storage,bus=xhci.0,drive=stick,bootindex=0"]
            elif ARCH == "x86_64":
                args += ["-drive", f"if=none,id=cd,file={iso},format=raw,media=cdrom,readonly=on", "-device", "ide-cd,bus=ide.0,drive=cd,bootindex=0"]
            else:   # virt has no IDE: an optical drive on virtio-scsi
                args += ["-device", "virtio-scsi-pci,id=scsi0", "-drive", f"if=none,id=cd,file={iso},format=raw,media=cdrom,readonly=on",
                         "-device", "scsi-cd,bus=scsi0.0,drive=cd,bootindex=0"]
            if a.flow == "auto":
                args += ["-drive", f"if=none,id=ans,file={self.answers},format=raw", "-device", "usb-storage,bus=xhci.0,drive=ans"]
        return args

    def run(self):
        a = self.a
        os.makedirs(a.out, exist_ok=True)
        self.rtc_base = HG.months_off_base()
        self.disk, self.disk2, self.answers = f"{a.out}/target.qcow2", f"{a.out}/target2.qcow2", f"{a.out}/answers.img"
        nvars = f"{a.out}/OVMF_VARS.fd"
        for d in (self.disk,) + ((self.disk2,) if a.fs == "zfs" and a.zfs_raid == "mirror" else ()):
            subprocess.check_call(["qemu-img", "create", "-q", "-f", "qcow2", d, f"{a.disk_gb}G"])
        if a.mode == "uefi":
            pflash_vars(nvars)
        self.tpm_proc = self.tpm_proc2 = None
        if a.flow in ("tui", "tui-vga", "gui"):
            installer_profile()                                 # fail at once, not hours later, when the walk of the guided installer cannot know its screens
        self.tpm_ctrl = None
        if a.tpm == "swtpm":
            self.tpm_ctrl = self.start_swtpm("tpm")
        self.key = f"{a.out}/test_key"
        for f in (self.key, self.key + ".pub"):
            if os.path.exists(f):
                os.unlink(f)
        subprocess.check_call(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "qemu-test", "-f", self.key])
        self.pub = open(self.key + ".pub").read().strip()
        if a.flow == "auto":
            pwhash = subprocess.check_output(["openssl", "passwd", "-6", "-salt", "qemutest1", PW]).decode().strip()
            make_answer_image(self.answers, a.project, answer_toml(a, self.pub, pwhash))
            self.step("answer-file-built", True, f"{a.project.upper()}-ANSWERS (root_password_hash + ssh key)")
        if a.flow == "fallback":
            self.fallback(nvars)
            self.res["ok"] = True
            json.dump(self.res, open(f"{a.out}/result.json", "w"), indent=1)
            print("ALL PASS", a.project, a.mode, a.media, a.flow)
            return
        try:
            self.phase1(nvars)
            self.disk_checks()
            if a.install_only:
                self.step("install-only", True, "stopped after the install: the disk layout was checked without booting it")
                self.res["ok"] = True
                json.dump(self.res, open(f"{a.out}/result.json", "w"), indent=1)
                print("ALL PASS", a.project, a.mode, a.media, a.flow, a.fs, "(install only)")
                return
            self.phase2(nvars)
            if a.restarts:
                self.restart_phase(nvars)
            if a.tpm == "swtpm" and a.tpm_negative:
                self.tpm_negative_phase(nvars)
            for f in [x for x in a.net_faults.split(",") if x]:
                self.netfault_phase(nvars, f)
        finally:
            if self.shots:
                json.dump(self.shots, open(f"{a.out}/gui-shots.json", "w"), indent=1)
        self.res["ok"] = True
        json.dump(self.res, open(f"{a.out}/result.json", "w"), indent=1)
        print("ALL PASS", a.project, a.mode, a.media, a.flow, a.fs)

    # ---- phase 1: boot the ISO and install
    def phase1(self, nvars):
        """an unattended install whose guest goes completely silent mid-way (gnome-light run 11851: unsquashfs onto the encrypted ZFS stopped at
        41 % and the serial line stayed quiet until the 1700 s wait ran out; the same install takes 110-270 s in every other run) is started
        once more on a fresh disk. Only on KVM and only for a SILENT guest (no serial byte for INSTALL_STALL_S): a guest that keeps
        printing, a FAILED install and a second stall all still fail exactly as before."""
        a = self.a
        retry = a.flow == "auto" and SLOW == 1
        try:
            return self._phase1_once(nvars, retry)
        except InstallStall as e:
            print(f"[WARN] installer-stalled-retry {e}; keeping the first attempt's serial log as 1-install-serial.attempt1.log and installing once more on a fresh disk", flush=True)
            try:
                os.replace(f"{a.out}/1-install-serial.log", f"{a.out}/1-install-serial.attempt1.log")
            except OSError:
                pass
            for d in (self.disk,) + ((self.disk2,) if a.fs == "zfs" and a.zfs_raid == "mirror" else ()):
                # the stalled guest was SIGKILLed a moment ago and may still hold the image's write lock (run 9242: "Failed to get write lock", the retry died
                # before it started): wait for the old QEMU to let go
                for _try in range(30):
                    try:
                        subprocess.check_call(["qemu-img", "create", "-q", "-f", "qcow2", d, f"{a.disk_gb}G"])
                        break
                    except Exception:      # (CalledProcessError; the unit test replaces the subprocess module)
                        if _try == 29:
                            raise
                        time.sleep(2)
            return self._phase1_once(nvars, False)

    def wait_installer(self, vm, total, stall_retry):
        """AUTOINSTALL-OK/FAILED. `total` (a KVM-speed estimate) is no longer a limit: an install that keeps running (an aarch64 TCG ZFS install takes
        hours) is waited for until it ends, QEMU exits, or the stall guard (no serial/disk/CPU progress for its window) stops the test. With
        stall_retry, raise InstallStall when the guest has sent nothing for INSTALL_STALL_S."""
        while True:
            m = vm.expect_raw(r"AUTOINSTALL-(OK|FAILED[^\n]*)", 20, consume=False)
            if m:
                return m
            if vm.p.poll() is not None:
                return None
            if stall_retry and time.time() - vm.last_rx >= INSTALL_STALL_S:
                raise InstallStall(f"no serial output for {int(time.time() - vm.last_rx)} s during the install{serial_tail(vm, 4) or ''}")

    def _phase1_once(self, nvars, stall_retry=False):
        a = self.a
        t0 = time.time()
        vm = VM("1-install", self.qemu_args(a.iso, False, nvars), a.out)
        kb = Kbd(vm, a.flow == "tui-vga")
        try:
            if a.flow == "tui-vga":
                # firmware, then the GRUB menu (6 s countdown, default entry = the GRAPHICAL installer): a blind sleep lost the race on a
                # loaded host (the countdown ended, the graphical installer booted, "vga-installer-started" failed). Wait until the highlight
                # bar is on the screen and press the hotkey at once (any key also stops the countdown).
                time.sleep(2)
                end = time.time() + 120
                while time.time() < end and vm.highlight_pixels(vm.grab()) < 1500:
                    pass
                kb.key("2", 0.5)                               # hotkey 2 = Install (text mode); the default entry is the graphical installer
                vm.shot("00-grub-menu")
                self.step("grub-text-install-entry", True, "VGA text installer (hotkey 2)")
            else:
                ok = vm.expect_raw(r"Serial console \(" + re.escape(ARCHS[a.arch]["serial"]), 120)  # the LAST menu line: the menu is fully drawn
                if not ok:
                    # first VM of a shard on a cold/loaded runner printed nothing on the UART for 120 s (nightly 13564 t4 server-openrc-x86_64
                    # bios-cdrom-tui-serial-xfs-static; the same ISO booted fine in every other mode that night). Boot the ISO once more from
                    # the same disk state; a second silent boot still fails grub-menu-reached exactly as before.
                    print(f"[WARN] grub-menu-retry no GRUB menu on the serial console after {int(time.time()-t0)}s; restarting the VM once", flush=True)
                    vm.p.kill()
                    vm.p.wait()
                    vm = VM("1-install", self.qemu_args(a.iso, False, nvars), a.out)
                    kb = Kbd(vm, False)
                    ok = vm.expect_raw(r"Serial console \(" + re.escape(ARCHS[a.arch]["serial"]), 120)
                self.step("grub-menu-reached", ok, f"after {int(time.time()-t0)}s")
                time.sleep(2)
                vm.shot("grub-menu")
                # boot menu hotkeys (common/boot/gen-grub-cfg.sh): s = serial-console submenu, 2 = text install, 4 = automated
                if a.flow == "gui":
                    self.shots.append((f"{vm.name}-grub-menu.png", "Boot menu (default entry: Graphical install)"))
                # s = the serial-console submenu (same entries, kernel console on the UART too), then the flow's hotkey; each key is
                # re-sent until GRUB shows it took it (a lost key let the countdown boot the graphical installer: run 2319)
                key, want = {"tui": ("2", r"Install \(text mode\)"), "auto": ("4", r"Automated install"), "gui": ("1", r"Graphical install")}[a.flow]
                ok, why = grub_serial_keys(vm, ["s", key], want)
                if not ok and why.startswith("GRUB silent"):
                    # GRUB went deaf to the UART on a loaded runner (nightly 13134 t3 server-openrc-x86_64 bios-cdrom-auto-ext4-dhcp-openconsole:
                    # menu reached after 1 s, then 4 x '4' with no byte back; every other boot mode and night passed). Boot the ISO once more
                    # from the same disk state; a second silent GRUB or any wrong entry still fails exactly as before.
                    print(f"[WARN] grub-silent-retry {why}; restarting the VM once", flush=True)
                    vm.p.kill()
                    vm.p.wait()
                    vm = VM("1-install", self.qemu_args(a.iso, False, nvars), a.out)
                    kb = Kbd(vm, False)
                    if vm.expect_raw(r"Serial console \(" + re.escape(ARCHS[a.arch]["serial"]), 120):
                        time.sleep(2)
                        ok, why = grub_serial_keys(vm, ["s", key], want)
                self.step("grub-entry-chosen", ok, why)
                # Waits on the guest's PROGRESS, not on 90 s: GRUB loads kernel + initramfs from the CD before the first kernel line, and on a loaded runner that
                # took longer than 90 s (fresh-install run 65285, server-openrc-x86_64, KVM: "[FAIL] kernel-boot-started" with a healthy ISO; earlier 90 s fixed
                # waits failed under aarch64 TCG, nightly 16855 t1). A stuck GRUB (no serial byte, disk write or CPU for the window) is still red, with where it stood.
                got, kinfo = bootwait.expect_boot(vm, init_cmds.BOOT_RE, boot_window(), label="1-install kernel start")
                self.step("kernel-boot-started", bool(got), "" if got else bootwait.failure_text("no kernel/init output after the boot entry was chosen", kinfo))
            if a.flow == "auto":
                ok = vm.expect_raw(r"AUTOINSTALL-START", 420)
                self.step("live-userland-up", ok, "live system booted, answer file found")
                b = ssh_banner(FWD_SSH if a.project == "horcrux" else FWD_SSH + 1)
                self.step("live-sshd-off", not b.startswith("SSH-"), f"banner on the live system: {b!r}")
                bad = vm.expect_raw(r"(ANSWER-FILE-ERROR[^\n]*|No answer file found[^\n]*)", 3, consume=False)
                self.step("answer-file-accepted", not bad, bad.group(0).decode() if bad else "validated")
                ok = self.wait_installer(vm, 1700 * (2 if a.fs == "zfs" and SLOW > 1 else 1), stall_retry)   # ZFS under TCG: 2x the budget
                good = bool(ok and b"AUTOINSTALL-OK" in ok.group(0))
                # a FAILED install names only the command; the command's own output is the lines before it, so print them (run 7208 apple-t2 apply)
                self.step("installer-finished", good, (ok.group(0).decode() + ("" if good else serial_tail(vm, 40))) if ok else qemu_gone_note(vm, "timeout") + serial_tail(vm))
                vm.shot("auto-finished")
                if a.headless_gates:
                    # the live clock started MONTHS off: the installer must have corrected it and written the hardware clock (liveinst/rtc.py `rtc:` line)
                    time.sleep(1)
                    try:
                        txt = open(f"{a.out}/1-install-serial.log", errors="replace").read()
                    except OSError:
                        txt = ""
                    m = re.findall(r"rtc: [^\r\n]*", txt)
                    self.step("installer-writes-rtc-from-a-synced-clock", any("hardware clock written (UTC) from a synced clock" in x for x in m), " | ".join(m)[:2600] or "no `rtc:` line in the install log")
            elif a.flow == "tui":
                self.drive_tui(vm, kb)
            elif a.flow == "gui":
                self.drive_gui(vm)
            else:
                self.drive_tui_vga(vm, kb)
            t = time.time()
            while vm.alive() and time.time() - t < T(180):
                time.sleep(1)
            self.step("vm-stopped-after-install", not vm.alive(), f"install phase {int(time.time()-t0)}s")
        finally:
            if vm.alive():
                vm.p.kill()

    def fallback(self, nvars):
        a = self.a
        vm = VM("1-fallback", self.qemu_args(a.iso, False, nvars), a.out)
        try:
            self.step("grub-menu-reached", vm.expect_raw(r"Serial console \(" + re.escape(ARCHS[a.arch]["serial"]), 120))
            time.sleep(2)
            ok, why = grub_serial_keys(vm, ["s", "4"], r"Automated install")   # serial-console submenu, then 4 = automated install
            self.step("grub-entry-chosen", ok, why)
            self.step("no-answer-file-detected", vm.expect_raw(r"No answer file found[^\n]*", 480),
                      "the automated entry refuses to install without an answer file")
            self.step("falls-back-to-guided-installer", vm.expect_raw(r"INSTALLER-FALLBACK-INTERACTIVE", 60))
            end = time.time() + T(150)
            while time.time() < end and vm.cyan_pixels(vm.grab()) < 50:
                time.sleep(3)
            vm.shot("fallback-installer")
            self.step("guided-installer-on-vga-after-fallback", time.time() < end, "installer title visible on the VGA console")
            self.step("nothing-was-written-to-the-disk", os.stat(self.disk).st_blocks * 512 < 5_000_000, "target disk untouched")
        finally:
            if vm.alive():
                vm.p.kill()

    # keystroke script shared by the serial and the VGA run ----------------------------
    def screens(self, vm, kb, wait):
        """keystroke script of the text installer (stages: keymap, hostname, disk, password, network, services, hardening, software)"""
        a, p = self.a, self.a.project
        vga = a.flow == "tui-vga"
        mirror = a.fs == "zfs" and a.zfs_raid == "mirror"
        shot = (lambda n: vm.shot(n)) if vga else (lambda n: None)
        wait(r"Language, keyboard and time zone", "01-language-keyboard-timezone")
        kb.key("TAB"); kb.key("TAB"); kb.key("TAB")        # install type -> language -> keyboard -> time zone
        kb.key("ENTER", 0.8)                               # popup list
        kb.text("Berlin")
        if vga:
            time.sleep(1); vm.shot("01b-timezone-picker")
        kb.key("ENTER")                                    # picks Europe/Berlin, focus moves to the buttons
        shot("01c-language-keyboard-timezone-filled")
        kb.key("ENTER", 1)
        wait(r"\] Host name", "02-hostname")
        kb.key("CLEAR"); kb.text(f"{p}-t1.test.lan")
        shot("02b-hostname-filled")
        kb.key("TAB"); kb.key("ENTER", 1)
        order = ["zfs", "xfs-luks", "xfs", "ext4"] if p == "horcrux" else ["zfs", "xfs", "ext4"]       # the Root-file-system choice, in screen order (stages.DiskStage)
        dflt = ("zfs" if a.mem >= 8192 else "xfs") if p == "patronus" else ("zfs" if a.mem >= 8192 else "xfs-luks")
        wait(r"\] File system", "03-filesystem")
        if not a.fs_default:
            for _ in range((order.index(a.fs) - order.index(dflt)) % len(order)):
                kb.key("RIGHT")                            # the choice wraps; the default is preselected
        if a.fs == "zfs":
            if p == "horcrux":
                kb.key("TAB")                              # -> 'Encrypt the disk' check box (ZFS native encryption, off); Patronus has none (TPM decides)
            if mirror:                                     # NOTE: mirror via the text wizard is not exercised by the default runs
                kb.key("TAB"); kb.key("SPACE")             # 'Show advanced options' -> the ZFS layout row appears ABOVE the focus (the focus index stays: it is now on 'Encrypt')
                kb.key("UP")                               # -> 'ZFS layout'
                kb.key("RIGHT")
                shot("03b-filesystem-zfs-mirror")
                kb.key("TAB")                              # -> 'ZFS pool name' (advanced text row under the layout; keeps rpool)
                kb.key("TAB")
                if p == "horcrux":
                    kb.key("TAB")                          # -> 'TEST MACHINE: NO disk encryption' (advanced row added by b9d3838; the VGA zfs-mirror run pressed ENTER on 'Show advanced options' and sat on the disk screen for 1700 s)
            kb.key("TAB")                                  # -> 'Show advanced options' (zfs single: next stop = buttons)
        elif a.fs == "xfs-luks":
            kb.key("TAB"); kb.text(PW_DISK); kb.key("TAB"); kb.text(PW_DISK)        # disk passphrase + confirmation
            shot("03b-filesystem-xfs-luks-passphrase")
            kb.key("TAB")                                  # -> 'Show advanced options'
        else:
            kb.key("TAB")                                  # -> 'Show advanced options' (xfs, ext4)
        kb.key("TAB")                                      # -> buttons
        kb.key("ENTER", 1)
        wait(r"\] Target disks?", "04-target-disk")
        kb.key("SPACE")
        if mirror:
            kb.key("DOWN"); kb.key("SPACE")
        shot("04b-target-disk-selected")
        kb.key("TAB"); kb.key("ENTER", 1)
        wait(r"Administrator account", "05-administrator-account")
        if self.P.get("web_user"):
            kb.text(self.P["web_user"]); kb.key("TAB")      # the administrator user name (system account, wheel + the product's admin group)
        kb.text(PW); kb.key("TAB"); kb.text(PW)
        kb.key("TAB"); kb.text("ops@example.test")
        kb.key("TAB"); kb.key("SPACE")                     # 'Show advanced options' -> the SSH key row appears and takes the focus
        kb.text(self.pub)
        shot("05b-administrator-account-filled")
        kb.key("TAB"); kb.key("TAB"); kb.key("ENTER", 1)
        if p == "horcrux":
            wait(r"\] Management network", "06-management-network")
            kb.key("TAB")                                  # -> VLAN tag (one NIC: no 'Bond with' row; empty = untagged)
            kb.key("TAB")                                  # -> IP configuration
            if a.static_ip:
                kb.key("RIGHT")                            # static
                kb.key("TAB"); kb.key("CLEAR"); kb.text(f"{a.static_ip}/24")
                kb.key("TAB"); kb.key("CLEAR"); kb.text("10.0.2.2")
                kb.key("TAB"); kb.key("CLEAR"); kb.text("10.0.2.3")
            shot("06b-management-network-filled")
            kb.key("TAB"); kb.key("ENTER", 1)
        else:
            wait(r"\] Interface assignment", "06-interface-assignment")
            shot("06b-interface-assignment-filled")
            kb.key("TAB"); kb.key("TAB"); kb.key("ENTER", 1)       # defaults: first NIC = WAN, second = LAN
            wait(r"WAN / LAN addressing", "07-wan-lan-addressing")
            kb.key("TAB")                                          # WAN stays DHCP; -> LAN address
            kb.key("CLEAR"); kb.text(f"{a.lan_ip}/24")
            shot("07b-wan-lan-addressing-filled")
            kb.key("TAB"); kb.key("ENTER", 1)
            if installer_profile().get("net_bonds_vlans"):  # the optional bonds / VLANs / management network screen (liveinst netvirt.enabled)
                wait(r"\] Bonds, VLANs and management network", "07c-bonds-vlans-management")
                if vga:                                    # docs: the rows the first box reveals; untick again, this flow installs plain ports
                    kb.key("SPACE", 1); shot("07d-bonds-vlans-management-on"); kb.key("SPACE", 1)
                kb.key("TAB"); kb.key("TAB"); kb.key("ENTER", 1)   # 'Show advanced options' -> buttons -> Next
        wait(r"\] Services", "08-services")
        for _ in range(TW.tabs("services", installer_profile())):               # optional services list, Update track, Updates -> buttons (defaults kept); the count is
            kb.key("TAB")                                  # checked against the installer's source by tests/test_tui_walk_matches_installer.py
        kb.key("ENTER", 1)
        wait(r"\] Security hardening", "09-hardening")
        if a.ssh_password_opt_in or a.console_open:
            kb.key("TAB"); kb.key("TAB"); kb.key("SPACE")  # 'Show advanced options'; focus lands on the first advanced row
            if a.ssh_password_opt_in:
                kb.key("SPACE")
            kb.key("TAB")                                  # -> open console menu
            if a.console_open:
                kb.key("SPACE")
            shot("09b-hardening-advanced")
            kb.key("TAB"); kb.key("TAB"); kb.key("ENTER", 1)
        else:
            for _ in range(TW.TABS["hardening"]):
                kb.key("TAB")
            kb.key("ENTER", 1)
        if installer_profile().get("occlumency_role"):      # host security role page (liveinst RoleStage, since 5863edd6): keep the Server default
            wait(r"\] Security role", "09a-security-role")
            for _ in range(TW.TABS["role"]):
                kb.key("TAB")                                  # role choice -> 'Show advanced options' -> buttons (Next)
            kb.key("ENTER", 1)
        if a.project == "horcrux":                          # kernel line page (profile kernel_line_choice): one choice field, keep Default
            wait(r"\] Kernel", "09c-kernel-line")
            for _ in range(TW.TABS["kernel"]):
                kb.key("TAB")                               # field -> buttons (Next)
            kb.key("ENTER", 1)
        wait(r"Software \(USE flags\)", "10-software-use-flags")
        shot("10b-software-use-flags")
        kb.key("TAB"); kb.key("ENTER", 1)                  # list -> buttons -> Next
        wait(r"Summary - ready to install", "11-summary")
        kb.text("ERASE")
        shot("11b-summary-confirmed")
        kb.key("TAB"); kb.key("ENTER", 1)

    def drive_tui(self, vm, kb):
        a = self.a

        def wait(pat, label):
            ok = vm.expect_screen(pat, 60)
            vm.snap(label)
            self.step(f"tui-screen-{label}", ok, "reached" if ok else "NOT reached; screen:\n" + vm.screen())
        vm.poke = True
        ok = vm.expect_screen(r"Language, keyboard and time zone", 480)
        self.step("tui-launched-on-serial", ok, f"guided installer is on {ARCHS[ARCH]['serial']}" if ok else vm.screen())
        b = ssh_banner(FWD_SSH if a.project == "horcrux" else FWD_SSH + 1)
        self.step("live-sshd-off", not b.startswith("SSH-"), f"banner on the live system: {b!r}")
        self.screens(vm, kb, wait)
        ok = vm.expect_screen(r"Installing", 120)
        vm.snap("08-installing")
        self.step("tui-installing", ok)
        ok = vm.expect_screen(r"Installation complete", 0, progress=True)   # the install itself: a progress wait, no total limit
        vm.snap("09-finished")
        self.step("tui-finished", ok, "finish screen reached" if ok else vm.screen())
        url = re.search(r"https://\S+", vm.screen())
        self.step("finish-screen-shows-web-url", bool(url), url.group(0) if url else "no URL")
        kb.key("ENTER", 1)                                  # < Reboot >

    def drive_tui_vga(self, vm, kb):
        st = {"h": None}

        def stable(timeout):
            """wait until the VGA screen stops changing (two identical grabs 1.5 s apart)"""
            end, prev = time.time() + T(timeout), None
            while time.time() < end:
                g = vm.grab()
                h = hash(g) if g else None
                if h is not None and h == prev:
                    return h
                prev = h
                time.sleep(1.5)
            return prev

        def wait(pat, label):
            if st["h"] is None:                     # first screen: wait until the installer's cyan title shows up
                end = time.time() + T(400)
                good = 0
                while time.time() < end and good < 3:              # 3 consecutive polls: a framebuffer mode-switch can flash random colours (cyan noise)
                    n = vm.cyan_pixels(vm.grab())
                    good = good + 1 if 50 <= n <= 1500 else 0
                    time.sleep(3)
                self.step("vga-installer-started", time.time() < end, "installer title visible on the VGA console")
                st["h"] = stable(30)
            else:                                   # later screens: the picture must change, then settle
                end = time.time() + 40
                while time.time() < end:
                    g = vm.grab()
                    if g and hash(g) != st["h"]:
                        break
                    time.sleep(1)
                st["h"] = stable(20)
            vm.shot(label)
        self.screens(vm, kb, wait)
        time.sleep(20)
        vm.shot("08-installing")
        # The install itself is a PROGRESS wait: no total time (a loaded TCG host needs 15..25 min, run 63536: 1475 s). It ends when the target is written
        # and idle (the finish screen), when QEMU exits, or when nothing moves for a whole window: the screen did not change AND the target disk was not
        # written. That is what a walk that never reached the confirmation looks like (the installer waits at some screen, the CPU of a TCG guest
        # still spins, so the CPU is no sign of life here); it then fails naming the last screen instead of waiting an hour for nothing.
        t, win = time.time(), boot_window()
        last_move, last_hash, last_disk, shown = time.time(), None, None, 0
        while vm.alive():
            time.sleep(10)
            try:
                st_ = os.stat(self.disk)
                disk = (st_.st_blocks, st_.st_mtime)
            except OSError:
                disk = None
            g = vm.grab()
            h = hash(g) if g else None
            if h != last_hash or disk != last_disk:
                last_move, last_hash, last_disk = time.time(), h, disk
            if time.time() - t > 120 and self.disk_idle():
                vm.shot("09-finished")
                self.finished_vga = True
                try:
                    kb.key("ENTER", 1)                      # < Reboot >
                except OSError as e:
                    # QEMU already left (-no-reboot: the guest rebooted itself or died between the idle check and the key press, seen on the slow aarch64 TCG runner).
                    # Not a failure here: phase 2 boots the installed disk and fails loudly if the install did not complete.
                    rebooted_itself = not vm.alive()
                    self.step("vga-reboot-key", rebooted_itself, f"VM already exited before the Reboot key ({e})" if rebooted_itself else f"QMP refused but QEMU is alive: {e}")
                break
            if time.time() - last_move > win:
                vm.shot("09-no-progress")
                written = (last_disk[0] * 512) // 1_000_000 if last_disk else 0
                self.step("vga-installer-progress", False,
                          f"nothing moved for {int(time.time() - last_move)} s (same screen, target disk untouched since then, {written} MB written): "
                          f"the installer is waiting at a screen, i.e. the key walk did not reach the install confirmation; see 09-no-progress.png")
                return
            if time.time() - t > 600 * (shown + 1):
                shown += 1
                print(f"[vga-install] {int(time.time() - t)} s, {int(((last_disk or (0, 0))[0] * 512) / 1e6)} MB written, last change {int(time.time() - last_move)} s ago", flush=True)
        self.step("vga-installer-finished", self.finished_vga, "finish screen reached (target disk written and idle), Reboot pressed")

    # ---- graphical installer (virtio-gpu): keyboard through QMP, assertions through AT-SPI + the status file
    def gsh(self, vm, cmd, timeout=40):
        """run a command in the live root shell on the serial console; returns its output"""
        tag = f"{int(time.time() * 1000) % 10**9}"
        vm.send(f"{cmd}; echo __D{tag}__$?\r")
        m, end = None, time.time() + timeout
        while not m and time.time() < end:
            m = vm.expect_raw(r"(?s).*?__D" + tag + r"__(\d+)", 5)
            if not m:
                vm.send("\x0c")      # an RX byte un-sticks QEMU's 16550 transmitter when the guest wrote a long line
        if not m:
            return None, "<timeout>"
        txt = m.group(0).decode(errors="replace")
        txt = txt.replace(f"echo __D{tag}__$?", "")
        return int(m.group(1)), re.sub(r"__D\d+__\d+$", "", txt).strip()

    def gstate(self, vm):
        rc, out = self.gsh(vm, "python3 -c \"import json;d=json.load(open('/run/live-installer/gui-status.json'));iss=d.pop('issues',[]);d.pop('pages',None);d.pop('t',None);d['issues']=[[i[0],i[1],i[2][:110]] for i in iss];print(json.dumps(d))\" 2>/dev/null")
        m = re.search(r"\{.*\}", out or "", re.S)
        try:
            return json.loads(m.group(0)) if m else {}
        except ValueError:
            return {}

    def gwait(self, vm, page, timeout=120, extra=None, record=True):
        end = time.time() + timeout
        st = {}
        while time.time() < end:
            st = self.gstate(vm)
            if st.get("page") == page and (extra is None or extra(st)):
                return st
            time.sleep(2)
        if record:
            self.step(f"gui-page-{page}", False, f"not reached; last status {st}")
        return st

    def gshot(self, vm, step, desc):
        time.sleep(1.5)
        n = len(self.shots) + 1
        label = f"{n:02d}-{step}"
        vm.shot(label)
        self.shots.append((f"{vm.name}-{label}.png", desc))

    def gkey(self, vm, *keys, pause=0.5):
        vm.qmp("send-key", keys=[{"type": "qcode", "data": k} for k in keys])
        time.sleep(pause)

    def gtype(self, vm, text):
        kb = Kbd(vm, True)
        kb.text(text)

    def atspi(self, vm, *args, timeout=40):
        q = " ".join("'" + x.replace("'", "'\\''") + "'" for x in args)
        return self.gsh(vm, f"/usr/libexec/live-installer-atspi {q}", timeout)

    def gfocus(self, vm, name, tries=45, rx=None, budget=300):
        """Tab until the widget whose accessible name starts with `name` (or any of a tuple of alternatives) has the keyboard focus (real keyboard navigation).
        `rx` adds a raw regex alternative (matched right after the `|` that starts the name)"""
        alts = [re.escape(n) for n in ((name,) if isinstance(name, str) else name)] + ([rx] if rx else [])
        # Wall-clock budget: each AT-SPI probe may run up to 40 s (it walks the whole tree, thousands of rows on the USE flags page),
        # so 45 tries could burn 30 min on one stalled host and the test was cut by the old total-time deadline with no failing step
        # (Horcrux nightly 15842 t5 uefi-usb-gui-ext4: last step gui-use-flags-default-has-no-errors, then silence). A stalled
        # probe now fails THIS lookup after the budget; the callers' own retries (and a named failing step) take over.
        deadline = time.time() + budget
        for i in range(tries):
            if time.time() > deadline:
                print(f"[gfocus] budget {budget}s spent looking for {name!r} after {i} tries", flush=True)
                return False
            rc, out = self.atspi(vm, "focused")
            if out and re.search(r"\|(?:" + "|".join(alts) + ")", out):
                return True
            self.gkey(vm, "tab", pause=0.3)
        return False

    def gnames(self, vm, *names):
        """AT-SPI: number of accessible nodes and which of `names` are missing (compact output: serial lines stay short)"""
        rc, out = self.atspi(vm, "names", *names, timeout=60)
        m = re.search(r"NODES=(\d+) MISSING=(\[[^\]]*\])", out or "")
        return (int(m.group(1)), json.loads(m.group(2))) if m else (0, list(names))

    def drive_gui(self, vm):
        a = self.a
        mirror = a.fs == "zfs" and a.zfs_raid == "mirror"
        # the graphical session came up on the VGA head; the root shell is on the serial console
        self.step("gui-grub-menu", True, "default entry = Graphical install; serial-console variant picked for the test shell")
        ok = vm.expect_raw(init_cmds.BOOT_RE, 120)
        end = time.time() + 480
        up = False
        while time.time() < end and not up:
            vm.send("\r")
            time.sleep(3)
            rc, out = self.gsh(vm, "echo SHELL-UP", 10)
            up = rc == 0 and "SHELL-UP" in (out or "")
        self.step("gui-live-root-shell-on-serial", up, "serial root shell of the live system (sshd stays off)")
        b = ssh_banner(FWD_SSH if a.project == "horcrux" else FWD_SSH + 1)
        self.step("live-sshd-off", not b.startswith("SSH-"), f"banner on the live system: {b!r}")
        st = self.gwait(vm, "keymap", 420)
        rc, out = self.gsh(vm, "ps -eo comm,args | grep -E '^cage' | head -2; cat /run/live-installer/gui-result 2>/dev/null; ps -eo comm | grep -qx cage && echo CAGE-RUNNING-$((40+2))")
        self.step("gui-running-in-cage-kiosk", "CAGE-RUNNING-42" in (out or ""), (out or "")[-120:].replace("\n", " "))
        # AT-SPI: the accessibility tree must expose the sidebar, the headline widgets and the buttons
        # the sidebar is one numbered label per page and Finish is the last page: read the page list the GUI publishes instead of a fixed
        # count (profiles add pages, e.g. Patronus' optional bonds/VLANs step)
        _, pout = self.gsh(vm, "python3 -c \"import json;print('PAGES='+','.join(json.load(open('/run/live-installer/gui-status.json'))['pages']))\" 2>/dev/null")
        pm = re.search(r"PAGES=([\w,]+)", pout or "")
        pages = pm.group(1).split(",") if pm else []
        netadv = "netadv" in pages
        # each entry: names of which ONE must exist. fd567c10 (2026-12-07): screens < 1500 px wide get the short toolbar labels
        # (Contrast / Large text; the test guest is 1280x800) and the install type is the ISO's edition ("Server - this ISO",
        # "Desktop (XFCE) - this ISO"), no longer "Server (default)"
        want_any = [("Next",), ("Abort",), ("High contrast", "Contrast"), ("Larger text", "Large text"), ("Server - this ISO", "Server (default)"),
                    ("1  Keyboard",), (f"{len(pages) or 11}  Finish",)]
        want = [n for g in want_any for n in g]
        n, missing = 0, want
        for _ in range(10):                       # the toolkit registers with the accessibility bus a few seconds after the first frame
            n, absent = self.gnames(vm, *want)
            missing = [g[0] for g in want_any if all(x in absent for x in g)]
            if n > 40 and not missing:
                break
            time.sleep(6)
        if not (n > 40 and not missing):         # why: the GUI log, the session/a11y buses and the probe's own error
            _, dbg = self.gsh(vm, "tail -n 15 /run/live-installer/gui.log; ps -eo pid,args | grep -E '[d]bus-daemon|[a]t-spi' | cut -c1-150; "
                                  "/usr/libexec/live-installer-atspi tree 2>&1 | tail -n 6", 60)
            print("gui-atspi-tree diagnostics:\n" + (dbg or "").replace("\r", ""), flush=True)
        self.step("gui-atspi-tree", n > 40 and not missing, f"{n} accessible nodes; missing: {missing}")
        self.gshot(vm, "keyboard", "Language, keyboard and install type (Server default)")
        # timezone through the keyboard-only picker
        # the time zone button is named after the zone the installer detected (fd567c10: live zone, DHCP, network location of the
        # CI host), so it is only "UTC" when nothing was detected on a server: accept UTC, the desktop prompt or any Area/Location zone
        ok = self.gfocus(vm, ("UTC", "Choose your time zone"), rx=r"[A-Z][A-Za-z_]+/[A-Za-z0-9_+-]+")
        self.step("gui-keyboard-tab-navigation", ok, "Tab reaches the time zone button (AT-SPI reports the focused widget)")
        self.gkey(vm, "spc", pause=1)
        self.gtype(vm, "Berlin")
        time.sleep(1)
        self.gshot(vm, "keyboard-timezone-picker", "Time zone picker: type to filter, Enter to choose")
        self.gkey(vm, "ret", pause=1)
        self.gshot(vm, "keyboard-filled", "Time zone set to Europe/Berlin")
        self.gnext(vm, "hostname")
        self.gshot(vm, "hostname", "Host name")
        self.gkey(vm, "ctrl", "a")
        self.gtype(vm, f"{a.project}-t1.test.lan")
        self.gshot(vm, "hostname-filled", "Host name typed")
        ok = self.gclick(vm, "Next")                 # a real pointer click (usb-tablet) on the Next button
        st = self.gwait(vm, "disk", 30)
        self.step("gui-mouse-click-next", ok and st.get("page") == "disk", "pointer click on 'Next' moved to the disk screen")
        # ---- disk
        if True:       # both products offer the root file system choice now (Patronus: ZFS default, XFS fallback, ext4 manual)
            # the proposal depends on the machine (ZFS from 8 GB RAM, encrypted XFS below): default runs leave it alone and only assert it
            self.gshot(vm, "disk-default", "File system default proposed by the installer, with the reason" + (": " + a.fs if a.fs_default else ""))
            if not a.fs_default:
                self.gclick(vm, {"ext4": "ext4", "xfs": "XFS", "zfs": "ZFS", "xfs-luks": "XFS in an encrypted"}[a.fs])
                time.sleep(1)
            if a.fs == "xfs-luks":
                ok = self.gfocus(vm, "Disk passphrase")
                self.gtype(vm, PW_DISK)
                ok = self.gfocus(vm, "Confirm passphrase") and ok
                self.gtype(vm, PW_DISK)
                self.step("gui-luks-passphrase-typed", ok, "disk passphrase + confirmation typed with the keyboard")
            if a.fs == "zfs" and (a.project == "horcrux" or mirror):
                self.gexpand(vm)
                time.sleep(1)
                if mirror:
                    self.gfocus(vm, "mirror")
                    self.gkey(vm, "spc")
        self.gshot(vm, "disk", "File system and target disk (nothing selected)")
        self.gexpand(vm)
        time.sleep(1)
        self.gshot(vm, "disk-advanced", "Disk page with Advanced options expanded")
        ok = self.gfocus(vm, "Disk /dev/vda")
        self.step("gui-disk-checkbox-focus", ok, "keyboard focus on /dev/vda")
        self.gkey(vm, "spc", pause=1)
        if mirror:
            self.gfocus(vm, "Disk /dev/vdb")
            self.gkey(vm, "spc", pause=1)
        self.gshot(vm, "disk-selected", "Disk selected: live layout preview (ESP/boot/root, no swap on a server) and the existing contents to be erased")
        self.gnext(vm, "rootpass")
        # ---- password
        self.gshot(vm, "password", "Administrator account")
        if self.P.get("web_user"):
            self.gtype(vm, self.P["web_user"])
            self.gkey(vm, "tab")
        self.gtype(vm, PW)
        self.gkey(vm, "tab")
        self.gtype(vm, PW)
        self.gkey(vm, "tab")
        self.gtype(vm, "ops@example.test")
        self.gexpand(vm)
        time.sleep(1)
        self.gfocus(vm, "SSH public key")
        self.gtype(vm, self.pub)
        self.gshot(vm, "password-advanced", "Administrator account with the SSH key under Advanced options")
        self.gnext(vm, "netconfig")
        # ---- network
        self.gshot(vm, "network", "Network: link state per NIC, addressing")
        self.gexpand(vm)
        time.sleep(1)
        if a.project == "horcrux":
            if a.static_ip:
                self.gclick(vm, "Static address")             # radio buttons: a real pointer click (Tab does not reach the 2nd radio of a group)
                time.sleep(1)
                self.gfocus(vm, "IP address / prefix")
                self.gtype(vm, f"{a.static_ip}/24")
                self.gkey(vm, "tab"); self.gtype(vm, "10.0.2.2")
                self.gkey(vm, "tab"); self.gtype(vm, "10.0.2.3")
                self.gshot(vm, "network-static-advanced", "Network with a static address (Advanced options)")
            else:
                self.gclick(vm, "Static address")
                time.sleep(1.5)
                self.gshot(vm, "network-static-advanced", "Network with 'Static address' chosen: address, gateway and DNS fields appear")
                self.gclick(vm, "DHCP")
                time.sleep(1)
        else:
            self.gshot(vm, "network-advanced", "WAN/LAN assignment and addressing (Advanced options)")
            self.gfocus(vm, "LAN address/prefix")
            self.gkey(vm, "ctrl", "a")
            self.gtype(vm, f"{a.lan_ip}/24")
        if netadv:                                       # optional bonds / VLANs / management network page: defaults = plain ports
            self.gnext(vm, "netadv")
            self.gshot(vm, "netadv", "Bonds (LAGG), VLANs and management network (off by default)")
        self.gnext(vm, "services")
        self.gshot(vm, "services", "Services")
        self.gnext(vm, "hardening")
        self.gshot(vm, "hardening", "Security hardening (secure defaults)")
        self.gexpand(vm)
        time.sleep(1)
        if a.ssh_password_opt_in:
            self.gfocus(vm, "Allow SSH password login"); self.gkey(vm, "spc")
        if a.console_open:
            self.gfocus(vm, "Open console menu"); self.gkey(vm, "spc")
        self.gshot(vm, "hardening-advanced", "Hardening with Advanced options (risky options OFF by default, with warnings)")
        for name, shot, desc in ((("High contrast", "Contrast"), "hardening-high-contrast", "High-contrast theme (accessibility switch, top right)"),
                                 (("Larger text", "Large text"), "hardening-larger-text", "Larger text (accessibility switch, top right)")):
            ok = self.gfocus(vm, name)
            self.step(f"gui-a11y-{name[0].split()[0].lower()}-switch", ok, f"'{name[0]}' reachable with the keyboard")
            self.gkey(vm, "spc", pause=2)
            self.gshot(vm, shot, desc)
            self.gkey(vm, "spc", pause=2)
        if installer_profile().get("occlumency_role"):      # host security role page (liveinst RoleStage, since 5863edd6): keep the Server default
            self.gnext(vm, "role")
            self.gshot(vm, "role", "Security role: Server (default) or Occlumency (opt-in, ZFS only)")
        if a.project == "horcrux":                          # kernel line page (profile kernel_line_choice): keep Default
            self.gnext(vm, "kernel")
            self.gshot(vm, "kernel-line", "Kernel line: Default (stable) or Newest (opt-in, held at what OpenZFS supports)")
        self.gnext(vm, "use_flags")
        # ---- USE flags
        st = self.gwait(vm, "use_flags", 60)
        self.gshot(vm, "use-flags", "Software (USE flags): presets, searchable flag list, Portage sanity check, binary vs source impact")
        self.step("gui-use-flags-default-has-no-errors", not [i for i in st.get("issues", []) if i[0] == "error"], f"{len(st.get('issues', []))} notes")
        # A QMP key press is sometimes lost (bios-cdrom-gui, Patronus run 777: the switch never flipped, no error
        # after 30 s, Next still enabled). The assertion below is unchanged; only the PRESS is retried, and only
        # while the page still shows the unflipped state (no error issue), so a press that did land is never undone.
        has_err = lambda s: any(i[0] == "error" for i in s.get("issues", []))      # noqa: E731
        for attempt in (1, 2, 3):
            if attempt == 1:
                self.gtype_search(vm, "ssl")           # the filter text stays for the retries
            self.gfocus(vm, "USE flag ssl:")
            self.gkey(vm, "spc", pause=2)
            st = self.gwait(vm, "use_flags", 30, has_err, record=False)
            if has_err(st):
                break
        self.step("gui-use-flags-sanity-check-error", any(i[0] == "error" for i in st.get("issues", [])) and not st.get("next_enabled", True),
                  "disabling 'ssl' is refused: " + (next((i[2] for i in st.get("issues", []) if i[0] == "error"), "")[:140]))
        self.gshot(vm, "use-flags-error", "USE flag sanity check ERROR (ssl switched off breaks installed packages) - Next is blocked")
        self.gkey(vm, "spc", pause=2)                      # back on
        st = self.gwait(vm, "use_flags", 30, lambda s: not any(i[0] == "error" for i in s.get("issues", [])))
        self.step("gui-use-flags-error-cleared", st.get("next_enabled", False), "ssl back on: Next enabled again")
        self.atspi(vm, "press", "Minimal")
        time.sleep(2)
        self.gshot(vm, "use-flags-minimal", "Minimal preset applied: source-build impact estimate")
        self.atspi(vm, "press", "Recommended")
        time.sleep(2)
        self.gnext(vm, "review")
        # ---- review + install
        self.gshot(vm, "review", "Review: the plan of every stage; disk erase confirmation")
        self.gfocus(vm, "Confirm erasing the disk")
        self.gkey(vm, "spc", pause=1)
        self.gshot(vm, "review-confirmed", "Erase confirmed; Install enabled")
        self.gnext(vm, "install")
        taken = set()
        t = time.time()
        while time.time() - t < 1700:
            st = self.gstate(vm)
            pct = st.get("pct", 0)
            if st.get("page") == "install":
                for mark, name in ((1, "progress-start"), (40, "progress-middle")):
                    if pct >= mark and name not in taken and (name != "progress-start" or pct < 30):
                        taken.add(name)
                        self.gshot(vm, name, f"Installing: {pct}% {st.get('note', '')}")
                if pct >= 90 and "progress-end" not in taken:
                    taken.add("progress-end")
                    self.gshot(vm, "progress-end", f"Installing: {pct}% {st.get('note', '')}")
            if st.get("page") == "finish":
                break
            time.sleep(6)
        self.step("gui-install-finished", st.get("page") == "finish", f"after {int(time.time() - t)}s; progress shots {sorted(taken)}")
        self.gshot(vm, "finish", "Installation complete: web UI address and login")
        seen = False
        for _ in range(8):                        # the accessibility tree follows the page change a moment later
            rc, _o = self.atspi(vm, "has", "Reboot")
            if rc == 0:
                seen = True
                break
            time.sleep(4)
        self.step("gui-reboot-button-in-atspi-tree", seen, "'Reboot' button is exposed to assistive technology")
        rc, out = self.atspi(vm, "press", "Reboot")
        if rc == 0 or rc is None:
            self.step("gui-reboot-pressed", True, "Reboot pressed through AT-SPI (the VM stops: -no-reboot)")
        else:                                       # fall back to the keyboard: Tab to the button, Enter
            ok = self.gfocus(vm, "Reboot")
            self.gkey(vm, "ret")
            self.step("gui-reboot-pressed", ok, f"AT-SPI press said {out.strip()[:60]!r}; keyboard Tab+Enter on 'Reboot'")

    def gexpand(self, vm):
        """open the 'Advanced options' expander with the keyboard (Tab to it, Space)"""
        ok = self.gfocus(vm, "Advanced options")
        self.gkey(vm, "spc", pause=1)
        return ok

    def gtype_search(self, vm, text):
        self.gfocus(vm, "Search USE flags")
        self.gtype(vm, text)
        time.sleep(1.5)

    def gclick(self, vm, name, scr=(1280, 800)):
        """click a button with the (absolute) pointer: position from AT-SPI, events through QMP"""
        rc, out = self.atspi(vm, "extents", name)
        m = re.search(r"EXTENTS (-?\d+) (-?\d+) (\d+) (\d+)", out or "")
        if not m:
            return False
        x, y, w, h = map(int, m.groups())
        ax, ay = int((x + w / 2) * 32767 / scr[0]), int((y + h / 2) * 32767 / scr[1])
        ev = lambda d: vm.qmp("input-send-event", events=d)       # noqa: E731
        ev([{"type": "abs", "data": {"axis": "x", "value": ax}}, {"type": "abs", "data": {"axis": "y", "value": ay}}])
        time.sleep(0.5)
        ev([{"type": "btn", "data": {"button": "left", "down": True}}])
        time.sleep(0.15)
        ev([{"type": "btn", "data": {"button": "left", "down": False}}])
        time.sleep(0.4)
        ev([{"type": "abs", "data": {"axis": "x", "value": int(900 * 32767 / scr[0])}}, {"type": "abs", "data": {"axis": "y", "value": int(720 * 32767 / scr[1])}}])   # park the pointer on blank space (not over a label)
        return True

    def gnext(self, vm, page):
        """Alt+Right (the Next shortcut), then wait for the next page"""
        self.gkey(vm, "alt", "right")
        st = self.gwait(vm, page, 60)
        self.step(f"gui-page-{page}", True, f"title: {st.get('title')}")
        return st

    def gui_first_boot_shots(self, vm):
        """installed system: the VGA console login + console menu, saved with the GUI shots"""
        kb = Kbd(vm, True)
        time.sleep(3)
        self.gshot(vm, "firstboot-login", "First boot: login prompt on the console")
        for tx in ("root\n", PW + "\n"):
            kb.text(tx)
            time.sleep(4)
        time.sleep(4)
        self.gshot(vm, "firstboot-console-menu", "First boot: console menu after the root login (assign interfaces, set IP, reset password, ...)")

    def disk_idle(self):
        """finish-screen heuristic for the VGA run: >1 GB written to the target (ZFS compresses) and nothing written for 75 s"""
        try:
            st = os.stat(self.disk)
            return st.st_blocks * 512 > 1_000_000_000 and time.time() - st.st_mtime > 75
        except OSError:
            return False

    def disk_checks(self):
        """the GPT the installer wrote (read from the qcow2 with qemu-img dd, no mount): servers/firewalls have NO swap partition; xfs-luks has a LUKS2 header"""
        a = self.a
        hdr = os.path.join(a.out, "gpt-head.bin")
        try:
            subprocess.run(["qemu-img", "dd", "-f", "qcow2", "-O", "raw", "bs=512", "count=40", f"if={self.disk}", f"of={hdr}"], check=True, capture_output=True, timeout=120)
            raw = open(hdr, "rb").read()
        except (OSError, subprocess.SubprocessError) as e:
            self.step("disk-gpt-readable", False, f"cannot read the target GPT: {e}")
            return
        if raw[512:520] != b"EFI PART":
            self.step("disk-gpt-readable", False, "no GPT signature")
            return
        n, size = struct.unpack_from("<II", raw, 512 + 80)
        base = struct.unpack_from("<Q", raw, 512 + 72)[0] * 512
        SWAP = "0657fd6d-a4ab-43c4-84e5-0933c84b4f4f"
        parts = []
        for i in range(n):
            e = raw[base + i * size: base + (i + 1) * size]
            if len(e) < 128 or e[:16] == bytes(16):
                continue
            tguid = str(uuid.UUID(bytes_le=e[:16]))
            first = struct.unpack_from("<Q", e, 32)[0]
            name = e[56:128].decode("utf-16le", "ignore").rstrip("\x00")
            parts.append((i + 1, tguid, first, name))
        desc = ", ".join(f"{no}:{nm or '-'}" for no, _t, _f, nm in parts)
        swaps = [pt for pt in parts if pt[1] == SWAP or "swap" in pt[3].lower()]
        self.step("disk-no-swap-partition", not swaps, f"partitions written: {desc}" + (f"; SWAP PARTITION FOUND: {swaps}" if swaps else "; none of them swap (zram only)"))
        if a.fs == "xfs-luks":
            lu = [pt for pt in parts if pt[3] in ("root", "cryptroot") or pt[1] == "ca7d7ccb-63ed-4c53-861c-1742536059cc"]
            ok = False
            if lu:
                try:
                    r = subprocess.run(["qemu-io", "-r", "-f", "qcow2", "-c", f"read -v {lu[0][2] * 512} 16", self.disk], capture_output=True, text=True, timeout=60)
                    hexs = re.findall(r"^[0-9a-f]+:\s+((?:[0-9a-f]{2} ){1,16})", r.stdout, re.M)
                    blk = bytes.fromhex("".join(hexs[:1]).replace(" ", ""))
                    ok = blk[:6] == b"LUKS\xba\xbe" and blk[6:8] == b"\x00\x02"
                except (OSError, subprocess.SubprocessError, ValueError):
                    ok = False
            self.step("disk-root-is-luks2", ok, f"LUKS2 header at the start of partition {lu[0][0] if lu else '?'}")
        try:
            os.unlink(hdr)
        except OSError:
            pass

    # ---- phase 2: boot the installed system and assert
    def phase2(self, nvars):
        a, P = self.a, self.P
        if a.mode == "uefi":
            pflash_vars(nvars)                                # fresh NVRAM = first boot of the disk, firmware re-scans
        t1 = time.time()
        serial = a.flow != "tui-vga"
        late = bool(a.headless_gates and serial)
        netnames = ["n0"] if a.project == "horcrux" else ["n0", "n1"]
        vm = VM("2-installed", self.qemu_args(None, True, nvars) + (["-S"] if late else []), a.out)
        self.cur_vm = vm
        if late:
            # LATE NETWORK: the NIC links stay down until the login prompt is on the console (a boot must never wait for the network);
            # the RTC is months off, so chrony / DHCP / the web UI have to catch up once the links come up
            r = HG.link(vm, netnames, False)
            vm.qmp("cont")
            self.step("installed-boots-with-the-network-links-down", all('"error"' not in x for x in r), " ".join(r)[:120])
        try:
            if serial and a.console_open:
                ok, binfo = bootwait.expect_boot(vm, r"Enter an option", boot_window(), label="2-installed boot")
                if not ok:
                    vm.shot("login-timeout")
                self.step("installed-boots-to-open-console-menu", ok, f"{int(time.time()-t1)}s, no login prompt (console menu opened by the installer)" if ok else bootwait.failure_text("no console menu", binfo))
                if late:
                    self.late_link_up(vm, netnames, ok)
            elif serial:
                ok, binfo = bootwait.expect_boot(vm, r"login:", boot_window(), label="2-installed boot")
                if not ok:
                    vm.shot("login-timeout")
                    tail = re.sub(r"\s+", " ", vm.screen()[-400:]) if hasattr(vm, "screen") else ""
                    print(f"login-timeout console tail: {tail}", flush=True)
                    # the whole boot, not just the last screen: which service the boot stood in and for how long decides host stall vs product hang
                    print("login-timeout serial log (last 6000 bytes):\n" + open(vm.log.name, "rb").read()[-6000:].decode(errors="replace"), flush=True)
                self.step("installed-boots-to-login", ok, (f"{int(time.time()-t1)}s" + (f" (disk passphrase typed {vm.luks_n}x at the initramfs prompt)" if VM.LUKS_UNLOCK else "")) if ok else bootwait.failure_text("no login prompt", binfo))
                if late:
                    self.late_link_up(vm, netnames, ok)
                vm.shot("login-prompt")
                self.serial_login(vm, P["old_pw"], expect_ok=False)
                # web_auth=pam products keep root LOCKED: the installer's administrator signs in and reaches the menu through sudo
                # An answer-file install (flow auto) sets root_password_hash, so root is NOT locked there and root's login shell runs the console menu
                # (profile.d/console-menu.sh); the [user] administrator only gets the menu through sudo when root is locked (guided installs). Logging in as
                # that administrator on an answer-file install lands in a plain shell, so console-menu-shown failed on uefi-usb-auto-zfs-mirror-sshpw (runs 2494/2548).
                root_unlocked = a.flow == "auto" and not getattr(a, "answer_file", "")
                self.step("serial-login-with-chosen-password", self.serial_login(vm, PW, expect_ok=True, user="root" if root_unlocked else P.get("web_user", "root")), "lands in the console menu")
            # the boot may still be running (tui-vga flow: no serial login before this point; a loaded TCG host needed 520 s for the initramfs alone, run 63536):
            # wait on PROGRESS, not on a number of seconds, and say where the boot stands. The factor reaches this wait through boot_window() only.
            def _health():
                r = http(FWD_WEB, P["health"][0])
                return (r[0], r[1], r[2][:200]) if r[1] == 200 else None
            got, hinfo = bootwait.wait_until(_health, bootwait.boot_guard(vm, boot_window()), vm.log.name, label="2-installed web", alive=lambda: vm.p.poll() is None, grace=boot_window())
            self.step("web-api-health", got, f"{self.guest_ip(True)}:{P['port']} {got[0]} {P['health'][0]} -> 200 (after {hinfo['waited']} s)" if got else bootwait.failure_text("no 200 from " + P["health"][0], hinfo))
            sc, code, body = http(FWD_WEB, "/")
            # /api/health answered 200 a moment ago, so a transport failure here (code 0: connection reset/refused) is the service being restarted by a boot-time
            # hook (nightly 16545+: gnome-light-openrc, `/ -> 0 (28 bytes)` right after the health 200), not an answer. Re-ask while the TRANSPORT fails; any HTTP
            # status (an error page, a 404, an empty body) is judged at once, and a service that never comes back says what the guest was doing.
            if code == 0:
                def _root():
                    r = http(FWD_WEB, "/")
                    return r if r[1] != 0 else None
                r, _ = bootwait.wait_until(_root, bootwait.boot_guard(vm, boot_window()), vm.log.name, label="2-installed web /", alive=lambda: vm.p.poll() is None, grace=boot_window())
                if r:
                    sc, code, body = r
            if code == 0:
                rc, o = ssh(FWD_SSH, self.key, init_cmds.web_down_diag_cmd(self.a.init), timeout=60)
                print(f"web-ui-root: no HTTP answer from / (the health URL answered 200 earlier), guest state:\n{o[-6000:]}", flush=True)
            self.step("web-ui-root", code == 200 and b"<" in body, f"{sc} / -> {code} ({len(body)} bytes)")
            if a.project == "horcrux":
                # owner: standard ports only. HTTPS on 443, HTTP on 80 that only redirects, nothing on the historical 8006 of a fresh install
                rc, o = ssh(FWD_SSH, self.key, "curl -s -o /dev/null -m8 -w 'HTTP80=%{http_code} %{redirect_url}' http://127.0.0.1:80/; echo; "
                            "echo LISTEN=$(ss -ltn | awk 'NR>1{print $4}' | grep -E ':(443|80|8006)$' | sed 's/.*://' | sort -n | tr '\\n' ,)")
                self.step("web-standard-ports-443-https-80-redirect",
                          rc == 0 and re.search(r"HTTP80=30[78] https://", o) is not None and "LISTEN=80,443," in o.replace(" ", ""),
                          re.sub(r"\s+", " ", o).strip()[:200])
            self.ssh_checks()
            if a.headless_gates:
                self.headless_checks(late)
            self.health("first-boot")
            if P.get("web_user"):
                # no generated password and no 'admin' account: the installer-created system user signs in (PAM)
                webpw = PW
                how = f"system user {P['web_user']} created by the installer (PAM)"
            elif a.flow == "auto":
                rc, pw = ssh(FWD_SSH, self.key, f"cat {P['pwfile']}")
                webpw = pw.strip().splitlines()[-1] if rc == 0 and pw.strip() else ""
                how = f"generated first-boot password from {P['pwfile']} (length {len(webpw)})"
            else:
                webpw = PW
                how = "the password typed in the installer"
            # the first PAM login after boot under TCG can outlast one probe (aarch64 nightly 12642 secureboot-mok: 'read operation timed out',
            # status 0 = no answer at all). Re-probe only on NO ANSWER (never on a 401, which counts toward the lockout); the 200 assertion stays.
            for _try in range(3):
                sc, code, resp = http(FWD_WEB, "/api/auth/login", "POST", {"username": P.get("web_user", "admin"), "password": webpw}, timeout=T(40))
                if code != 0:
                    break
                time.sleep(5)
            self.step("web-login", code == 200 and (a.project == "patronus" or b"token" in resp or b"ticket" in resp), f"{how}: POST /api/auth/login -> {code} {resp[:60]!r}")
            if P.get("web_user"):
                # no built-in admin, root and a wrong password are refused with the same 401; the old first-boot files do not exist
                # a refused system-user login answers only after PAM (yescrypt, pam_faildelay) plus the web fail floor (4 s); under TCG that
                # outran http()'s fixed 10 s, so pxadmin read as status 0 (no answer) in patronus aarch64 run 2445. Scale the wait, keep the assertion.
                bad = {u: http(FWD_WEB, "/api/auth/login", "POST", {"username": u, "password": pw}, timeout=T(40))[1]
                       for u, pw in (("admin", PW), ("root", PW), (P["web_user"], PW + "x"))}
                rc, o = ssh(FWD_SSH, self.key, f"id {P['web_user']}; test -e {P['pwfile']} && echo PWFILE-PRESENT; test -e {P['seedfile']} && echo SEED-PRESENT; ls /etc/pam.d/{P['pam']} || echo NO-PAM-SERVICE")
                # the web login must go through the product's PAM service: without /etc/pam.d/<svc> Patronus' sysauth silently falls back to
                # its shadow-file backend, which cannot verify yescrypt (what chpasswd writes), so plainly-set passwords got 401 (patronus run 1077)
                self.step("web-no-admin-account-root-and-wrong-password-refused", all(c == 401 for c in bad.values()) and "PRESENT" not in o and "wheel" in o and P["admin_group"] in o
                          and "NO-PAM-SERVICE" not in o,
                          f"admin/root/wrong password -> {bad}; {o.strip().splitlines()[0][:120] if o.strip() else o!r}" + (f"; /etc/pam.d/{P['pam']} MISSING" if "NO-PAM-SERVICE" in o else ""))
            if a.flow != "auto":
                rc, o = ssh(FWD_SSH, self.key, f"sleep 15; for f in {P['seedfile']} {P['pwfile']}; do test -e $f && echo present:$f || echo gone:$f; done")
                self.step("first-boot-password-files-removed", "present" not in o and o.count("gone") == 2, o.strip().replace("\n", " "))
            if a.project == "patronus":
                sc, code, _ = http(FWD_WAN, "/login", timeout=6)
                self.step("patronus-wan-web-blocked", code == 0, f"WAN 10.0.2.15:{P['port']} -> {code or 'no answer (dropped/refused)'}")
            vm.shot("installed-running")
            # the INSTALLED system's os-release: package-owned, a version + build + variant, and no "live"/"installer" anywhere in the pretty name
            rc, o = ssh(FWD_SSH, self.key, "cat /etc/os-release; qfile -q /usr/lib/os-release", timeout=30)
            o = o if isinstance(o, str) else str(o)
            kv = dict(re.findall(r'^([A-Z_]+)="?([^"\n]*)"?$', o, re.M))
            if a.project == "horcrux":
                good = bool(kv.get("VERSION_ID") and kv.get("BUILD_ID") and kv.get("VARIANT_ID")) and kv.get("ID_LIKE") == "gentoo" \
                    and not re.search(r"live|installer", kv.get("PRETTY_NAME", ""), re.I) and "git.canutethegreat.com" not in o \
                    and "sys-apps/horcrux-release" in o
                self.step("installed-os-release-is-versioned-and-package-owned", good, kv.get("PRETTY_NAME", "?") + " | VARIANT_ID=" + kv.get("VARIANT_ID", "?") + " BUILD_ID=" + kv.get("BUILD_ID", "?"))
            if a.project == "horcrux":
                # installed-host login text: package-owned dynamic motd + pre-login banner, and none of the live medium's text
                rc, o = ssh(FWD_SSH, self.key, "echo MOTD-BEGIN; cat /etc/motd 2>/dev/null; /usr/libexec/horcrux-motd; echo MOTD-END; echo ISSUE-BEGIN; cat /etc/issue.net; cat /etc/issue.d/*.issue; echo ISSUE-END; "
                            "sshd -T 2>/dev/null | grep -i '^banner '; qfile -q /etc/issue.net /usr/libexec/horcrux-motd", timeout=60)
                o = o if isinstance(o, str) else str(o)
                good = LT.installed_login_text_ok(o)   # the judgement lives in login_text.py, unit-tested against the PRODUCT's own motd script
                self.step("installed-motd-and-ssh-banner-are-product-owned", bool(good), re.sub(r"\s+", " ", o)[:200])
            if a.flow == "gui":
                self.gui_first_boot_shots(vm)
                if a.hold_file:
                    end = time.time() + 1500
                    print("HOLD: installed system is up; waiting for", a.hold_file, flush=True)
                    while time.time() < end and not os.path.exists(a.hold_file) and vm.alive():
                        time.sleep(3)
            if serial:
                self.console_menu_checks(vm)
            else:
                self.vga_console_check(vm)
        finally:
            if vm.alive():
                if serial:
                    if not self.menu_off:
                        ssh(FWD_SSH, self.key, "poweroff", timeout=10)
                else:
                    ssh(FWD_SSH, self.key, "poweroff", timeout=10)
                time.sleep(8)
            if vm.alive():
                vm.p.kill()


    # ---- post-install console menu (serial line; same program as on VGA tty1)
    menu_off = False

    def opt(self, vm, key, dialog=(), done=r"Press Enter to return to the menu", timeout=120):
        """pick a menu option, answer the prompts in `dialog` [(regex, text)], wait for `done`, return the text seen.
        A dialog entry (regex, text, True) is OPTIONAL: a product whose menu has no such prompt (Patronus' older console menu has no
        IPv6 question) reaches `done` instead, and the entry is skipped. Without that, the harness waited 60 s for a prompt that never
        came and left the menu at "Press Enter to return": the next option's keys were swallowed by it ("<<missing prompt: User name>>"),
        the password was never reset, and web_login_code's 401 retries then locked the harness out (429) -- a012c3cc2e."""
        vm.send(key + "\r")
        seen = ""
        reached_done = False
        for ent in dialog:
            pat, ans = ent[0], ent[1]
            optional = len(ent) > 2 and ent[2]
            if optional:
                m = vm.expect_raw("(?s).*?(?:" + pat + "|" + done + ")", 60)
                if m and re.search(done, m.group(0).decode(errors="replace")[-400:]) and not re.search(pat, m.group(0).decode(errors="replace")[-400:]):
                    seen += m.group(0).decode(errors="replace")
                    reached_done = True
                    break
            else:
                m = vm.expect_raw("(?s).*?" + pat, 60)
            if not m:
                return seen + "<<missing prompt: " + pat + ">>"
            seen += m.group(0).decode(errors="replace")
            time.sleep(0.3)
            vm.send(ans + "\r")
        if not reached_done:
            m = vm.expect_raw("(?s).*?" + done, timeout)
            seen += m.group(0).decode(errors="replace") if m else "<<timeout waiting for: " + done + ">>"
        else:
            m = True
        if m and done.startswith("Press Enter"):
            vm.send("\r")
            vm.expect_raw("Enter an option", 30)
        return seen

    def web_login_code(self, pw, wait=0):
        """POST /api/auth/login until 200 or `wait` runs out; returns the last HTTP code (0 = no answer).
        Only 'no answer' / 5xx are retried freely (the web service is restarting). A 401 is the product's verdict on the credential and
        every one counts toward its per-address lockout (5 failures / 15 min -> 429), so retrying it would make the harness lock itself
        out; allow ONE re-probe for a slow reset, then report it. A 429 is never a credential verdict and waiting out the window is
        pointless: return it at once so the step reports the lockout instead of 'wrong password'."""
        end = time.time() + wait
        refused = 0
        while True:
            # A probe that lands while the web service is restarting (the console-menu password reset restarts it) is accepted and then
            # hangs until its own timeout. With a T(40) probe and a 20 s wait that single hang used up the whole wait and returned 0
            # (run 2972, uefi-usb-auto-openconsole only: "new password -> 0, old password -> 401"). When a wait is given, probe in short
            # slices so the retries fit inside it; the 200/401 assertion is unchanged.
            sc, code, resp = http(FWD_WEB, "/api/auth/login", "POST", {"username": self.P.get("web_user", "admin"), "password": pw}, timeout=T(10) if wait else T(40))
            self.login_err = resp.decode(errors="replace")[:80] if code == 0 else ""      # why there was no HTTP answer (timeout / refused / TLS)
            if code == 401:
                refused += 1
            if code == 200 or code == 429 or refused >= 2 or time.time() >= end:
                return code
            time.sleep(4)

    def console_menu_checks(self, vm):
        a, P = self.a, self.P
        vm.expect_screen(r"Assign interfaces", 30)     # the menu may still be drawing after the login returned
        scr = vm.screen()
        # The VT model is 24 rows and the menu fills ~22: one kernel message printed after the menu was drawn (a 2-line
        # 'clocksource: Long readout interval, skipping watchdog check' when the runner cgroup stalls the guest, run 4127) scrolls the
        # header off the top. Enter at the prompt makes the menu clear the screen and redraw itself, so ask for a repaint (up to 3 times)
        # before judging; the assertion below is unchanged.
        for _ in range(3):
            if "console menu" in scr:
                break
            vm.send("\r")
            time.sleep(1.5)
            vm.expect_screen(r"Enter an option", 15)
            scr = vm.screen()
        vm.snap("console-menu")
        vm.shot("console-menu")
        want = ["console menu", "Assign interfaces", "Reset a user password" if P.get("web_user") else "Reset the admin password", "Web UI:"]   # web_auth=pam products reword option 3
        missing = [w for w in want if w not in scr]
        self.step("console-menu-shown", not missing,
                  "header, interface list, web URL and the numbered options are on the serial console"
                  + (f" [missing {missing!r}; screen tail: {re.sub(chr(10), ' | ', scr.strip())[-300:]!r}]" if missing else ""))
        t = self.opt(vm, "9")
        self.step("console-menu-status", "Web UI :" in t and "running" in t, re.sub(r"\s+", " ", t)[:120])
        t = self.opt(vm, "7", [("Host name or IP address to ping", "x;reboot")], done=r"Press Enter to return to the menu")
        self.step("console-menu-ping-rejects-injection", "Not a valid host name" in t, "x;reboot refused")
        t = self.opt(vm, "7", [("Host name or IP address to ping", "10.0.2.2")], done=r"packets transmitted", timeout=40)
        vm.expect_raw("Press Enter to return", 20)
        vm.send("\r")
        vm.expect_raw("Enter an option", 20)
        self.step("console-menu-ping", "packets transmitted" in t, "ping 10.0.2.2 ran")
        # option 2: re-apply the current address as static on the interface that carries the web UI (keeps the port forward alive)
        rc, o = ssh(FWD_SSH, self.key, f"ip -o -4 addr show | grep -F ' {self.guest_ip(True)}/'")
        m = re.search(r"\d+: (\S+)\s+inet (\S+)", o)
        self.step("console-menu-find-interface", bool(m), o.strip()[:80])
        nic, addr = m.group(1), m.group(2)
        dlg = [("Interface to configure", nic), ("IP configuration", "s"), ("IP address/prefix", addr)]
        if a.project == "horcrux":
            dlg += [("Gateway", "10.0.2.2"), ("DNS server", "10.0.2.3")]
        # the menu asks for the IPv6 mode after the IPv4 answers (484be61c); an unanswered prompt left the menu waiting, dhcpcd.conf was never
        # written and the step failed with the guest still on its DHCP lease (run 7208). Keep the default (auto).
        dlg += [("IPv6: \\(a\\)uto", "a", True)]       # optional: Patronus' console menu has no IPv6 question yet
        t = self.opt(vm, "2", dlg, timeout=120)
        # dhcpcd re-applies the address and the port-forwarded sshd can be unreachable for a while afterwards: on the aarch64 TCG
        # guest the single immediate ssh failed (run 1302, rc 255 -> "ssh still works" FAIL) while x86 KVM passed. Retry for up to
        # 90 s; only a still-unreachable or wrong result after that fails, and the detail now says why.
        end = time.time() + 90
        while True:
            rc, o = ssh(FWD_SSH, self.key, f"grep -c 'BEGIN console-menu {nic}' /etc/dhcpcd.conf; ip -4 addr show dev {nic}")
            if rc == 0 or time.time() >= end:
                break
            time.sleep(5)
        self.step("console-menu-set-static-ip", rc == 0 and o.strip().startswith("1") and addr in o and nic in t,
                  f"{nic} {addr} static via /etc/dhcpcd.conf; ssh still works" + ("" if rc == 0 and addr in o and nic in t else f" [rc={rc} out={o.strip()[:160]!r} menu={t[-160:]!r}]"))
        # The menu restarts patronus-web for option 3, and on OpenRC that refuses with "cannot start patronus-web as dhcpcd would
        # not start" while dhcpcd is still (re)starting after option 2 (run 68491, aarch64 TCG). Wait until dhcpcd is settled.
        ssh(FWD_SSH, self.key, "command -v rc-service >/dev/null || exit 0; for i in $(seq 1 45); do rc-service dhcpcd status 2>&1 | grep -q started && exit 0; sleep 2; done; exit 0")
        # option 3: reset the web admin password; the new one must log in (hash compatible with the product), the old one not
        if self.P.get("web_user"):
            t = self.opt(vm, "3", [("User name", self.P["web_user"]), ("New admin password", PW2), ("Confirm", PW2), ("same password for the root console", "n")])
        else:
            t = self.opt(vm, "3", [("New admin password", PW2), ("Confirm", PW2), ("same password for the root console", "n")])
        c_new, c_old = self.web_login_code(PW2, 60), self.web_login_code(PW)
        self.step("console-menu-reset-password", c_new == 200 and c_old != 200, f"new password -> {c_new}, old password -> {c_old}"
                  + ("" if c_new == 200 else f" [menu said: {re.sub(chr(10), ' | ', t.strip())[-200:]!r}]"))
        # option 11 backup, 4 factory reset, 10 restore
        t = self.opt(vm, "11", [], done=r"Backup written: \S+")
        # the forwarded sshd can drop a connection right after the password reset (run 752: empty output, no rc) - retry the
        # read for up to 60 s; the assertion (manifest + db in the archive) is unchanged and the detail now carries rc
        end = time.time() + 60
        while True:
            rc, o = ssh(FWD_SSH, self.key, f"ls /var/backups/{a.project}/; tar tzf /var/backups/{a.project}/*manual*.tar.gz | head -20")
            if ("MANIFEST.json" in o and ".db" in o) or time.time() >= end:
                break
            time.sleep(5)
        self.step("console-menu-backup", "MANIFEST.json" in o and (".db" in o), f"rc={rc} " + re.sub(r"\s+", " ", o)[:140])
        vm.expect_raw("Press Enter to return", 20)
        vm.send("\r")
        vm.expect_raw("Enter an option", 20)
        if self.P.get("web_user"):
            t = self.opt(vm, "4", [("Type RESET", "RESET")], done=r"Factory defaults restored", timeout=240)
        else:
            t = self.opt(vm, "4", [("Type RESET", "RESET"), ("New admin password", PW3), ("Confirm", PW3)], done=r"Factory defaults restored", timeout=240)
        vm.expect_raw("Press Enter to return", 20)
        vm.send("\r")
        vm.expect_raw("Enter an option", 20)
        c3 = self.web_login_code(PW2 if self.P.get("web_user") else PW3, 180)    # system users survive a product factory reset: the same account still signs in
        err3 = self.login_err
        if c3 == 0:
            # Patronus run 1298 (qemu-uefi-usb-auto-zfs-default-tpm, 1 of 9 same-sha runs of this scenario): no HTTP answer for 180 s and an ssh
            # 'timed out during banner exchange' although the guest was idle with 22/8443 listening, yet the very next request (the old-password
            # probe below) got a 401, so the forwarded ports came back late. ONE bounded retry of the no-answer case (a second 120 s wait for the
            # SAME login); a wrong answer (401) or a guest that never answers still fails, and the assertion below is unchanged.
            print(f"[factory-reset] no HTTP answer for 180 s ({err3!r}); one more 120 s wait for the same login", flush=True)
            # guest-originated traffic on every NIC (serial shell pings each slirp peer) before the second wait: the guest was idle in both
            # recorded stalls (j05543, j06220, j08032) and the forwards only came back once it spoke; the probe output says whether it helped
            print("[factory-reset] nudge: " + serial_probe(vm, 60), flush=True)
            c3 = self.web_login_code(PW2 if self.P.get("web_user") else PW3, 120)
            err3 = self.login_err
            print(f"[factory-reset] after the retry: new password -> {c3}", flush=True)
        c2 = self.web_login_code(PW2) if not self.P.get("web_user") else 401
        if c3 != 200:
            rc, o = ssh(FWD_SSH, self.key, f"{init_cmds.service_status_cmd(self.a.init, self.P['svc'])}; ls -la /var/lib/{a.project}; tail -n 8 /var/log/{a.project}/web-error.log; nft list ruleset 2>&1 | grep -n {P['port']} | head -5; ss -ltn | grep {P['port']}")
            print("[DIAG] " + o.replace("\n", "\n[DIAG] "))
            diag = " [no answer: " + err3 + "; " + re.sub(r"\s+", " ", o)[:200] + "]" if c3 == 0 else ""
            if c3 == 0:
                diag += stall_diag(vm, rc, o)
                if rc != 0:
                    diag += serial_probe(vm)
                    # the probe made the guest send packets (ping of the slirp gateway): say whether the dead forward came back by itself afterwards
                    rc_after, _ = ssh(FWD_SSH, self.key, "true")
                    diag += f" [ssh forward after the serial probe: rc={rc_after}]"
        else:
            diag = ""
        self.step("console-menu-factory-reset", c3 == 200 and c2 != 200, f"factory defaults: new password -> {c3}, password from before the reset -> {c2}" + diag)
        # a forwarded sshd can answer 'timed out during banner exchange' (rc 255) right after the reset: re-ask for up to 60 s, result unchanged
        end = time.time() + 60
        while True:
            rc, o = ssh(FWD_SSH, self.key, f"sleep 12; test -e {P['seedfile']} && echo present || echo gone")
            if rc != 255 or time.time() >= end:
                break
            time.sleep(5)
        self.step("console-menu-firstboot-file-removed", "gone" in o, f"{P['seedfile']}: {o.strip()}")
        vm.send("10\r")
        m = vm.expect_raw(r"(?s).*?Backup to restore", 60)
        txt = m.group(0).decode(errors="replace") if m else ""
        mm = re.search(r"(\d+)\) \S*-manual-\S*", txt)
        self.step("console-menu-restore-lists-backups", bool(mm), re.sub(r"\s+", " ", txt)[-160:])
        vm.send(mm.group(1) + "\r")
        vm.expect_raw("Type RESTORE", 30)
        vm.send("RESTORE\r")
        ok = vm.expect_raw("Configuration restored", 240)
        vm.expect_raw("Press Enter to return", 20)
        vm.send("\r")
        vm.expect_raw("Enter an option", 20)
        c2, c3 = self.web_login_code(PW2, 180), self.web_login_code(PW3)
        self.step("console-menu-restore", bool(ok) and c2 == 200 and (c3 != 200 or bool(self.P.get("web_user"))), f"after restoring the backup: password from the backup -> {c2}, factory-reset password -> {c3}")
        vm.snap("console-menu-after")
        # option 5: power off from the menu
        vm.send("5\r")
        vm.expect_raw("Power off", 20)
        vm.send("y\r")
        # a systemd shutdown of a ZFS-root guest (stop jobs, pool export, PSCI off) runs several times longer under TCG than the OpenRC one:
        # runs 3161/3281 (aarch64 TCG) still had QEMU alive 270 s after the 'y'. Wait T(300) before judging; the assertion is unchanged and a
        # miss prints where the shutdown stood.
        end = time.time() + T(300)
        while vm.alive() and time.time() < end:
            time.sleep(2)
        self.menu_off = True
        off = not vm.alive()
        self.step("console-menu-poweroff", off, "option 5 powered the VM off" + ("" if off else f" (still running {int(T(300))} s after confirming)" + serial_tail(vm, 40)))

    def vga_console_check(self, vm):
        """VGA-only run (no serial): log in on tty1 by keyboard; the console menu must be what runs there."""
        kb = Kbd(vm, True)
        vm.shot("vga-console-login")
        pam = self.P.get("web_user")

        def tty1_wait(pat, secs):
            """poll the guest (over ssh) until the processes on tty1 (and the pty children sudo starts for them) match pat; (found, last ps output).
            pat is a regex applied to the tty1 lines, or a callable applied to the whole listing. The VGA console has no text to wait on,
            and fixed 4 s sleeps were shorter than a PAM login + sudo + menu start on the emulated aarch64 guest (run 3110: empty ps
            output, no process on tty1 at all), so every keyboard step now waits for the guest's own progress instead of the clock."""
            end, o = time.time() + T(secs), ""
            while True:
                rc, o = ssh(FWD_SSH, self.key, "ps -eo tty,args | grep -E '^ *(tty1|pts/[0-9]+) '", timeout=30)
                o = o if isinstance(o, str) else str(o)
                t1 = "\n".join(l for l in o.splitlines() if re.match(r"\s*tty1\s", l))
                if (pat(o) if callable(pat) else re.search(pat, t1, re.M)):
                    return True, (o if callable(pat) else t1)
                if time.time() >= end:
                    return False, t1

        # The administrator's profile runs `sudo /usr/bin/console-menu`: that command line CONTAINS "console-menu" while sudo still waits for the
        # password, so it alone proves nothing. Once the password is accepted, sudo (use_pty) runs the menu on a pty of its own: the python
        # process `python3 /usr/bin/console-menu` is then on pts/N while sudo stays on tty1 (run 3242: tty1 showed only sudo, pts/0 the menu, and
        # the check kept waiting for a python process ON tty1). So the menu is up when its python process runs on tty1 (root's login shell) or
        # on a pty with sudo's tty1 line as its parent.
        menu_py = r"^\s*%s\s+(?!(?:\S*/)?sudo\b)(?:\S+\s+)?\S*console-menu\b"

        def menu_up(o):
            if re.search(menu_py % "tty1", o, re.M):
                return True
            return bool(re.search(r"^\s*tty1\s+(?:\S*/)?sudo\b.*console-menu", o, re.M) and re.search(menu_py % r"pts/\d+", o, re.M))
        menu_re = menu_up
        stage = {}
        found, o = False, ""
        for attempt in (1, 2, 3):
            # A keystroke batch can be lost (agetty flushes the tty input when it redraws its prompt; run 17265: the guest was
            # up over ssh and tty1 still showed a bare agetty). Retry the whole login instead of failing on one lost key.
            last = attempt == 3
            kb.text((pam or "root") + "\n")
            # Wait for the guest's own progress, but type the NEXT key whether or not the wait matched: a pattern that never matches the guest's
            # real command line must cost time, not turn into a retyped user name that lands in the password prompt (runs 3152/3170/17466: every
            # x86_64 VGA login ended on a bare agetty after the polling version of this check; the fixed-sleep version passed).
            ok, o = tty1_wait(r"\blogin\b|sudo|console-menu|-?bash|-?sh$", 30 if last else 20)   # agetty hands over to login once the user name is in
            stage["user"] = (ok, re.sub(r"\s+", " ", o)[:80])
            time.sleep(T(3))                                 # the password prompt is drawn after PAM starts the conversation
            kb.text(PW + "\n")
            if pam:                                          # root is locked: the administrator's profile runs `sudo console-menu`, which asks again
                ok, o = tty1_wait(lambda x: bool(re.search(r"^\s*tty1\s.*sudo", x, re.M)) or menu_up(x), 40 if last else 25)
                stage["pw"] = (ok, re.sub(r"\s+", " ", o)[:80])
                if not menu_up(o):
                    time.sleep(T(3))
                    kb.text(PW + "\n")
            found, o = tty1_wait(menu_re, 120 if last else 60)
            if found:
                break
            print(f"[vga-login] attempt {attempt}: no console-menu on tty1 yet: {re.sub(chr(10), ' | ', o)[:160]}")
            # a failed login hands tty1 back to a fresh agetty; retype the user name only once it is back at the prompt (not into a password prompt)
            tty1_wait(r"agetty", 60)
            time.sleep(T(5))
        time.sleep(2)
        vm.shot("vga-console-menu")
        rc, o2 = ssh(FWD_SSH, self.key, "ps -eo tty,args | grep '[c]onsole-menu'")
        o2 = o2 if isinstance(o2, str) else str(o2)
        up = rc == 0 and menu_up(o2)
        if not up:
            rc3, why = ssh(FWD_SSH, self.key, "tail -n 40 /var/log/messages /var/log/auth.log 2>/dev/null | grep -iE 'login|sudo|pam|getty' | tail -n 8", timeout=30)
            print("[vga-login] stages " + repr(stage) + " guest log: " + re.sub(chr(10), " | ", why if isinstance(why, str) else str(why)))
            o = (o2 + " | tty1: " + re.sub(r"\s+", " ", o) + " | stages " + repr(stage))[:300]
        else:
            o = o2
        self.step("console-menu-on-vga-tty1", up, o.strip()[:300])

    def serial_login(self, vm, pw, expect_ok, user="root"):
        for _ in range(6):
            time.sleep(2)     # agetty flushes the tty input when it restarts after "Login incorrect"/a timeout; text typed into that gap is lost (runs 2469/2491: the password went to the login prompt)
            vm.send("\r")
            if not vm.expect_raw("login:", 20):
                continue
            vm.send(user + "\r")
            if vm.expect_raw("Password", 15):
                vm.send(f"{pw}\r")
                if expect_ok:
                    if user != "root" and vm.expect_raw(r"(\[sudo\] password|\nPassword: )", 60):
                        vm.send(f"{pw}\r")     # the console menu runs as root through sudo (profile.d/console-menu.sh); the prompt is "[sudo] password for u:" or, with the
                        # lecture/plain-prompt build on this image, just "Password:" (live-iso runs 1034/1035: waited for [sudo], sudo timed out, retry loop)
                    # 25 -> 120 s: on a loaded runner (4 VMs, ZFS mirror) the console menu / shell can take longer than
                    # 25 s after the password; the old wait then fell through to a fresh "\r" and a second login round
                    # (run 1440 uefi-usb-auto-zfs-mirror-sshpw). Assertion unchanged.
                    if vm.expect_raw(r"(Enter an option|# |\$ )", 120):
                        return True
                    with vm.lock:
                        print("serial_login: no console menu after the password; last serial bytes:", bytes(vm.raw[-300:]))
                else:
                    r = vm.expect_raw(r"(Login incorrect|#|\$ )", 20)
                    self.step("old-default-root-password-rejected", bool(r) and b"incorrect" in r.group(0), "Login incorrect" if r else "no answer")
                    vm.expect_raw("login:", 30)     # let the fresh login prompt appear (and be consumed) before the next login starts
                    return False
        return False

    # ---- service health (first boot AND every guest reboot): services up, forwarding on, no DB/CPU errors in the logs
    DB_ERR = r"readonly database|read-only database|database is locked|unable to open database|database disk image is malformed"

    def health_script(self, check_logs=True):
        P = self.P
        sh = init_cmds.services_health_sh(self.a.init, P["services"])
        # the installed system runs the init of the ISO it came from (init-parity phase 3): PID 1 and the init markers must agree with --init
        if self.a.init == "systemd":
            sh += ['[ "$(cat /proc/1/comm)" = systemd ] && [ -d /run/systemd/system ] || echo "BAD PID 1 is $(cat /proc/1/comm), expected systemd"',
                   # an ordering cycle makes systemd drop a random job each boot (a flaky boot): never acceptable
                   'journalctl -b -q --no-pager -o cat 2>/dev/null | grep -m3 -i "ordering cycle" | sed "s|^|BAD |"',
                   # each failed unit with the tail of its journal, so the gate's FAIL line says why it failed
                   'systemctl --failed --no-legend --plain 2>/dev/null | awk \'{print $1}\' | while read -r u; do echo "BAD failed unit: $u"; '
                   'echo "BAD   $u: $(systemctl show -p Result -p ExecMainCode -p ExecMainStatus -p NRestarts -p InactiveEnterTimestamp "$u" 2>/dev/null | paste -sd " ")"; '
                   'journalctl -b -q --no-pager -o cat -n 6 -u "$u" 2>/dev/null | sed "s|^|BAD   $u: |"; done']
        else:
            sh += ['[ ! -d /run/systemd/system ] && [ -e /run/openrc/softlevel ] || echo "BAD PID 1 is $(cat /proc/1/comm), expected OpenRC init"']
        if P.get("forward"):
            sh += ['[ "$(cat /proc/sys/net/ipv4/ip_forward)" = 1 ] || echo "BAD net.ipv4.ip_forward=$(cat /proc/sys/net/ipv4/ip_forward)"',
                   '[ "$(cat /proc/sys/net/ipv6/conf/all/forwarding)" = 1 ] || echo "BAD net.ipv6.conf.all.forwarding=$(cat /proc/sys/net/ipv6/conf/all/forwarding)"',
                   'nft list table inet patronus >/dev/null 2>&1 || echo "BAD nft table inet patronus is not loaded"']
        for f in P.get("dbfiles", []):
            sh.append(f'[ -e {f} ] || echo "BAD {f} missing"; su -s /bin/sh {P["dbuser"]} -c "test -w {f}" || echo "BAD {f} is not writable by {P["dbuser"]}: $(stat -c %U:%G:%a {f})"')
        logs = " ".join(P.get("logdirs", []) + ["/var/log/messages", "/var/log/syslog"])
        if check_logs:
            sh.append(f'grep -rIiE -A2 "{self.DB_ERR}" {logs} 2>/dev/null | head -8 | sed "s/^/BAD db error in log: /"')
            if self.a.init == "systemd":     # services log to the journal (no syslog daemon on the systemd images)
                sh.append(f'journalctl -b -q --no-pager 2>/dev/null | grep -iE -A2 "{self.DB_ERR}" | head -8 | sed "s/^/BAD db error in journal: /"')
        # directory modes (2026-12-30): a git checkout under umask 002 put 0775 on /etc, /usr, /usr/bin ... through `COPY dir/ /`; sshd then refuses certificate logins.
        # Same rule as normalize-fs-perms.sh: nothing under / (top level), /etc, /usr (two levels) is group/other-writable unless sticky or setgid.
        sh.append('for d in / /etc /etc/ssh /usr; do [ -d "$d" ] || continue; m=$(stat -c %a "$d"); [ "$m" = 755 ] || echo "BAD directory mode: $d is $m, must be 755"; done; '
                  'find /etc /usr -xdev -maxdepth 2 -type d -perm /022 ! -perm -1000 ! -perm -2000 ' + "".join(f"! -path {p} " for p in self.tolerated_paths)
                  + '2>/dev/null | head -8 | while read -r d; do echo "BAD directory mode: $d is $(stat -c %a "$d"), group/other-writable"; done')
        sh.append('dmesg 2>/dev/null | grep -iE "invalid opcode|traps: .*(trap|ip:)" | head -3 | sed "s/^/BAD cpu fault: /"')
        sh.append("echo HEALTH-DONE")
        return "\n".join(sh)

    def health(self, label, wait=240, check_logs=True):
        """poll until every check passes (services settle after boot); a failure prints what was wrong"""
        end, last = time.time() + wait, ""
        vm = getattr(self, "cur_vm", None)
        g = bootwait.boot_guard(vm, boot_window()) if vm is not None else None     # services settle after boot: wait on the guest's progress, not on `wait` s
        fin_at = None
        while True:
            rc, out = ssh(FWD_SSH, self.key, self.health_script(check_logs), timeout=60)
            bad = [l for l in out.splitlines() if l.startswith("BAD")]
            if "HEALTH-DONE" in out and not bad:
                self.step(f"health-{label}", True, f"{', '.join(self.P['services'])} started" + (", ip_forward=1, nft table loaded" if self.P.get("forward") else "") + (", no DB errors in logs" if check_logs else ""))
                return
            last = " | ".join(bad) or out.strip()[-200:]
            # log/db errors do not heal by waiting
            if g is None:
                expired = time.time() > end
            else:       # no time limit while the guest shows life; a finished boot gets one boot window to settle; no life at all ends it too
                fin_at = fin_at or (time.time() if bootwait.boot_finished(vm.log.name) else None)
                expired = (fin_at is not None and time.time() - fin_at > boot_window()) or g.step() is not None or vm.p.poll() is not None
            if expired or any(l.startswith(("BAD db error", "BAD cpu fault")) for l in bad):
                self.step(f"health-{label}", False, last[:400])
                return
            time.sleep(6)

    def restart_phase(self, nvars):
        """boot the installed disk again and restart it from inside the guest a.restarts times; health after every boot"""
        a = self.a
        vm = VM("3-boot0", self.qemu_args(None, True, nvars), a.out)      # NVRAM kept: real firmware remembers its boot entries
        self.cur_vm = vm
        try:
            for n in range(a.restarts + 1):
                t = time.time()
                ok, binfo = bootwait.wait_until(lambda: ssh(FWD_SSH, self.key, "true", timeout=15)[0] == 0, bootwait.boot_guard(vm, boot_window()), vm.log.name,
                                                label=f"3-boot{n} ssh", alive=vm.alive, grace=boot_window())
                self.step(f"boot{n}-ssh-up", ok, f"{int(time.time()-t)}s" if ok else bootwait.failure_text("ssh not up", binfo))
                # boot0 follows the console-menu run (factory reset / restore swap the DB while the root daemons run: a
                # transient DB warning in their logs is expected there), so its log check is skipped and the logs are
                # cleared; boot1+ then prove a plain guest restart leaves no DB errors.
                self.health(f"boot{n}", check_logs=(n > 0))
                if n == 0:
                    ssh(FWD_SSH, self.key, "for f in /var/log/patronus/*.log /var/log/messages /var/log/syslog; do [ -f $f ] && : > $f; done; true", timeout=20)
                if n == a.restarts:
                    if a.project == "patronus":
                        self.dns_gate()
                    break
                ssh(FWD_SSH, self.key, "sync; (sleep 1; " + "re" + "boot) >/dev/null 2>&1 &", timeout=15)
                for _ in range(120):                                         # -no-reboot: QEMU exits when the guest resets
                    if not vm.alive():
                        break
                    time.sleep(1)
                self.step(f"boot{n}-guest-reset", not vm.alive(), "the guest's own restart command reset the VM")
                vm = VM(f"3-boot{n+1}", self.qemu_args(None, True, nvars), a.out)
                self.cur_vm = vm
            ssh(FWD_SSH, self.key, "poweroff", timeout=10)
            time.sleep(8)
        finally:
            if vm.alive():
                vm.p.kill()

    def dns_gate(self):
        """after the restart: the resolver of the router answers and validates DNSSEC (the unbound directories and the trust anchor are what a tightened mode could break)"""
        rc, o = self._b64run("python3", DNS_GATE, 400)
        flat = re.sub(r"\s+", " ", o).strip()[-420:]
        if "UNBOUND-NOT-RUNNING" in o:
            self.step("dns-resolver-after-restart", True, "unbound is not running in this profile: nothing to break | " + flat[:200])
            return
        self.step("dns-answers-after-restart", "DNS-ANSWER-OK" in o, flat)
        if "DNSSEC-OFF" in o:
            self.step("dnssec-validates-after-restart", True, "dnssec is off in the unbound configuration | " + flat[:160])
        else:
            self.step("dnssec-validates-after-restart", "DNSSEC-AD-OK" in o, flat)
        # Run 74753: the image was older than the repair, so the gate above ran with /etc/unbound/var still 0770 and proved nothing about the tightened mode. Put the
        # directory in the state the product package leaves (pkg_postinst: root:unbound 0750 when it holds nothing but the .keep_* marker), restart unbound, ask again. An image that already has 0750
        # (built after the image gate) passes through the same steps unchanged.
        rc, o2 = self._b64run("sh", TIGHTEN_UNBOUND_VAR, 200)
        self.step("unbound-var-is-root-unbound-0750", "VAR-0750" in o2, re.sub(r"\s+", " ", o2).strip()[-240:])
        rc, o3 = self._b64run("python3", DNS_GATE, 400)
        flat3 = re.sub(r"\s+", " ", o3).strip()[-420:]
        self.step("dns-answers-with-var-0750-after-unbound-restart", "DNS-ANSWER-OK" in o3 and "VARDIR root:unbound:750" in o3, flat3)
        self.step("dnssec-validates-with-var-0750-after-unbound-restart", ("DNSSEC-AD-OK" in o3 or "DNSSEC-OFF" in o3) and "VARDIR root:unbound:750" in o3, flat3)

    NETFAULT_BREAK = r"""
set -e
LAN=$(sed -n 's/^lan_interface *= *"\(.*\)"/\1/p' /etc/patronus/patronus.toml | head -1)
# the akfirewall state: no global noipv4ll / denyinterfaces, a denyinterfaces BELOW an interface block (dhcpcd ignores it), the LAN on 169.254
python3 - "$LAN" <<'PY'
import re, sys
lan = sys.argv[1]
t = open("/etc/dhcpcd.conf").read()
t = re.sub(r"(?ms)^# BEGIN (live-installer-net|patronus-managed).*?^# END \1\n?", "", t)
t = re.sub(r"(?m)^(noipv4ll|denyinterfaces .*)\n", "", t)
t += "\ninterface %s\nstatic ip_address=%s/24\ndenyinterfaces %s\n" % (lan, sys.argv[2] if len(sys.argv) > 2 else "10.77.0.1", lan)
open("/etc/dhcpcd.conf", "w").write(t)
PY
sync
"""

    def netfault_phase(self, nvars, fault):
        """Boot the INSTALLED disk with one network fault and require a working LAN or a console message that names the fix.
        no-lan-address: dhcpcd.conf put back into the broken layout of a real user report (the LAN port ends on 169.254 and gets no
          DHCP service); after the reboot the boot passes must have repaired it (layout normalised, LAN address back, web UI on the LAN).
        rename: the NICs sit on other PCI slots (new interface names, same MACs); roles follow the MACs.
        swap: the cables exchanged; the console must say so in plain words and name the fix (the box never swaps roles by itself)."""
        a, P = self.a, self.P
        if fault not in ("swap", "no-lan-address", "rename") or (fault == "swap" and a.project != "patronus"):
            self.step(f"netfault-{fault}-skipped", True, "not applicable to this product")
            return
        self.fault = ""
        if fault == "no-lan-address":
            vm = VM("4-netfault-prep", self.qemu_args(None, True, nvars), a.out)
            try:
                ok = any(ssh(FWD_SSH, self.key, "true", timeout=15)[0] == 0 or time.sleep(5) for _ in range(60)) and ssh(FWD_SSH, self.key, "true", timeout=15)[0] == 0
                self.step("netfault-prep-ssh-up", ok, "installed system reachable before the fault is injected")
                if a.project == "patronus":
                    rc, o = ssh(FWD_SSH, self.key, self.NETFAULT_BREAK.replace("10.77.0.1", a.lan_ip) + "\ntrue", timeout=60)
                else:
                    # Horcrux: the management port loses its address (flushed) and dhcpcd.conf gets a stray static stanza for a port that does not exist
                    rc, o = ssh(FWD_SSH, self.key, "printf '\\ninterface enp9s9\\nstatic ip_address=192.0.2.9/24\\ndenyinterfaces enp9s9\\n' >> /etc/dhcpcd.conf; sync", timeout=30)
                self.step("netfault-no-lan-address-injected", rc == 0, o.strip()[:100])
                ssh(FWD_SSH, self.key, "poweroff", timeout=10)
                time.sleep(8)
            finally:
                if vm.alive():
                    vm.p.kill()
        self.fault = fault
        vm = VM(f"4-netfault-{fault}", self.qemu_args(None, True, nvars), a.out)
        try:
            if fault == "swap":
                ok, binfo = bootwait.expect_boot(vm, r"(login:|Enter an option)", boot_window(), label="4-netfault swap boot")
                if ok and not vm.expect_raw(r"Enter an option", 1):
                    root_unlocked = a.flow == "auto" and not getattr(a, "answer_file", "")
                    ok = self.serial_login(vm, PW, True, user="root" if root_unlocked else P.get("web_user", "root"))
                self.step("netfault-swap-console-up", bool(ok), "installed system booted with WAN and LAN cables exchanged" if ok else bootwait.failure_text("no console", binfo))
                t = self.opt(vm, "16", [("r = repair now", "")], done=r"Enter = back|PROBLEM|No problem found", timeout=120)
                vm.expect_raw("Press Enter to return", 20)
                vm.send("\r")
                self.step("netfault-swap-console-names-the-fix", "swapped" in t and "option 1" in t.lower() and "169.254" not in t,
                          re.sub(r"\s+", " ", t)[-240:])
                return
            up, _ = bootwait.wait_until(lambda: ssh(FWD_SSH, self.key, "true", timeout=15)[0] == 0, bootwait.boot_guard(vm, boot_window()), vm.log.name,
                                        label=f"4-netfault {fault} ssh", alive=vm.alive, grace=boot_window())
            if not up:
                # not reachable: then the console MUST say what is wrong and the fix (never a silent dead box)
                root_unlocked = a.flow == "auto" and not getattr(a, "answer_file", "")
                ok = vm.expect_raw(r"(login:|Enter an option)", 60)
                if ok and not vm.expect_raw(r"Enter an option", 1):
                    self.serial_login(vm, PW, True, user="root" if root_unlocked else P.get("web_user", "root"))
                scr = vm.screen()
                self.step(f"netfault-{fault}-console-names-the-fix", bool(re.search(r"ATTENTION: .*(option|Option) ", scr)), re.sub(r"\s+", " ", scr)[-240:])
                return
            # sshd answers before the web service has bound its port (run 8888: /login -> 0 right after ssh came up); wait for it like web-api-health does
            ok200, _ = bootwait.wait_until(lambda: http(FWD_WEB, P["health"][0])[1] == 200, bootwait.boot_guard(vm, boot_window()), vm.log.name,
                                           label=f"4-netfault {fault} web", alive=vm.alive, grace=boot_window())
            code = 200 if ok200 else http(FWD_WEB, P["health"][0])[1]
            if code != 200:     # ssh answers, the web UI does not: say what the guest was doing (service state, listeners, daemon logs)
                rc, o = ssh(FWD_SSH, self.key, init_cmds.web_down_diag_cmd(self.a.init), timeout=60)
                print(f"netfault-{fault}: web UI not answering, guest state:\n{o[-6000:]}", flush=True)
            self.step(f"netfault-{fault}-web-ui-reachable-on-the-lan-forward", code == 200, f"{P['health'][0]} -> {code}")
            rc, o = ssh(FWD_SSH, self.key, "cat /etc/dhcpcd.conf; echo ==; ip -4 -o addr; echo ==; cat /etc/live-installer/ports.json 2>/dev/null; echo ==; "
                        "cat /etc/patronus/patronus.toml 2>/dev/null; echo ==; ss -lnu", timeout=30)
            conf = o.split("==")[0]
            lines = conf.splitlines()
            scope = next((i for i, l in enumerate(lines) if re.match(r"\s*interface\s", l)), len(lines))
            self.step(f"netfault-{fault}-dhcpcd-conf-layout", not any(l.startswith("denyinterfaces") for l in lines[scope:]),
                      "no denyinterfaces below an interface block" + ("" if not any(l.startswith("denyinterfaces") for l in lines[scope:]) else f": {conf[-200:]!r}"))
            self.step(f"netfault-{fault}-no-link-local-address", "169.254." not in o.split("==")[1], re.sub(r"\s+", " ", o.split("==")[1])[:160])
            if a.project == "patronus":
                self.step(f"netfault-{fault}-lan-dhcp-server-listening", re.search(r":67\b", o.split("==")[-1]) is not None, "udp 67 listening on the firewall")
            if fault == "rename":
                ports = o.split("==")[2]
                toml = o.split("==")[3]
                self.step("netfault-rename-roles-follow-the-mac", a.project != "patronus" or (re.search(r"enp\d+s\d+", ports) and "0x" not in ports and
                          all(n in toml for n in re.findall(r'"(enp\w+)"', ports))), re.sub(r"\s+", " ", ports)[:160])
        finally:
            self.fault = ""
            if vm.alive():
                ssh(FWD_SSH, self.key, "poweroff", timeout=10)
                time.sleep(8)
            if vm.alive():
                vm.p.kill()

    def late_link_up(self, vm, netnames, reached):
        """the console prompt is up with the links still down: bring the NICs up now"""
        self.link_up_t = time.time()
        r = HG.link(vm, netnames, True)
        self.step("boot-reaches-the-console-without-a-network", bool(reached), f"login/menu prompt reached with the links down; links up now: {' '.join(r)[:100]}")

    def headless_checks(self, late):
        """installed-system gates of a headless-first product (see headless_gates.py), identical on every architecture"""
        a = self.a
        sh = lambda cmd, timeout=60: ssh(FWD_SSH, self.key, cmd, timeout=int(T(timeout)))
        HG.gui_check(sh, self.step)
        web = ""
        if a.flow == "auto":
            rc, pw = ssh(FWD_SSH, self.key, f"cat {self.P['pwfile']} 2>/dev/null")
            web = pw.strip().splitlines()[-1] if rc == 0 and pw.strip() else ""
        # root's password IS the test login password PW by design (answer file); the generated web admin password must differ from it and from root's hash
        HG.account_check(sh, self.step, web_secret=web, console_open=a.console_open)
        if a.flow == "auto" and web:
            sc, code, resp = http(FWD_WEB, "/api/auth/login", "POST", {"username": self.P.get("web_user", "admin"), "password": PW}, timeout=T(40))
            self.step("web-admin-refuses-the-root-login-password", code in (400, 401, 403, 429), f"POST /api/auth/login admin/<root login password> -> {code}")
        HG.clock_gate(sh, self.step, timeout=T(480), label="months-off-rtc-clock-stepped-by-chrony-after-the-late-network" if late else "months-off-rtc-clock-stepped-by-chrony")
        if late and a.project == "patronus":
            end, o = time.time() + T(180), ""
            while time.time() < end:
                rc, o = sh("ip -4 -o addr show scope global")
                if "10.0.2.15" in o:
                    break
                time.sleep(5)
            self.step("wan-dhcp-lease-after-the-late-link-up", "10.0.2.15" in o, re.sub(r"\s+", " ", o).strip()[:160])

    def _b64run(self, interp, text, timeout=300):
        import base64
        return ssh(FWD_SSH, self.key, f"echo {base64.b64encode(text.encode()).decode()} | base64 -d | {interp}", timeout=int(T(timeout)))

    def storage_gates(self):
        """owner rule 2026-10-29/11-03 on the installed server/firewall: (1) the Portage database matches the disk, (2) a kernel module builds against the running
        kernel (what the zfs module needs after every kernel update), (3) sys-fs/zfs carries USE="dist-kernel modules" so a kernel update rebuilds the module in the same transaction,
        (4) the disk encryption is exactly what the profile promises: Patronus = ZFS native encryption sealed to a working TPM 2.0 (unattended), else NO encryption."""
        a = self.a
        # a background emerge (xfce: media-fonts/urw-fonts, nightly 12642 xfce-openrc-x86_64 luks-desktop-xfce, twice) has a -MERGING-<pkg>/CONTENTS in the VDB that vanishes when
        # the merge completes; the DB matches the disk only once Portage is idle, so wait for that (bounded) and then run the same strict check
        self._b64run("sh", "i=0; while [ $i -lt 90 ]; do if pgrep -x emerge >/dev/null || pgrep -f 'bin/emerge|ebuild.sh' >/dev/null || ls -d /var/db/pkg/*/-MERGING-* >/dev/null 2>&1; then sleep 10; i=$((i+1)); else break; fi; done; true", 1000)
        # nightly 45432 t2 xfce: the hourly cron tick (:17) of the installed system's horcrux-autoupdate started `emerge -uDN @world` under the test and merged
        # media-fonts/urw-fonts while the check walked /var/db/pkg (glob saw -MERGING-urw-fonts-*/CONTENTS, the merge renamed it away: FileNotFoundError).
        # Hold the updater (the documented test-lab hold) and let a running emerge finish before the database is read.
        rc, q = ssh(FWD_SSH, self.key, QUIESCE_UPDATER, timeout=int(T(3000)))
        self.step("package-updater-held-and-idle-before-the-database-check", "QUIESCED" in q, re.sub(r"\s+", " ", q).strip()[:200])
        rc, o = self._b64run("python3", CONTENTS_CHECK, 1500)   # walks every CONTENTS file of the VDB: 20 min of emulated CPU on a loaded ARM host (run 68378: 900 s was too short)
        m = re.search(r"CONTENTS-MISSING (\d+) files", o)
        self.step("package-contents-complete-no-missing-files", bool(m) and m.group(1) == "0" and "CONTENTS-PACKAGES" in o and "MERGING-LEFT 0" in o, re.sub(r"\s+", " ", o).strip()[:400])
        rc, o = self._b64run("sh", GPU_CHECK, 120)
        self.step("gpu-settings-written-for-this-machine", gpu_check_ok(o), re.sub(r"\s+", " ", o).strip()[-300:])
        rc, o = self._b64run("sh", KMOD_CHECK, 600)
        self.step("kernel-module-builds-against-running-kernel", "KMOD-OK" in o, re.sub(r"\s+", " ", o).strip()[-300:])
        if a.fs == "zfs":
            rc, o = ssh(FWD_SSH, self.key, "if qlist -I sys-kernel/gentoo-kernel-bin sys-kernel/gentoo-kernel | grep -q .; then "
                        "grep -qw dist-kernel /var/db/pkg/sys-fs/zfs-[0-9]*/USE && grep -qw modules /var/db/pkg/sys-fs/zfs-[0-9]*/USE && echo DISTKERNEL-OK || echo DISTKERNEL-MISSING; "
                        "else echo NOT-DIST-KERNEL; fi; qlist -Iv sys-kernel/gentoo-kernel-bin sys-fs/zfs sys-fs/zfs-kmod virtual/dist-kernel; ls /usr/src; uname -r")
            # OpenZFS >= 2.4: the module is part of sys-fs/zfs (USE=modules); sys-fs/zfs-kmod is retired and must not be installed
            self.step("zfs-module-in-sys-fs-zfs-uses-dist-kernel-so-kernel-updates-rebuild-it", "DISTKERNEL-OK" in o and "zfs-kmod" not in o, re.sub(r"\s+", " ", o).strip()[:300])
            rc, o = ssh(FWD_SSH, self.key, ZFS_VERSION_CHECK)
            self.step("zfs-userland-and-loaded-module-are-the-same-openzfs-2.4-release", "ZFSVER-OK" in o, re.sub(r"\s+", " ", o).strip()[:300])
            fx = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixtures", "zfs-2.4-block-cloning-endian-pool.img.xz")
            prc, po = ssh_put(FWD_SSH, self.key, fx, "/var/tmp/hx-foreign-bce.img.xz")
            rc, o = ssh(FWD_SSH, self.key, BLOCK_CLONING_ENDIAN_CHECK, timeout=int(T(300)))
            o = f"put rc={prc} {po.strip()[:80]} | " + o
            self.step("pool-with-block-cloning-endian-active-imports-read-write", "BCE-RW-OK" in o, re.sub(r"\s+", " ", o).strip()[-400:])
        if a.project != "patronus":
            return
        want_enc = a.fs == "zfs" and a.tpm == "swtpm" and not a.tpm_sb_required
        if a.fs == "zfs":
            rc, z = ssh(FWD_SSH, self.key, "zfs get -H -o value encryption,keyformat,keylocation,keystatus rpool | tr '\\n' ' '")
            if want_enc:
                ok = "aes-256-gcm hex prompt available" in z.replace("\r", "")
                # lsinitrd unpacks every initramfs (zfs + tpm2 tools, tens of MB) on a busy guest: it exceeded the default 40 s (run 21014: "timeout"), so allow T(240) and retry once
                for _try in range(2):
                    rc, t = ssh(FWD_SSH, self.key, "ls -l /etc/tpm-unlock; for k in /boot/initramfs-*.img; do lsinitrd $k | grep -E 'tpm2_unseal|tpm-zfskey|tpm-unlock/key' | wc -l; done; grep -c . /etc/dracut.conf.d/92-tpm-unlock.conf", timeout=int(T(240)))
                    if t.strip() != "timeout":
                        break
                self.step("disk-encrypted-with-tpm-sealed-key-unlocked-without-a-console-prompt", ok and "key.priv" in t, re.sub(r"\s+", " ", z + " | " + t)[:300])
            else:
                self.step("disk-not-encrypted-because-no-tpm-no-prompt", z.split()[:1] == ["off"], re.sub(r"\s+", " ", z)[:200])
        else:
            rc, z = ssh(FWD_SSH, self.key, "lsblk -rno FSTYPE | grep -c crypto_LUKS; ls /etc/crypttab 2>&1 | head -1")
            self.step("xfs-fallback-has-no-luks-no-prompt", z.split()[0:1] == ["0"], re.sub(r"\s+", " ", z)[:120])
        # the encryption decision is also printed by the installer
        try:
            log = open(f"{self.a.out}/1-install-serial.log", errors="replace").read()
        except OSError:
            log = ""
        if self.a.flow == "auto":
            self.step("installer-reported-the-encryption-decision", ("Disk encryption: encrypted" in log) if want_enc else ("Disk encryption: NOT encrypted" in log), "installer log line 'Disk encryption: ...' present" if log else "no installer log")

    def tpm_negative_phase(self, nvars):
        """a different TPM (blank swtpm) must NOT release the key: the system must not come up unattended (and must not silently boot unencrypted)"""
        a = self.a
        self.tpm_ctrl = self.start_swtpm("tpm2")
        if a.mode == "uefi":
            pflash_vars(nvars)
        vm = VM("4-wrong-tpm", self.qemu_args(None, True, nvars), a.out)
        try:
            got = vm.expect_raw(r"(refused to unseal|Key load error|Enter passphrase|Enter key|Key for)", T(300))
            up = ssh(FWD_SSH, self.key, "true", timeout=15)[0] == 0
            self.step("wrong-tpm-does-not-release-the-disk-key", bool(got) and not up, "the initramfs reported the TPM refusal and did not boot" if got and not up else f"prompt/refusal seen={bool(got)} ssh_up={up}")
        finally:
            if vm.alive():
                vm.p.kill()

    def secure_boot_checks(self):
        """the installed system really booted with Secure Boot ON through shim + our signed chain, and enforces module signatures"""
        cmd = ("od -An -t u1 /sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c | awk '{print \"SB=\" $NF}'; "
               "dmesg | grep -m1 -o 'Secure boot enabled'; mokutil --sb-state 2>&1 | head -1; "
               "ls /boot/efi/EFI/BOOT/; sbverify --list /boot/efi/EFI/BOOT/grub*.efi 2>/dev/null | grep -m1 'subject:'; "
               "echo ZFSMOD=$(lsmod | grep -cE '^(zfs|spl) '); echo REJECTED=$(dmesg | grep -c 'Loading of unsigned module is rejected'); "
               "ls /etc/secureboot/ 2>/dev/null; echo SBEND")
        rc, out = ssh(FWD_SSH, self.key, cmd, timeout=int(T(60)))
        o = out.replace("\r", "")
        flat = re.sub(r"\s+", " ", o)[:300]
        # the "Secure boot enabled" dmesg line is printed by arch/x86/kernel/setup.c only; the arm64 kernel never prints it,
        # so on aarch64 the evidence is the firmware SecureBoot variable (SB=1) plus mokutil --sb-state agreeing ("SecureBoot enabled")
        kern_sb = "Secure boot enabled" in o or (ARCH != "x86_64" and "SecureBoot enabled" in o)
        self.step("secure-boot-enabled-in-installed-system", "SB=1" in o and kern_sb, flat)
        self.step("secure-boot-esp-is-shim-chain", all(x in o for x in ("BOOTX64.EFI" if ARCH == "x86_64" else "BOOTAA64.EFI", "mm", "grub.cfg")), flat)
        if self.a.fs == "zfs":
            self.step("secure-boot-zfs-module-signed-and-loaded", "ZFSMOD=2" in o, flat)
        self.step("secure-boot-machine-key-configured", "machine.key" in o and "machine.der" in o, flat)

    def restrict(self):
        """`,restrict=on` on the guest's outside network unless --packages online: the guest can not reach the internet (hostfwd still works), so the
        installer's package update runs its OFFLINE path in every present flow (duration and results as before, plus the offline message on the last screen)"""
        a = self.a
        if getattr(a, "packages", "online") == "online" or getattr(a, "headless_gates", False):
            return ""       # headless gates need the late network (chrony step, first-boot tree sync); the offline install is proven by the flows without them
        return ",restrict=on"

    def image_faults(self):
        """the first boot of the image itself, before any update: the known faults of a published image (KNOWN_IMAGE_FAULTS) and the revision that repairs each.
        A fault that is still tolerated (the image is older than its repair) is remembered in self.tolerated_paths: the strict health check leaves exactly that path
        out, and only that one."""
        for name, test, pkg, fixed, why, *rest in KNOWN_IMAGE_FAULTS:
            cat, pn = pkg.split("/")
            rc, out = ssh(FWD_SSH, self.key, f"{test}; echo VER=$(ls -d /var/db/pkg/{cat}/{pn}-[0-9]* 2>/dev/null | head -1 | sed 's#.*/{pn}-##'); "
                          f"echo BT=$(cat /var/db/pkg/{cat}/{pn}-[0-9]*/BUILD_TIME 2>/dev/null | head -1)", timeout=60)
            built = fixed.startswith("@")           # a repair named by the build time of the package (an image build date), not by a package revision
            ver = (re.search(r"BT=(\d*)" if built else r"VER=(\S*)", out) or [None, ""])[1]
            present = "FAULT" in out
            ok, txt = image_fault_verdict(ver, fixed, present)
            if ok and present and rest and rest[0]:
                self.tolerated_paths = self.tolerated_paths + [rest[0]]
            self.step(f"image-known-fault-{name}", ok, f"{txt}; {why}; " + " ".join(re.findall(r"FAULT [^\n]*", out))[:160])

    tolerated_paths = []

    UPDATER_FINDING_SH = r"""
S=$(cat /var/tmp/pf-fallback.start 2>/dev/null); E=$(cat /var/tmp/pf-fallback.end 2>/dev/null)
echo "UPDATER-SECONDS $(( ${E:-0} - ${S:-0} ))"
# every merge that completed during the run (emerge.log: "<epoch>:  ::: completed emerge (N of M) cat/pkg-ver to /"); a package installed from a binary has BINPKGMD5 in its
# vdb entry, one built here does not
b=0
for a in $(awk -F: -v s="${S:-0}" -v e="${E:-0}" '$1>=s && $1<=e && /::: completed emerge \(/ {sub(/.*completed emerge \([0-9]+ of [0-9]+\) /,""); sub(/ to .*/,""); print}' /var/log/emerge.log); do
  if [ -f /var/db/pkg/$a/BINPKGMD5 ]; then b=$((b+1)); continue; fi
  st=$(grep -F ">>> emerge (" /var/log/emerge.log | grep -F " $a to " | tail -1 | cut -d: -f1)
  en=$(grep -F "::: completed emerge (" /var/log/emerge.log | grep -F " $a to " | tail -1 | cut -d: -f1)
  echo "UPDATER-SOURCE $a secs=$(( ${en:-0} - ${st:-0} ))"
done
echo "UPDATER-BINARY $b"
echo "UPDATER-LOG $(ls -t /var/log/horcrux-autoupdate/*.log 2>/dev/null | head -1)"
tail -n 12 /var/tmp/pf-fallback.log | sed 's/^/UPDATER-TAIL /'
echo UPDATER-DONE
"""

    def updater_finding(self, G):
        """what the on-box updater had to build from source (a user's machine builds it too): a FINDING, written with times to <out>/updater-finding.txt and the log.
        Never red by itself; the updater's own exit code is the step above."""
        import base64
        rc, out = G("echo " + base64.b64encode(self.UPDATER_FINDING_SH.encode()).decode() + " | base64 -d | sh", 120)
        lines = [l for l in out.splitlines() if l.startswith("UPDATER-")]
        src = [l for l in lines if l.startswith("UPDATER-SOURCE")]
        txt = "\n".join(lines)
        print("FINDING the on-box updater of the old image:\n" + txt, flush=True)
        try:
            with open(os.path.join(self.a.out, "updater-finding.txt"), "w") as f:
                f.write(txt + "\n")
        except OSError:
            pass
        self.step("updater-source-builds-recorded", "UPDATER-DONE" in out, f"{len(src)} package(s) built from source: " + "; ".join(l.split(None, 1)[1] for l in src)[:300])

    def packages_checks(self):
        """--packages online: what a user gets. The installed system must have today's packages: the installer's own update (package-update.json) or, for an
        image whose installer predates the stage, one binary-only emerge in the guest; then nothing is pending, nothing was compiled."""
        a = self.a
        G = lambda cmd, t=900: ssh(FWD_SSH, self.key, cmd, timeout=int(T(t)))
        rc, out = G("cat /var/lib/live-installer/package-update.json 2>/dev/null; echo; cat /usr/share/live-installer/IMAGE-CHANGES.txt 2>/dev/null | head -3", 60)
        try:
            res = json.loads(out.split("\n\n")[0].strip() or "{}")
        except ValueError:
            res = {}
        st = res.get("status", "")
        reach = binhost_up_from_host()
        self.step("package-update-result-recorded", bool(st) or not a.require_installer_update, f"status={st or 'absent (image predates the update stage)'} packages={res.get('packages', '-')} installed={res.get('installed_version', '-')}")
        if a.require_installer_update and reach:
            self.step("installer-updated-packages", st in ("updated", "current"), f"status={st} reason={res.get('reason', '')[:120]}")
        if st not in ("updated", "current"):
            # An image whose installer has no update stage (or whose installer update did not run): the machine is brought current exactly as a user's machine is.
            # Horcrux: by the on-box updater with its own settings (`horcrux-autoupdate run`: overlay + tree sync, binaries first, the small file-only overlay packages
            # from their ebuild; --ignore-hold only lifts this test's own hold against the hourly cron). 2026-12-31 PM decision: the test used to take binary packages
            # only, and the overlay packages (horcrux-core-1-r25 ...) never reached the guest, because the binhost never publishes them.
            # A product without that updater (Patronus: its payload comes from its own overlay, not from the binhost) keeps the binary-only emerge of the world.
            # `run` answers "an emerge is already running; trying again later", exit 0, when a first-boot emerge / tree sync still runs (run 73851, 2027-01-01:
            # the answer was taken for an update, and glibc 2.43 -> 2.44, libffi, libmd were still pending): that is a deferral, not an update. The hourly cron
            # of a user's machine would try again; the test tries again every 20 s (up to 30 min), records what held it back, and is red when it never ran.
            _, o0 = G("command -v horcrux-autoupdate >/dev/null 2>&1 && echo ONBOX || echo NOBOX", 60)
            onbox = "ONBOX" in o0
            # an image older than the horcrux-release fix (ebuild pkg_postinst drops baselayout's claim on /usr/lib/os-release) still carries that claim, and the
            # baselayout merge of the update then deletes the file horcrux-release owns (run 65285): do what the fixed package does, before the update
            un = "for c in /var/db/pkg/sys-apps/baselayout-*/CONTENTS; do [ -f $c ] && grep -q \"^obj /usr/lib/os-release \" /var/db/pkg/sys-apps/horcrux-release-*/CONTENTS 2>/dev/null && sed -i \"\\\\#^obj /usr/lib/os-release #d\" $c; done; "   # no single quote: it is sent inside sh -c '...'
            if onbox:
                run = ("rm -f /var/tmp/pf-fallback.deferred; rm -f /run/horcrux-autoupdate.hold; n=0; while :; do horcrux-autoupdate run > /var/tmp/pf-fallback.log 2>&1; rc=$?; "
                       "grep -q \"trying again later\" /var/tmp/pf-fallback.log || break; n=$((n+1)); "
                       "{ echo \"deferred $n at $(date +%s)\"; ps -eo pid,etime,args | grep -E \"[e]merge|[e]maint|[r]sync|[e]build\" | cut -c1-200; } >> /var/tmp/pf-fallback.deferred 2>&1; "
                       "if [ $n -ge 90 ]; then rc=75; break; fi; sleep 20; done; : > /run/horcrux-autoupdate.hold")
                cmd = "rm -f /var/tmp/pf-fallback.done; nohup sh -c '" + un + "umask 022; date +%s > /var/tmp/pf-fallback.start; " + run + "; (eix-update -q >/dev/null 2>&1 || true); date +%s > /var/tmp/pf-fallback.end; echo $rc > /var/tmp/pf-fallback.done' >/dev/null 2>&1 &"
                limit = 5400
            else:
                upd = ["emerge", "--update", "--newuse", "--changed-use", "--deep", "--with-bdeps=n", "--usepkgonly", "--rebuilt-binaries=n", "--getbinpkg", "--binpkg-respect-use=y", "--quiet-build=y", "--ask=n", "--color=n", "@world"]
                cfg = un + "for p in sys-apps/horcrux-repo-config sys-apps/horcrux-core sys-apps/horcrux-autoupdate; do portageq has_version / $p && emerge --oneshot --update --usepkgonly --getbinpkg --quiet-build=y --ask=n --color=n $p; done; "
                cmd = "rm -f /var/tmp/pf-fallback.done; nohup sh -c '(emerge --sync -q gentoo || emerge-webrsync -q || true); " + cfg + " ".join(upd) + " > /var/tmp/pf-fallback.log 2>&1; rc=$?; (eix-update -q >/dev/null 2>&1 || true); echo $rc > /var/tmp/pf-fallback.done' >/dev/null 2>&1 &"
                limit = 3600
            G(cmd, 60)
            out = ""; rc = 255
            for _ in range(int(T(limit)) // 20):         # an updated openssh restarts sshd: poll with fresh sessions, tolerate a dropped one
                time.sleep(20)
                r, o = G("cat /var/tmp/pf-fallback.done 2>/dev/null && tail -15 /var/tmp/pf-fallback.log", 60)
                if r == 0 and o.strip():
                    rc = int(o.split()[0]) if o.split()[0].isdigit() else 1; out = o; break
            detail = out.strip()[-160:].replace("\n", " | ")
            if rc != 0:
                _, lg = G("grep -E 'no ebuilds built with USE|All binary packages that could satisfy|there are no binary packages|masked by|Change USE|is blocking|circular|ERROR:|^>>> Emerging \\(|^>>> Installing|trying again later' /var/tmp/pf-fallback.log 2>/dev/null | tail -6; echo ---; tail -3 /var/tmp/pf-fallback.log 2>/dev/null", 60)
                detail = ("no result in %d s" % int(T(limit)) if rc == 255 and not out else f"rc={rc}") + " | " + re.sub(r"\s+", " ", lg.replace("\n", " | "))[-330:]
            if onbox:
                _, dd = G("cat /var/tmp/pf-fallback.deferred 2>/dev/null | head -12", 30)
                if dd.strip():
                    print("FINDING the updater was deferred (an emerge / sync was running):\n" + dd.strip(), flush=True)
                    detail += f" | deferred {dd.count('deferred ')}x while: " + re.sub(r"\s+", " ", dd.strip().split("deferred ", 2)[1] if "deferred " in dd else dd)[:160]
            self.step("update-by-the-onbox-updater-ok" if onbox else "update-binary-only-ok", rc == 0 and "!!!" not in out, detail)
            if onbox:
                self.updater_finding(G)
        rc, out = G("emerge -p --update --newuse --changed-use --deep --with-bdeps=n --usepkgonly --rebuilt-binaries=n --getbinpkg --binpkg-respect-use=y --color=n @world 2>&1 | grep -E '^\\[(binary|ebuild)' | head -5; echo END", 900)
        pend_all = [l for l in out.splitlines() if l.startswith("[")]
        # a NEW SLOT of a package whose newer slot is installed (python 3.13 beside 3.14, pulled only by a binary built for both targets) is no old software:
        # every installed package is at its newest version. It is reported, and the next ordinary update adds it; it is not "pending" in the sense of this check.
        slot_only = [l for l in pend_all if re.match(r"\[binary\s+N\w*S", l)]
        pend = [l for l in pend_all if l not in slot_only]
        if pend:        # say WHY it is pending (the reverse dependency), so a red run can be read from the log alone
            rc, why = G("emerge -pvt --update --newuse --changed-use --deep --with-bdeps=n --usepkgonly --rebuilt-binaries=n --getbinpkg --binpkg-respect-use=y --color=n @world 2>&1 | head -40; "
                        "echo ---; emerge -p --depclean --color=n 2>&1 | tail -3; echo ---; portageq envvar PYTHON_TARGETS PYTHON_SINGLE_TARGET", 900)
            print("PENDING-WHY\n" + why, flush=True)
        self.step("no-package-pending-today", not pend, ("pending: " + " ; ".join(pend[:3])) if pend else "newest binary packages of the track are installed" + (f" (only new slots beside installed ones: {len(slot_only)}: {slot_only[0][:90]})" if slot_only else ""))
        self.step("no-source-build", not any(l.startswith("[ebuild") for l in pend), "binary packages only")

    def ssh_checks(self):
        a = self.a
        end = time.time() + T(90)
        while True:
            rc, out = ssh(FWD_SSH, None, "true", extra=["-o", "PreferredAuthentications=none", "-o", "PubkeyAuthentication=no", "-o", "BatchMode=yes"])
            methods = re.search(r"Permission denied \(([^)]*)\)", out)
            # right after boot (aarch64 TCG) the forwarded port can answer "kex_exchange_identification: Connection reset" while sshd is still
            # starting (run 10100): only a real answer, or none after 90 s (x timeout factor), decides
            if methods or time.time() >= end:
                break
            time.sleep(5)
        m = methods.group(1) if methods else out.strip()[:80]
        if a.ssh_password_opt_in:
            self.step("ssh-password-auth-offered-after-opt-in", "password" in m or "keyboard-interactive" in m, f"server offers: {m}")
        else:
            self.step("ssh-password-auth-not-offered", methods is not None and "password" not in m and "keyboard-interactive" not in m, f"server offers: {m}")
        if shutil.which("sshpass"):
            r = subprocess.run(["sshpass", "-p", PW, "ssh", "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "PubkeyAuthentication=no",
                                "-o", "PreferredAuthentications=password,keyboard-interactive", "-o", "ConnectTimeout=10", "-p", str(FWD_SSH), "root@127.0.0.1", "echo PWLOGIN-OK"],
                               capture_output=True, text=True, timeout=40)
            ok = "PWLOGIN-OK" in r.stdout
            if a.ssh_password_opt_in:
                self.step("ssh-root-password-login-works-after-opt-in", ok, (r.stdout + r.stderr).strip()[-80:])
            else:
                self.step("ssh-root-password-login-refused", not ok and "Permission denied" in r.stderr, (r.stdout + r.stderr).strip()[-100:])
        else:
            print("[SKIP] sshpass not installed: the password attempt itself was not made (offered auth methods were checked)")
        rc, out = ssh(FWD_SSH, self.key, "echo KEYLOGIN-OK; sshd -T 2>/dev/null | grep -Ei '^(permitrootlogin|passwordauthentication) '; hostname; (cat /etc/timezone 2>/dev/null; readlink -f /etc/localtime); findmnt -no FSTYPE /; id -u")
        flat = out.strip().replace("\n", " | ")[:220]
        self.step("ssh-key-login-accepted", rc == 0 and "KEYLOGIN-OK" in out, flat)
        self.image_faults()
        ssh(FWD_SSH, self.key, HOLD_UPDATER)   # no cron-started update under the remaining (slow, TCG) gates
        if a.packages == "online":
            self.packages_checks()
        if SECURE_BOOT == "mok":
            self.secure_boot_checks()
        HG.admin_tools_gate(lambda cmd, timeout=60: ssh(FWD_SSH, self.key, cmd, timeout=int(T(timeout))), self.step)
        HG.editor_defaults_gate(lambda cmd, timeout=60: ssh(FWD_SSH, self.key, cmd, timeout=int(T(timeout))), self.step)
        if getattr(self, "P", {}).get("web_user"):
            # the installer-created administrator: in the portage group, runs equery + eix itself (owner 2026-11-17)
            HG.portage_group_gate(lambda cmd, timeout=90: ssh(FWD_SSH, self.key, cmd, timeout=int(T(timeout))), self.step, self.P["web_user"], wait=int(T(300)), offline=bool(self.restrict()))
        HG.docker_forward_gate(lambda cmd, timeout=60: ssh(FWD_SSH, self.key, cmd, timeout=int(T(timeout))), self.step, slow=SLOW)
        HG.vm_scope_gate(lambda cmd, timeout=60: ssh(FWD_SSH, self.key, cmd, timeout=int(T(timeout))), self.step, slow=SLOW)
        UG.gate(lambda cmd, timeout=60: ssh(FWD_SSH, self.key, cmd, timeout=int(T(timeout))), self.step, HG.b64)
        low = out.lower()
        # OpenSSH prints prohibit-password as either that or the old alias without-password
        rootlogin = re.search(r"permitrootlogin (\S+)", low)
        pwauth = re.search(r"passwordauthentication (\S+)", low)
        got = (rootlogin.group(1) if rootlogin else "?", pwauth.group(1) if pwauth else "?")
        ok = got == ("yes", "yes") if a.ssh_password_opt_in else (got[0] in ("prohibit-password", "without-password") and got[1] == "no")
        self.step("sshd-effective-config", ok, f"PermitRootLogin={got[0]} PasswordAuthentication={got[1]}")
        if a.flow == "auto":
            rc, uf = ssh(FWD_SSH, self.key, "cat /etc/portage/package.use/00-live-installer; echo ---; cat /etc/live-installer/use-preset; echo ---; head -3 /etc/live-installer/use-rebuild-pending; echo ---; sysctl -n kernel.kptr_restrict")
            parts = uf.split("---")
            self.step("answer-file-use-flags-applied", rc == 0 and len(parts) >= 3 and "*/* -" in parts[0] and "minimal" in parts[1], re.sub(r"\s+", " ", uf)[:220])
            self.step("hardening-sysctl-applied", parts[-1].strip().endswith("2"), "kernel.kptr_restrict=" + parts[-1].strip()[-3:])
            if a.project == "horcrux" and a.kernel_line != "default":
                rc, kl = ssh(FWD_SSH, self.key, "cat /var/lib/horcrux/kernel-line.json; echo ---; cat /etc/portage/package.accept_keywords/horcrux-kernel-line; "
                             "echo ---; cat /etc/portage/package.mask/horcrux-kernel-line 2>/dev/null; echo ---; "
                             "ls -d /var/db/pkg/sys-fs/zfs-kmod-* /var/db/pkg/sys-fs/zfs-[0-9]* 2>/dev/null; true")
                kp = kl.split("---")
                ok = (rc == 0 and len(kp) >= 4 and f'"line": "{a.kernel_line}"' in kp[0] and "sys-kernel/gentoo-kernel-bin ~" in kp[1]
                      and ("sys-fs/zfs" not in kp[3] or ">=sys-kernel/gentoo-kernel-bin-" in kp[2]))   # zfs-kmod (< 2.4) or sys-fs/zfs (2.4+, module inside) caps the line
                self.step("answer-file-kernel-line-applied", ok, re.sub(r"\s+", " ", kl)[:300])
        rc, g = ssh(FWD_SSH, self.key, "command -v cage; ls /var/db/pkg/gui-wm /var/db/pkg/gui-libs 2>&1 | head -3; python3 -c 'import gi' 2>&1 | tail -1; echo END")
        rc, vr = ssh(FWD_SSH, self.key, "cat /etc/live-iso-variant 2>/dev/null")
        if "desktop" in vr:                 # the Desktop image IS a GTK/GNOME system: its GUI packages are part of the product, not live-only
            self.step("graphical-installer-stack-removed-from-server", True, "n/a on the Desktop image (GNOME stays)")
        else:
            self.step("graphical-installer-stack-removed-from-server", "/cage" not in g.split("END")[0].replace("No such", "") and "ModuleNotFound" in g and "gtk" not in g, re.sub(r"\s+", " ", g)[:160])
        self.step("hostname-and-timezone", f"{a.project}-t1" in out and "Europe/Berlin" in out, "host name + Europe/Berlin applied")
        self.step("root-filesystem", ("xfs" if a.fs == "xfs-luks" else a.fs) in out.replace("\r", "").split("\n"), f"/ is {a.fs}" + (" (the installer's own default, never ext4)" if a.fs_default else ""))
        # OWNER RULE: a server/firewall install has NO on-disk swap (partition, LV or file): zram is the only swap
        swap_cmd = ("echo ACTIVE; swapon --noheadings --raw --show=NAME,TYPE; echo FSTAB; grep -E '^[^#]*[[:space:]]swap[[:space:]]' /etc/fstab; echo BLK; blkid -t TYPE=swap -o device | grep -v '^/dev/zram'; "
                     "lsblk -rno NAME,PARTTYPE,PARTLABEL | grep -v '^zram' | grep -iE '0657fd6d-a4ab-43c4-84e5-0933c84b4f4f|swap'; echo FILES; find / -xdev -maxdepth 2 \\( -name 'swapfile' -o -name 'swap.img' -o -name '*.swp' -size +1M \\) 2>/dev/null; echo END")

        # zram is set up by a boot-runlevel service; on a slow TCG guest (aarch64 run 1338, zfs-mirror) ssh can answer before the swap is
        # visible: poll the SAME assertion for up to ~2 min instead of sampling once; the failure detail carries why zram is missing
        for _try in range(9):
            rc, sw = ssh(FWD_SSH, self.key, swap_cmd)
            if rc == 0 and re.search(r"^/dev/zram", sw.replace("\r", ""), re.M):
                break
            time.sleep(15)
        else:
            _, dg = ssh(FWD_SSH, self.key, init_cmds.boot_diag_cmd(self.a.init))
            print("[INFO] zram diagnostics: " + re.sub(r"\s+", " ", dg)[:1800])
        sec, cur = {}, None
        for ln in sw.replace("\r", "").splitlines():
            if ln.strip() in ("ACTIVE", "FSTAB", "BLK", "FILES", "END"):
                cur = ln.strip()
                sec[cur] = ""
            elif cur:
                sec[cur] += ln + "\n"
        sec = {k: v.strip() for k, v in sec.items()}
        active = [l for l in sec.get("ACTIVE", "").splitlines() if l.strip()]
        on_disk = [l for l in active if not l.startswith("/dev/zram")]
        bad = on_disk or sec.get("FSTAB") or sec.get("BLK") or sec.get("FILES")
        self.step("server-no-ondisk-swap", rc == 0 and "END" in sw and not bad,
                  "active swap: " + (", ".join(active) or "none") + "; fstab/blkid/partitions/files with swap: " + ("NONE" if not bad else re.sub(r"\s+", " ", sw)[:160]))
        self.step("server-zram-swap-active", any(l.startswith("/dev/zram") for l in active), "zram is the swap: " + ", ".join(active)[:100])
        if a.fs == "zfs":
            rc, z = ssh(FWD_SSH, self.key, "zpool status rpool; zpool list -H -o name,health rpool")
            ok = "ONLINE" in z and (a.zfs_raid != "mirror" or ("mirror-0" in z and z.count("vd") >= 2))
            self.step("zfs-pool-online", ok, re.sub(r"\s+", " ", z)[:220])
        self.storage_gates()



# What pkg_postinst of the product package does to /etc/unbound/var (same condition: no file but Portage's .keep_* marker), then a restart of unbound on either init and a wait for the process
TIGHTEN_UNBOUND_VAR = r"""
d=/etc/unbound/var
if [ -d $d ] && [ -z "$(find $d -mindepth 1 ! -name '.keep*' 2>/dev/null)" ]; then chown root:unbound $d && chmod 0750 $d; fi
echo "VAR $(stat -c %U:%G:%a $d 2>&1)"
[ "$(stat -c %a $d 2>/dev/null)" = 750 ] && echo VAR-0750
if [ -d /run/systemd/system ]; then systemctl restart unbound; else rc-service unbound restart; fi
i=0; while [ $i -lt 30 ] && ! pgrep -x unbound >/dev/null; do sleep 1; i=$((i+1)); done
echo "UNBOUND-PID $(pgrep -x unbound | head -1)"
"""

# DNS and DNSSEC of the router's own resolver (unbound), asked like a client: a raw UDP query with the DO bit to every local address, AD flag in the answer.
# UNBOUND_GATE_PORT (test only) moves the port. Run inside the guest with python3 (stdlib only).
DNS_GATE = r"""
import os, random, re, socket, struct, subprocess, sys, time
PORT = int(os.environ.get("UNBOUND_GATE_PORT", "53"))
def sh(c):
    return subprocess.run(c, shell=True, capture_output=True, text=True).stdout
def query(server, name, want_ad):
    qid = random.randrange(65536)
    q = struct.pack(">HHHHHH", qid, 0x0100, 1, 0, 0, 1) + b"".join(bytes([len(x)]) + x.encode() for x in name.split(".")) + b"\x00" + struct.pack(">HH", 1, 1)
    q += b"\x00" + struct.pack(">HHIH", 41, 4096, 0x8000, 0)
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.settimeout(8)
    try:
        s.sendto(q, (server, PORT)); r = s.recv(4096)
    except OSError:
        return None
    finally:
        s.close()
    if len(r) < 12 or struct.unpack(">H", r[:2])[0] != qid:
        return None
    fl = struct.unpack(">H", r[2:4])[0]
    return {"rcode": fl & 15, "ad": bool(fl & 0x20), "an": struct.unpack(">H", r[6:8])[0]}
fr = os.environ.get("UNBOUND_GATE_RUNNING")
running = (fr == "1") if fr is not None else subprocess.run("pgrep -x unbound >/dev/null", shell=True).returncode == 0
if not running:
    print("UNBOUND-NOT-RUNNING"); sys.exit(0)
conf = sh("unbound-checkconf -o auto-trust-anchor-file 2>/dev/null").strip() if not os.environ.get("UNBOUND_GATE_CONF") else os.environ["UNBOUND_GATE_CONF"]
anchor = conf.split()[-1].strip('"') if conf else ""
print("ANCHOR", anchor or "-", sh("stat -c '%U:%G:%a %s bytes' " + anchor + " 2>&1").strip() if anchor else "", "| VARDIR", sh("stat -c '%U:%G:%a' /etc/unbound/var 2>&1").strip(), "| LIBDIR", sh("stat -c '%U:%G:%a' /var/lib/unbound 2>&1").strip())
servers = ["127.0.0.1"] + [x for x in re.findall(r"inet (\d+\.\d+\.\d+\.\d+)", sh("ip -4 -o addr show scope global")) if x]
if os.environ.get("UNBOUND_GATE_SERVERS"):
    servers = os.environ["UNBOUND_GATE_SERVERS"].split()
names = ["cloudflare.com", "iana.org", "ietf.org"]
end = time.time() + int(os.environ.get("UNBOUND_GATE_SECONDS", "120")); answered = None; ad = None
while time.time() < end and not (answered and (ad or not anchor)):
    for srv in servers:
        for n in names:
            r = query(srv, n, True)
            if r and r["rcode"] == 0 and r["an"] > 0:
                answered = answered or (srv, n, r)
                if r["ad"]:
                    ad = (srv, n, r)
                    break
        if ad:
            break
    if not (answered and (ad or not anchor)):
        time.sleep(5)
if answered:
    print("DNS-ANSWER-OK %s %s rcode=%d answers=%d" % (answered[0], answered[1], answered[2]["rcode"], answered[2]["an"]))
else:
    print("DNS-NO-ANSWER from", " ".join(servers))
if not anchor:
    print("DNSSEC-OFF")
elif ad:
    print("DNSSEC-AD-OK %s %s" % (ad[0], ad[1]))
else:
    print("DNSSEC-NO-AD")
"""


# ---- shared storage gates (Portage database complete, kernel modules buildable): used by every project's server runs and by zfs-enc-test.py
# horcrux-autoupdate (cron :17 hourly on the installed Horcrux systems) must not start under a running test: hold it, then wait for an emerge that is already running
# nightly 12888 t1 server-openrc-aarch64: an update started before the hold was an `emerge -uDN @world` that SOURCE-built podman under TCG: still running after 45 min, then the
# 3 h hard deadline killed the other test of the shard. The hold is taken as early as the first ssh login (HOLD_UPDATER); a run that started before it and is still compiling after
# 10 min is stopped (never while a -MERGING- dir exists: a merge in progress is always allowed to finish), because the test is about the image, not about the updater's build.
HOLD_UPDATER = "mkdir -p /run; : > /run/horcrux-autoupdate.hold"

# Known faults of a PUBLISHED image (2026-12-31, PM decision): what a machine installed from an image still has on its very first boot, BEFORE any update, and the
# package revision whose normal update repairs it. The check lists them and says which revision repairs each; it fails again as soon as the image itself already
# carries that revision (or a newer one) and still has the fault: then the image build, not the update, is broken. Every other check (health-first-boot) runs AFTER the
# on-box updater, like on a user's machine. Add a fault with its own shell test (prints FAULT when it is present) and the revision that repairs it; drop it when
# no published image is older than the repair any more.
KNOWN_IMAGE_FAULTS = [
    ("libvirt-directories-775",
     "for d in /etc/libvirt/lxc /etc/libvirt/storage; do [ -d \"$d\" ] && [ \"$(stat -c %a \"$d\")\" != 755 ] && echo \"FAULT $d is $(stat -c %a \"$d\")\"; done; true",
     "sys-apps/horcrux-core", "1-r25",
     "libvirtd makes /etc/libvirt/lxc and /etc/libvirt/storage group-writable on its first start; horcrux-core >= 1-r25 owns them 0755 and repairs them in pkg_postinst"),
    # Patronus images built before 2026-12-30 11:51 PST (1798660297: the normalize-fs-perms gate of the image build): net-dns/unbound installs /etc/unbound/var as
    # root:unbound 0770 (its upstream ebuild, for the anchor file of auto-trust-anchor-file; Patronus keeps its anchor in /var/lib/unbound, so the directory is unused).
    # Every image built after the gate has 0750 (the gate takes group/other write away); the product package tightens it again on an update (pkg_postinst).
    # Only this path is left out of the health check, and only for an image older than the gate.
    ("unbound-var-770",
     "[ -d /etc/unbound/var ] && [ \"$(stat -c %a /etc/unbound/var)\" != 750 ] && echo \"FAULT /etc/unbound/var is $(stat -c %U:%G:%a /etc/unbound/var)\"; true",
     "net-firewall/patronus", "@1798660297",
     "net-dns/unbound makes /etc/unbound/var root:unbound 0770; the image gate (normalize-fs-perms) and the net-firewall/patronus package make it 0750", "/etc/unbound/var"),
]


def _rev(v):
    """'1-r25' -> (1, 25); '1' -> (1, 0); '0.1.0_p2026' -> (0, 1, 0, ...) good enough for the revisions of our own overlay packages"""
    m = re.match(r"^([0-9][0-9.]*)(?:-r([0-9]+))?", v or "")
    if not m:
        return ((), 0)
    return (tuple(int(x) for x in m.group(1).split(".") if x), int(m.group(2) or 0))


def image_fault_verdict(installed, fixed_in, present):
    """(ok, text) for one known fault of a published image. installed = version of the package on the image ('' = unknown), fixed_in = revision that repairs it.
    fixed_in '@<epoch>': the repair is in every image whose package was built at or after that time; installed is then the package's BUILD_TIME."""
    if not present:
        return True, "not present"
    if fixed_in.startswith("@"):
        if installed.isdigit() and int(installed) < int(fixed_in[1:]):
            return True, f"known fault of this image (built {installed}), repaired in every image built after {fixed_in[1:]}"
        return False, f"the image was built {installed or 'at an unknown time'}, not before the repair ({fixed_in[1:]}), and still has the fault: the IMAGE BUILD is broken"
    if installed and _rev(installed) < _rev(fixed_in):
        return True, f"known fault of this image (has {installed}), repaired by >= {fixed_in} (the update below)"
    return False, f"the image has {installed or 'an unknown version'}, which is not older than the repairing {fixed_in}, and still has the fault: the IMAGE BUILD is broken"
# Horcrux images carry sys-apps/horcrux-gpu (Portage's VIDEO_CARDS from the GPUs the machine has: the installer or first boot wrote it on this very machine). Other
# projects built from this tree have no such tool: GPU-ABSENT is a pass for them. A Horcrux install without the file, or a failing doctor line, is a failure.
GPU_CHECK = r"""
if [ -x /usr/sbin/horcrux-gpu ]; then
  /usr/sbin/horcrux-gpu check; echo "GPU-CHECK-RC $?"
  grep -q '^VIDEO_CARDS="-\* ' /etc/portage/profile/make.defaults 2>/dev/null && echo GPU-MAKEDEFAULTS-OK
  test -s /var/lib/horcrux/gpu/state.json && echo GPU-STATE-OK
  echo "GPU-EFFECTIVE $(portageq envvar VIDEO_CARDS 2>&1)"
else
  echo GPU-ABSENT
fi
"""


def gpu_check_ok(out):
    """True for a project without the tool, or when the tool's own check passes and the files exist"""
    return "GPU-ABSENT" in out or ("GPU-CHECK-RC 0" in out and "GPU-MAKEDEFAULTS-OK" in out and "GPU-STATE-OK" in out)


QUIESCE_UPDATER = r"""
mkdir -p /run; : > /run/horcrux-autoupdate.hold
busy() { pgrep -f '/[e]merge( |$)' >/dev/null 2>&1 || pgrep -f '[h]orcrux-autoupdate (cron|run)' >/dev/null 2>&1; }
i=0; stopped=""
while busy; do
  i=$((i+1))
  if [ $i -gt 120 ] && [ -z "$stopped" ] && ! ls -d /var/db/pkg/*/-MERGING-* >/dev/null 2>&1; then
    pkill -TERM -f '[h]orcrux-autoupdate (cron|run)'; pkill -TERM -f '/[e]merge( |$)'; sleep 20
    pkill -KILL -f '/[e]merge( |$)' >/dev/null 2>&1; stopped=" (a still-compiling update was stopped after 10 min)"
  fi
  [ $i -gt 540 ] && { echo "QUIESCE-TIMEOUT emerge still running after 45 min"; exit 0; }
  sleep 5
done
echo "QUIESCED after $((i*5)) s$stopped"
"""

CONTENTS_CHECK = r"""
import glob, os, collections, re
# the ONLY files that may be missing: runtime state dirs Portage records with .keep markers. Intentional strips are removed from the CONTENTS records at build
# time by common/vdb-prune.py (reviewed list); anything else missing here is a bug in the image (tar --exclude, a strip eating a toolchain file, ...).
ALLOW_PREFIX = ("/var/log/", "/var/spool/", "/var/cache/", "/var/tmp/", "/run/", "/tmp/")
miss = collections.OrderedDict(); n = 0; pk = 0
# an interrupted merge leaves /var/db/pkg/<cat>/-MERGING-<pf>: it is not an installed package (and is a failure of its own, reported below)
left = sorted(glob.glob("/var/db/pkg/*/-MERGING-*"))
for cf in sorted(glob.glob("/var/db/pkg/*/[!-]*/CONTENTS")):
    pkg = "/".join(cf.split("/")[-3:-1]); pk += 1
    for line in open(cf, errors="replace"):
        if line.startswith("obj "):
            path = " ".join(line.rstrip("\n").split(" ")[1:-2])
        elif line.startswith("sym "):
            path = line[4:line.index(" -> ")]
        else:
            continue
        if os.path.lexists(path) or path.startswith(ALLOW_PREFIX):
            continue
        # the .keep_* placeholder of an empty runtime state dir (x11-misc/lightdm: /var/lib/lightdm-data) is not content
        if re.match(r"^/var/lib/[^/]+/\.keep(_[^/]*)?$", path):
            continue
        # dist-kernel records the initramfs / unified kernel image it assembles beside the kernel and moves them to /boot
        if re.match(r"^/usr/src/linux-[^/]+/arch/[^/]+/boot/(initrd|uki\.efi)", path):
            continue
        # dev-libs/glib owns placeholder cache files that its own pkg_postinst (glib-compile-schemas, gio-querymodules) REMOVES again when the system has no schemas /
        # GIO modules, which is every server: a glib merged by the guest's first-boot update (daily 15155 bios-cdrom-auto-ext4-dhcp-openconsole, glib-2.88.4-r1) reports exactly these two
        # paths missing. That is Portage/glib behaviour, not an image defect; every other file of glib (and any other package) is still checked.
        if pkg.startswith("dev-libs/glib-") and path in ("/usr/lib64/gio/modules/giomodule.cache", "/usr/lib/gio/modules/giomodule.cache", "/usr/share/glib-2.0/schemas/gschemas.compiled"):
            continue
        miss.setdefault(pkg, []).append(path); n += 1
print("CONTENTS-PACKAGES", pk)
print("MERGING-LEFT", len(left), " ".join(left[:3]))
print("CONTENTS-MISSING", n, "files in", len(miss), "packages")
for p, m in sorted(miss.items(), key=lambda x: -len(x[1]))[:8]:
    print("  ", len(m), p, " ".join(m[:4]))
"""

KMOD_CHECK = r"""
set -e; kv=$(uname -r); d=$(mktemp -d); cd $d
test -e /lib/modules/$kv/build/Makefile || { echo "NO-KERNEL-BUILD-TREE for $kv ($(readlink /lib/modules/$kv/build))"; exit 1; }
printf '#include <linux/module.h>\n#include <linux/init.h>\nstatic int __init hx_init(void){return 0;}\nstatic void __exit hx_exit(void){}\nmodule_init(hx_init);\nmodule_exit(hx_exit);\nMODULE_LICENSE("GPL");\n' > hx.c
printf 'obj-m := hx.o\n' > Kbuild
make -C /lib/modules/$kv/build M=$d modules > build.log 2>&1 || { tail -15 build.log; echo KMOD-BUILD-FAILED; exit 1; }
modinfo -F vermagic $d/hx.ko | grep -q "^$kv " && echo KMOD-OK $kv
cd /; rm -rf $d
"""

# OpenZFS >= 2.4 (Proxmox VE 9 importer story): userland and the LOADED module are one release, never a 2.3 module under 2.4 tools
ZFS_VERSION_CHECK = r"""
u=$(zfs version 2>/dev/null | sed -n 's/^zfs-\([0-9][0-9.]*\).*/\1/p' | head -1); k=$(sed 's/-.*//' /sys/module/zfs/version 2>/dev/null)
echo "userland=$u module=$k pkgs=$(qlist -Iv sys-fs/zfs sys-fs/zfs-kmod | tr '\n' ' ')"
case "$u" in 2.[4-9]*|2.[1-9][0-9]*|[3-9].*) [ -n "$k" ] && [ "$u" = "$k" ] && echo ZFSVER-OK;; *) echo "ZFSVER-OLD";; esac
"""

# a pool with feature@block_cloning_endian ACTIVE (read-only compatible: OpenZFS 2.3 imports it read-only only) must import READ-WRITE:
# (1) the foreign fixture pool (made by another OpenZFS 2.4 build, fixtures/make-block-cloning-endian-pool.sh), (2) a pool made here and
# activated with `cp --reflink`. Both are file vdevs under /var/tmp, never imported at boot (cachefile=none), destroyed afterwards.
BLOCK_CLONING_ENDIAN_CHECK = r"""
set -u; fail=0
# the file vdevs live on a private tmpfs (never a file vdev on the root pool itself)
d=${HX_BCE_DIR:-/run/hx-bce-vdev}; mkdir -p $d; [ -n "${HX_BCE_DIR:-}" ] || mountpoint -q $d || mount -t tmpfs -o size=512M,mode=0700 hx-bce $d
mv /var/tmp/hx-foreign-bce.img.xz $d/ 2>/dev/null
feat() { zpool get -H -o property,value feature@block_cloning,feature@block_cloning_endian,feature@dynamic_gang_header,feature@physical_rewrite "$1" | tr '\t\n' '= '; }
rwcheck() { # $1 pool $2 mountpoint
  ro=$(zpool get -H -o value readonly "$1"); bce=$(zpool get -H -o value feature@block_cloning_endian "$1")
  echo "$1: readonly=$ro bce=$bce $(feat "$1")"
  [ "$ro" = off ] && [ "$bce" = active ] && echo rw-probe > "$2/rw-probe" && sync && zpool sync "$1" || return 1
}
rm -f $d/hx-foreign-bce.img; xz -dc $d/hx-foreign-bce.img.xz > $d/hx-foreign-bce.img && rm -f $d/hx-foreign-bce.img.xz
if zpool import -o cachefile=none -R /run/hx-bce -d $d/hx-foreign-bce.img hxbcefix; then
  rwcheck hxbcefix /run/hx-bce/hxbcefix && (cd /run/hx-bce/hxbcefix && [ "$(sha256sum < a | cut -d' ' -f1)" = "$(cut -d' ' -f1 SHA256)" ] && cmp a b) && echo FOREIGN-RW-OK || fail=1
  zpool export hxbcefix || fail=1
else echo FOREIGN-IMPORT-FAILED; fail=1; fi
rm -f $d/hx-foreign-bce.img
p=hxbcelocal; f=$d/hx-local-bce.img; rm -f $f; truncate -s 256M $f
zpool create -f -o cachefile=none -O mountpoint=/run/hx-bce-local $p $f || fail=1
head -c 1048576 /dev/urandom > /run/hx-bce-local/a; sync; cp --reflink=always /run/hx-bce-local/a /run/hx-bce-local/b; sync; zpool sync $p
zpool export $p && zpool import -o cachefile=none -d $f $p && rwcheck $p /run/hx-bce-local && cmp /run/hx-bce-local/a /run/hx-bce-local/b && echo LOCAL-RW-OK || fail=1
zpool destroy $p 2>/dev/null; rm -f $f
zpool list -H -o name | tr '\n' ' '; [ -n "${HX_BCE_DIR:-}" ] || { umount $d && rmdir $d; }
[ $fail = 0 ] && echo BCE-RW-OK
"""

def main():
    global ARCH, SLOW, RUNNER, SECURE_BOOT, SB_ISO
    arm_stall_guard()
    ap = argparse.ArgumentParser()
    ap.add_argument("--iso", required=True)
    ap.add_argument("--project", required=True, choices=PROJECTS)
    ap.add_argument("--arch", choices=list(ARCHS), default=HOST_ARCH, help="guest architecture (default: this host's)")
    ap.add_argument("--slow", type=float, default=0, help="timeout multiplier for emulation (default: env QEMU_SLOW, else 1 with KVM / 3 native TCG / 10 cross TCG)")
    ap.add_argument("--mode", choices=["uefi", "bios"], default="uefi")
    ap.add_argument("--media", choices=["usb", "cdrom"], default="usb")
    ap.add_argument("--flow", choices=["auto", "tui", "tui-vga", "fallback", "gui"], default="auto")
    ap.add_argument("--fs", choices=["default", "zfs", "xfs-luks", "xfs", "ext4"], default="default",
                    help="default = do NOT choose: the installer proposes (ZFS with >= 8 GB RAM on Horcrux, XFS+LUKS below 8 GB, XFS on the Patronus image) and the test asserts that proposal")
    ap.add_argument("--install-only", action="store_true", help="stop after the install and check the written disk (GPT, LUKS header) without booting it (xfs-luks needs a typed passphrase at every boot)")
    ap.add_argument("--zfs-raid", choices=["single", "mirror"], default=None)
    ap.add_argument("--ssh-password-opt-in", action="store_true")
    ap.add_argument("--static-ip", default="", help="horcrux management address (empty = DHCP)")
    ap.add_argument("--answer-file", default="", help="auto flow: use this answer file verbatim (__HX_TEST_PUBKEY__ is replaced by the run's ssh key) instead of the built-in one")
    ap.add_argument("--lan-ip", default="10.77.0.1", help="patronus LAN address")
    ap.add_argument("--console-open", action="store_true", help="installer option: open console menu (no login on the console)")
    ap.add_argument("--kernel-line", choices=["default", "newest"], default="default",
                    help="horcrux auto flow: answer-file [system] kernel_line (the installed system's Portage pins + manager setting are checked)")
    ap.add_argument("--hold-file", default="", help="gui flow: before powering the installed system off, wait until this file exists (screenshot of the web UI from outside)")
    ap.add_argument("--out", required=True)
    ap.add_argument("--keep-disks", action="store_true", help="keep target*.qcow2/answers.img/OVMF_VARS.fd in --out (default: delete them when the run ends, pass or fail; they are 20-40 GB of regenerable state)")
    ap.add_argument("--mem", type=int, default=4096)
    ap.add_argument("--tpm", choices=["none", "swtpm"], default="none", help="attach a software TPM 2.0 (swtpm) that keeps its state across the install and every boot; Patronus then must install ENCRYPTED with TPM unlock")
    ap.add_argument("--tpm-sb-required", action="store_true", help="with --tpm swtpm (Patronus): the answer file does NOT accept TPM-only binding; the guest has no Secure Boot, so the installer must refuse to seal and install NOT encrypted")
    ap.add_argument("--tpm-negative", action="store_true", help="with --tpm swtpm: afterwards boot the disk with a DIFFERENT (blank) TPM and assert the key is NOT released (no unattended boot)")
    ap.add_argument("--cpu", default=os.environ.get("QEMU_TEST_CPU", "qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+cx16"),
                    help="QEMU CPU model. Default = x86-64-v2 (no AVX/BMI): catches binaries built for a host-tuned CPU. Never `host`.")
    ap.add_argument("--restarts", type=int, default=0, help="after the install checks: boot the installed disk again and restart it N times from inside the guest, asserting service health after each boot")
    ap.add_argument("--headless-gates", action="store_true", help="headless-first gates (headless_gates.py): every boot starts with an RTC months off, the installed system boots with the NIC links down until the login prompt, no GUI stack, no empty password/autologin, chrony steps the clock after the late network")
    ap.add_argument("--net-faults", default="", help="comma list of swap,no-lan-address,rename (Patronus) / no-lan-address,rename (Horcrux): after the install boot the installed disk "
                    "with that network fault and assert a working LAN (web UI reachable through the LAN/management forward) or a console message naming the fix")
    ap.add_argument("--disk-gb", type=int, default=24)
    ap.add_argument("--secure-boot", choices=["off", "mok", "nokey"], default="off",
                    help="UEFI Secure Boot: mok = ON with the ISO's certificate enrolled in MokList (installer + installed system must boot), "
                         "nokey = ON with nothing enrolled (use secureboot-test.py for that case); needs the .ms OVMF/AAVMF build + virt-fw-vars")
    ap.add_argument("--packages", choices=["offline", "online"], default="offline",
                    help="offline (default): the guest's user network is restricted (no way out; the host forwards still work), so the installer's package update says 'no network' and every present flow proves the offline install; "
                         "online: the guest can reach the binhost and packages_checks() proves the installed system has today's packages")
    ap.add_argument("--require-installer-update", action="store_true",
                    help="online only: the INSTALLER itself must have updated the packages (package-update.json status updated|current). Without it an image whose installer predates the update stage is brought current by a binary-only emerge in the guest (what the first online boot does)")
    ap.add_argument("--init", choices=init_cmds.INITS, default="openrc", help="init system of the image under test (its INIT, common/image-name.sh): selects the service checks run in the guest")
    args = ap.parse_args()
    ARCH = args.arch
    args.fs_default = args.fs == "default"
    if args.fs_default:       # the installer's own default: ZFS >= 8 GB RAM, below that XFS+LUKS (Horcrux) / plain XFS (Patronus: it must boot unattended)
        args.fs = ("zfs" if args.mem >= 8192 else "xfs") if args.project == "patronus" else ("zfs" if args.mem >= 8192 else "xfs-luks")
    VM.LUKS_UNLOCK = PW_DISK if (args.fs == "xfs-luks" and args.project == "horcrux") else None   # the installed disk asks for it at every boot
    args.zfs_raid = args.zfs_raid or ("single" if args.fs_default else "mirror")
    if args.mode == "bios" and not ARCHS[ARCH]["bios"]:
        ap.error(f"{ARCH} has no legacy BIOS: use --mode uefi")
    if args.secure_boot != "off":
        if args.mode != "uefi":
            ap.error("--secure-boot needs --mode uefi")
        SECURE_BOOT, SB_ISO = args.secure_boot, args.iso
    kvm = os.path.exists("/dev/kvm") and ARCH == HOST_ARCH
    SLOW = args.slow or float(os.environ.get("QEMU_SLOW", 0) or 0) or (1.0 if kvm else 3.0 if ARCH == HOST_ARCH else 10.0)
    print(f"arch={ARCH} host={HOST_ARCH} accel={'kvm' if kvm else 'tcg'} timeout-factor={SLOW}", flush=True)
    try:
        RUNNER = Runner(args)
        RUNNER.run()
    finally:
        for r in [x for x in (globals().get("RUNNER"),) if x]:
            for pr in (r.tpm_proc, r.tpm_proc2):
                if pr and pr.poll() is None:
                    pr.terminate()
            shutil.rmtree(os.path.join(args.out, "tpm"), ignore_errors=True)
            shutil.rmtree(os.path.join(args.out, "tpm2"), ignore_errors=True)
        if not args.keep_disks:
            for n in ("target.qcow2", "target2.qcow2", "answers.img", "OVMF_VARS.fd"):
                try:
                    os.unlink(os.path.join(args.out, n))
                except OSError:
                    pass


if __name__ == "__main__":
    main()

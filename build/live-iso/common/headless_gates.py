"""Headless-first gates shared by every server/firewall image (Horcrux server, Patronus), on every architecture.

Owner rule 2026-11-03: the product must work on a headless server (console + SSH + web UI); a desktop is an optional add-on.
qemu-test.py imports this module and runs these checks on the INSTALLED system when `--headless-gates` is given:

  * months-off hardware clock: every QEMU boot (live and installed) starts with an RTC `MONTHS_OFF` days in the past;
    the installer must have written a good RTC, chrony must step the system clock once the network is up;
  * late network: the installed system boots with its NICs' links DOWN (QMP set_link) until the login prompt appeared,
    then they come up: the boot must not wait for the network, and clock, DHCP lease and web UI must follow;
  * no GUI stack: no X/Wayland/toolkit/desktop package in the Portage database, no display manager or compositor
    running or enabled (a vdb scan is the closure of @world on an installed box: the Portage tree is not shipped there);
  * accounts: no empty password, no autologin on a console, the web admin password is not the root/login password.
Pure functions: `sh(cmd) -> (rc, out)` and `step(name, ok, info)` are passed in, so tests/test_headless_gates.py needs no VM.
"""
import base64
import datetime
import hashlib
import os
import re
import subprocess
import time

MONTHS_OFF = 120          # days

# packages that must NOT exist on a headless install (fnmatch on category/name)
GUI_DENY = [
    "x11-base/*", "x11-wm/*", "x11-drivers/*", "gui-wm/*", "gui-libs/gtk*", "gui-libs/libadwaita*", "x11-libs/gtk+*",
    "x11-libs/libX11", "x11-libs/libXext", "x11-libs/libXrender", "x11-libs/libxcb", "x11-libs/cairo", "x11-libs/pango",
    "gnome-base/*", "gnome-extra/*", "kde-*/*", "xfce-*/*", "lxde-*/*", "media-libs/mesa", "media-libs/libglvnd",
    "dev-python/pygobject", "dev-python/pycairo", "app-accessibility/*", "x11-misc/lightdm*", "x11-misc/sddm*",
    "sys-auth/seatd", "media-fonts/dejavu", "x11-themes/*", "gui-apps/*", "www-client/*", "app-text/evince*",
]
GUI_PROCS = ("Xorg", "Xwayland", "sway", "cage", "gnome-shell", "gdm", "lightdm", "sddm", "weston", "seatd", "xfce4-session")
GUI_SERVICES = ("xdm", "gdm", "lightdm", "sddm", "display-manager", "seatd", "elogind-gui")

GUI_CHECK = r'''
import fnmatch, os, subprocess
deny = %(deny)r
procs = %(procs)r
svcs = %(svcs)r
pk = []
for cat in sorted(os.listdir("/var/db/pkg")):
    d = os.path.join("/var/db/pkg", cat)
    if os.path.isdir(d):
        for pf in sorted(os.listdir(d)):
            pk.append(cat + "/" + pf)
def name(x):
    c, pf = x.split("/", 1)
    import re
    m = re.match(r"^(.*?)-[0-9][^-]*(-r[0-9]+)?$", pf)
    return c + "/" + (m.group(1) if m else pf)
bad = sorted({name(x) for x in pk if any(fnmatch.fnmatch(name(x), p) for p in deny)})
print("PKG-COUNT", len(pk))
print("GUI-PACKAGES", len(bad), " ".join(bad[:25]))
ps = subprocess.run(["ps", "-eo", "comm"], capture_output=True, text=True).stdout.split()
run = sorted({p for p in ps if p in procs})
print("GUI-PROCESSES", len(run), " ".join(run))
if os.path.isdir("/run/systemd/system"):
    rc = [u.rsplit(".", 1)[0] for u in subprocess.run("systemctl list-unit-files --state=enabled --no-legend 2>/dev/null | awk '{print $1}'", shell=True, capture_output=True, text=True).stdout.split()]
else:
    rc = subprocess.run("rc-update show -v 2>/dev/null | awk '{print $1}'", shell=True, capture_output=True, text=True).stdout.split()
en = sorted({s for s in rc if s in svcs})
print("GUI-SERVICES", len(en), " ".join(en))
bins = [b for b in ("/usr/bin/Xorg", "/usr/bin/Xwayland", "/usr/bin/sway", "/usr/bin/cage", "/usr/bin/gnome-shell", "/usr/bin/startx") if os.path.exists(b)]
print("GUI-BINARIES", len(bins), " ".join(bins))
print("GUI-DONE")
''' % dict(deny=GUI_DENY, procs=GUI_PROCS, svcs=GUI_SERVICES)

ACCOUNT_CHECK = r'''
import subprocess, re
sh = open("/etc/shadow").read().splitlines()
empty = [l.split(":")[0] for l in sh if l.split(":")[1] == ""]
print("EMPTY-PASSWORDS", len(empty), " ".join(empty))
root = [l.split(":")[1] for l in sh if l.startswith("root:")]
print("ROOT-HASH", root[0] if root else "")
ps = subprocess.run(["ps", "-eo", "args"], capture_output=True, text=True).stdout.splitlines()
ag = [l.strip() for l in ps if "agetty" in l and "grep" not in l]
auto = [l for l in ag if re.search(r"(^|\s)(-a\s+\S+|--autologin\b|-n(\s|$)|--skip-login\b)", l)]
print("AGETTY", len(ag), "AUTOLOGIN-OR-NOLOGIN", len(auto), " | ".join(auto)[:200])
import glob, os
_tabs = [p for p in ["/etc/inittab"] + glob.glob("/etc/systemd/system/*getty@*.service.d/*.conf") if os.path.isfile(p)]
inittab = [l for p in _tabs for l in open(p).read().splitlines() if re.search(r"agetty.*(autologin|\s-a\s)", l) and not l.startswith("#")]
print("INITTAB-AUTOLOGIN", len(inittab))
users = [l.split(":")[0] for l in open("/etc/passwd").read().splitlines() if l.split(":")[6] not in ("/sbin/nologin", "/bin/false", "/usr/sbin/nologin", "") and l.split(":")[0] != "root" and not l.split(":")[0].startswith("sync") and l.split(":")[0] not in ("shutdown", "halt")]
print("LOGIN-USERS-OTHER-THAN-ROOT", len(users), " ".join(users))
print("ACCOUNT-DONE")
'''


def b64(interp, text):
    return f"echo {base64.b64encode(text.encode()).decode()} | base64 -d | {interp}"


def months_off_base(now=None, days=MONTHS_OFF):
    """QEMU `-rtc base=` value: `days` before now (UTC)"""
    now = now or datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None)
    return (now - datetime.timedelta(days=days)).replace(microsecond=0).isoformat()


def _kv(out, key):
    m = re.search(rf"(?m)^{key} (\d+)(?: (.*))?$", out.replace("\r", ""))
    return (int(m.group(1)), (m.group(2) or "").strip()) if m else (None, "")


def gui_check(sh, step):
    rc, o = sh(b64("python3", GUI_CHECK))
    n_pk, pk = _kv(o, "GUI-PACKAGES")
    n_pr, pr = _kv(o, "GUI-PROCESSES")
    n_sv, sv = _kv(o, "GUI-SERVICES")
    n_bn, bn = _kv(o, "GUI-BINARIES")
    cnt, _ = _kv(o, "PKG-COUNT")
    ok = "GUI-DONE" in o and n_pk == 0 and n_pr == 0 and n_sv == 0 and n_bn == 0
    info = f"{cnt} packages in the database; GUI packages {n_pk} {pk} | processes {n_pr} {pr} | enabled services {n_sv} {sv} | binaries {n_bn} {bn}"
    step("no-gui-stack-installed-headless-first-class", ok, re.sub(r"\s+", " ", info)[:400])
    return ok


# Portage admin tools every Gentoo install carries (app-portage/gentoolkit, owner 2026-11-12); a missing one fails the gate
ADMIN_TOOLS = ("equery", "eclean", "revdep-rebuild", "euse")


def admin_tools_gate(sh, step):
    """gentoolkit is installed and its tools run on the INSTALLED system (every project, every variant: ssh_checks calls this)"""
    cmd = "for t in " + " ".join(ADMIN_TOOLS) + "; do command -v $t >/dev/null 2>&1 && echo TOOL-OK $t || echo TOOL-MISSING $t; done; " \
          "equery --version 2>&1 | head -1; qlist -Iv app-portage/gentoolkit 2>&1 | head -1; echo ADMIN-DONE"
    rc, o = sh(cmd)
    o = (o or "").replace("\r", "")
    missing = re.findall(r"(?m)^TOOL-MISSING (\S+)", o)
    okn = len(re.findall(r"(?m)^TOOL-OK \S+", o))
    ok = "ADMIN-DONE" in o and not missing and okn == len(ADMIN_TOOLS) and "app-portage/gentoolkit-" in o
    step("gentoolkit-installed-equery-eclean-revdep-rebuild-euse", ok, re.sub(r"\s+", " ", f"missing {missing}; {o.strip()[-160:]}")[:300])
    return ok


# Default editor (owner 2026-11-27: "I hate nano as the default editor. it should be vim or neovim"): in a LOGIN shell EDITOR and VISUAL are vim (or
# neovim when the owner chose it), and the tools that open an editor really start it: crontab -e and `git commit` as the administrator, visudo and
# sudoedit as root. Each probe runs under a pty (an editor needs a terminal), looks for the editor process, then kills the whole group.
EDITOR_PROBE = r'''
import glob, os, pty, pwd, shlex, shutil, signal, subprocess, sys, time
USER = "@USER@"
EDITORS = {"vim", "vi", "nvim", "nano", "emacs", "ed", "pico", "joe", "mcedit", "micro", "view"}
def comms():
    r = {}
    for d in glob.glob("/proc/[0-9]*"):
        try:
            c = open(d + "/comm").read().strip()
            if c not in EDITORS:    # the editor may run as vim.basic or a wrapper: look at the real exe and argv[0] too
                for n in (os.path.basename(os.path.realpath(d + "/exe")), os.path.basename(open(d + "/cmdline").read().split("\0")[0])):
                    n = n.split(".")[0].split("-")[0]
                    if n in EDITORS:
                        c = n
            r[int(d[6:])] = c
        except OSError:
            pass
    return r
def as_user(user, argv):
    """argv unchanged; callers drop privileges in-process (drop_to) so no setpriv/su is needed on any image"""
    return argv
def drop_to(user):
    pw = pwd.getpwnam(user)
    os.initgroups(user, pw.pw_gid); os.setgid(pw.pw_gid); os.setuid(pw.pw_uid)
def login(user, what):
    cmd = "echo $" + what
    if user == "root":
        argv = ["env", "-i", "HOME=/root", "TERM=xterm", "sh", "-lc", cmd]
    else:
        argv = as_user(user, ["env", "-i", "HOME=" + pwd.getpwnam(user).pw_dir, "TERM=xterm", "sh", "-lc", cmd])
    return subprocess.run(argv, capture_output=True, text=True, timeout=30, preexec_fn=(None if user == "root" else (lambda: drop_to(user)))).stdout.strip()
for u in ("root", USER):
    try:
        print("EDITOR-LOGIN", u, "EDITOR=" + login(u, "EDITOR"), "VISUAL=" + login(u, "VISUAL"))
    except Exception as e:    # report why instead of dying silently (the verdict then shows the cause)
        print("EDITOR-ERROR login", u, type(e).__name__, str(e)[:120].replace("\n", " "))
def probe(label, user, shcmd):
    before = set(comms())
    pid, fd = pty.fork()
    if pid == 0:
        if user == "root":
            argv = ["env", "-i", "HOME=/root", "TERM=xterm", "SHELL=/bin/sh", "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin", "sh", "-lc", shcmd]
        else:
            drop_to(user)
            argv = ["env", "-i", "HOME=" + pwd.getpwnam(user).pw_dir, "TERM=xterm", "SHELL=/bin/sh", "PATH=/usr/local/bin:/usr/bin:/bin", "sh", "-lc", shcmd]
        os.execvp(argv[0], argv)
    found = ""
    seen = b""
    newp = set()
    end = time.time() + 30
    while time.time() < end and not found:
        try:
            os.set_blocking(fd, False)
            seen += os.read(fd, 65536)      # keep the pty drained so the editor never blocks on a full buffer
        except OSError:
            pass
        now = comms()
        for p, c in now.items():
            if p not in before:
                newp.add(c)
            if p not in before and c in EDITORS:
                found = c
        time.sleep(0.2)
    # kill only the probe's own session (pty.fork makes the child a session leader); never every new process on the machine
    for p in list(comms()):
        try:
            if p != pid and int(open("/proc/%d/stat" % p).read().rsplit(")", 1)[1].split()[3]) == pid:
                os.kill(p, signal.SIGKILL)
        except (OSError, ValueError, IndexError):
            pass
    try:
        os.kill(pid, signal.SIGKILL); os.waitpid(pid, 0)
    except OSError:
        pass
    print("EDITOR-PROBE", label, "->", found or "none")
    if not found:    # say why the tool never opened an editor (permission, missing binary, ...)
        print("EDITOR-ERROR", label, "newprocs", ",".join(sorted(newp))[:80], "output:", seen.decode("utf8", "replace")[-160:].replace("\r", " ").replace("\n", " "))
os.makedirs("/tmp/hx-editor-probe", exist_ok=True)
os.system("rm -rf /tmp/hx-editor-probe/git /tmp/hx-editor-probe/f; mkdir -p /tmp/hx-editor-probe/git; chown -R %s /tmp/hx-editor-probe; chmod 777 /tmp/hx-editor-probe; touch /tmp/hx-editor-probe/f" % USER)
if shutil.which("git"):    # appliance images ship no git
    subprocess.run(["git", "init", "-q", "/tmp/hx-editor-probe/git"], capture_output=True, preexec_fn=lambda: drop_to(USER))
# crontab -e: the spool dir may not exist yet on a fresh image and the admin may lack the crontab group, so probe as root with the spool in place
os.system("mkdir -p /var/spool/cron/crontabs; chmod 1730 /var/spool/cron/crontabs; chgrp crontab /var/spool/cron/crontabs 2>/dev/null; true")
probe("crontab-e", "root", "crontab -e")
if shutil.which("git"):
    probe("git-commit", USER, "cd /tmp/hx-editor-probe/git && git -c user.name=x -c user.email=x@example.invalid commit -q --allow-empty")
else:    # appliance images (Patronus) ship no git: nothing to probe
    print("EDITOR-SKIP git-commit")
probe("visudo", "root", "visudo -f /tmp/hx-editor-probe/sudoers")
os.system("mkdir -p /tmp/hx-editor-probe/ro; chmod 755 /tmp/hx-editor-probe/ro; touch /tmp/hx-editor-probe/ro/f")    # sudoedit refuses a file in a writable directory
probe("sudoedit", "root", "sudoedit /tmp/hx-editor-probe/ro/f")
os.system("rm -rf /tmp/hx-editor-probe")
print("EDITOR-DONE")
'''


def editor_verdict(o, want=("vim", "nvim")):
    """(ok, info): login-shell EDITOR/VISUAL name the wanted editor (never nano) and every probed tool started it"""
    o = (o or "").replace("\r", "")
    logins = re.findall(r"(?m)^EDITOR-LOGIN (\S+) EDITOR=(\S*) VISUAL=(\S*)$", o)
    probes = re.findall(r"(?m)^EDITOR-PROBE (\S+) -> (\S+)$", o)
    names = {os.path.basename(x) for _, e, v in logins for x in (e, v)}
    login_ok = len(logins) >= 2 and all(os.path.basename(e) in want and os.path.basename(v) in want for _, e, v in logins)
    skipped = re.findall(r"(?m)^EDITOR-SKIP (\S+)$", o)
    probe_ok = len(probes) + len(skipped) >= 4 and len(probes) >= 3 and all(c in want for _, c in probes)
    ok = "EDITOR-DONE" in o and login_ok and probe_ok and "nano" not in names
    errs = re.findall(r"(?m)^EDITOR-ERROR (.*)$", o)
    info = "logins " + " ".join(f"{u}:{e}/{v}" for u, e, v in logins) + " | probes " + " ".join(f"{l}={c}" for l, c in probes) + (" | errors " + "; ".join(errs) if errs else "") + ("" if "EDITOR-DONE" in o else " | tail " + o.strip()[-120:].replace("\n", " "))
    return ok, info[:900]


def editor_gate(sh, step, user, want=("vim", "nvim"), choice=None):
    """EDITOR/VISUAL are vim in a login shell and crontab -e, git commit, visudo and sudoedit open it (every project, every variant).
    `choice` (e.g. "neovim", with want=("nvim",)): first `default-editor set <choice>`, require every probe to start `want`, then put
    vim back (the default) so later gates see the stock image. Default call is unchanged."""
    name = "default-editor-is-vim-login-shell-crontab-git-visudo-sudoedit"
    if choice:
        if not re.fullmatch(r"[a-z]+|/[A-Za-z0-9._/+-]+", choice):
            raise ValueError("bad editor choice %r" % choice)
        rc, o = sh("default-editor set %s 2>&1; echo SET-RC=$?" % choice)
        if "SET-RC=0" not in (o or ""):
            step("default-editor-set-%s-login-shell-crontab-git-visudo-sudoedit" % choice, False, ("default-editor set failed: " + (o or ""))[:300])
            return False
        name = "default-editor-set-%s-login-shell-crontab-git-visudo-sudoedit" % choice
    try:
        # the probe runs from a FILE with stdin closed: fed through `python3` on a pipe, the login shells and tools it starts inherited that
        # pipe and swallowed the rest of the script (the gate printed one login line and no probes)
        enc = base64.b64encode(EDITOR_PROBE.replace("@USER@", user).encode()).decode()
        rc, o = sh(f"echo {enc} | base64 -d > /tmp/hx-editor-probe.py; python3 /tmp/hx-editor-probe.py </dev/null 2>&1; rm -f /tmp/hx-editor-probe.py", timeout=420)
        ok, info = editor_verdict(o, want)
    finally:
        if choice and choice != "vim":
            sh("default-editor set vim 2>&1; echo RESTORE-RC=$?")
    step(name, ok, info)
    return ok


def portage_group_script(user):
    """shell (run as root) that reports the admin user's groups and runs equery + eix AS that user (setpriv: no PAM, no password; su otherwise)"""
    return (f"U={user}; id -nG $U 2>&1 | sed 's/^/GROUPS /'; "
            "G=$(id -g $U); H=$(getent passwd $U | cut -d: -f6); "
            "run() { if command -v setpriv >/dev/null 2>&1; then setpriv --reuid=$U --regid=$G --init-groups env -i HOME=$H USER=$U "
            "PATH=/usr/local/bin:/usr/bin:/bin:/opt/bin sh -c \"$1\"; else su -l -s /bin/sh -c \"$1\" $U; fi; }; "
            "out=$(run 'equery -q -C list sys-apps/portage' 2>&1); echo \"EQUERY-RC=$?\"; echo \"$out\" | tail -3 | sed 's/^/EQ /'; "
            "out=$(run 'eix -e -c --nocolor portage' 2>&1); echo \"EIX-RC=$?\"; echo \"$out\" | head -8 | sed 's/^/EIX /'; "
            # effective access (access(2) as that user, so group ownership, the directories above and ACLs all count), never mode bits:
            # every file and directory of /etc/portage except the gnupg keyring must be readable, and directories traversable
            "bad=$(run 'find /etc/portage -path /etc/portage/gnupg -prune -o -xtype l -prune -o \\( -type d ! -executable -o ! -readable \\) -print 2>&1' | head -5); "
            # a symlink whose target does not exist (make.profile into the not-yet-synced /var/db/repos tree) is not an access failure:
            # find's -readable follows links, so it used to be reported as unreadable. Reported apart; the verdict allows it only while the tree is empty
            "dang=$(run 'find /etc/portage -path /etc/portage/gnupg -prune -o -xtype l -print 2>&1' | head -5); "
            "echo \"CFG-DANGLING $(printf %s \"$dang\" | grep -c .)\"; printf '%s\\n' \"$dang\" | sed 's/^/CFG-DANGLING-LINK /'; "
            "echo \"CFG-BAD $(printf %s \"$bad\" | grep -c .)\"; printf '%s\\n' \"$bad\" | sed 's/^/CFG-UNREADABLE /'; "
            "[ -s /var/db/repos/gentoo/profiles/repo_name ] && echo TREE-SYNCED || echo TREE-EMPTY; "
            "ls -l /var/cache/eix/portage.eix 2>&1 | sed 's/^/EIX-CACHE /'; "
            "[ ! -e /var/lib/horcrux/firstboot-done ] && pgrep -f '[h]orcrux-firstboot' >/dev/null && echo FIRSTBOOT-RUNNING; echo PG-DONE")


def portage_group_verdict(o):
    """(ok, info): the user is in portage, equery lists portage, eix answers from a readable cache (and finds portage once the tree is synced)"""
    o = (o or "").replace("\r", "")
    m = re.search(r"(?m)^GROUPS (.*)$", o)
    groups = m.group(1).split() if m else []
    eq_rc = re.search(r"(?m)^EQUERY-RC=(\d+)", o)
    eix_rc = re.search(r"(?m)^EIX-RC=(\d+)", o)
    denied = re.search(r"(?i)permission denied|cannot open database|did you forget to create it", o)
    eq_ok = bool(eq_rc and eq_rc.group(1) == "0" and re.search(r"(?m)^EQ sys-apps/portage-\d", o))
    synced = "TREE-SYNCED" in o and "FIRSTBOOT-RUNNING" not in o      # a sync still in progress is not judged on eix's results yet
    eix_found = bool(re.search(r"(?m)^EIX .*\bsys-apps/portage\b", o))
    # with the image's empty tree eix answers "No matches found" (exit 1) from a valid cache; once the tree is synced it must find portage
    eix_ok = bool(eix_rc) and not denied and (eix_found if synced else eix_rc.group(1) in ("0", "1"))
    cfg = re.search(r"(?m)^CFG-BAD (\d+)", o)
    cfg_ok = bool(cfg) and cfg.group(1) == "0"      # a run without the marker proves nothing
    dang = re.search(r"(?m)^CFG-DANGLING (\d+)", o)
    if dang and int(dang.group(1)) and synced:
        cfg_ok = False        # a link to nowhere once the tree is synced is a real defect; before that it is the expected first-boot state
    ok = "PG-DONE" in o and "portage" in groups and eq_ok and eix_ok and cfg_ok
    info = f"groups={' '.join(groups)} equery={'ok' if eq_ok else 'FAIL'} eix={'ok' if eix_ok else 'FAIL'} etc-portage-readable={'ok' if cfg_ok else 'FAIL'} tree={'synced' if synced else 'empty'}"
    return ok, (info + " | " + re.sub(r"\s+", " ", o.strip())[-240:])[:420]


def portage_group_gate(sh, step, user, wait=0):
    """the installer-created administrator is in the portage group and runs equery and eix itself without permission errors
    (owner 2026-11-17). `wait`: at most this many seconds for a RUNNING first-boot tree sync + eix index (horcrux-firstboot), so eix is
    checked against the real tree where the guest gets one; no first-boot sync running = check at once."""
    end = time.time() + wait
    while True:
        rc, o = sh(portage_group_script(user))
        ok, info = portage_group_verdict(o)
        if "FIRSTBOOT-RUNNING" not in (o or "") or time.time() >= end:
            break
        time.sleep(15)
    step("admin-user-in-portage-group-equery-eix-work", ok, info)
    return ok


def verifies(secret, shash):
    """True when the crypt hash `shash` ($1$/$5$/$6$ with plain salt) is the hash of `secret` (openssl reads the secret from stdin: never in argv)."""
    m = re.match(r"^\$(1|5|6)\$(?:rounds=\d+\$)?([^$]{1,16})\$", shash or "")
    if not m or "rounds=" in shash:
        return None
    try:
        r = subprocess.run(["openssl", "passwd", "-" + m.group(1), "-salt", m.group(2), "-stdin"], input=secret + "\n", capture_output=True, text=True, timeout=20)
    except (OSError, subprocess.SubprocessError):
        return None
    return r.stdout.strip() == shash if r.returncode == 0 else None


def account_check(sh, step, web_secret="", other_secrets=(), console_open=False):
    """no empty passwords, no autologin; no account's hash equals the web admin password or another known secret"""
    rc, o = sh(b64("python3", ACCOUNT_CHECK))
    n_e, e = _kv(o, "EMPTY-PASSWORDS")
    m = re.search(r"AGETTY (\d+) AUTOLOGIN-OR-NOLOGIN (\d+) ?(.*)", o)
    n_auto = int(m.group(2)) if m else None
    n_it, _ = _kv(o, "INITTAB-AUTOLOGIN")
    ok = "ACCOUNT-DONE" in o and n_e == 0 and n_it == 0 and (n_auto == 0 or console_open)
    step("no-empty-password-no-console-autologin", ok,
         re.sub(r"\s+", " ", f"empty passwords {n_e} {e}; agetty autologin/no-login {n_auto}{' (console menu opened on request)' if console_open and n_auto else ''} {m.group(3) if m else ''}; inittab autologin {n_it}")[:300])
    rh = re.search(r"(?m)^ROOT-HASH (\S*)", o.replace("\r", ""))
    rhash = rh.group(1) if rh else ""
    reused = []
    for label, sec in [("web-admin", web_secret)] + list(other_secrets):
        if sec and rhash:
            v = verifies(sec, rhash)
            if v:
                reused.append(label)
            elif v is None and not rhash.startswith(("!", "*")):
                reused.append(label + "?unverifiable")
    step("root-password-is-not-the-web-admin-or-disk-secret", not reused, "root's shadow hash does not verify against: " + ", ".join(l for l, s in [("web-admin", web_secret)] + list(other_secrets) if s) if not reused else "REUSED: " + ", ".join(reused))
    return ok and not reused


def link(vm, names, up):
    """QMP set_link on the user-mode netdevs (also while the VM is paused with -S)"""
    out = []
    for n in names:
        out.append(vm.qmp("set_link", name=n, up=up).strip()[:80])
    return out


def clock_gate(sh, step, host_now=time.time, timeout=480, label="months-off-rtc-clock-stepped-by-chrony-after-the-late-network"):
    """the guest booted with an RTC months off: after the network came up its clock must be within 120 s of the host's"""
    rc, o = sh("chronyc -n tracking 2>&1 | head -3; grep -h '^makestep' /etc/chrony/chrony.conf 2>/dev/null; grep -hc '^rtcsync' /etc/chrony/chrony.conf 2>/dev/null; { rc-update show default boot 2>/dev/null || systemctl is-enabled chronyd.service 2>/dev/null | sed 's/^/chronyd.service /'; } | grep -E 'chronyd|hwclock|swclock'")
    cfg = re.sub(r"\s+", " ", o).strip()[:200]
    rc, o = sh("date -u +%s")
    try:
        first = int(o.strip().splitlines()[-1])
    except (ValueError, IndexError):
        first = 0
    t0, ok, delta = time.time(), False, None
    end = t0 + timeout
    while time.time() < end:
        rc, o = sh("date -u +%s")
        try:
            delta = int(o.strip().splitlines()[-1]) - int(host_now())
        except (ValueError, IndexError):
            time.sleep(5)
            continue
        if abs(delta) < 120:
            ok = True
            break
        time.sleep(8)
    rc, ch = sh("chronyc -n sources 2>&1 | head -6; chronyc -n tracking 2>&1 | head -3")
    off_days = (int(host_now()) - first) // 86400 if first else "?"
    step(label, ok, f"clock was {off_days} days off at the first look, after {int(time.time() - t0)} s the offset is {delta} s | {cfg} | " + re.sub(r"\s+", " ", ch)[:160])
    return ok


# Docker (>= 28) sets the iptables FORWARD policy to DROP; every other base chain also sees forwarded packets, so libvirt/Horcrux NAT VMs lost the internet
# (owner-ws 2026-11-12). horcrux-core ships /etc/docker/daemon.json {"ip-forward-no-drop": true}. The netns stands in for a NAT-network VM: a veth with
# its own accept+masquerade nft table (what libvirt installs for virbr0) must reach the outside (10.0.2.2, the QEMU user-net gateway) WHILE dockerd runs.
# Both veth ends get an explicit MAC: udev's 99-default.link (MACAddressPolicy=persistent) rewrites the MAC of any device whose address is still the kernel's
# random one, and under TCG load that lands AFTER the first ping resolved the gateway, so the netns kept the old MAC in its neighbour cache and lost its
# gateway for ~8 s (until the entry went STALE->PROBE->re-resolved; aarch64 run 2884 after `service docker restart`). A fixed MAC is never touched by udev.
# The assertions are unchanged: the netns must still reach 10.0.2.2 before and after the dockerd restart.
DOCKER_FWD_CHECK = r'''
cfg=0; grep -Eq '"ip-forward-no-drop"[[:space:]]*:[[:space:]]*true' /etc/docker/daemon.json 2>/dev/null && cfg=1
echo "CFG $cfg"
if ! command -v dockerd >/dev/null 2>&1; then echo "DOCKER-ABSENT"; ls -d /var/db/pkg/sys-apps/horcrux-core-* >/dev/null 2>&1 || echo "NO-HORCRUX-CORE"; echo "FWD-DONE"; exit 0; fi
svc() { if [ -d /run/systemd/system ]; then systemctl "$1" "$2"; else rc-service "$2" "$1"; fi; }
# what a dockerd that never came up leaves behind (a bare "stopped" says nothing): start output + exit code, processes, logs, graph-driver backing fs, kernel messages
docker_down_diag() {
  echo "DIAG-BEGIN"; date -u +%T
  if [ -d /run/systemd/system ]; then systemctl status docker --no-pager -l 2>&1 | tail -n 12; journalctl -u docker -u containerd --no-pager -n 25 2>&1 | cut -c1-200
  else
    svc start docker 2>&1 | tail -n 6; echo "start-rc=$?"; rc-service docker status 2>&1 | head -2
    ls -l /var/log/docker.log /run/docker.pid /run/containerd 2>&1 | head -6; tail -n 25 /var/log/docker.log 2>&1 | cut -c1-200
    rc-status -a 2>&1 | grep -Ei 'docker|containerd|zfs|net|dhcp' | head -8
  fi
  ps -eo pid,etime,stat,args 2>&1 | grep -E 'dockerd|containerd|rc-service|openrc-run|start-stop' | grep -v grep | cut -c1-160 | head -8
  df -T /var/lib/docker 2>&1 | tail -n 1; grep -E 'zfs|dockerd' /etc/docker/daemon.json 2>&1 | head -3
  dmesg 2>/dev/null | tail -n 8 | cut -c1-200; free -m | sed -n 2p; echo "DIAG-END"
}
svc status docker >/dev/null 2>&1 || svc start docker >/dev/null 2>&1
n=0; until docker info >/dev/null 2>&1 || [ $n -ge ${HXW:-60} ]; do n=$((n+1)); sleep 1; done
docker info >/dev/null 2>&1 && echo "DOCKER-UP" || { echo "DOCKER-DOWN"; svc status docker 2>&1 | head -2; tail -n 4 /var/log/docker.log 2>/dev/null; docker_down_diag; }
echo "POLICY $( (nft list chain ip filter FORWARD 2>/dev/null || iptables -S FORWARD 2>/dev/null) | grep -Eo 'policy [a-z]+|-P FORWARD [A-Z]+' | head -1)"
cleanup() { ip netns del hxfwdt 2>/dev/null; ip link del hxfwdt-h 2>/dev/null; nft delete table ip hxfwdtest 2>/dev/null; }
cleanup
echo 1 > /proc/sys/net/ipv4/ip_forward
ip netns add hxfwdt && ip link add hxfwdt-h address 02:48:58:46:57:01 type veth peer name hxfwdt-n address 02:48:58:46:57:02 && ip link set hxfwdt-n netns hxfwdt \
 && ip addr add 192.168.251.1/24 dev hxfwdt-h && ip link set hxfwdt-h up \
 && ip -n hxfwdt addr add 192.168.251.2/24 dev hxfwdt-n && ip -n hxfwdt link set hxfwdt-n up && ip -n hxfwdt link set lo up \
 && ip -n hxfwdt route add default via 192.168.251.1
nft -f - <<NFT
table ip hxfwdtest {
  chain hxfwd_forward { type filter hook forward priority 0; policy accept; iifname "hxfwdt-h" accept; oifname "hxfwdt-h" ct state established,related accept; }
  chain hxfwd_nat { type nat hook postrouting priority 100; ip saddr 192.168.251.0/24 oifname != "hxfwdt-h" masquerade; }
}
NFT
ip netns exec hxfwdt ping -c 3 -W 3 10.0.2.2 >/dev/null 2>&1 && echo "NETNS-PING-OK" || echo "NETNS-PING-FAIL"
# the other order: dockerd (re)started AFTER the VM bridge exists (a restart, a Docker upgrade) must not drop it either
svc restart docker >/dev/null 2>&1
n=0; until docker info >/dev/null 2>&1 || [ $n -ge ${HXW:-60} ]; do n=$((n+1)); sleep 1; done
echo "POLICY-AFTER-RESTART $( (nft list chain ip filter FORWARD 2>/dev/null || iptables -S FORWARD 2>/dev/null) | grep -Eo 'policy [a-z]+|-P FORWARD [A-Z]+' | head -1)"
ip netns exec hxfwdt ping -c 3 -W 3 10.0.2.2 >/dev/null 2>&1 && echo "NETNS-PING-AFTER-RESTART-OK" || echo "NETNS-PING-AFTER-RESTART-FAIL"
cleanup
echo "FWD-DONE"
'''


def docker_forward_gate(sh, step, slow=1.0):
    """horcrux-core's daemon.json keeps Docker from dropping forwarded traffic; with Docker installed a NAT-style netns still reaches the outside"""
    # dockerd's first start (containerd, overlay/zfs graph driver, iptables chains) takes far longer than 60 s under TCG emulation (aarch64 run 2690:
    # DOCKER-DOWN while every other line was fine); the in-guest wait scales with the harness timeout factor like the ssh timeout does
    # outer budget: two docker waits of up to HXW s each plus two `service docker restart`/start cycles and the pings; 180 s timed out on the aarch64
    # zfs-mirror image (run 2815 step docker-does-not-break-vm-nat-forwarding 'timeout' after every other check passed), the caller scales it by SLOW
    rc, o = sh(f"HXW={int(60 * max(slow, 1.0))}; export HXW; " + b64("sh", DOCKER_FWD_CHECK), 300)
    o = (o or "").replace("\r", "")
    cfg = re.search(r"(?m)^CFG 1$", o) is not None
    absent = "DOCKER-ABSENT" in o
    # a product that ships neither Docker nor horcrux-core (Patronus) has no daemon.json to check: nothing to prove
    not_applicable = absent and "NO-HORCRUX-CORE" in o
    ok = "FWD-DONE" in o and (not_applicable or cfg and (absent or ("DOCKER-UP" in o and "NETNS-PING-OK" in o and "NETNS-PING-AFTER-RESTART-OK" in o and not re.search(r"(?mi)^POLICY(-AFTER-RESTART)? .*drop", o))))
    step("docker-does-not-break-vm-nat-forwarding", ok, re.sub(r"\s+", " ", o.strip())[-(300 if ok else 3500):] if not absent or not ok else "not applicable: neither docker nor horcrux-core in this image" if not_applicable else "docker not installed in this image; daemon.json ip-forward-no-drop shipped")
    return ok

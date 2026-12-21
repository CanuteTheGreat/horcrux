"""Post-install console menu (OPNsense/pfSense style) for the installed system.

Plain line-oriented text: identical on the VGA console and on a serial line. Started from
/etc/profile.d/console-menu.sh for root logins on tty1/ttyS0/hvc0 (or autologin when the
installer was told to open the console menu), `console-menu` runs it by hand.
"""
import datetime
import ipaddress
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time

from . import initsys
from . import netdiag as ND
from . import netfix
from . import netlayout as NL
from . import system as S

BACKUP_DIR_FMT = "/var/backups/{name}"
DHCPCD = "/etc/dhcpcd.conf"
HOST_RE = re.compile(r"^[A-Za-z0-9]([A-Za-z0-9.-]{0,251}[A-Za-z0-9])?$|^[0-9a-fA-F:]+$")


# --------------------------------------------------------------------------
# pure helpers (unit tested)
# --------------------------------------------------------------------------
def strip_iface_stanza(text, iface):
    """Remove every `interface <iface>` stanza (up to the next blank line / `interface`) and our managed block."""
    out, skip = [], False
    managed = re.compile(r"^# BEGIN console-menu %s$" % re.escape(iface))
    managed_end = re.compile(r"^# END console-menu %s$" % re.escape(iface))
    in_block = False
    for line in text.splitlines():
        if managed.match(line):
            in_block = True
            continue
        if in_block:
            if managed_end.match(line):
                in_block = False
            continue
        if re.match(r"^interface\s+%s\s*$" % re.escape(iface), line):
            skip = True
            continue
        if skip:
            if not line.strip() or line.startswith("interface "):
                skip = False
                if line.startswith("interface "):
                    out.append(line)
            continue
        out.append(line)
    while out and not out[-1].strip():
        out.pop()
    return "\n".join(out) + ("\n" if out else "")


IPV6_MODES = ("auto", "static", "none")      # auto = router advertisements / DHCPv6 (dhcpcd's default)


def ipv6_problem(addr):
    """an IPv6 address with prefix (2001:db8::2/64), or None"""
    import ipaddress
    try:
        i = ipaddress.ip_interface(addr)
    except ValueError:
        return f"{addr!r} is not an IPv6 address/prefix (e.g. 2001:db8::2/64)"
    if i.version != 6 or "/" not in addr:
        return f"{addr!r} is not an IPv6 address/prefix (e.g. 2001:db8::2/64)"
    return None


def dhcpcd_block(iface, mode, address="", gateway="", dns="", v6="auto", v6_address="", v6_gateway=""):
    if v6 not in IPV6_MODES:
        raise ValueError(f"IPv6 mode {v6!r} (one of {', '.join(IPV6_MODES)})")
    if mode != "static" and v6 == "auto":
        return f"# BEGIN console-menu {iface}\n# {iface}: DHCP (set from the console menu)\n# END console-menu {iface}\n"
    lines = [f"# BEGIN console-menu {iface}", f"interface {iface}"]
    if mode == "static":
        lines.append(f"static ip_address={address}")
        if gateway:
            lines.append(f"static routers={gateway}")
        if dns:
            lines.append("static domain_name_servers=" + " ".join(re.split(r"[\s,]+", dns.strip())))
    if v6 == "static":
        lines += [f"static ip6_address={v6_address}", "noipv6rs"]          # fixed address: no SLAAC/DHCPv6 address next to it
    elif v6 == "none":
        lines.append("noipv6")
    lines.append(f"# END console-menu {iface}")
    return "\n".join(lines) + "\n"


def apply_iface_config(text, iface, mode, address="", gateway="", dns="", v6="auto", v6_address="", v6_gateway=""):
    return strip_iface_stanza(text, iface) + "\n" + dhcpcd_block(iface, mode, address, gateway, dns, v6, v6_address, v6_gateway)


def apply_roles(text, wan, lan, opts=None):
    """Set wan_interface / lan_interface (and opt_interfaces = OPT1, OPT2 ... in that order; None keeps the current list) in the
    [network] section of patronus.toml text."""
    if opts is None:
        opts = read_opts(text)
    lines = [l for l in text.splitlines() if not re.match(r"\s*(wan_interfaces?|lan_interfaces?|opt_interfaces)\s*=", l)
             and l.strip() not in ("# written by live-installer", "# written by live-installer / console menu")]
    roles = ["# written by live-installer / console menu"]
    if wan:
        roles.append(f'wan_interface = "{wan}"')
    if lan:
        roles.append(f'lan_interface = "{lan}"')
    if opts:
        roles.append("opt_interfaces = [" + ", ".join(f'"{o}"' for o in opts) + "]")
    out, placed = [], False
    for l in lines:
        out.append(l)
        if l.strip() == "[network]" and not placed:
            out += roles
            placed = True
    if not placed:
        out += ["", "[network]"] + roles
    return "\n".join(out) + "\n"


def read_roles(text):
    m = lambda k: (re.search(rf'(?m)^\s*{k}\s*=\s*"([^"]*)"', text) or [None, ""])[1]
    return m("wan_interface"), m("lan_interface")


def read_opts(text):
    """opt_interfaces = ["eth2", "eth3"] -> ["eth2", "eth3"] (OPT1, OPT2)"""
    m = re.search(r'(?m)^\s*opt_interfaces\s*=\s*\[([^\]]*)\]', text)
    return re.findall(r'"([^"]+)"', m.group(1)) if m else []


def subnet_clash(addr, others):
    """(name, cidr) of the first port in `others` [(name, cidr)] whose network overlaps addr's, else None. Two ports on one subnet leave the box
    with two connected routes for it: whichever the kernel prefers wins and the other side stops working (QA P-05, P-18)."""
    try:
        mine = ipaddress.ip_interface(addr).network
    except ValueError:
        return None
    for name, cidr in others:
        try:
            if ipaddress.ip_interface(cidr).network.overlaps(mine):
                return name, cidr
        except ValueError:
            continue
    return None


def port_problems(roles, opts, ports):
    """plain-word findings about the ports of a WAN/LAN box (QA P-01/P-12/P-13/P-18/P-27/P-28). roles = (wan, lan), opts = [optional ports],
    ports = [{"name", "link" (bool), "ip" (CIDR or "")}]. Pure, so it is unit tested."""
    wan, lan = roles
    out = []
    by = {p["name"]: p for p in ports}
    w, l = by.get(wan), by.get(lan)
    if w and w["link"] and (not w["ip"] or w["ip"].startswith("169.254.")):
        out.append(f"The WAN port {wan} has no address (no DHCP answer on it). Check the cable to the upstream router; if it is plugged into "
                   f"{lan or 'the other port'}, the cables or roles are swapped: option 1 assigns the ports again.")
    for p in ports:
        if p["name"] in (wan, lan) or p["name"] in opts:
            continue
        if p["link"]:
            out.append(f"Port {p['name']} has a cable but no role (it is neither WAN nor LAN) and is not used. Option 1 gives it a role.")
    if w and l and w["ip"] and l["ip"] and not w["ip"].startswith("169.254."):
        c = subnet_clash(l["ip"], [(wan, w["ip"])])
        if c:
            out.append(f"The LAN {l['ip']} overlaps the WAN {w['ip']} (same network): LAN clients and the upstream cannot both work. "
                       "Option 2 on the LAN port sets another LAN address.")
    return out


def console_items(profile, taken):
    """the product's own console-menu items (profile `console_items`, a list of tables: key, title, run = argv, optional
    show = argv run first (e.g. a list to choose from), ask = a prompt whose answer replaces {answer} in run/then,
    confirm = the question asked after run, then = argv (or a list of argv, run in order, stopping at the first failure)
    run after a yes).
    Returns (items, problems); an item whose key clashes with a built-in one or another item is dropped with a problem."""
    out, bad, seen = [], [], set(taken)
    for i, it in enumerate(profile.get("console_items", []) or []):
        k, t, run = str(it.get("key", "")).strip(), str(it.get("title", "")).strip(), it.get("run")
        argvs = [run] + ([it["show"]] if "show" in it else []) + then_list(it)
        if not k or not t or not all(isinstance(a, list) and a and all(isinstance(x, str) for x in a) for a in argvs):
            bad.append(f"console_items[{i}]: needs key, title and run = [argv] (show/then: argv too)")
            continue
        if k in seen:
            bad.append(f"console_items[{i}]: key {k!r} is already used")
            continue
        seen.add(k)
        out.append(dict(it, key=k, title=t))
    return out, bad


def then_list(it):
    """an item's follow-up commands: then = argv or [argv, argv ...]"""
    t = it.get("then")
    if not t:
        return []
    return [t] if all(isinstance(x, str) for x in t) else list(t)


def fill_argv(argv, answer):
    """{answer} placeholders of a console item's argv (one argv element each: never a shell)"""
    return [a.replace("{answer}", answer) for a in argv]


def host_ok(h):
    return bool(h) and len(h) <= 253 and bool(HOST_RE.match(h)) and not h.startswith("-")


def member_allowed(name, allowed_roots):
    """A backup member may only restore below the product's own config paths."""
    n = os.path.normpath("/" + name.lstrip("/"))
    if ".." in name.split("/"):
        return False
    if n == "/MANIFEST.json":
        return True
    return any(n == r or n.startswith(r.rstrip("/") + "/") for r in allowed_roots)


def argon2_encode(password, run=None):
    """PHC argon2id string (the products verify with the Rust argon2 crate, which reads params from the string)."""
    run = run or subprocess.run
    salt = os.urandom(12).hex()
    r = run(["argon2", salt, "-id", "-e", "-t", "2", "-m", "16", "-p", "1"], input=password, capture_output=True, text=True, timeout=60)
    h = (r.stdout or "").strip()
    if r.returncode != 0 or not h.startswith("$argon2id$"):
        raise RuntimeError("argon2 hashing failed: " + (r.stderr or h)[:100])
    return h


# --------------------------------------------------------------------------
# the menu
# --------------------------------------------------------------------------
class Console:
    def __init__(self, profile, inp=input, out=None, root="/"):
        self.p = profile
        self.inp = inp
        self.out = out or sys.stdout
        self.root = root
        self.name = profile["name"]
        self.web = profile.get("web_service") or next((s for s in profile.get("services", []) if "web" in s or "api" in s), "")
        self.db = profile.get("db_path", "")
        self.table = profile.get("db_table", "users")
        self.cfg_paths = list(profile.get("config_paths", [f"/etc/{self.name}"]))
        self.backup_dir = BACKUP_DIR_FMT.format(name=self.name)
        self.init = initsys.running_init()

    def svc_cmd(self, action, svc):
        """argv for a service action on this (running) system: rc-service on OpenRC, systemctl on systemd"""
        return initsys.control_cmd(self.init, action, svc)

    # -- io ---------------------------------------------------------------
    def say(self, s=""):
        print(s, file=self.out, flush=True)

    def ask(self, prompt, default=""):
        try:
            v = self.inp(prompt + (f" [{default}]" if default else "") + ": ")
        except EOFError:
            raise
        v = (v or "").strip()
        return v or default

    def choice(self, prompt, letters, default):
        """one-letter answer that must be one of `letters` (Enter = default). A tired admin typing 2 or x for (s)tatic used to get DHCP with no
        message (installer QA 2026-12-18); now it asks again and names the keys."""
        while True:
            v = self.ask(prompt, default).lower()[:1]
            if v in letters:
                return v
            self.say(f"Type one of: {', '.join(letters)} (or just press Enter for {default}).")

    def yes(self, prompt, default=False):
        v = self.ask(prompt + (" [Y/n]" if default else " [y/N]")).lower()
        return default if not v else v[0] == "y"

    def pause(self):
        try:
            self.inp("\nPress Enter to return to the menu ")
        except EOFError:
            pass

    def secret(self, prompt):
        import getpass
        try:
            return getpass.getpass(prompt)
        except (EOFError, OSError):
            return self.inp(prompt)

    # -- status ---------------------------------------------------------------
    def web_url(self):
        ip = ""
        if self.p["network_mode"] == "wan-lan":
            _, lan = self.roles()
            if lan:
                ip = S.nic_ip(lan).split("/")[0]
                if not ip or ip.startswith("169.254."):
                    return "LAN has no address"
                return S.web_url(self.p, ip)
        for n in S.list_nics():
            ip = S.nic_ip(n["name"]).split("/")[0]
            if ip and not ip.startswith("169.254."):
                break
            ip = ""
        return S.web_url(self.p, ip or '<no address yet>')

    def roles(self):
        if self.p["network_mode"] != "wan-lan":
            return "", ""
        return read_roles(S.read(self.root + "etc/patronus/patronus.toml"))

    def opts(self):
        if self.p["network_mode"] != "wan-lan":
            return []
        return read_opts(S.read(self.root + "etc/patronus/patronus.toml"))

    def header(self):
        wan, lan = self.roles()
        opts = self.opts()
        self.say("\033[H\033[2J" if os.environ.get("TERM", "dumb") != "dumb" else "")
        # the menu (16 options since the port probes / management link items) must fit a 24-row console with the header still on screen: no
        # blank line under the title, and one blank line between the addresses and the options (nightly 14650: the header scrolled off, qemu-test console-menu-shown)
        self.say(f"*** {self.p['title']} - console menu ***   {S.read('/etc/hostname')}")
        for n in S.list_nics():
            role = ("WAN" if n["name"] == wan else "LAN" if n["name"] == lan else
                    f"OPT{opts.index(n['name']) + 1}" if n["name"] in opts else "")
            ip = ND.addr_text(S.nic_ip(n["name"]))
            lf = ND.link_facts(n["name"])
            link = "wifi" if n["wifi"] else (ND.fmt_speed(lf) if lf["link"] else "no link")
            self.say(f" {role:<5}{n['name']:<10}{link:<14}{ip}")
        m = self.mgmt()
        if m is not None and not NL.is_plain(m):
            l3 = NL.l3_iface(m)
            self.say(f" {'MGMT':<5}{l3:<10}{'up' if S.carrier(l3) else 'no link':<8}{S.nic_ip(l3) or '-'}   ({NL.describe(m)})")
        self.say("")
        self.say(f" Web UI: {self.web_url()}   (user: " + ("a system user in wheel/" + self.p.get("web_admin_group", "horcrux-admin") if self.p.get("web_auth") == "pam" else "admin") + ")")
        al = self.alerts()
        if al:
            # Whatever the problems are, the header must stay on a 24-row console (each alert wraps to 2 rows at 80 columns): the rows left after the
            # title, ports and web line are shared out, and a summary line replaces the alerts that do not fit (nightly 8602 patronus aarch64:
            # console-menu-shown lost the title off the top of the screen).
            rows = 24 - 2 - self.menu_rows() - (2 + len(S.list_nics()) + (1 if m is not None and not NL.is_plain(m) else 0) + 1 + 1)
            shown = []
            for a in al[:3]:
                need = 1 + (len(" ATTENTION: " + a) - 1) // 80
                if rows - need < 1:        # keep one row for the summary line
                    break
                shown.append(a)
                rows -= need
            for a in shown:
                self.say(" ATTENTION: " + a)
            if rows >= 1:
                self.say(" Option 16 shows every port, what is wrong and the repair." if len(shown) == len(al) else
                         f" ATTENTION: {len(al) - len(shown)} more problem(s). Option 16 shows every port and the repair.")

    MENU = [
        ("1", "Assign interfaces"), ("2", "Set interface IP address (DHCP / static)"), ("3", "Reset the admin password"),
        ("4", "Reset to factory defaults"), ("5", "Power off"), ("6", "Reboot"), ("7", "Ping host"), ("8", "Shell"),
        ("9", "Show web UI URL and status"), ("10", "Restore a configuration backup"), ("11", "Create a configuration backup"),
        ("12", "Restart the web UI"), ("13", "Turn SSH on or off"), ("14", "Live system view (top, q quits)"),
        ("15", "Management link: bond / VLAN"), ("16", "Network status, repair and support bundle"), ("0", "Log out"),
    ]

    def items(self):
        """the product's console items (profile console_items) after the built-in ones"""
        it, bad = console_items(self.p, [k for k, _ in self.MENU])
        return it

    def menu_entries(self):
        out = []
        for k, t in self.MENU[:-1] + [(i["key"], i["title"]) for i in self.items()] + self.MENU[-1:]:
            if k == "15" and self.p["network_mode"] == "wan-lan":
                continue                        # a firewall assigns WAN/LAN instead (option 1)
            if k == "3" and self.p.get("web_auth") == "pam":
                t = "Reset a user password"          # the web UI signs in system users: this is chpasswd, not a web database
            out.append((k, t))
        return out

    def menu_rows(self):
        return len(self.menu_entries())

    def show_menu(self):
        self.header()
        for k, t in self.menu_entries():
            self.say(f"  {k:>2}) {t}")
        self.say("")

    def loop(self):
        acts = {"1": self.assign, "2": self.set_ip, "3": self.reset_password, "4": self.factory_reset, "5": self.poweroff,
                "6": self.reboot, "7": self.ping, "8": self.shell, "9": self.status, "10": self.restore, "11": self.backup_cmd,
                "12": self.restart_web, "13": self.ssh_toggle, "14": self.top}
        for it in self.items():
            acts[it["key"]] = (lambda it=it: self.run_item(it))
        if self.p["network_mode"] != "wan-lan":
            acts["15"] = self.mgmt_link
        acts["16"] = self.netstatus
        self.startup_probe()
        while True:
            self.show_menu()
            try:
                c = self.ask("Enter an option")
            except EOFError:
                return 0
            if c in ("0", "exit", "logout", "q"):
                return 0
            fn = acts.get(c)
            if not fn:
                if c:
                    self.say(f"'{c}' is not a menu option.")
                    time.sleep(1)
                continue
            try:
                fn()
            except EOFError:
                return 0
            except KeyboardInterrupt:
                self.say("\n(interrupted)")
            except Exception as e:  # noqa - never kill the console on a bug
                self.say(f"Error: {e}")
            if c not in ("5", "6", "8", "14"):
                self.pause()

    # -- 12 / 13 / 14 + the product's items ------------------------------------------
    def restart_web(self):
        if not self.web:
            self.say("This system has no web UI service.")
            return
        self.say(f"Restarting {self.web} ...")
        rc, o = self.rc_restart(self.web)
        up = self.wait_listening(60)
        self.say(f"  {self.web}: " + ("running, " + self.web_url() if up else "NOT listening: " + (o.strip()[-160:] or "see the service log")))

    def ssh_svc(self):
        return self.p.get("ssh_service", "sshd")

    def ssh_running(self):
        rc, o = S.sh(self.svc_cmd("status", self.ssh_svc()))
        return ("started" in o) if self.init == "openrc" else rc == 0

    def ssh_toggle(self):
        svc, on = self.ssh_svc(), self.ssh_running()
        self.say(f"SSH ({svc}) is {'ON' if on else 'OFF'}.")
        if on:
            if os.environ.get("SSH_CONNECTION"):
                self.say("You are connected over SSH: turning it off ends this session.")
            if not self.yes("Turn SSH OFF (stopped now and at boot)?"):
                return
            for cmd in [self.svc_cmd("stop", svc)] + initsys.disable_cmds(self.init, svc):
                S.sh(cmd)
        else:
            if not self.yes("Turn SSH ON (started now and at boot)?", True):
                return
            for cmd in initsys.enable_cmds(self.init, svc) + [self.svc_cmd("start", svc)]:
                S.sh(cmd)
        self.say(f"SSH is now {'ON' if self.ssh_running() else 'OFF'}.")

    def top(self):
        subprocess.run(["top"])

    def run_item(self, it):
        """a profile console item: optional question, the command in the foreground, optional confirm + follow-up command"""
        answer = ""
        if it.get("show"):
            subprocess.run(it["show"])
        if it.get("ask"):
            answer = self.ask(it["ask"], str(it.get("default", "")))
            if not answer:
                return
        r = subprocess.run(fill_argv(it["run"], answer))
        steps = then_list(it)
        if steps and getattr(r, "returncode", 0) == 0 and self.yes(it.get("confirm", "Apply it now?")):
            for argv in steps:
                if getattr(subprocess.run(fill_argv(argv, answer)), "returncode", 0) != 0:
                    self.say("Stopped: that step failed.")
                    break

    # -- 9 status ---------------------------------------------------------------
    def web_login_text(self):
        """who can sign in to the web UI: the real user names when the product signs in system users (PAM), else the built-in admin.
        QA 2026-12-18: option 9 said 'login: admin' on installs whose only account is the one the admin chose (admin is a reserved name)."""
        if self.p.get("web_auth") != "pam":
            return "admin"
        grp = self.p.get("web_admin_group", "horcrux-admin")
        names = []
        try:
            for line in open(self.root + "etc/group"):
                f = line.rstrip("\n").split(":")
                if len(f) >= 4 and f[0] in (grp, "wheel"):
                    names += [u for u in f[3].split(",") if u and u not in names]
        except OSError:
            pass
        return ", ".join(names) if names else f"a system user in the {grp} group"

    def status(self):
        self.say(f"Web UI : {self.web_url()}   login: {self.web_login_text()}")
        self.say(f"Host   : {S.read('/etc/hostname')}   up: {S.sh('uptime -p')[1].strip()}   kernel {os.uname().release}")
        for svc in self.p.get("services", []):
            rc, o = S.sh(self.svc_cmd("status", svc))
            up = ("started" in o) if self.init == "openrc" else rc == 0
            self.say(f"  {svc:<16}{'running' if up else (o.strip().replace(chr(10), ' ')[:40] or 'not running')}")
        rc, o = S.sh("df -h / | tail -1")
        self.say("Root fs: " + re.sub(r"\s+", " ", o.strip()))
        rc, o = S.sh("sshd -T 2>/dev/null | grep -Ei '^(permitrootlogin|passwordauthentication) '")
        self.say("SSH    : " + o.strip().replace("\n", ", "))
        self.say("Backups: " + (", ".join(sorted(os.listdir(self.backup_dir))[-3:]) if os.path.isdir(self.backup_dir) else "none yet"))

    # -- 1 / 2 interfaces ----------------------------------------------------------
    def record_path(self):
        return self.root + NL.default(self.p, "record").format(name=self.name).lstrip("/")

    def mgmt(self):
        """the management link recorded by the installer (None = none recorded: an older install, one NIC)"""
        try:
            return NL.from_record(json.loads(S.read(self.record_path()) or "null") or {}, self.p) if S.read(self.record_path()) else None
        except (ValueError, TypeError):
            return None

    def mgmt_link(self):
        """12: change the NICs, bond mode and VLAN tag of the management link (written for this init, applied now)"""
        if self.p["network_mode"] == "wan-lan":
            return
        old = self.mgmt() or NL.ensure({"iface": "", "mode": "dhcp", "address": "", "gateway": "", "dns": ""}, self.p)
        self.say("Current management link: " + NL.describe(old) + (f"  (address on {NL.l3_iface(old)})" if NL.l3_iface(old) else ""))
        nics = S.list_nics()
        for i, n in enumerate(nics, 1):
            self.say(f"  {i}) {S.nic_line(n)}")
        names = {str(i): n["name"] for i, n in enumerate(nics, 1)}
        v = self.ask("NIC(s) for the management link, space separated (two or more = a bond)", " ".join(old["ifaces"]))
        ifaces = [names.get(x, x) for x in re.split(r"[\s,]+", v.strip()) if x]
        new = NL.ensure({k: old.get(k, "") for k in ("mode", "address", "gateway", "dns")}, self.p)
        new.update({"iface": ifaces[0] if ifaces else "", "ifaces": ifaces, "bond": dict(old["bond"])})
        if len(ifaces) > 1:
            self.say("Bond modes: " + ", ".join(NL.BOND_MODES))
            new["bond"]["mode"] = self.ask("Bond mode", old["bond"]["mode"])
            if new["bond"]["mode"] in NL.HASH_MODES:
                new["bond"]["xmit_hash_policy"] = self.ask("Transmit hash policy (" + ", ".join(NL.HASH_POLICIES) + ")",
                                                           old["bond"]["xmit_hash_policy"])
            if new["bond"]["mode"] == "802.3ad":
                new["bond"]["lacp_rate"] = self.ask("LACP rate (slow/fast)", old["bond"]["lacp_rate"])
            mi = self.ask("Link check interval in ms (miimon)", str(old["bond"]["miimon"]))
            new["bond"]["miimon"] = int(mi) if mi.isdigit() else mi
        new["vlan"] = NL.vlan_int(self.ask("VLAN tag 1-4094 (0 = untagged)", str(old["vlan"] or 0)))
        errs = NL.problems(new, nics)
        if errs:
            for e in errs:
                self.say("  " + e)
            return
        self.say("New management link: " + NL.describe(new) + f"  (address on {NL.l3_iface(new)}, " +
                 (new["address"] if new["mode"] == "static" else "DHCP") + ")")
        if os.environ.get("SSH_CONNECTION"):
            self.say("WARNING: you are logged in over SSH; the session drops if the new link does not come up.")
        if not self.yes("Write and apply it now?", False):
            return
        self.write_mgmt(old, new)

    def write_mgmt(self, old, new, run=None, live=True):
        """write the new layout for this system's stack (old record's `stack`: dhcpcd + netifrc/networkd, or NetworkManager) and apply it"""
        run = run or (lambda cmd: S.sh(cmd, timeout=60))
        rec = json.loads(S.read(self.record_path()) or "{}") if S.read(self.record_path()) else {}
        nm = rec.get("stack") == "networkmanager"
        rel = "/" + NL.default(self.p, "record").format(name=self.name).lstrip("/")
        for line in NL.write_target(self.root, new, initsys.target_init(self.root), run, rel, nm=nm, old=old):
            self.say("  " + line)
        if nm:
            if live:
                run(["nmcli", "connection", "reload"])
                rc, o = run(["nmcli", "connection", "up", NL.NM_PREFIX + (NL.link_parent(new) if NL.is_bond(new) and not new["vlan"] else NL.l3_iface(new))])
                self.say("Management link: " + ("up" if rc == 0 else o.strip()[-160:]))
            return
        path = self.root + DHCPCD.lstrip("/")
        txt = open(path).read() if os.path.exists(path) else ""
        old_l3, new_l3 = NL.l3_iface(old), NL.l3_iface(new)
        txt = NL.apply_dhcpcd(txt, new)
        if old_l3 and old_l3 != new_l3:
            txt = strip_iface_stanza(txt, old_l3)
        if new_l3:
            txt = apply_iface_config(txt, new_l3, new.get("mode", "dhcp"), new.get("address", ""), new.get("gateway", ""), new.get("dns", ""))
        open(path, "w").write(txt)
        if not live:
            return
        ok, info = NL.apply_live(new, lambda c, chk: S.sh(c, timeout=30), restart_dhcpcd=lambda: S.sh(self.svc_cmd("restart", "dhcpcd"), timeout=90),
                                 nic_ip=S.nic_ip, wait_secs=int(NL.default(self.p, "live_wait_secs")), prev=old)
        self.say(("Management link up: " + (info or new_l3)) if ok else ("Not up yet: " + info))

    def pick_nic(self, prompt, allow_none=False, allow_detect=True, probe=False):
        nics = S.list_nics()
        m = self.mgmt()
        if m is not None and not NL.is_plain(m) and NL.l3_iface(m):
            nics = nics + [{"name": NL.l3_iface(m), "mac": NL.describe(m)[:40], "wifi": False, "driver": "", "model": ""}]
        if not nics:
            self.say("No network interface found. Plug in a NIC (USB Ethernet works) or check the firmware message:")
            self.say("  dmesg | grep -i firmware")
            return None
        S.bring_up(nics)
        time.sleep(1)
        probes = self.probe_all(nics) if probe else {}
        for i, n in enumerate(nics, 1):
            role = self.role_map().get(n["name"]) if self.p["network_mode"] == "wan-lan" else ""
            self.say(f"  {i}) {S.nic_line(n)}{self.probe_note(n['name'], probes)}" + (f"   [{role}]" if role else ""))
        extra = "  d) detect by unplug/replug" if allow_detect else ""
        if allow_none:
            extra += "  n) none"
        self.say(extra.strip())
        v = self.ask(prompt).lower()
        if v == "n" and allow_none:
            return ""
        if v == "d" and allow_detect:
            wired = [n["name"] for n in nics if not n["wifi"]]
            self.say("Unplug and replug the cable of the port you want (45 s) ...")
            got = S.detect_link_change(wired, 45)
            self.say(f"detected: {got}" if got else "no link change seen")
            return got
        if v.isdigit() and 1 <= int(v) <= len(nics):
            return nics[int(v) - 1]["name"]
        if any(n["name"] == v for n in nics):
            return v
        self.say("Not a valid choice.")
        return None

    def assign(self):
        if self.p["network_mode"] == "wan-lan":
            wan0, lan0 = self.roles()
            self.say(f"Current: WAN={wan0 or '-'}  LAN={lan0 or '-'}")
            self._probes = None
            wan = self.pick_nic("WAN interface (number, name or d)", probe=True)
            if wan is None:
                return
            lan = self.pick_nic("LAN interface (number, name, d or n for none)", allow_none=True)
            if lan is None:
                return
            if wan == lan:
                self.say("WAN and LAN must be different.")
                return
            wan, lan = self.role_check(wan, lan)
            if wan is None:
                return
            opts = []
            while lan and len(S.list_nics()) > 2 + len(opts):
                o = self.pick_nic(f"OPT{len(opts) + 1} interface (number, name, d, or n when done)", allow_none=True)
                if not o:
                    break
                if o in (wan, lan) or o in opts:
                    self.say(f"{o} already has a role.")
                    continue
                opts.append(o)
            path = self.root + "etc/patronus/patronus.toml"
            txt = S.read(path)
            open(path, "w").write(apply_roles(txt, wan, lan, opts))
            S.sh(["chgrp", "patronus", path])
            S.sh(["chmod", "0640", path])
            self.say(f"WAN={wan}  LAN={lan}" + "".join(f"  OPT{i}={o}" for i, o in enumerate(opts, 1)) + " written to /etc/patronus/patronus.toml")
            try:
                netfix.record_ports({k: v for k, v in [("WAN", wan), ("LAN", lan)] + [(f"OPT{i}", o) for i, o in enumerate(opts, 1)] if v},
                                    self.root + netfix.PORTS_JSON.lstrip("/"))
                self.write_dhcpcd_global()
            except OSError as e:
                self.say(f"  (could not record the port MAC addresses: {e})")
            sync = self.p.get("roles_sync_cmd")            # the product's command that moves the roles from that file into its config store
            if sync:
                r = subprocess.run(list(sync), capture_output=True, text=True)
                out = ((r.stdout or "") + (r.stderr or "")).strip()
                self.say(("  " + out.replace("\n", "\n  ")) if out else "  roles stored")
                if r.returncode != 0:
                    self.say("  The roles were NOT stored (see above); the file keeps them for the next boot.")
            if self.yes("Set the addresses now (option 2)?", True):
                for nm in (wan, lan, *opts):
                    if nm:
                        self.set_ip(nm)
            self.restart_services(("patronus-firewall", "patronus-applyd"))
        else:
            nm = self.pick_nic("Management interface (number, name or d)")
            if nm:
                self.set_ip(nm)

    # A restart can re-apply the whole config store (Patronus: `patronus apply` runs from the firewall service). On a loaded guest that took
    # longer than the old 120 s, and S.sh then killed rc-service half way: ruleset half loaded, web port unreachable for minutes.
    RESTART_TIMEOUT = 300

    def rc_restart(self, svc):
        """rc-service <svc> restart; one retry when it fails (the service is left in a defined state first)"""
        rc, o = S.sh(self.svc_cmd("restart", svc), timeout=self.RESTART_TIMEOUT)
        if rc != 0:
            time.sleep(3)
            rc, o = S.sh(self.svc_cmd("restart", svc), timeout=self.RESTART_TIMEOUT)
        return rc, o

    def port_listening(self):
        port = self.p.get("web_port", 443)
        return S.sh(f"ss -ltn 2>/dev/null | grep -q ':{port} '")[0] == 0

    def wait_listening(self, timeout, interval=2, clock=time.monotonic, nap=time.sleep):
        end = clock() + timeout
        while True:
            if self.port_listening():
                return True
            if clock() >= end:
                return False
            nap(interval)

    def start_web(self, wait=120):
        """start the web service and wait until its port listens; one restart when it does not (never report success on a dead web UI)"""
        if not self.web:
            return True
        S.sh(self.svc_cmd("start", self.web), timeout=self.RESTART_TIMEOUT)
        if self.wait_listening(wait):
            return True
        self.say(f"  {self.web}: not listening after {wait} s, restarting it")
        self.rc_restart(self.web)
        return self.wait_listening(wait)

    def restart_services(self, svcs):
        for s in svcs:
            if initsys.exists(s, "/", self.init):
                rc, o = self.rc_restart(s)
                self.say(f"  {s}: " + ("restarted" if rc == 0 else "restart failed: " + o.strip()[-80:]))

    def set_ip(self, nm=None):
        nm = nm or self.pick_nic("Interface to configure (number, name or d)")
        if not nm:
            return
        nic = next((n for n in S.list_nics() if n["name"] == nm), None)
        if nic and nic["wifi"] and self.yes(f"{nm} is Wi-Fi. (Re)connect to a network?", not S.nic_ip(nm)):
            self.wifi(nm)
        mode = self.choice("IP configuration: (d)hcp or (s)tatic", "ds", "d")
        if mode == "s":
            while True:
                addr = self.ask("IP address/prefix (e.g. 192.168.1.50/24)")
                e = S.cidr_problem(addr)
                if not e:
                    others = [(n["name"], S.nic_ip(n["name"])) for n in S.list_nics() if n["name"] != nm and S.nic_ip(n["name"])]
                    c = subnet_clash(addr, others)
                    if c:
                        e = f"{c[0]} already uses {c[1]} (same network as {addr}). Choose an address in a different network."
                if not e:
                    break
                self.say(e)
            gw = ""
            if not (self.p["network_mode"] == "wan-lan" and nm == self.roles()[1]):
                while True:
                    gw = self.ask("Gateway (empty = none)")
                    e = S.ip_problem(gw, addr) if gw else None
                    if not e:
                        break
                    self.say(e)
            dns = ""
            while gw:
                dns = self.ask("DNS server(s), space separated", gw)
                e = S.dns_problem(dns)
                if not e:
                    break
                self.say(e)
            cfg = ("static", addr, gw, dns)
        else:
            cfg = ("dhcp", "", "", "")
        v6 = {"a": "auto", "s": "static", "n": "none"}[self.choice("IPv6: (a)uto (router advertisements / DHCPv6), (s)tatic or (n)one", "asn", "a")]
        v6a = ""
        while v6 == "static":
            v6a = self.ask("IPv6 address/prefix (e.g. 2001:db8::2/64)")
            e = ipv6_problem(v6a)
            if not e:
                break
            self.say(e)
        self.apply_ip(nm, cfg, v6, v6a)

    def lan_ports(self):
        """ports the product addresses itself (Patronus LAN and OPTn): dhcpcd must never manage them"""
        if self.p["network_mode"] != "wan-lan":
            return []
        wan, lan = self.roles()
        return [n for n in [lan] + self.opts() if n]

    def write_dhcpcd_global(self, extra=()):
        """normalise dhcpcd.conf: noipv4ll + denyinterfaces for the LAN/OPT ports in the GLOBAL part. Returns the new text."""
        path = self.root + DHCPCD.lstrip("/")
        txt = open(path).read() if os.path.exists(path) else ""
        new = ND.dhcpcd_normalise(txt, deny=self.lan_ports() + list(extra))
        if new != txt:
            open(path, "w").write(new)
        return new

    def apply_ip(self, nm, cfg, v6="auto", v6a=""):
        """write the port's address into dhcpcd.conf the way dhcpcd really reads it, release the port from the manager when the product
        addresses it itself, put the address on the port, then CHECK it is there and say so (or say exactly what failed)."""
        path = self.root + DHCPCD.lstrip("/")
        txt = open(path).read() if os.path.exists(path) else ""
        static = cfg[0] == "static"
        mine = nm in self.lan_ports()
        txt = apply_iface_config(txt, nm, *cfg, v6=v6, v6_address=v6a)
        deny = self.lan_ports()
        new = ND.dhcpcd_normalise(txt, deny=deny, noipv4ll=True if static else None)
        open(path, "w").write(new)
        bad = ND.dhcpcd_problems(new, deny)
        S.sh(["ip", "link", "set", nm, "up"])
        rc, o = S.sh(self.svc_cmd("restart", "dhcpcd"), timeout=90)       # the manager rereads the file; a denied port is now left alone
        S.sh(["ip", "-4", "addr", "flush", "dev", nm])                   # the old lease / 169.254 address goes
        if static:
            S.sh(["ip", "addr", "replace", cfg[1], "dev", nm])           # apply right now even if dhcpcd is slow
            if cfg[2]:
                S.sh(["ip", "route", "replace", "default", "via", cfg[2], "dev", nm])
        else:
            end = time.time() + 25
            while time.time() < end and not ND.global_ip(nm)[0]:
                time.sleep(1)
        if v6 == "static":
            S.sh(["ip", "-6", "addr", "replace", v6a, "dev", nm])
        ok, text = self.verify_ip(nm, cfg, bad, rc, o)
        self.say(f"{nm}: {S.nic_ip(nm) or 'no address (yet)'}" + (f"   IPv6 {v6a}" if v6 == "static" else f"   IPv6 {v6}"))
        self.say(("  OK: " if ok else "  NOT DONE: ") + text)
        return ok

    def verify_ip(self, nm, cfg, layout_problems=(), restart_rc=0, restart_out=""):
        """did the address stick? -> (ok, one plain sentence; on failure it names the fix)"""
        for a in re.findall(r"inet (169\.254\.\S+)", S.sh(["ip", "-4", "-o", "addr", "show", "dev", nm])[1]):
            S.sh(["ip", "-4", "addr", "del", a, "dev", nm])               # a self-assigned address is never what we want
        got, ll = ND.global_ip(nm)
        if cfg[0] == "static":
            want = cfg[1]
            if got.split("/")[0] == want.split("/")[0]:
                note = " dhcpcd.conf is in order." if not layout_problems else " But: " + "; ".join(layout_problems) + "."
                return True, f"{nm} has {want}, set in /etc/dhcpcd.conf and on the port." + note
            why = f"{nm} does not have {want} (it has {got or 'no address'})."
            if layout_problems:
                why += " " + "; ".join(layout_problems) + "."
            if restart_rc != 0:
                why += f" The dhcpcd restart failed: {restart_out.strip()[-80:]}."
            return False, why + " Fix: console option 16, then r, repairs it; or check the cable and run option 2 again."
        if got:
            return True, f"{nm} got {got} from DHCP."
        return False, (f"no DHCP answer on {nm} within 25 seconds. Fix: check the cable and that a DHCP server is on that network"
                       + ("; a LAN port normally has a fixed address: use option 2 and answer s." if nm in self.lan_ports() else "."))

    # -- port probes: what answers on each port ------------------------------------------
    _probes = None

    def probe_all(self, nics=None):
        if self._probes is None:
            nics = nics if nics is not None else S.list_nics()
            wired = [n["name"] for n in nics if not n["wifi"] and S.carrier(n["name"])]
            self.say("Checking each cabled port for an upstream DHCP server (about 5 seconds) ...")
            self._probes = ND.probe_ports(wired, 4.0)
        return self._probes

    def probe_note(self, name, probes):
        pr = (probes or {}).get(name)
        if not pr:
            return ""
        if pr.get("error"):
            return f"   upstream DHCP: unknown ({pr['error']})"
        if pr.get("seen"):
            return f"   upstream DHCP: YES ({pr['server']})"
        return "   upstream DHCP: no" + ("  (this box's own DHCP server answered)" if pr.get("ours") else "")

    def role_check(self, wan, lan):
        """warn loudly about swapped cables and offer to swap the roles; returns (wan, lan) or (None, None) to cancel"""
        pr = self._probes or {}
        rows = [{"name": n, "link": S.carrier(n), "upstream": (pr[n]["seen"] if n in pr and not pr[n].get("error") else None),
                 "server": pr.get(n, {}).get("server", ""), "ip": ""} for n in (wan, lan) if n]
        wan_static = wan in ND.static_ifaces(S.read(self.root + "etc/dhcpcd.conf"))
        probs, sug = ND.advise(rows, wan, lan, wan_static=wan_static)
        probs = [x for x in probs if "swapped" in x or "no DHCP server" in x]      # a cable that is simply not plugged in yet is no reason to stop
        if sug.get("wan") and sug["wan"] != wan and not probs:
            self.say(f"  Suggestion: {sug['wan']} has an upstream DHCP server, so it is probably the WAN.")
        if not probs:
            return wan, lan
        self.say("")
        self.say("  *** WARNING ***")
        for x in probs:
            self.say("  " + x)
        if lan and self.yes(f"Swap the roles (WAN={lan}, LAN={wan})?", bool(pr.get(lan, {}).get("seen"))):
            return lan, wan
        if not self.yes("Keep these roles anyway?", False):
            self.say("Nothing was changed.")
            return None, None
        return wan, lan

    # -- 16 network status, repair, support bundle -----------------------------------------
    def role_map(self):
        wan, lan = self.roles()
        m = {n: r for n, r in [(wan, "WAN"), (lan, "LAN")] if n}
        m.update({o: f"OPT{i}" for i, o in enumerate(self.opts(), 1)})
        return m

    def alerts(self):
        """quick plain-word problems for the header (no network probing, no waiting)"""
        out = []
        try:
            if self.p["network_mode"] == "wan-lan":
                roles = self.roles()
                present = {n["name"] for n in S.list_nics()}
                for r, n in zip(("WAN", "LAN"), roles):
                    if n and n not in present:
                        out.append(f"{r} is set to {n}, but this machine has no such port. Option 1 assigns the ports again.")
                if roles[1] and roles[1] in present:
                    ip = S.nic_ip(roles[1])
                    if not ip or ND.is_link_local(ip):
                        out.append(f"The LAN port {roles[1]} has no address, so LAN clients cannot get one from this box.")
                if roles[0] in present and roles[1] in present:
                    st = ND.load_state(self.root + ND.STATE_FILE.lstrip("/"))
                    lan_up = next((r for r in st.get("ports", []) if r["name"] == roles[1] and r.get("upstream")), None)
                    if lan_up:
                        out.append(f"The LAN port {roles[1]} is receiving an upstream DHCP offer: the cables may be swapped.")
            if self.p["network_mode"] == "wan-lan":
                ports = [{"name": n["name"], "link": bool(S.carrier(n["name"])), "ip": S.nic_ip(n["name"])} for n in S.list_nics()]
                out += [x for x in port_problems(self.roles(), self.opts(), ports) if x not in out]
            st = ND.load_state(self.root + ND.STATE_FILE.lstrip("/"))
            out += [x for x in st.get("problems", []) if x not in out]
            bad = ND.dhcpcd_problems(S.read(self.root + "etc/dhcpcd.conf"), self.lan_ports())
            if bad:
                out.append("/etc/dhcpcd.conf: " + bad[0] + ". Option 16, then r, repairs it.")
        except Exception:  # noqa - the header must always draw
            pass
        return out

    def lan_dhcp_state(self):
        """(listening, leases) for the product's LAN DHCP server; leases from the profile's lease_files"""
        rc, o = S.sh("ss -lnu 2>/dev/null")
        listening = bool(re.search(r":67\s", o))
        n = 0
        for lf in self.p.get("lease_files", ["/var/lib/kea/kea-leases4.csv", "/var/lib/misc/dnsmasq.leases"]):
            t = S.read(lf)
            if not t:
                continue
            lines = [x for x in t.splitlines() if x.strip() and not x.startswith(("address,", "#"))]
            n += len(lines)
        return listening, n

    def web_answers(self):
        """does the web UI answer on the management address? -> (ok, text)"""
        import ssl
        import urllib.request
        ip = ""
        for nic in S.list_nics():
            a = S.nic_ip(nic["name"]).split("/")[0]
            if a and not ND.is_link_local(a):
                ip = a
                break
        if not ip:
            return False, "no address to ask"
        url = S.web_url(self.p, ip)
        ctx = ssl.create_default_context()
        ctx.check_hostname, ctx.verify_mode = False, ssl.CERT_NONE
        try:
            r = urllib.request.urlopen(url, timeout=6, context=ctx)
            return True, f"{url} answers ({r.status})"
        except urllib.error.HTTPError as e:
            return True, f"{url} answers ({e.code})"
        except Exception as e:  # noqa
            return False, f"{url} does not answer ({str(e)[:50]})"

    def netstatus(self):
        nics = S.list_nics()
        self.say("Checking the ports (about 5 seconds) ...")
        rows = ND.collect(nics, self.role_map())
        wan, lan = self.roles()
        for r in rows:
            self.say(" " + ND.row_text(r))
        listening = None
        if self.p["network_mode"] == "wan-lan":
            listening, leases = self.lan_dhcp_state()
            self.say(f" LAN DHCP server: {'listening' if listening else 'NOT listening'}, {leases} lease(s) given")
        else:
            ok, t = self.web_answers()
            self.say(f" Web UI: {t}")
        wan_static = wan in ND.static_ifaces(S.read(self.root + "etc/dhcpcd.conf")) if wan else False
        probs, sug = ND.advise(rows, wan, lan, wan_static, listening if self.p["network_mode"] == "wan-lan" else None)
        probs += ["/etc/dhcpcd.conf: " + x + "." for x in ND.dhcpcd_problems(S.read(self.root + "etc/dhcpcd.conf"), self.lan_ports())]
        probs += [x for x in ND.load_state(self.root + ND.STATE_FILE.lstrip("/")).get("problems", []) if x not in probs]
        probs += self.product_findings()
        ND.save_state(rows, probs, self.root + ND.STATE_FILE.lstrip("/"))
        self.say("")
        if probs:
            for x in probs:
                self.say(" PROBLEM: " + x)
        else:
            self.say(" No problem found.")
        self.say("")
        c = self.ask("r = repair now, b = save a support bundle, Enter = back", "").lower()[:1]
        if c == "r":
            self.repair()
        elif c == "b":
            self.bundle()

    def startup_probe(self):
        """once per login (state older than 10 minutes): look for an upstream DHCP server on the WAN/LAN ports so the header can say the
        cables look swapped without anyone opening option 16. Never blocks longer than the probe timeout; never raises."""
        try:
            if self.p["network_mode"] != "wan-lan" or os.geteuid() != 0:
                return
            st = ND.load_state(self.root + ND.STATE_FILE.lstrip("/"), max_age=600)
            if st.get("ports"):
                return
            wan, lan = self.roles()
            names = [n for n in (wan, lan) if n and S.carrier(n)]
            if not names:
                return
            rows = ND.collect([{"name": n, "wifi": False, "mac": ""} for n in names], self.role_map(), probe=True, timeout=3.0)
            ND.save_state(rows, [x for x in ND.load_state(self.root + ND.STATE_FILE.lstrip("/")).get("problems", [])], self.root + ND.STATE_FILE.lstrip("/"))
        except Exception:  # noqa
            pass

    def product_findings(self):
        """what the product's own boot pass / doctor found (profile setup_status_file, JSON: findings[{ok,title,detail,fix}]), plain words"""
        f = self.p.get("setup_status_file")
        try:
            d = json.loads(S.read(self.root + f.lstrip("/"))) if f else {}
        except ValueError:
            return []
        out = []
        for x in d.get("findings", []):
            if not x.get("ok", True):
                out.append(" ".join(y for y in (x.get("title", ""), x.get("detail", ""), ("Fix: " + x["fix"]) if x.get("fix") else "") if y))
        return out

    def repair(self):
        """the same steps the boot pass runs (netfix), then the product's re-apply, then a fresh look"""
        self.say("Repairing: dhcpcd.conf layout, port roles by MAC address, product network apply ...")
        r = netfix.run(self.p, root=self.root, log=lambda x: self.say("  " + x))
        if not (r["changed"] or r["problems"]):
            self.say("  nothing needed fixing in the files")
        if self.p["network_mode"] == "wan-lan":
            for nm in self.lan_ports():                      # a LAN port with a 169.254 address: the static one from dhcpcd.conf goes on it
                want = ND.static_ifaces(S.read(self.root + "etc/dhcpcd.conf")).get(nm)
                got, ll = ND.global_ip(nm)
                if want and (not got or ll and want.split("/")[0] != got.split("/")[0]):
                    S.sh(["ip", "-4", "addr", "flush", "dev", nm])
                    S.sh(["ip", "addr", "replace", want, "dev", nm])
                    self.say(f"  {nm}: set {want} from /etc/dhcpcd.conf")
        S.sh(self.svc_cmd("restart", "dhcpcd"), timeout=90)
        for cmd in self.p.get("repair_cmds", []):
            rc, o = S.sh(list(cmd), timeout=self.RESTART_TIMEOUT)
            self.say(f"  {' '.join(cmd)}: " + ("done" if rc == 0 else "failed: " + o.strip()[-100:]))
        self.reapply()
        time.sleep(2)
        self._probes = None
        ND.save_state([], [], self.root + ND.STATE_FILE.lstrip("/"))
        self.say("Done. Option 16 again shows the result.")

    def bundle(self):
        """one tar.gz under /root: config, dhcpcd.conf, ip/ethtool output, service status, logs; secrets redacted"""
        bc = self.p.get("bundle_cmd")
        if bc:                                   # the product writes the same layout itself (Patronus: patronus doctor --bundle) and prints the path
            rc, o = S.sh(list(bc), timeout=120)
            if rc == 0 and o.strip():
                self.say("Support bundle saved: " + o.strip().splitlines()[-1])
                self.say("Passwords, keys and tokens are blanked in it. Copy it off with scp and send it to support.")
                return
        svc = " ".join(self.p.get("services", []))
        cmds = list(ND.BUNDLE_CMDS) + [("netdiag.txt", "python3 -m liveinst.netdiag")]
        cmds.append(("service-status.txt", f"for s in {svc}; do echo == $s; " + " ".join(self.svc_cmd("status", "$s")) + " 2>&1 | head -12; done"))
        logs = ["/var/log/messages", "/var/log/live-netfix.log"] + [f"/var/log/{self.name}/{x}" for x in
                (os.listdir(f"/var/log/{self.name}") if os.path.isdir(f"/var/log/{self.name}") else [])[:12]]
        try:
            path = ND.make_bundle(self.name, [c for c in self.cfg_paths if not c.endswith(".db")] + ["/etc/live-installer"], cmds, logs)
        except OSError as e:
            self.say(f"Could not write the support bundle: {e}. Free some space under /root and try again.")
            return
        self.say(f"Support bundle saved: {path}")
        self.say("Passwords, keys and tokens are blanked in it. Copy it off with scp and send it to support.")

    def wifi(self, iface):
        nets = S.wifi_scan(iface)
        for i, (ss, sec, sig) in enumerate(nets, 1):
            self.say(f"  {i}) {ss}  [{sec}] {sig}")
        v = self.ask("Network number, or the SSID typed in")
        ssid = nets[int(v) - 1][0] if v.isdigit() and 1 <= int(v) <= len(nets) else v
        if not ssid:
            return
        psk = self.secret("Passphrase (empty for an open network): ")
        ok, info = S.wifi_connect(iface, ssid, psk)
        self.say("connected, " + info if ok else "failed: " + info)
        if ok:
            S.write_wifi_profile("/", ssid, psk)

    # -- 3 reset password --------------------------------------------------------------
    def new_password(self):
        for _ in range(3):
            a = self.secret("New admin password: ")
            if a == "":
                return None
            e = S.password_problem(a, S.read("/etc/hostname"))
            if e:
                self.say(e)
                continue
            if a != self.secret("Confirm: "):
                self.say("The passwords differ.")
                continue
            return a
        return None

    def set_web_password(self, pw):
        """Update admin in the product DB; return 'db' or 'file' (first-boot file when no account exists yet)."""
        if self.db and os.path.exists(self.db):
            import sqlite3
            h = argon2_encode(pw)
            con = sqlite3.connect(self.db, timeout=20)
            try:
                cur = con.execute(f"UPDATE {self.table} SET password_hash=? WHERE username='admin'", (h,))
                con.commit()
                if cur.rowcount:
                    try:
                        con.execute("DELETE FROM sessions")             # log existing sessions out (Horcrux)
                        con.commit()
                    except sqlite3.Error:
                        pass
                    return "db"
            finally:
                con.close()
        self.write_firstboot(pw)
        return "file"

    def write_firstboot(self, pw):
        pf = self.p.get("admin_password_file")
        if not pf:
            raise RuntimeError("this product has no first-boot password file")
        os.makedirs(os.path.dirname(pf), exist_ok=True)
        fd = os.open(pf, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as f:
            f.write(pw + "\n")
        owner = self.p.get("admin_password_owner", "root")
        S.sh(["chown", f"{owner}:{owner}", pf])

    def remove_firstboot_later(self):
        """the first-boot password file must not stay on disk: remove it once the web port listens (detached)"""
        pf = self.p.get("admin_password_file")
        if not pf:
            return
        port = self.p.get("web_port", 443)
        script = (f"n=0; while [ $n -lt 300 ]; do if ss -ltn 2>/dev/null | grep -q ':{port} '; then sleep 5; rm -f {pf}; exit 0; fi; "
                  f"sleep 2; n=$((n+2)); done")
        subprocess.Popen(["sh", "-c", script], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)

    def reset_system_password(self):
        """web_auth = pam: the web UI accounts ARE the system users, so a reset is a chpasswd (sessions of that user are dropped)"""
        import pwd
        users = [u.pw_name for u in pwd.getpwall() if 1000 <= u.pw_uid < 60000 and u.pw_shell not in ("/sbin/nologin", "/usr/sbin/nologin", "/bin/false")]
        self.say("Reset the password of a system user (the web UI and the console use it). Empty input cancels.")
        self.say("Users: " + (", ".join(users) or "(none)"))
        name = self.ask("User name").strip()
        if not name or name not in users:
            self.say("Cancelled." if not name else "No such login user.")
            return
        pw = self.new_password()
        if not pw:
            self.say("Cancelled.")
            return
        rc, o = S.sh(f"printf '%s:%s\\n' {S.shquote(name)} {S.shquote(pw)} | chpasswd")
        if rc == 0:
            self.clear_login_lock(name)
        self.say(f"Password of {name} changed." if rc == 0 else "could not change it: " + o)
        if rc == 0:
            # The web service keeps its own in-memory per-client login throttle (5 failures -> 429 for 15 min, even for the right
            # password). Failed probes before the reset (the old password, a typo) leave the client locked out of the NEW password too
            # (lab patronus-vm console-menu-reset-password "new password -> 429"). Restarting the web service clears it, as the
            # non-PAM reset path already does.
            self.restart_services((self.web,))
        if rc == 0 and self.yes("Use the same password for the root console login?", False):
            rc, o = S.sh(f"printf 'root:%s\\n' {S.shquote(pw)} | chpasswd")
            if rc == 0:
                self.clear_login_lock("root")
            self.say("root console password changed." if rc == 0 else "could not change root: " + o)

    @staticmethod
    def clear_login_lock(name):
        """A reset password must work at once. system-auth's pam_faillock locks a user for 10 min after 3 failed logins in
        15 min (no faillock.conf = the defaults), and a locked user is refused even with the new password; an administrator
        resetting a password expects that lock to be gone too. So clear the user's failure records with pam_faillock's own
        tool (absent on a PAM-less tier, where there is nothing to clear)."""
        if shutil.which("faillock"):
            S.sh(["faillock", "--user", name, "--reset"])

    def reset_password(self):
        if self.p.get("web_auth") == "pam":
            return self.reset_system_password()
        self.say("Reset the web administrator ('admin') password. Empty input cancels.")
        pw = self.new_password()
        if not pw:
            self.say("Cancelled.")
            return
        how = self.set_web_password(pw)
        if how == "file":
            self.say("No admin account exists yet: the password is applied at the next start of the web service.")
            self.restart_services((self.web,))
            self.remove_firstboot_later()
        else:
            self.say("Web admin password changed (existing web sessions were dropped).")
        if self.yes("Use the same password for the root console login?", True):
            rc, o = S.sh(f"printf 'root:%s\\n' {S.shquote(pw)} | chpasswd")
            self.say("root console password changed." if rc == 0 else "could not change root: " + o)

    # -- 4 factory reset ------------------------------------------------------------------------
    def factory_reset(self):
        self.say("RESET TO FACTORY DEFAULTS removes the web UI configuration database (users, settings, rules).")
        self.say("A backup is written to " + self.backup_dir + " first. Network roles and addresses are kept.")
        if self.ask("Type RESET to continue").strip() != "RESET":
            self.say("Cancelled.")
            return
        path = self.make_backup("pre-factory-reset")
        self.say("Backup: " + path)
        pam = self.p.get("web_auth") == "pam"
        pw = None if pam else self.new_password()
        gen = False
        if not pw and not pam:
            import secrets
            pw = secrets.token_urlsafe(18) + "9!"
            gen = True
        if self.web:
            S.sh(self.svc_cmd("stop", self.web), timeout=60)
        for f in self.reset_files():
            try:
                os.remove(f)
            except OSError:
                pass
        self.reapply()
        if not pam:
            self.write_firstboot(pw)
        up = self.start_web()
        if not pam:
            self.remove_firstboot_later()
        self.say("Factory defaults restored; the web service was restarted." if up else
                 "Factory defaults restored, but the web service is NOT listening: check /var/log and run '%s'." % " ".join(self.svc_cmd("restart", self.web)))
        if pam:
            return self.say(f"Sign in to the web UI with your system user (wheel / {self.p.get('web_admin_group', 'horcrux-admin')}); there is no separate web account.")
        self.say("Web admin password: " + (pw + "   (generated - note it now, it is not shown again)" if gen else "the one you just entered"))

    def reapply(self):
        """re-seed / re-apply what depends on the config store (Patronus: firewall + applyd), then fix ownership"""
        for svc in self.p.get("reapply_services", []):
            if initsys.exists(svc, "/", self.init):
                rc, o = self.rc_restart(svc)
                self.say(f"  {svc}: " + ("restarted" if rc == 0 else "restart failed: " + o.strip()[-80:]))
        owner = self.p.get("admin_password_owner", "root")
        if owner != "root" and self.db:
            S.sh(["chown", "-R", f"{owner}:{owner}", os.path.dirname(self.db)])

    def reset_files(self):
        db = self.db
        fs = [db, db + "-wal", db + "-shm", db + "-journal"] if db else []
        return fs + list(self.p.get("factory_reset_files", []))

    # -- 5 / 6 / 8 / 7 -----------------------------------------------------------------------------
    def poweroff(self):
        if self.yes("Power off the system now?"):
            os.sync()
            S.sh(["poweroff"])
            time.sleep(60)

    def reboot(self):
        if self.yes("Reboot the system now?"):
            os.sync()
            S.sh(["reboot"])
            time.sleep(60)

    def ping(self):
        h = self.ask("Host name or IP address to ping")
        if not host_ok(h):
            self.say("Not a valid host name or address.")
            return
        subprocess.run(["ping", "-c", "4", "-W", "2", h])

    def shell(self):
        self.say("Root shell. Type exit to return to the console menu.")
        env = dict(os.environ, CONSOLE_MENU_INNER="1")
        subprocess.run(["/bin/bash", "-l"], env=env)

    # -- backups ------------------------------------------------------------------------------------
    def make_backup(self, tag="manual", dest_dir=None):
        d = dest_dir or self.backup_dir
        os.makedirs(d, mode=0o700, exist_ok=True)
        ts = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
        out = os.path.join(d, f"{self.name}-config-{tag}-{ts}.tar.gz")
        stage = tempfile.mkdtemp(prefix="cfgbak-")
        try:
            with open(os.path.join(stage, "MANIFEST.json"), "w") as f:
                json.dump({"project": self.name, "created": ts, "host": S.read("/etc/hostname"), "format": 1}, f)
            members = []
            for pth in self.cfg_paths:
                if self.db and pth == self.db and os.path.exists(pth):
                    dst = stage + pth
                    os.makedirs(os.path.dirname(dst), exist_ok=True)
                    rc, o = S.sh(["sqlite3", pth, f".backup '{dst}'"], timeout=120)       # consistent copy, service keeps running
                    if rc != 0:
                        shutil.copy2(pth, dst)
                    members.append(pth.lstrip("/"))
                elif os.path.exists(pth):
                    members.append(pth.lstrip("/"))
            with tarfile.open(out, "w:gz", dereference=True) as tf:
                tf.add(os.path.join(stage, "MANIFEST.json"), "MANIFEST.json")
                for m in members:
                    src = os.path.join(stage, m) if os.path.exists(os.path.join(stage, m)) else "/" + m
                    tf.add(src, m)
            os.chmod(out, 0o600)
        finally:
            shutil.rmtree(stage, ignore_errors=True)
        return out

    def backup_cmd(self):
        out = self.make_backup()
        self.say("Backup written: " + out)
        usb = self.usb_mounts()
        if usb and self.yes("Also copy it to a USB stick?", False):
            mnt = usb[0][0] if len(usb) == 1 else usb[int(self.ask("Which one (number)", "1")) - 1][0]
            shutil.copy(out, mnt)
            os.sync()
            self.say(f"copied to {mnt}")
            self.umount_usb()

    def usb_mounts(self):
        """Mount removable/unmounted partitions read-write under /mnt/usb-N; return [(mountpoint, label)]."""
        res = []
        rc, o = S.sh(["lsblk", "-rpno", "NAME,FSTYPE,RM,MOUNTPOINT,LABEL,TYPE"])
        i = 0
        for line in o.splitlines():
            f = line.split(" ")
            if len(f) < 6 or f[5] not in ("part", "disk") or not f[1] or f[1] in ("swap", "LVM2_member", "crypto_LUKS", "zfs_member", "iso9660", "squashfs"):
                continue
            if f[3] or f[2] != "1":
                continue
            i += 1
            mnt = f"/mnt/usb-{i}"
            os.makedirs(mnt, exist_ok=True)
            if S.sh(["mount", f[0], mnt])[0] == 0:
                res.append((mnt, f[4].replace("\\x20", " ") or f[0]))
        return res

    def umount_usb(self):
        for d in os.listdir("/mnt") if os.path.isdir("/mnt") else []:
            if d.startswith("usb-"):
                S.sh(["umount", "/mnt/" + d])

    def find_backups(self):
        found = []
        import glob
        for pat in (f"{self.backup_dir}/*.tar.gz",):
            found += [(f, "local") for f in sorted(glob.glob(pat))]
        for mnt, label in self.usb_mounts():
            for f in sorted(glob.glob(f"{mnt}/*.tar.gz") + glob.glob(f"{mnt}/{self.name}*/*.tar.gz")):
                found.append((f, f"USB {label}"))
        return found

    def check_backup(self, path):
        """Return (ok, message). Only <project>-manifested archives with allowed member paths."""
        try:
            with tarfile.open(path) as tf:
                names = tf.getnames()
                man = json.load(tf.extractfile("MANIFEST.json"))
                if man.get("project") != self.name:
                    return False, f"this backup is for '{man.get('project')}', not {self.name}"
                bad = [n for n in names if not member_allowed(n, self.cfg_paths)]
                if bad:
                    return False, "contains files outside the product's config paths: " + bad[0]
                for m in tf.getmembers():
                    if m.issym() or m.islnk() or m.isdev():
                        return False, "contains a link or device node: " + m.name
        except Exception as e:  # noqa
            return False, f"not a usable backup: {e}"
        return True, "ok"

    def restore(self):
        found = self.find_backups()
        if not found:
            self.say(f"No backups found in {self.backup_dir} or on an attached USB stick (*.tar.gz).")
            return
        for i, (f, src) in enumerate(found, 1):
            self.say(f"  {i}) {os.path.basename(f)}   [{src}]")
        v = self.ask("Backup to restore (number, empty cancels)")
        if not v.isdigit() or not 1 <= int(v) <= len(found):
            self.say("Cancelled.")
            return
        path = found[int(v) - 1][0]
        ok, msg = self.check_backup(path)
        if not ok:
            self.say("Refused: " + msg)
            return
        if self.ask("This REPLACES the current configuration (a backup of it is made first). Type RESTORE").strip() != "RESTORE":
            self.say("Cancelled.")
            return
        self.say("Saved the current configuration as " + self.make_backup("pre-restore"))
        if self.web:
            S.sh(self.svc_cmd("stop", self.web), timeout=60)
        for f in self.reset_files():
            try:
                os.remove(f)
            except OSError:
                pass
        with tarfile.open(path) as tf:
            members = [m for m in tf.getmembers() if m.name != "MANIFEST.json"]
            tf.extractall("/", members=members, filter="tar")
        self.reapply()
        if self.web:
            S.sh(self.svc_cmd("start", self.web), timeout=120)
        self.umount_usb()
        self.say("Configuration restored; web service restarted.")


def mgmt_cli(con, args, out=sys.stdout, nics=None):
    """non-interactive management link tool for the product's API (horcrux-api PUT /api/network/management):
    --mgmt-show prints the recorded layout; --mgmt-apply FILE (or - for stdin) validates a record, writes it for this init and, with
    --live, applies it now. Prints one JSON object; exit 0 = written, 2 = refused (errors listed)."""
    if args[0] == "--mgmt-show":
        m = con.mgmt()
        out.write(json.dumps({"recorded": m is not None, "record": NL.record(m) if m else None}) + "\n")
        return 0
    src = args[1] if len(args) > 1 else "-"
    rec = json.load(sys.stdin if src == "-" else open(src))
    new = NL.from_record(rec, con.p)
    nics = S.list_nics() if nics is None else nics
    errs = NL.problems(new, nics)
    if new.get("mode") == "static":
        for k, fn in (("address", S.cidr_problem), ("gateway", lambda v: S.ip_problem(v, new["address"]) if v else None),
                      ("dns", lambda v: S.dns_problem(v) if v else None)):
            e = fn(new.get(k, ""))
            if e:
                errs.append(f"{k}: {e}")
    if not new["ifaces"]:
        errs.append("interfaces: at least one NIC")
    if errs:
        out.write(json.dumps({"ok": False, "errors": errs}) + "\n")
        return 2
    old = con.mgmt() or NL.ensure({"iface": new["iface"], "ifaces": [new["iface"]], "mode": "dhcp", "address": "", "gateway": "", "dns": ""}, con.p)
    con.out = sys.stderr                    # progress lines; stdout stays one JSON object
    con.write_mgmt(old, new, live="--live" in args)
    out.write(json.dumps({"ok": True, "applied": "--live" in args, "record": NL.record(new)}) + "\n")
    return 0


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    if os.geteuid() != 0:
        print("The console menu must run as root.")
        return 1
    p = S.load_profile()
    if argv and argv[0] in ("--mgmt-show", "--mgmt-apply"):
        return mgmt_cli(Console(p, out=sys.stderr), argv)
    os.environ["CONSOLE_MENU_INNER"] = "1"
    return Console(p).loop()

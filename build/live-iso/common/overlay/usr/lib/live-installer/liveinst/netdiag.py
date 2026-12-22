"""Network redundancy for a fresh box: probe the ports, normalise dhcpcd.conf, explain what is wrong in plain words.

Shared by the guided installer (port roles), the console menu (option 1 probes, option 2 verification, the status/diagnostics
item, repair, support bundle) and `python3 -m liveinst.netdiag` (the same checks from a shell, and what a boot-time pass can call).

Everything that decides something is a pure function (unit tested); the I/O wrappers are thin. No text this module prints carries a
single quote in a command it suggests (a bare console may not be able to type one) and no 169.254 address is ever offered as a URL.
"""
import io
import json
import os
import re
import socket
import struct
import subprocess
import tarfile
import time

LINK_LOCAL = "169.254."
MARK_B = "# BEGIN live-installer-net"
MARK_E = "# END live-installer-net"
SCOPE_RE = re.compile(r"^\s*(interface|ssid|profile|arping)\s")      # a line that opens a per-interface scope in dhcpcd.conf
STATE_FILE = "/run/live-installer/netstate.json"


def sh(cmd, timeout=20):
    try:
        r = subprocess.run(cmd, shell=isinstance(cmd, str), capture_output=True, text=True, timeout=timeout)
        return r.returncode, (r.stdout or "") + (r.stderr or "")
    except Exception as e:  # noqa
        return 1, str(e)


def read(path, default=""):
    try:
        with open(path) as f:
            return f.read().strip()
    except OSError:
        return default


def is_link_local(addr):
    return str(addr or "").startswith(LINK_LOCAL)


# --------------------------------------------------------------------------
# dhcpcd.conf layout
# --------------------------------------------------------------------------
def _scope_start(lines):
    """index of the first line that opens a per-interface scope (moved up over a directly preceding `# BEGIN ...` marker, so a
    console-menu block stays in one piece); len(lines) when the file has no scope"""
    for i, l in enumerate(lines):
        if SCOPE_RE.match(l):
            while i > 0 and lines[i - 1].startswith("# BEGIN "):
                i -= 1
            return i
    return len(lines)


def _deny_names(line):
    return line.split()[1:] if line.strip().startswith("denyinterfaces") else []


def dhcpcd_normalise(text, deny=(), noipv4ll=None):
    """Return dhcpcd.conf text with `noipv4ll` and `denyinterfaces <deny>` in the GLOBAL part (before the first interface scope).

    dhcpcd reads denyinterfaces only outside every `interface` block: a line written after one is silently ignored (the port stays under
    the manager, falls back to 169.254.x and no address you set sticks). So:
      - `denyinterfaces` lines found inside a scope are removed and their names are moved to the global block;
      - our own block (MARK_B..MARK_E, wherever an old build left it) is rebuilt from `deny` + the moved names;
      - `noipv4ll` is global whenever something is denied (or noipv4ll=True); a per-interface `noipv4ll` inside a scope is left alone;
      - the file is otherwise untouched, and normalising twice gives the same text.
    """
    deny = [d for d in dict.fromkeys(str(x).strip() for x in deny) if d]
    lines = text.splitlines()
    out, in_ours = [], False
    for l in lines:                      # 1. drop our own block wherever it sits
        if l.strip() == MARK_B:
            in_ours = True
            continue
        if in_ours:
            if l.strip() == MARK_E:
                in_ours = False
            continue
        out.append(l)
    if in_ours:                          # a BEGIN without END: keep the text that followed, drop only the marker
        out = [l for l in lines if l.strip() != MARK_B]
    start = _scope_start(out)
    glob, scoped = out[:start], out[start:]
    moved, kept = [], []
    for l in scoped:                     # 2. denyinterfaces inside a scope never worked: move the names
        if l.strip().startswith("denyinterfaces"):
            moved += _deny_names(l)
        else:
            kept.append(l)
    names = list(dict.fromkeys(deny + moved))
    have_global_deny = {n for l in glob for n in _deny_names(l)}
    names = [n for n in names if n not in have_global_deny]
    want_nollc = bool(noipv4ll) or bool(names) or bool(have_global_deny & set(deny))
    has_nollc = any(l.strip() == "noipv4ll" for l in glob)
    block = []
    if (want_nollc and not has_nollc) or names:
        block = [MARK_B] + (["noipv4ll"] if want_nollc and not has_nollc else []) + (["denyinterfaces " + " ".join(names)] if names else []) + [MARK_E]
    while glob and not glob[-1].strip() and kept:
        glob.pop()
    res = glob + block + ([""] if (glob or block) and kept and kept[0].strip() else []) + kept
    return "\n".join(res).rstrip("\n") + "\n" if res else ""


def dhcpcd_problems(text, deny=()):
    """what is wrong with the layout (plain words), [] when it is fine"""
    lines = text.splitlines()
    start = _scope_start(lines)
    glob, scoped = lines[:start], lines[start:]
    bad = []
    mis = [n for l in scoped for n in _deny_names(l)]
    if mis:
        bad.append("denyinterfaces for " + " ".join(mis) + " is below an interface block, where dhcpcd ignores it")
    have = {n for l in glob for n in _deny_names(l)}
    miss = [d for d in deny if d not in have]
    if miss:
        bad.append("dhcpcd is not told to leave " + " ".join(miss) + " alone")
    if deny and not any(l.strip() == "noipv4ll" for l in glob):
        bad.append("noipv4ll is not set globally (a port that fails DHCP falls back to 169.254.x)")
    return bad


def static_ifaces(text):
    """{iface: 'address/prefix'} of the `interface X` + `static ip_address=` stanzas"""
    out, cur = {}, None
    for l in text.splitlines():
        m = re.match(r"^\s*interface\s+(\S+)\s*$", l)
        if m:
            cur = m.group(1)
            continue
        if SCOPE_RE.match(l):
            cur = None
        m = re.match(r"^\s*static\s+ip_address=(\S+)", l)
        if m and cur:
            out[cur] = m.group(1)
    return out


# --------------------------------------------------------------------------
# DHCP probe: one DISCOVER on the wire, never a REQUEST (no lease is taken, nothing is configured)
# --------------------------------------------------------------------------
MAGIC = b"\x63\x82\x53\x63"


def _csum(b):
    if len(b) % 2:
        b += b"\0"
    s = sum(struct.unpack("!%dH" % (len(b) // 2), b))
    s = (s >> 16) + (s & 0xFFFF)
    s += s >> 16
    return ~s & 0xFFFF


def build_discover(mac, xid):
    """the BOOTP/DHCP payload of a DISCOVER (broadcast flag set: the server may answer a port that has no address)"""
    mb = bytes.fromhex(mac.replace(":", ""))
    p = struct.pack("!BBBBIHH4s4s4s4s16s64s128s", 1, 1, 6, 0, xid, 0, 0x8000, b"\0" * 4, b"\0" * 4, b"\0" * 4, b"\0" * 4, mb.ljust(16, b"\0"),
                    b"", b"")
    opts = b"\x35\x01\x01" + b"\x37\x04\x01\x03\x06\x33" + b"\xff"
    return p + MAGIC + opts


def frame_discover(mac, xid):
    """Ethernet+IPv4+UDP frame carrying the DISCOVER (0.0.0.0:68 -> 255.255.255.255:67)"""
    pay = build_discover(mac, xid)
    udp = struct.pack("!HHHH", 68, 67, 8 + len(pay), 0) + pay
    ip = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(udp), xid & 0xFFFF, 0, 64, 17, 0, b"\0" * 4, b"\xff" * 4)
    ip = ip[:10] + struct.pack("!H", _csum(ip)) + ip[12:]
    return b"\xff" * 6 + bytes.fromhex(mac.replace(":", "")) + b"\x08\x00" + ip + udp


def parse_offer(frame, xid):
    """an Ethernet frame -> {server, offer, router, lease} when it is a DHCP OFFER/ACK for xid, else None"""
    if len(frame) < 14 + 20 + 8 + 240 or frame[12:14] != b"\x08\x00":
        return None
    ihl = (frame[14] & 0x0F) * 4
    if frame[14 + 9] != 17:
        return None
    u = 14 + ihl
    sport, dport = struct.unpack("!HH", frame[u:u + 4])
    if (sport, dport) != (67, 68):
        return None
    b = frame[u + 8:]
    if len(b) < 240 or b[0] != 2 or struct.unpack("!I", b[4:8])[0] != xid or b[236:240] != MAGIC:
        return None
    opts, i, typ, server, router, lease = b[240:], 0, 0, "", "", 0
    while i < len(opts):
        o = opts[i]
        if o == 255:
            break
        if o == 0:
            i += 1
            continue
        if i + 1 >= len(opts):
            break
        ln = opts[i + 1]
        v = opts[i + 2:i + 2 + ln]
        if o == 53 and v:
            typ = v[0]
        elif o == 54 and ln == 4:
            server = socket.inet_ntoa(v)
        elif o == 3 and ln >= 4:
            router = socket.inet_ntoa(v[:4])
        elif o == 51 and ln == 4:
            lease = struct.unpack("!I", v)[0]
        i += 2 + ln
    if typ not in (2, 5):
        return None
    return {"server": server or socket.inet_ntoa(frame[26:30]), "offer": socket.inet_ntoa(b[16:20]), "router": router, "lease": lease}


def local_ips():
    rc, out = sh(["ip", "-4", "-o", "addr", "show"])
    return set(re.findall(r"inet (\d+\.\d+\.\d+\.\d+)", out))


def probe_dhcp(iface, timeout=4.0, ours=None):
    """Send DISCOVER on `iface` and listen. {seen, server, offer, router, ours, error}. An offer from an address this machine holds is
    OUR OWN DHCP server (the LAN side of a router): reported as ours, never as an upstream."""
    res = {"seen": False, "server": "", "offer": "", "router": "", "ours": False, "error": ""}
    ours = local_ips() if ours is None else ours
    try:
        mac = read(f"/sys/class/net/{iface}/address")
        if not re.match(r"^[0-9a-f:]{17}$", mac):
            res["error"] = "no MAC address"
            return res
        s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(0x0800))
        s.bind((iface, 0))
        s.settimeout(0.5)
        xid = int.from_bytes(os.urandom(4), "big")
        end = time.time() + timeout
        sent = 0.0
        try:
            while time.time() < end:
                if time.time() - sent > 1.5:
                    s.send(frame_discover(mac, xid))
                    sent = time.time()
                try:
                    fr = s.recv(2048)
                except socket.timeout:
                    continue
                o = parse_offer(fr, xid)
                if not o:
                    continue
                res.update(o)
                res["ours"] = o["server"] in ours
                if res["ours"]:
                    continue                  # keep listening: a real upstream may answer too
                res["seen"] = True
                break
        finally:
            s.close()
    except PermissionError:
        res["error"] = "needs root"
    except OSError as e:
        res["error"] = str(e)[:60]
    return res


# --------------------------------------------------------------------------
# link facts
# --------------------------------------------------------------------------
def parse_ethtool(text):
    sp = re.search(r"Speed:\s*(\d+)\s*Mb/s", text)
    du = re.search(r"Duplex:\s*(\w+)", text)
    ln = re.search(r"Link detected:\s*(\w+)", text)
    return {"speed": int(sp.group(1)) if sp else 0, "duplex": du.group(1).lower() if du else "",
            "link": (ln.group(1).lower() == "yes") if ln else None}


def link_facts(name):
    base = f"/sys/class/net/{name}"
    up = read(base + "/carrier") == "1"
    speed, duplex = 0, ""
    if up:
        try:
            speed = max(0, int(read(base + "/speed", "0")))
        except ValueError:
            speed = 0
        duplex = read(base + "/duplex")
        if not speed:
            rc, o = sh(["ethtool", name])
            if rc == 0:
                e = parse_ethtool(o)
                speed, duplex = e["speed"], e["duplex"] or duplex
    return {"link": up, "speed": speed, "duplex": duplex, "mac": read(base + "/address")}


def fmt_speed(f):
    if not f["link"]:
        return "no link"
    if not f["speed"]:
        return "link up"
    return f"{f['speed']} Mb/s" + (f" {f['duplex']}" if f["duplex"] else "")


def addr_text(ip):
    """plain words for an address column: 169.254.x is NOT an address"""
    if not ip:
        return "no address"
    if is_link_local(ip):
        return "no address (only 169.254 self-assigned)"
    return ip


def global_ip(name):
    """the first non-link-local IPv4 address (with prefix) of a port, '' when none; second value: a 169.254 one is present"""
    rc, out = sh(["ip", "-4", "-o", "addr", "show", "dev", name])
    ips = re.findall(r"inet (\S+)", out)
    good = [i for i in ips if not is_link_local(i)]
    return (good[0] if good else ""), any(is_link_local(i) for i in ips)


# --------------------------------------------------------------------------
# judging: pure
# --------------------------------------------------------------------------
def advise(ports, wan, lan, wan_static=False, lan_dhcp_server=None):
    """ports: [{name, link, upstream(bool|None), ip, ...}]. Returns (problems, suggestion) where problems are plain sentences naming the
    fix and suggestion is {"wan": name} or {}. Never auto-acts: a router that swaps its own roles on a guess is worse than one that says so."""
    by = {p["name"]: p for p in ports}
    probs, sug = [], {}
    up = [p["name"] for p in ports if p.get("upstream") and not p.get("wifi")]
    if len(up) == 1:
        sug = {"wan": up[0]}
    w, l = by.get(wan), by.get(lan)
    if l and l.get("upstream"):
        probs.append(f"The LAN port {lan} is getting an address offer from another DHCP server ({l.get('server') or 'unknown'}). "
                     f"That is an upstream network, not your LAN. The cables are probably swapped"
                     + (f": the WAN port {wan} sees no upstream." if w and w.get("link") and not w.get("upstream") and not wan_static else ".")
                     + " Console option 1 assigns the ports again (answer s to swap the roles).")
    if w and wan and not wan_static and w.get("link") and w.get("upstream") is False and not (l and l.get("upstream")):
        probs.append(f"The WAN port {wan} has a link but no DHCP server answers on it. Check the cable to the modem or upstream router.")
    if w and wan and not w.get("link"):
        probs.append(f"The WAN port {wan} has no link (cable out or wrong port).")
    if l and lan and not l.get("link"):
        probs.append(f"The LAN port {lan} has no link (cable out or wrong port).")
    if l and lan and l.get("link") and not l.get("ip"):
        probs.append(f"The LAN port {lan} has no address, so LAN clients cannot get an address from this box. "
                     f"Use console option 2 to set one, or option 16 and then r to repair it.")
    if lan_dhcp_server is False and l and l.get("ip"):
        probs.append("The LAN address is set but the LAN DHCP server is not listening. Console option 16, then r, repairs it.")
    if sug.get("wan") and wan and sug["wan"] != wan and (l and sug["wan"] == lan):
        probs.append(f"Suggestion: {lan} should be the WAN and {wan} the LAN. Use console option 1, then answer s to swap the roles.")
    return probs, sug


# --------------------------------------------------------------------------
# collecting
# --------------------------------------------------------------------------
def probe_ports(names, timeout=4.0, run=None):
    """probe several ports at once -> {name: probe dict} (a thread per port: the wait is one timeout, not N)"""
    import threading
    if not names:
        return {}
    run = run or probe_dhcp
    res, ours = {}, local_ips()

    def one(n):
        res[n] = run(n, timeout, ours) if run is probe_dhcp else run(n)
    ths = [threading.Thread(target=one, args=(n,), daemon=True) for n in names]
    for t in ths:
        t.start()
    for t in ths:
        t.join(timeout + 3)
    for n in names:
        res.setdefault(n, {"seen": False, "server": "", "offer": "", "router": "", "ours": False, "error": "no answer"})
    return res


def collect(nics, roles, probes=None, probe=True, timeout=4.0):
    """one row per NIC: role, link/speed/duplex, mac, address, upstream DHCP. roles = {name: "WAN"|"LAN"|"OPT1"|...}"""
    wired = [n["name"] for n in nics if not n.get("wifi")]
    if probes is None:
        for n in wired:
            sh(["ip", "link", "set", n, "up"])
        time.sleep(1)
        probes = probe_ports([n for n in wired if link_facts(n)["link"]], timeout) if probe else {}
    rows = []
    for n in nics:
        nm = n["name"]
        f = link_facts(nm)
        ip, ll = global_ip(nm)
        pr = probes.get(nm)
        rows.append({"name": nm, "role": roles.get(nm, ""), "wifi": bool(n.get("wifi")), "mac": f["mac"] or n.get("mac", ""), "link": f["link"],
                     "speed": f["speed"], "duplex": f["duplex"], "ip": ip, "link_local": ll,
                     "upstream": (bool(pr["seen"]) if pr and not pr.get("error") else None) if f["link"] else False,
                     "server": (pr or {}).get("server", "") if pr and pr.get("seen") else "", "probe_error": (pr or {}).get("error", "")})
    return rows


def row_text(r, width=10):
    role = f"{r['role']:<5}"
    link = "wifi" if r.get("wifi") else fmt_speed(r)
    up = "" if r.get("wifi") or not r["link"] else ("   upstream DHCP: yes (" + r["server"] + ")" if r.get("upstream") else
                                                     "   upstream DHCP: no" if r.get("upstream") is False else "   upstream DHCP: unknown")
    return f"{role}{r['name']:<{width}}{link:<16}{r['mac']}  {addr_text(r['ip'])}{up}"


def save_state(rows, problems, path=STATE_FILE):
    try:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            json.dump({"time": int(time.time()), "ports": rows, "problems": problems}, f)
    except OSError:
        pass


def load_state(path=STATE_FILE, max_age=6 * 3600):
    try:
        d = json.load(open(path))
        if time.time() - d.get("time", 0) <= max_age:
            return d
    except (OSError, ValueError):
        pass
    return {}


# --------------------------------------------------------------------------
# role re-resolution (NIC names that change after install)
# --------------------------------------------------------------------------
def macs_of(names):
    return {n: read(f"/sys/class/net/{n}/address") for n in names if n}


def remap_roles(recorded, present):
    """recorded = {role: {"name": n, "mac": m}}, present = {name: mac}. Returns ({role: new_name}, [unresolvable roles]). A role whose
    name still has the recorded MAC keeps it; a role whose MAC lives under another name follows the MAC; a recorded MAC that is gone
    is unresolvable (a replaced NIC: the console says so)."""
    by_mac = {m.lower(): n for n, m in present.items() if m}
    out, lost = {}, []
    for role, rec in recorded.items():
        name, mac = rec.get("name", ""), (rec.get("mac") or "").lower()
        if not name:
            continue
        if not mac:
            if name in present:
                out[role] = name
            else:
                lost.append(role)
            continue
        if present.get(name, "").lower() == mac:
            out[role] = name
        elif mac in by_mac:
            out[role] = by_mac[mac]
        else:
            lost.append(role)
    return out, lost


# --------------------------------------------------------------------------
# support bundle: one tar.gz under /root, secrets redacted
# --------------------------------------------------------------------------
SECRET_RE = re.compile(r"(?im)^(\s*[\w.\-]*(?:password|passwd|secret|psk|token|private_?key|passphrase|api_?key|hash|auth_key|preshared)[\w.\-]*\s*[=:]\s*).*$")
SECRET_WPA = re.compile(r'(?im)^(\s*(?:psk|password|wep_key\d?|identity|private_key_passwd)\s*=).*$')


def redact(text):
    text = SECRET_WPA.sub(r"\1<redacted>", text)
    return SECRET_RE.sub(r"\1<redacted>", text)


def bundle_files(cfg_paths):
    """config files worth bundling (text, small): the product config dirs minus databases and keys"""
    out = []
    for p in cfg_paths:
        if os.path.isfile(p):
            out.append(p)
        elif os.path.isdir(p):
            for d, _, fs in os.walk(p):
                for f in fs:
                    fp = os.path.join(d, f)
                    if re.search(r"(\.db|\.sqlite3?|\.key|\.pem|\.p12|\.pfx|id_[a-z0-9]+|shadow|\.gpg)$", f) or os.path.getsize(fp) > 512 * 1024:
                        continue
                    out.append(fp)
    return out


def make_bundle(name, cfg_paths, extra_cmds, log_paths, dest_dir="/root", now=None):
    """write dest_dir/<name>-support-<time>.tar.gz and return its path. Every text member goes through redact()."""
    now = now or time.strftime("%Y%m%d-%H%M%S")
    path = os.path.join(dest_dir, f"{name}-support-{now}.tar.gz")
    members = {}
    for p in bundle_files(cfg_paths) + ["/etc/dhcpcd.conf", "/etc/hostname", "/etc/os-release"] + list(log_paths):
        t = read(p) if os.path.isfile(p) else ""
        if t:
            members["files/" + p.lstrip("/")] = t if p.startswith("/var/log") is False else "\n".join(t.splitlines()[-400:])
    for label, cmd in extra_cmds:
        rc, o = sh(cmd, timeout=30)
        members["cmd/" + label] = o
    os.makedirs(dest_dir, exist_ok=True)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "wb") as raw, tarfile.open(fileobj=raw, mode="w:gz") as tf:
        for n, t in sorted(members.items()):
            b = redact(t).encode("utf-8", "replace")
            ti = tarfile.TarInfo(f"{name}-support-{now}/{n}")
            ti.size, ti.mtime, ti.mode = len(b), int(time.time()), 0o600
            tf.addfile(ti, io.BytesIO(b))
    return path


BUNDLE_CMDS = [("ip-addr.txt", "ip -d addr"), ("ip-route.txt", "ip route; ip -6 route"), ("ip-link.txt", "ip -s link"),
               ("ethtool.txt", "for i in $(ls /sys/class/net); do echo == $i; ethtool $i 2>&1 | head -30; done"),
               ("dhcpcd-processes.txt", "ps ax | grep -i dhcp | grep -v grep"), ("listening.txt", "ss -lntu"),
               ("rc-status.txt", "rc-status -a 2>/dev/null || systemctl list-units --type=service --no-pager 2>/dev/null"),
               ("dmesg-net.txt", "dmesg | grep -iE 'eth|enp|eno|link|dhcp|firmware' | tail -150"),
               ("version.txt", "uname -a; date")]


def main(argv=None):
    """python3 -m liveinst.netdiag [--json]   -> the port table with probes, plain-word problems"""
    import sys
    from . import system as S
    argv = argv if argv is not None else sys.argv[1:]
    nics = S.list_nics()
    rows = collect(nics, {})
    probs, _ = advise(rows, "", "")
    if "--json" in argv:
        print(json.dumps({"ports": rows, "problems": probs}))
    else:
        for r in rows:
            print(row_text(r))
        for p in probs:
            print("!", p)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

"""System probing, validation helpers and the install engine (no UI here)."""
import ipaddress
import json
import os
import re
import shutil
import subprocess
import time

from . import answermatch, arch, hwprofile, incomplete, initsys, luksroot, netdiag, netlayout, netvirt, portageperms, portableswap, secretcheck, sshunlock, testmachine, tpmunlock, updchan, updpolicy, zfsswap

PROC_SYS_KERNEL = "/proc/sys/kernel/"   # tests point it at a temp dir
LOG = "/var/log/live-installer.log"


# --------------------------------------------------------------------------
# small helpers
# --------------------------------------------------------------------------
def fmt_size(n):
    n = float(n)
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if n < 1000 or unit == "TB":
            return f"{n:.0f} {unit}" if unit == "B" else f"{n:.1f} {unit}"
        n /= 1000.0


def sh(cmd, timeout=60):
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


def efi_boot():
    # arm64 / riscv64 have no legacy BIOS: always the UEFI path
    return os.path.isdir("/sys/firmware/efi") or not arch.has_bios()


# --------------------------------------------------------------------------
# profile (per project) - /etc/live-installer/profile.toml
# --------------------------------------------------------------------------
def load_profile(path="/etc/live-installer/profile.toml"):
    import tomllib
    with open(path, "rb") as f:
        p = tomllib.load(f)
    p.setdefault("filesystems", ["xfs", "ext4"])
    p.setdefault("swap_mb", 0)
    p.setdefault("network_mode", "management")
    p.setdefault("services", [])
    p.setdefault("web_scheme", "https")
    p.setdefault("default_hostname", p["name"] + ".localdomain")
    p.setdefault("web_port", 443)   # the standard HTTPS port; a profile sets another one only deliberately
    p.setdefault("config_paths", [f"/etc/{p['name']}"])
    return p


# --------------------------------------------------------------------------
# validation
# --------------------------------------------------------------------------
COMMON_BAD = {"password", "passw0rd", "123456", "12345678", "qwerty", "letmein", "admin", "administrator",
              "changeme", "horcrux", "patronus", "welcome", "iloveyou", "root", "toor"}


def password_problem(pw, hostname="", min_len=12):
    """Return None when acceptable, else a sentence."""
    if len(pw) < min_len:
        return f"Password must be at least {min_len} characters ({len(pw)} so far)."
    low = pw.lower()
    for bad in COMMON_BAD:
        if bad in low and len(pw) < 20:
            return f"Password contains the guessable word '{bad}'."
    if len(set(pw)) < 5:
        return "Password uses too few different characters."
    classes = sum(bool(re.search(p, pw)) for p in (r"[a-z]", r"[A-Z]", r"[0-9]", r"[^A-Za-z0-9]"))
    if classes < 3 and len(pw) < 20:
        return "Mix at least 3 of: lower case, upper case, digits, symbols (or use 20+ characters)."
    seq = "abcdefghijklmnopqrstuvwxyz0123456789"
    if any(seq[i:i + 6] in low for i in range(len(seq) - 5)):
        return "Password contains a long keyboard/alphabet sequence."
    h = hostname.split(".")[0].lower()
    if h and len(h) >= 4 and h in low:
        return "Password must not contain the host name."
    return None


def password_strength(pw):
    score = min(len(pw), 20) * 3
    score += 8 * sum(bool(re.search(p, pw)) for p in (r"[a-z]", r"[A-Z]", r"[0-9]", r"[^A-Za-z0-9]"))
    score = min(score, 100)
    word = "weak" if score < 60 else "ok" if score < 80 else "strong"
    return f"{word} ({score}/100)"


def password_hint(pw):
    """non-blocking warning for a password that looks typed with Caps Lock on or that a console may not be able to type again (installer QA H-07).
    A serial/SSH terminal cannot see the Caps Lock key, so the only signal is the text itself."""
    if not pw:
        return ""
    if any(ord(ch) > 127 for ch in pw):
        return "Non-ASCII characters: the boot-time prompts and a serial console may use another layout. Prefer plain ASCII."
    letters = [ch for ch in pw if ch.isalpha()]
    if len(letters) >= 4 and not any(ch.islower() for ch in letters):
        return "No lower-case letters: is Caps Lock on? Passwords are case-sensitive."
    return ""


GENERIC_HOSTNAMES = {"surface-pro", "surface", "localhost", "gentoo", "ubuntu", "debian"}


def hostname_problem(h):
    """per-machine installs must carry the owner's chosen name (Harry Potter places for his machines), never an image default"""
    if h and h.split(".")[0] in GENERIC_HOSTNAMES:
        return f"'{h.split('.')[0]}' is a generic default, not this machine's name: use the name the owner chose for it."
    if not h or len(h) > 253:
        return "Enter a host name (FQDN preferred, e.g. node1.example.com)."
    for label in h.split("."):
        if not re.fullmatch(r"[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?", label):
            return "Use lower-case letters, digits and '-' in each dot-separated label."
    return None


def _unusable_address_problem(a):
    """addresses a tired admin types by mistake that can never be a host's own address (QA 2026-12-18: 169.254.5.5/16 was accepted as the
    management address, the same dead address a real user ended up with after DHCP failed)"""
    if a.is_link_local:
        return "169.254.x.x is the self-assigned 'no DHCP answered' range and is not reachable. Use a real address from your network."
    if a.is_loopback or a.is_multicast or a.is_unspecified or a.is_reserved:
        return f"{a} cannot be a host address. Use an address from your own network."
    return None


def cidr_problem(v):
    v = v if v is not None else ""
    if v != v.strip():
        return "Remove the space before or after the address."
    if "/" not in v:
        return f"Add the prefix length after the address, for example {v or '192.168.1.10'}/24 (the /24 is the netmask)."
    if re.search(r"/\d+\.\d+\.\d+\.\d+$", v):
        return "Write the netmask as a prefix length, for example /24 instead of /255.255.255.0."
    try:
        i = ipaddress.ip_interface(v)
    except ValueError:
        return "Use CIDR notation, e.g. 192.168.1.10/24"
    if i.version != 4:
        return "Only IPv4 static addresses are supported here."
    bad = _unusable_address_problem(i.ip)
    if bad:
        return bad
    if i.network.prefixlen > 30:
        return "Prefix length must be 30 or smaller."
    if i.network.prefixlen < 8:
        return "Prefix length must be 8 or larger (a /24 is typical); a very short prefix would send all traffic to this port."
    if i.ip == i.network.network_address or i.ip == i.network.broadcast_address:
        return "That is the network/broadcast address."
    return None


def ip_problem(v, inside=None):
    try:
        a = ipaddress.ip_address(v)
    except ValueError:
        return "Not a valid IP address."
    if inside:
        try:
            iface = ipaddress.ip_interface(inside)
        except ValueError:
            return None
        if a not in iface.network:
            return f"Gateway must be inside {iface.network}."
        if a == iface.ip:
            return "The gateway cannot be this machine's own address: enter the router's address."
        if a == iface.network.network_address or a == iface.network.broadcast_address:
            return f"{a} is the network/broadcast address, not a router. Enter the router's address."
    return None


def dns_problem(v):
    for part in re.split(r"[\s,]+", v.strip()):
        if part and ip_problem(part):
            return f"'{part}' is not a valid IP address."
    return None if v.strip() else "Enter at least one DNS server."


def email_problem(v):
    return None if re.fullmatch(r"[^@\s]+@[^@\s]+\.[^@\s]+", v or "") else "Enter an e-mail address like admin@example.com"


def ssh_key_problem(v):
    v = (v or "").strip()
    if not v:
        return None
    lines = [l for l in v.splitlines() if l.strip() and not l.startswith("#")]
    for l in lines:
        if not re.match(r"^(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp\d+|sk-ssh-ed25519@openssh\.com|sk-ecdsa-sha2-nistp256@openssh\.com) [A-Za-z0-9+/=]+( .*)?$", l.strip()):
            return "Not an OpenSSH public key line (ssh-ed25519 AAAA... comment)."
        rc, _o = sh(f"echo {shquote(l.strip())} | ssh-keygen -l -f /dev/stdin")
        if rc != 0:
            return "ssh-keygen rejects this public key."
    return None


def shquote(s):
    return "'" + s.replace("'", "'\\''") + "'"


def crypt_hash_problem(h):
    if not re.fullmatch(r"\$(6|5|y|2[aby])\$[^:\s]+", h or ""):
        return "root_password_hash must be a crypt hash ($6$..., $y$..., $5$... or $2b$...), never a plain password"
    return None


# --------------------------------------------------------------------------
# hardware probing
# --------------------------------------------------------------------------
def live_disk_name():
    dev = os.path.realpath("/run/initramfs/livedev") if os.path.exists("/run/initramfs/livedev") else ""
    if not dev:
        rc, out = sh("findmnt -no SOURCE /run/initramfs/live 2>/dev/null")
        dev = out.strip() if rc == 0 else ""
    if not dev:
        return ""
    rc, out = sh(["lsblk", "-no", "PKNAME", dev])
    pk = out.strip().splitlines()[0] if rc == 0 and out.strip() else ""
    return pk or os.path.basename(dev)


def list_disks(include_live=False):
    rc, out = sh(["lsblk", "-J", "-b", "-o", "NAME,PATH,MODEL,SIZE,TYPE,RM,TRAN,ROTA,FSTYPE,LABEL,PARTLABEL"])
    if rc != 0:
        return []
    live = live_disk_name()
    disks = []
    list_disks.too_small = []
    for d in json.loads(out).get("blockdevices", []):
        if d.get("type") != "disk" or d["name"].startswith(("loop", "ram", "zram", "sr", "fd", "nbd")):
            continue
        if int(d.get("size") or 0) < 2 * 1000**3:
            if d["name"] != live:             # a disk that is not offered says so (QA P-10: a 1 GB disk next to a 20 GB one vanished silently)
                list_disks.too_small.append(f"{d.get('path') or '/dev/' + d['name']} ({fmt_size(int(d.get('size') or 0))})")
            continue
        if d["name"] == live and not include_live:
            continue
        tran = (d.get("tran") or "").lower()
        if d["name"].startswith("nvme"):
            kind = "NVMe"
        elif d["name"].startswith("mmcblk"):
            kind = "eMMC"
        elif tran == "usb":
            kind = "USB"
        elif str(d.get("rota")) in ("1", "True", "true"):
            kind = "HDD"
        else:
            kind = "SSD"
        parts = []
        for c in d.get("children") or []:
            parts.append({"path": c.get("path") or "/dev/" + c["name"], "size": int(c.get("size") or 0),
                          "fstype": c.get("fstype") or "", "label": c.get("label") or "",
                          "partlabel": c.get("partlabel") or ""})
        if not parts and d.get("fstype"):
            # a file system (or LUKS / RAID / LVM / ZFS member) written straight onto the whole disk has no partition table: it used to be shown as
            # "no partitions - looks empty" right above the ERASE prompt (installer QA 2026-12-18)
            parts.append({"path": d.get("path") or "/dev/" + d["name"], "size": int(d.get("size") or 0), "fstype": d["fstype"],
                          "label": d.get("label") or "", "partlabel": "(whole disk, no partition table)"})
        model = (d.get("model") or "").strip() or "(unknown model)"
        disks.append({"path": d.get("path") or "/dev/" + d["name"], "name": d["name"], "size": int(d.get("size") or 0),
                      "model": model, "kind": kind, "removable": str(d.get("rm")) in ("1", "True", "true"),
                      "parts": parts, "interrupted": incomplete.is_interrupted(d.get("path") or "/dev/" + d["name"])})
    return disks


list_disks.too_small = []


def too_small_note():
    """one sentence naming the disks list_disks() left out for being under 2 GB ('' when none)"""
    t = getattr(list_disks, "too_small", [])
    return ("Not offered, smaller than 2 GB: " + ", ".join(t) + ".") if t else ""


NIC_SKIP = ("lo", "veth", "docker", "br-", "virbr", "bond", "dummy", "sit", "tun", "tap", "ifb", "gre", "wg")


def list_nics():
    nics = []
    for n in sorted(os.listdir("/sys/class/net")):
        if n.startswith(NIC_SKIP):
            continue
        base = f"/sys/class/net/{n}"
        if not os.path.exists(base + "/device"):
            continue
        wifi = os.path.isdir(base + "/wireless") or os.path.isdir(base + "/phy80211")
        drv = os.path.basename(os.path.realpath(base + "/device/driver")) if os.path.exists(base + "/device/driver") else ""
        rc, props = sh(f"udevadm info -q property -p {base}")
        model = ""
        for key in ("ID_MODEL_FROM_DATABASE", "ID_MODEL_ENC"):
            m = re.search(rf"^{key}=(.*)$", props, re.M)
            if m:
                model = m.group(1).replace("\\x20", " ")
                break
        nics.append({"name": n, "mac": read(base + "/address"), "wifi": wifi, "driver": drv, "model": model})
    return nics


def bring_up(nics):
    for n in nics:
        if not n["wifi"]:
            sh(["ip", "link", "set", n["name"], "up"])


def carrier(name):
    return read(f"/sys/class/net/{name}/carrier") == "1"


def nic_ip(name):
    rc, out = sh(["ip", "-4", "-o", "addr", "show", "dev", name])
    ips = re.findall(r"inet (\S+)", out)
    return next((ip for ip in ips if not ip.startswith("169.254.")), ips[0] if ips else "")


def nic_line(n):
    kind = "Wi-Fi" if n["wifi"] else ("link UP" if carrier(n["name"]) else "no link")
    ip = nic_ip(n["name"])
    return f"{n['name']:<10} {n['mac']}  {kind:<8} {n['driver']:<10} {n['model'][:24]}" + (f"  {ip}" if ip else "")


def detect_link_change(names, timeout=45, tick=None):
    """OPNsense-style assignment: wait until one NIC's carrier flips; return its name."""
    base = {n: carrier(n) for n in names}
    end = time.time() + timeout
    while time.time() < end:
        for n in names:
            if carrier(n) != base[n]:
                return n
        if tick:
            tick(int(end - time.time()))
        time.sleep(0.5)
    return None


WPA_CONF = "etc/wpa_supplicant/wpa_supplicant.conf"
WPA_CONF_HEAD = "# written by live-installer; wpa_supplicant (started by dhcpcd on a Wi-Fi interface) reads it. wpa_cli can edit it (update_config=1)\nctrl_interface=DIR=/run/wpa_supplicant GROUP=wheel\nupdate_config=1\n"


def wpa_cli(iface, *args, timeout=15):
    return sh(["wpa_cli", "-i", iface] + list(args), timeout=timeout)


def wpa_security(flags):
    """wpa_supplicant scan flags ('[WPA2-PSK-CCMP][ESS]') -> the short label the Wi-Fi screens show"""
    if "EAP" in flags:
        return "8021x"
    if "SAE" in flags and "PSK" not in flags:
        return "sae"
    if "WPA" in flags or "RSN" in flags:
        return "psk"
    if "WEP" in flags:
        return "wep"
    return "open"


def parse_scan_results(out):
    """wpa_cli scan_results (bssid / frequency / signal level / flags / ssid, tab separated) -> [(ssid, security, '***')] strongest first, one row per SSID"""
    best = {}
    for line in out.splitlines():
        p = line.split("\t")
        if len(p) < 5 or not re.fullmatch(r"[0-9a-fA-F:]{17}", p[0]):
            continue
        ssid = p[4].strip()
        if not ssid or "\\x00" in ssid:       # hidden networks
            continue
        try:
            dbm = int(p[2])
        except ValueError:
            dbm = -100
        if ssid not in best or dbm > best[ssid][0]:
            best[ssid] = (dbm, wpa_security(p[3]))
    return [(ssid, sec, "*" * max(1, min(4, (dbm + 100) // 15))) for ssid, (dbm, sec) in sorted(best.items(), key=lambda kv: -kv[1][0])]


def wifi_scan(iface):
    """networks around, through wpa_supplicant (dhcpcd starts it on the Wi-Fi interface; started here when it is not running yet)"""
    ensure_supplicant(iface)
    wpa_cli(iface, "scan")
    time.sleep(4)
    rc, out = wpa_cli(iface, "scan_results")
    return parse_scan_results(out)


def ensure_supplicant(iface):
    """wpa_supplicant on iface: normally started by dhcpcd's wpa_supplicant hook; started here when that has not happened"""
    if os.path.exists(f"/run/wpa_supplicant/{iface}"):
        return
    conf = "/" + WPA_CONF
    if not os.path.exists(conf):
        os.makedirs(os.path.dirname(conf), exist_ok=True)
        open(conf, "w").write(WPA_CONF_HEAD)
    sh(["wpa_supplicant", "-B", "-i", iface, "-c", conf])
    for _ in range(10):
        if os.path.exists(f"/run/wpa_supplicant/{iface}"):
            return
        time.sleep(0.5)


def _wpa_quote(v):
    return '"' + v.replace("\\", "\\\\").replace('"', '\\"') + '"'


def wpa_network_block(ssid, psk):
    """one wpa_supplicant.conf network block (WPA2/WPA3 personal, or open when psk is empty); the passphrase is hashed by wpa_passphrase when available"""
    if not psk:
        return "\nnetwork={\n\tssid=%s\n\tkey_mgmt=NONE\n}\n" % _wpa_quote(ssid)
    return "\nnetwork={\n\tssid=%s\n\tpsk=%s\n\tkey_mgmt=WPA-PSK SAE\n\tieee80211w=1\n}\n" % (_wpa_quote(ssid), _wpa_quote(psk))


def write_wifi_profile(root, ssid, psk):
    """wpa_supplicant network for the installed/running system (root = target dir, '/' on the live/installed system): a block in
    /etc/wpa_supplicant/wpa_supplicant.conf, mode 0600. An SSID that is already in the file is kept (never duplicated)."""
    path = os.path.join(root, WPA_CONF)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    cur = open(path).read() if os.path.exists(path) else WPA_CONF_HEAD
    if "ssid=" + _wpa_quote(ssid) not in cur:
        cur = cur.rstrip("\n") + "\n" + wpa_network_block(ssid, psk)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        f.write(cur)
    return path


def write_nm_wifi_profile(root, ssid, psk):
    """NetworkManager keyfile for the installed system. No `interface-name`: the installed system names the NIC differently
    from the live stick (a pinned name left the profile dead on hogshead). Mode 0600 or NM ignores the file."""
    import uuid
    d = os.path.join(root, "etc/NetworkManager/system-connections")
    os.makedirs(d, exist_ok=True)
    path = os.path.join(d, re.sub(r"[^A-Za-z0-9._-]", "_", ssid) + ".nmconnection")
    txt = ("[connection]\nid=%s\nuuid=%s\ntype=wifi\nautoconnect=true\n\n[wifi]\nmode=infrastructure\nssid=%s\n\n" % (ssid, uuid.uuid4(), ssid)
           + ("[wifi-security]\nkey-mgmt=wpa-psk\npsk=%s\n\n" % psk if psk else "")
           + "[ipv4]\nmethod=auto\n\n[ipv6]\nmethod=auto\n")
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        f.write(txt)
    return path


def write_nm_wired_dhcp_profile(root):
    """NetworkManager keyfile: DHCP on ANY wired adapter, whenever one shows up (no interface-name, lowest priority, so a specific profile wins).
    A one-port machine is installed with NO network card (madammalkins 2026-12-08: the live system had none to carry over) and its USB adapter
    is plugged in later: NetworkManager's own default profile for it came up as ipv4.method=link-local (169.254.x.x), the installed system was
    never reachable. Mode 0600 or NM ignores the file."""
    import uuid
    d = os.path.join(root, "etc/NetworkManager/system-connections")
    os.makedirs(d, exist_ok=True)
    path = os.path.join(d, "horcrux-wired-dhcp.nmconnection")
    txt = ("[connection]\nid=Wired (DHCP, any adapter)\nuuid=%s\ntype=ethernet\nautoconnect=true\nautoconnect-priority=-10\n\n[ethernet]\n\n"
           "[ipv4]\nmethod=auto\n\n[ipv6]\nmethod=auto\n" % uuid.uuid4())
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        f.write(txt)
    return path


def has_nm_ethernet_profile(root):
    d = os.path.join(root, "etc/NetworkManager/system-connections")
    for f in (os.listdir(d) if os.path.isdir(d) else []):
        try:
            if re.search(r"(?m)^type=ethernet\s*$", open(os.path.join(d, f)).read()):
                return True
        except OSError:
            pass
    return False


def strip_pinned_interfaces(root):
    """drop `interface-name=` lines from every NM profile under root (carried-over profiles)"""
    d = os.path.join(root, "etc/NetworkManager/system-connections")
    n = 0
    for f in (os.listdir(d) if os.path.isdir(d) else []):
        p = os.path.join(d, f)
        t = open(p).read()
        t2 = re.sub(r"(?m)^interface-name=.*\n", "", t)
        if t2 != t:
            open(p, "w").write(t2)
            n += 1
    return n


def nm_wifi_networks(directory):
    """(ssid, psk) of every Wi-Fi profile in a NetworkManager system-connections directory (psk '' = open network).
    802.1x/enterprise profiles and anything without a readable SSID are skipped."""
    import configparser
    out = []
    if not os.path.isdir(directory):
        return out
    for fn in sorted(os.listdir(directory)):
        if not fn.endswith(".nmconnection"):
            continue
        cp = configparser.RawConfigParser(strict=False, interpolation=None)
        try:
            cp.read(os.path.join(directory, fn))
        except (configparser.Error, OSError, UnicodeDecodeError):
            continue
        if cp.get("connection", "type", fallback="") not in ("wifi", "802-11-wireless"):
            continue
        ssid = cp.get("wifi", "ssid", fallback="") or cp.get("802-11-wireless", "ssid", fallback="")
        if not ssid:
            continue
        key_mgmt = cp.get("wifi-security", "key-mgmt", fallback="")
        if key_mgmt in ("wpa-eap", "ieee8021x"):
            continue
        out.append((ssid, cp.get("wifi-security", "psk", fallback="")))
    return out


def carry_wifi_to_wpa_supplicant(root, sources=("/etc/NetworkManager/system-connections",)):
    """NetworkManager's Wi-Fi backend is wpa_supplicant, which autoconnects any NetworkManager keyfile on its own (the old iwd backend needed a second
    /var/lib/iwd file per network). Make sure every Wi-Fi profile joined on the live system (nmtui, GNOME) or carried over is a mode-0600 keyfile in the
    target (copied when the target lacks it, never overwriting one that exists) without the live system's `interface-name=` pin (the installed system
    names its Wi-Fi device differently, hogshead 2026-10-30). Enterprise (802.1x) profiles are copied too: NetworkManager and wpa_supplicant handle them.
    Returns the keyfiles copied into the target."""
    d = os.path.join(root, "etc/NetworkManager/system-connections")
    copied = []
    for src in sources:
        if not os.path.isdir(src) or os.path.realpath(src) == os.path.realpath(d):
            continue
        for fn in sorted(os.listdir(src)):
            p = os.path.join(src, fn)
            dst = os.path.join(d, fn)
            if not fn.endswith(".nmconnection") or not os.path.isfile(p) or os.path.exists(dst):
                continue
            try:
                txt = open(p).read()
            except (OSError, UnicodeDecodeError):
                continue
            if not re.search(r"(?m)^type=(wifi|802-11-wireless)\s*$", txt):
                continue
            os.makedirs(d, exist_ok=True)
            fd = os.open(dst, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
            with os.fdopen(fd, "w") as f:
                f.write(txt)
            copied.append(dst)
    strip_pinned_interfaces(root)
    return copied


def wifi_connect(iface, ssid, psk):
    """join a network through wpa_supplicant (wpa_cli), then wait for the DHCP address (dhcpcd; asked once when it has not reacted)"""
    ensure_supplicant(iface)
    rc, out = wpa_cli(iface, "add_network")
    nid = (out.strip().splitlines() or ["x"])[-1]
    if not nid.isdigit():
        return False, "wpa_supplicant is not answering on " + iface
    steps = [("set_network", nid, "ssid", _wpa_quote(ssid))]
    steps += [("set_network", nid, "psk", _wpa_quote(psk)), ("set_network", nid, "key_mgmt", "WPA-PSK")] if psk else [("set_network", nid, "key_mgmt", "NONE")]
    steps += [("enable_network", nid), ("select_network", nid)]
    for st in steps:
        rc, out = wpa_cli(iface, *st)
        if "FAIL" in out:
            wpa_cli(iface, "remove_network", nid)
            return False, f"wpa_supplicant refused {st[0]}"
    wpa_cli(iface, "save_config")
    end = time.time() + 30
    asked = False
    while time.time() < end:
        if nic_ip(iface):
            return True, nic_ip(iface)
        if not asked and time.time() > end - 20:
            sh(["dhcpcd", "-n", iface])
            asked = True
        time.sleep(1)
    rc, out = wpa_cli(iface, "status")
    return False, out.strip()[-200:]


def keymaps():
    found = set()
    for root, _d, files in os.walk("/usr/share/keymaps"):
        for f in files:
            if f.endswith((".map.gz", ".map")):
                found.add(f.split(".map")[0])
    pref = ["us", "uk", "de", "fr", "es", "it", "se", "no", "dk", "fi", "pt-latin1", "br-abnt2", "dvorak", "colemak", "us-acentos"]
    out = [k for k in pref if k in found]
    out += sorted(found - set(out))
    return out or ["us"]


def timezones():
    zs = []
    tab = "/usr/share/zoneinfo/zone1970.tab"
    if os.path.exists(tab):
        for l in open(tab):
            if not l.startswith("#") and l.strip():
                zs.append(l.split("\t")[2])
    else:
        for root, _d, files in os.walk("/usr/share/zoneinfo"):
            for f in files:
                p = os.path.relpath(os.path.join(root, f), "/usr/share/zoneinfo")
                if "/" in p and not p.startswith(("posix", "right", "Etc")):
                    zs.append(p)
    zs = sorted(set(zs))
    return ["UTC"] + zs


LOCALES = [("en_US.UTF-8", "English (United States)"), ("en_GB.UTF-8", "English (United Kingdom)"),
           ("de_DE.UTF-8", "Deutsch"), ("fr_FR.UTF-8", "Francais"), ("es_ES.UTF-8", "Espanol"),
           ("it_IT.UTF-8", "Italiano"), ("pt_BR.UTF-8", "Portugues (Brasil)"), ("nl_NL.UTF-8", "Nederlands"),
           ("sv_SE.UTF-8", "Svenska"), ("pl_PL.UTF-8", "Polski"), ("ru_RU.UTF-8", "Russian"),
           ("ja_JP.UTF-8", "Japanese"), ("zh_CN.UTF-8", "Chinese (Simplified)")]


def apply_live_keymap(km):
    sh(["loadkeys", km], timeout=15)


def mem_mb():
    m = re.search(r"MemTotal:\s+(\d+)", read("/proc/meminfo"))
    return int(m.group(1)) // 1024 if m else 0


def large_screen():
    try:
        w = int(read("/sys/class/graphics/fb0/virtual_size").split(",")[0])
        return w >= 1600
    except (ValueError, IndexError):
        return False


# --------------------------------------------------------------------------
# answer-file location
# --------------------------------------------------------------------------
SQUASHFS_CANDIDATES = ("/run/initramfs/live/LiveOS/squashfs.img", "/run/initramfs/squashfs.img", "/run/initramfs/squashed.img", "/cdrom/LiveOS/squashfs.img")


ANSWERS_MNT = "/run/answers-media"       # where the answers volume is mounted (the answer file's profile source points here)
ANSWERS_COPY = "/run/live-installer-answers.toml"


def find_answer_file(proj, cmdline):
    """kernel arg <proj>.answers=URL | path, else a volume labelled <PROJ>-ANSWERS holding answer.toml"""
    m = re.search(rf"{proj}\.answers=(\S+)", cmdline)
    if m:
        src = m.group(1)
        dst = "/run/live-installer-answers.toml"
        if src.startswith(("http://", "https://")):
            from . import machineprofile
            # a bad minute on the line must not end the unattended install before it began: waits with growing pauses, no time limit (skip/cancel
            # files in /run/horcrux-download); a file shorter than the server announced counts as a failed try
            machineprofile._download(src, dst, None, 30, log=lambda l: print(l, flush=True))
            return dst
        if os.path.exists(src):
            return src
    label = f"{proj.upper()}-ANSWERS"
    for _ in range(15):          # USB media can take a few seconds to appear
        rc, dev = sh(["blkid", "-L", label])
        if rc == 0 and dev.strip():
            mnt = ANSWERS_MNT
            os.makedirs(mnt, exist_ok=True)
            if sh(["mount", "-o", "ro", dev.strip(), mnt])[0] == 0 or os.path.ismount(mnt):
                # one medium for several machines (machines/<name>/answer.toml + [match]) or an answer file with [match]: pick THIS machine's
                # entry; any other machine is refused here, before anything is written (answermatch.py)
                try:
                    sel = answermatch.select(mnt)
                except (answermatch.Refused, answermatch.AlreadyInstalled):
                    sh(["umount", mnt])
                    raise
                cands = [sel.answer] if sel else [os.path.join(mnt, n) for n in ("answer.toml", "answers.toml")]
                for p in cands:
                    if os.path.exists(p):
                        shutil.copy(p, ANSWERS_COPY)
                        try:
                            os.chmod(ANSWERS_COPY, 0o600)          # it may hold the disk passphrase and password hashes
                        except OSError:
                            pass
                        if sel and (sel.rel or sel.media() or "match" in sel.answers):
                            try:
                                answermatch.remember(dev.strip(), sel)   # for [media] consume after the install
                            except OSError as e:
                                print(f"AUTOINSTALL-MATCH cannot record the selected entry ({e}): it will not be consumed", flush=True)
                        # the answer file points at the volume's machine-profile bundle (source = "/run/answers-media/profile"): keep a
                        # copy of it where that path still resolves once the volume is unmounted
                        staged = None
                        prof = sel.profile if sel else os.path.join(mnt, "profile")
                        if os.path.isdir(prof):
                            staged = mnt + ".profile"
                            shutil.rmtree(staged, ignore_errors=True)
                            shutil.copytree(prof, staged)
                        # the volume may sit on the TARGET disk: a mounted partition keeps the kernel from re-reading the new partition table
                        sh(["umount", mnt])
                        if staged:
                            if os.path.ismount(mnt):
                                shutil.rmtree(staged, ignore_errors=True)    # still mounted: the bundle is readable in place
                            else:
                                os.makedirs(mnt, exist_ok=True)
                                shutil.rmtree(os.path.join(mnt, "profile"), ignore_errors=True)   # an earlier lookup (live sshd) left one
                                shutil.move(staged, os.path.join(mnt, "profile"))
                        return ANSWERS_COPY
        time.sleep(2)
    return None


# --------------------------------------------------------------------------
# config model shared by the TUI and the answer file
# --------------------------------------------------------------------------
def zfs_available():
    """can this live system use ZFS (module built for the running kernel + userland)? LIVEINST_ZFS=0|1 overrides (dev/dry-run, tests)"""
    env = os.environ.get("LIVEINST_ZFS")
    if env in ("0", "1"):
        return env == "1"
    if os.path.isdir("/sys/module/zfs"):
        return True
    return shutil.which("zpool") is not None and subprocess.run(["modinfo", "-n", "zfs"], capture_output=True).returncode == 0


def _default_fs(profile):
    """ZFS by default; XFS (+LUKS) fallback when RAM < 8 GB / no ZFS module / image without ZFS. Never ext4 (hwprofile.choose_fs)"""
    hw_p, _m = hwprofile.detect()
    return hwprofile.choose_fs(profile.get("filesystems", ["xfs"]), mem_mb(), hw_p, zfs_available())


def default_config(profile):
    fs, fs_why = _default_fs(profile)
    c = _default_config(profile, fs, fs_why)
    from . import updchan
    c["update_channel"] = updchan.default(profile)
    updpolicy.defaults(c, profile)
    netvirt.defaults(c)
    netlayout.ensure(c["mgmt"], profile)    # bond / VLAN keys of the management link (one untagged NIC by default)
    apply_encryption_policy(profile, c)
    return c


def apply_encryption_policy(profile, c, tpm_ok=None, sb=None):
    """profile encryption = \"tpm-or-none\" (appliances): ZFS is encrypted only when a working TPM 2.0 can unlock it unattended, otherwise NOT
    encrypted. No passphrase prompt at boot, ever. The TPM key is sealed only to a measured Secure Boot chain; with Secure Boot off the disk is NOT encrypted
    unless the answer file accepts TPM-only binding (encryption = "tpm-no-secureboot"). Sets zfs_encrypt / zfs_keymode / enc_why (shown on the disk page)
    and tpm_weak (sealed without Secure Boot: written to /etc/tpm-unlock/state)."""
    if profile.get("encryption") != "tpm-or-none":
        return
    c["zfs_keymode"], c["zfs_passphrase"] = "tpm", ""
    if c.get("fs") != "zfs":
        c["zfs_encrypt"], c["enc_why"] = False, "NOT encrypted: encryption needs the ZFS file system with a TPM (XFS here would need a passphrase at every boot)"
        return
    want = c.get("enc_request", "auto")
    if want == "none":
        c["zfs_encrypt"], c["enc_why"] = False, "NOT encrypted: switched off in the answer file"
        return
    ok, why, weak, weak_why = tpmunlock.evaluate(profile, tpm_ok, sb, want == tpmunlock.OPT_IN)
    c["zfs_encrypt"], c["enc_why"] = ok, why
    c["tpm_weak"], c["tpm_weak_reason"] = weak, weak_why


def _default_config(profile, fs, fs_why):
    return {
        "locale": "en_US.UTF-8", "keymap": "us", "timezone": "UTC",
        "disks": [], "fs": fs, "fs_why": fs_why, "zfs_raid": "single", "zfs_pool": "rpool", "zfs_force_import": "auto", "luks_passphrase": "",
        "hostid": "", "kernel_cmdline": "",   # [disk] hostid (keep a pool's hostid) / [boot] kernel_cmdline (extra kernel args)
        "swap": "auto",              # auto (portable = hibernate swap, server = none) | none | hibernate  (portableswap.py)
        "desktop": {"enable": False, "user": "", "password": "", "password_hash": "", "autologin": False}, "hw": "auto",
        "hostname": profile["default_hostname"],
        "mgmt": {"iface": "", "mode": "dhcp", "address": "", "gateway": "", "dns": ""},
        "wan": {"iface": "", "mode": "dhcp", "address": "", "gateway": "", "dns": ""},
        "lan": {"iface": "", "mode": "static", "address": "192.168.1.1/24"},
        "opt": [],                    # wan-lan products: OPT1, OPT2 ... interfaces (role only; addresses are set after install)
        "update_channel": "",         # products with update_channels (updchan.py)
        "update_track": "",           # products with update_policy_file (updpolicy.py): stable | testing | daily
        "updates_policy": "",         # none | in-series | all
        "wifi": None,
        "root_password": "", "root_hash": "", "web_password": "",
        "ssh_keys": [], "ssh_password_auth": False, "email": "",
        "unlock_ssh": False, "unlock_ssh_keys": [], "unlock_net_wait": sshunlock.DEFAULT_NET_WAIT,   # [unlock] opt-in remote ssh unlock (sshunlock.py)
        "console_open": False,
        # ZFS root with native encryption (the passphrase is typed by the user; only held in memory)
        "zfs_encrypt": False, "zfs_passphrase": "", "zfs_keymode": "passphrase", "enc_why": "",
        testmachine.KEY: False,         # explicit, warned, non-default: NO disk encryption (testmachine.py)
        # Apple T2 Mac support: auto = detect PCI 106b:1801; firmware = auto | none | path to a firmware.tar / brcm dir
        "t2": "auto", "t2_firmware": "auto",
        # install profile: server | desktop (desktop needs the desktop image variant)
        "install_type": "server",
        "user_name": "", "user_fullname": "", "user_hash": "", "user_password": "", "user_autologin": False,
        # desktop editions: "Run virtual machines on this computer" (desktop.VM_SERVICES); OFF unless asked for. Servers always run the manager.
        "run_vms": False,
        "services_off": [], "ssh_enabled": True,
        # host security role (stages.RoleStage, profile occlumency_role): server | occlumency; applied by `horcrux role apply` on the first boot
        "role": "server", "role_accept_network_loss": False, "role_host_owned": [],
        "sysctl_hardening": bool(profile.get("sysctl_hardening", True)),
        "use": {"preset": "recommended", "flags": {}},
        # UEFI Secure Boot (secureboot.py): auto = shim + signed GRUB/kernel whenever the image is signed; machine key for updates
        "secure_boot": "auto", "secure_boot_key": "", "secure_boot_cert": "", "secure_boot_mok_password": "", "secure_boot_machine_key": True,
        # kernel line (kernelline.py; profile kernel_line_choice): default | newest
        "kernel_line": "default",
    }


def config_from_answers(profile, path):
    import tomllib
    with open(path, "rb") as f:
        a = tomllib.load(f)
    c = default_config(profile)
    g = a.get("global", {})
    for k_in, k_out in (("locale", "locale"), ("keyboard", "keymap"), ("timezone", "timezone"), ("hostname", "hostname"),
                        ("email", "email")):
        if g.get(k_in):
            c[k_out] = g[k_in]
    wc = str(g.get("wifi_country", "")).strip().upper()
    if wc and not (len(wc) == 2 and wc.isascii() and wc.isalpha()):
        raise InstallError(f"answer file: wifi_country {wc!r} must be a two-letter country code (for example DE or US)")
    c["wifi_country"] = wc          # written to the profile's country_file (Patronus: /etc/patronus/country); empty = unset, the web UI warns
    c["root_hash"] = g.get("root_password_hash", "")
    keys = g.get("ssh_keys", g.get("ssh_key", []))
    c["ssh_keys"] = [keys] if isinstance(keys, str) else list(keys)
    c["ssh_password_auth"] = bool(g.get("ssh_password_auth", False))
    c["console_open"] = bool(g.get("console_menu_open", False))
    c["install_type"] = str(g.get("install_type", "server")).lower()
    h = a.get("hardening", {})
    c["ssh_enabled"] = bool(h.get("ssh", True))
    c["sysctl_hardening"] = bool(h.get("sysctl", c["sysctl_hardening"]))
    if "ssh_password_auth" in h:
        c["ssh_password_auth"] = bool(h["ssh_password_auth"])
    if "console_menu_open" in h:
        c["console_open"] = bool(h["console_menu_open"])
    ro = a.get("role", {})
    if ro:
        c["role"] = str(ro.get("name", "server")).lower()
        if c["role"] not in ("server", "occlumency"):
            raise InstallError(f"answer file: [role] name {c['role']!r} must be server or occlumency")
        if c["role"] == "occlumency" and not profile.get("occlumency_role"):
            raise InstallError("answer file: [role] name = \"occlumency\" is not offered by this product")
        c["role_accept_network_loss"] = bool(ro.get("accept_network_loss", False))
        c["role_host_owned"] = [str(x) for x in ro.get("host_owned", [])]
    sv = a.get("services", {})
    c["services_off"] = list(sv.get("disable", []))
    u = a.get("use_flags", {})
    c["use"] = {"preset": str(u.get("preset", "recommended")).lower(), "flags": {}}
    for fl in u.get("enable", []):
        c["use"]["flags"][fl] = True
    for fl in u.get("disable", []):
        c["use"]["flags"][fl] = False
    c["use"]["from_answers"] = bool(u)
    c["kernel_line"] = str(a.get("system", {}).get("kernel_line", c["kernel_line"])).lower()
    d = a.get("disk", {})
    if d.get("filesystem"):
        c["fs"], c["fs_why"] = d["filesystem"], "chosen in the answer file"
    # no filesystem in the answer file = the machine's default (ZFS, XFS fallback), never ext4
    c["luks_passphrase"] = d.get("luks_passphrase", "")
    c["swap"] = str(d.get("swap", g.get("swap", "auto"))).lower()
    de = a.get("desktop", {})
    if de:
        c["desktop"].update({k: de[k] for k in ("enable", "user", "password", "password_hash", "autologin") if k in de})
    # answer file: [desktop] run_vms = true|false (default false; an old file without the key keeps working: the manager stays off on a desktop edition)
    c["run_vms"] = de.get("run_vms", False) is True
    c["hw"] = a.get("hardware", {}).get("profile", "auto")
    c["zfs_raid"] = d.get("zfs_raid", "single")
    c["zfs_force_import"] = str(d.get("zfs_force_import", "auto")).strip().lower()    # auto | yes | no (be.conf ZFS_FORCE_IMPORT)
    if d.get("zfs_pool"):
        c["zfs_pool"] = str(d["zfs_pool"]).strip()
    enc = d.get("encryption", d.get("encrypt", False))
    if profile.get("encryption") == "tpm-or-none":
        # appliance: encryption is decided by the machine (TPM present and working -> encrypted + unattended, else none); "auto" | "none" only
        c["enc_request"] = enc if enc in ("auto", "none", tpmunlock.OPT_IN) else ("none" if enc is False and "encryption" in d else "auto")
        if d.get("passphrase"):
            c["enc_passphrase_given"] = True
        apply_encryption_policy(profile, c)
    else:
        c["zfs_encrypt"] = bool(enc)
        c["zfs_passphrase"] = d.get("passphrase", "")
    c[testmachine.KEY] = bool(d.get(testmachine.KEY, False))
    c["t2"] = str(g.get("t2", "auto"))
    c["t2_firmware"] = str(g.get("t2_firmware", "auto"))
    # TEST ONLY (QEMU cannot be a T2 Mac): "skip" leaves out the T2 kernel and the apple-bce initramfs gate so the rest of the T2 layer
    # (packages, firmware capture, config) can be exercised in a VM. Never set by the installer UI or a machine profile.
    c["t2_kernel"] = str(g.get("t2_kernel", "auto"))
    c["hw_layers"] = str(g.get("hw_layers", "auto"))     # "none": no hardware layers (TEST ONLY: answer-stick-test.py's no-network install on an Intel CI host)
    c["install_type"] = str(g.get("install_type", "server"))
    u = a.get("user", {})
    c["user_name"], c["user_fullname"] = u.get("name", ""), u.get("fullname", u.get("name", ""))
    c["user_hash"], c["user_password"] = u.get("password_hash", ""), u.get("password", "")
    c["user_autologin"] = bool(u.get("autologin", False))
    dl = d.get("disks", d.get("disk", "first"))
    c["disks"] = [dl] if isinstance(dl, str) else list(dl)
    if d.get("hostid"):
        c["hostid"] = str(d["hostid"])          # keep an existing ZFS pool's hostid (the pool is created under it; initramfs carries it)
    sshunlock.from_answers(c, a)
    b = a.get("boot", {})
    if b.get("kernel_cmdline"):
        c["kernel_cmdline"] = str(b["kernel_cmdline"])
    n = a.get("network", {})
    for sect in ("mgmt", "wan", "lan"):
        src = n.get("management" if sect == "mgmt" else sect, {})
        for k in ("iface", "mode", "address", "gateway"):
            if k in src:
                c[sect][k] = src[k]
        if "dns" in src:
            v = src["dns"]
            c[sect]["dns"] = " ".join(v) if isinstance(v, list) else v
        if src.get("iface") == "none":
            c[sect]["iface"] = ""
            c[sect]["_none"] = True
        if sect == "mgmt":
            # link aggregation + VLAN tag: interfaces = [..] (more than one = a bond), [network.management.bond], vlan = <id>
            c["answer_errors"] = netlayout.from_answers(src, c["mgmt"], profile)
            if "interfaces" not in src and "iface" in src:
                c["mgmt"]["ifaces"] = [src["iface"]] if src["iface"] not in ("", "auto", "none") else []
            netlayout.ensure(c["mgmt"], profile)
    opt = n.get("opt", [])
    c["opt"] = [opt] if isinstance(opt, str) else [str(x) for x in opt]
    netvirt.from_answers(c, n)
    from . import updchan
    updchan.from_answers(c, a, profile)
    updpolicy.from_answers(c, a, profile)
    from . import pkgupdate
    pkgupdate.from_answers(c, a)
    sb = a.get("secure_boot", {})
    if sb:
        c["secure_boot"] = str(sb.get("mode", "auto")).lower()
        base = os.path.dirname(os.path.abspath(path))
        for k in ("key", "cert"):
            if sb.get(k):
                c[f"secure_boot_{k}"] = sb[k] if os.path.isabs(sb[k]) else os.path.join(base, sb[k])
        c["secure_boot_mok_password"] = str(sb.get("mok_password", ""))
        c["secure_boot_machine_key"] = bool(sb.get("machine_key", True))
    return c


def validate_config(profile, c, unattended=False, nic_names=None, require_secret=True):
    """Return a list of problems (empty = ok)."""
    errs = testmachine.problems(c)
    testmachine.normalize(c)            # no-op unless the explicit test-machine choice is set (xfs-luks -> xfs, no passphrases)
    if c.get("install_type", "server") != "server":
        from . import desktop            # the Desktop image variant (marker file) installs the desktop profile
        if not (c["install_type"] == "desktop" and desktop.available()):
            errs.append(f"install_type {c['install_type']!r}: this ISO installs a server; 'desktop' needs the Desktop (GNOME, KDE or XFCE) ISO "
                        "(the only values are 'server' and 'desktop')")
    if not c.get("timezone"):
        errs.append("timezone is not set")
    bad_off = [x for x in c.get("services_off", []) if x not in profile.get("services_optional", [])]
    if bad_off:
        errs.append("services.disable may only name optional services: " + ", ".join(bad_off))
    errs += use_problems(profile, c)
    from . import secureboot
    sbp = secureboot.mode_problem(c, efi_boot())
    if sbp:
        errs.append(sbp)
    from . import kernelline
    kl = c.get("kernel_line", "default")
    kp = kernelline.problem(kl)
    if kp:
        errs.append(f"system.{kp}")
    elif kl != "default" and not kernelline.offered(profile):
        errs.append("system.kernel_line: this product does not offer a kernel line choice")
    if c["fs"] not in profile["filesystems"]:
        errs.append(f"filesystem {c['fs']} not offered ({', '.join(profile['filesystems'])})")
    if hostname_problem(c["hostname"]):
        errs.append("hostname: " + hostname_problem(c["hostname"]))
    if not c["disks"]:
        errs.append("no target disk")
    if c["fs"] == "zfs":
        from . import zfsroot
        if len(set(c["disks"])) != len(c["disks"]):
            errs.append("the same disk is listed twice")
        rp = zfsroot.raid_problem(c["zfs_raid"], len(set(c["disks"])))
        if rp:
            errs.append(rp)
        if c.get("zfs_force_import", "auto") not in ("auto", "yes", "no"):
            errs.append("zfs_force_import must be auto, yes or no")
        pp = zfsroot.pool_name_problem(zfsroot.pool_name(c))
        if pp:
            errs.append(pp)
    if c["fs"] != "zfs" and len(c["disks"]) > 1:
        errs.append("only ZFS uses more than one disk")
    if c.get("install_type") == "desktop":
        from . import desktop
        if desktop.user_problem(c.get("user_name", "")):
            errs.append("user: " + desktop.user_problem(c.get("user_name", "")))
        if c.get("user_hash"):
            if crypt_hash_problem(c["user_hash"]):
                errs.append("user password hash: " + crypt_hash_problem(c["user_hash"]))
        elif not c.get("user_password"):
            errs.append("user: no password")
    if profile.get("web_auth") == "pam" and c.get("install_type", "server") != "desktop":
        # the web UI signs in system users (PAM): without a login user nobody could use it (root web login is off)
        from . import desktop
        if desktop.user_problem(c.get("user_name", "")):
            errs.append("user: the web UI signs in system users, so an administrator account is required - " + desktop.user_problem(c.get("user_name", "")))
        elif not (c.get("user_hash") or c.get("user_password")):
            errs.append("user: no password for " + c["user_name"])
    if profile.get("encryption") == "tpm-or-none" and c.get("enc_passphrase_given"):
        errs.append("this product never asks for a disk passphrase at boot: remove 'passphrase' from the answer file (encryption is automatic with a working TPM 2.0, otherwise off)")
    if c.get("zfs_encrypt") and c.get("zfs_keymode") == "tpm":
        if c["fs"] != "zfs":
            errs.append("TPM disk encryption is ZFS native encryption: choose the ZFS file system")
    elif c.get("zfs_encrypt"):
        if c["fs"] != "zfs":
            errs.append("disk encryption is ZFS native encryption: choose the ZFS file system")
        else:
            from . import zfsroot
            pp = zfsroot.passphrase_problem(c.get("zfs_passphrase", ""))
            if pp:
                errs.append("disk passphrase: " + pp)
    errs += luksroot.validate(c)
    errs += portableswap.validate(c)
    errs += sshunlock.validate(c, initsys.running_init())
    errs += secretcheck.reuse_problems(c)        # the disk passphrase is only for the disk (never an account password)
    de = c.get("desktop") or {}
    if de.get("enable") and not de.get("user"):
        errs.append("desktop: a user name is required")
    if require_secret:
        if c["root_hash"]:
            if crypt_hash_problem(c["root_hash"]):
                errs.append(crypt_hash_problem(c["root_hash"]))
        elif c["root_password"]:
            pp = password_problem(c["root_password"], c["hostname"])
            if pp:
                errs.append(pp)
        elif not c["ssh_keys"] and not has_login_user(c):
            errs.append("no root password hash and no SSH key supplied: the installed system would be unreachable")
    for k in c["ssh_keys"]:
        if ssh_key_problem(k):
            errs.append("ssh key: " + ssh_key_problem(k))
    if c["email"] and email_problem(c["email"]):
        errs.append("email: " + email_problem(c["email"]))
    nets = ["wan", "lan"] if profile["network_mode"] == "wan-lan" else ["mgmt"]
    errs += list(c.get("answer_errors") or [])
    if "mgmt" in nets:
        errs += netlayout.problems(netlayout.ensure(c["mgmt"], profile))
    for s in nets:
        n = c[s]
        if n.get("mode") == "static":
            if cidr_problem(n.get("address", "")):
                errs.append(f"{s} address: " + cidr_problem(n["address"]))
            if s != "lan":
                if n.get("gateway") and ip_problem(n["gateway"], n["address"]):
                    errs.append(f"{s} gateway: " + ip_problem(n["gateway"], n["address"]))
                if n.get("dns") and dns_problem(n["dns"]):
                    errs.append(f"{s} dns: " + dns_problem(n["dns"]))
    errs += opt_problems(profile, c, nic_names)
    from . import updchan
    if updchan.problem(profile, c.get("update_channel", "")):
        errs.append(updchan.problem(profile, c.get("update_channel", "")))
    errs += updpolicy.problems(profile, c)
    from . import pkgupdate
    if pkgupdate.problem(c):
        errs.append(pkgupdate.problem(c))
    errs += netvirt.problems(profile, c, nic_names)
    return errs


def opt_problems(profile, c, nic_names=None):
    """OPT interfaces: wan-lan products only, distinct, not the WAN/LAN port, present on this machine (when the NIC list is known)"""
    opts = c.get("opt") or []
    if not opts:
        return []
    if profile["network_mode"] != "wan-lan":
        return ["network.opt: OPT interfaces exist only on WAN/LAN products"]
    errs = []
    if len(set(opts)) != len(opts):
        errs.append("network.opt: an interface is listed twice")
    for o in opts:
        if o in (c["wan"].get("iface"), c["lan"].get("iface")):
            errs.append(f"network.opt: {o} is already the WAN or LAN interface")
        elif nic_names is not None and o not in nic_names:
            errs.append(f"network.opt: no interface {o} on this machine ({', '.join(nic_names) or 'none found'})")
    return errs


def has_login_user(c):
    """a sudo-capable account is created (root can then stay locked)"""
    d = c.get("desktop") or {}
    return bool((c.get("user_name") and (c.get("user_hash") or c.get("user_password")))
                or (d.get("enable") and d.get("user") and (d.get("password") or d.get("password_hash"))))


def use_problems(profile, c):
    """Answer-file / GUI hard errors for the USE selection (preset names, Portage sanity check)."""
    from . import useflags
    u = c.get("use") or {}
    if u.get("preset", "recommended") not in [x[0] for x in useflags.PRESETS] + ["custom"]:
        return [f"use_flags.preset {u.get('preset')!r} unknown (recommended, minimal, full)"]
    meta = useflags.load_meta()
    if not meta:
        return ["use_flags given but the ISO carries no Portage metadata"] if u.get("flags") else []
    flags = useflags.effective_choices(meta, profile, u)
    return ["use_flags: " + i.text for i in useflags.check(meta, profile, flags) if i.level == "error"]


def part_path(disk, n):
    return f"{disk}p{n}" if disk[-1].isdigit() else f"{disk}{n}"


def resolve_disk_spec(spec, glob_fn=None, realpath=None, exists=None, removable=None):
    """Map a target-disk spec to exactly one fixed (non-removable) kernel block device.

    `spec` may be a kernel path (/dev/nvme0n1), a /dev/disk/by-*/ symlink (the machine
    profile selects the root pool by stable id, never 'first'), or a shell glob of either.
    Returns the canonical kernel device (so part_path appends p1/1, never a by-id '-part1').
    Raises InstallError on no match, more than one distinct device, or a removable match
    (the install disk must be fixed, never a USB stick like azkaban's `bulk` pool)."""
    import glob as _glob
    glob_fn = glob_fn or _glob.glob
    realpath = realpath or os.path.realpath
    exists = exists or os.path.exists
    if removable is None:
        removable = _disk_is_removable
    cands = sorted(set(glob_fn(spec))) if any(ch in spec for ch in "*?[") else [spec]
    cands = [c for c in cands if exists(c)]
    if not cands:
        raise InstallError(f"target disk {spec!r} matches no block device")
    devs = []
    for c in cands:
        dev = realpath(c)
        if dev not in devs:
            devs.append(dev)
    if len(devs) != 1:
        raise InstallError(f"target disk {spec!r} is ambiguous (matches {', '.join(devs)}): name it unambiguously")
    dev = devs[0]
    if removable(dev):
        raise InstallError(f"target disk {spec!r} resolves to the removable device {dev}: refusing "
                           "(the install disk must be fixed, not a USB stick)")
    return dev


def _disk_is_removable(dev):
    """True when `dev` (a kernel block device path) is a removable/USB whole disk, read from sysfs."""
    name = os.path.basename(os.path.realpath(dev))
    base = f"/sys/block/{name}"
    try:
        if open(f"{base}/removable").read().strip() == "1":
            return True
    except OSError:
        pass
    # USB-attached disks: the block device's parent chain goes through a usb driver
    try:
        link = os.path.realpath(f"{base}/device")
        return "/usb" in link or "/usb" in os.path.realpath(f"{base}")
    except OSError:
        return False


# --------------------------------------------------------------------------
# the installer
# --------------------------------------------------------------------------
# first-boot hook (horcrux-firstboot runs /usr/libexec/horcrux-firstboot.d/* once the network is up; a failing hook never stops the first boot)
FIRSTBOOT_ROLE_HOOK = """#!/bin/sh
# Occlumency role requested at install time: install the role packages and apply it (snapshot first). Runs once.
[ -e /var/lib/horcrux/role-applied ] && exit 0
grep -Eq '^role[[:space:]]*=[[:space:]]*"occlumency"' /etc/horcrux/role.toml 2>/dev/null || exit 0
emaint sync -r horcrux >/dev/null 2>&1 || true      # the image's overlay copy predates the role packages
if horcrux role apply --fresh-install --emerge; then
	mkdir -p /var/lib/horcrux; date -u > /var/lib/horcrux/role-applied
	echo "Occlumency role applied: reboot to claim the devices (then: horcrux role resume)"
else
	echo "Occlumency role NOT applied: see 'horcrux role status' and 'horcrux role preflight'; the host stays a normal server"
	exit 1
fi
"""


EIX_POSTSYNC = """#!/bin/sh
# written by the installer: rebuild eix's package search index after every tree sync (emerge --sync / emerge-webrsync)
command -v eix-update >/dev/null 2>&1 || exit 0
eix-update -q >/dev/null 2>&1 || true
exit 0
"""

class InstallError(Exception):
    pass


class Installer:
    def __init__(self, profile, cfg, log, progress):
        self.p, self.c = profile, cfg
        self.log_cb, self.progress_cb = log, progress
        self.target = "/mnt/target"
        self.efi = efi_boot()
        self.logf = None
        from . import t2 as _t2
        want = str(cfg.get("t2", "auto")).lower()
        self.t2 = (_t2.detect() if want == "auto" else want in ("1", "yes", "true", "on"))
        self.hw_profile = self.hw_model = None
        self.luks_uuid = ""
        self.swap_mode, self.swap_mb, self.swap_why, self.swap_dev, self.swap_uuid = "none", 0, "", "", ""

    # -- plumbing -----------------------------------------------------
    def log(self, line):
        line = line.rstrip()
        if not line:
            return
        self.log_cb(line)
        try:
            with open(LOG, "a") as f:
                f.write(line + "\n")
        except OSError:
            pass

    def prog(self, pct, note):
        self.progress_cb(pct, note)

    def run(self, cmd, check=True, input_=None, line_cb=None, chroot=False, env=None):
        if chroot:
            cmd = ["chroot", self.target] + (cmd if isinstance(cmd, list) else ["sh", "-c", cmd])
        self.log("$ " + (cmd if isinstance(cmd, str) else " ".join(shquote(x) if " " in x else x for x in cmd)))
        pr = subprocess.Popen(cmd, shell=isinstance(cmd, str), stdin=subprocess.PIPE if input_ is not None else subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, bufsize=1, start_new_session=bool(getattr(self, "watch_idle", None)),
                              env={**os.environ, **(env or {})})
        if input_ is not None:
            pr.stdin.write(input_)
            pr.stdin.close()
        wd = getattr(self, "watch_idle", None)     # (idle seconds, directories): a download that moves no byte and prints nothing that long hangs
        if wd:
            self._watchdog(pr, *wd)
        for line in pr.stdout:
            self._last_output = time.time()
            if line_cb:
                line_cb(line)
            else:
                self.log(line)
        rc = pr.wait()
        if rc != 0 and check:
            raise InstallError(f"command failed ({rc}): {cmd if isinstance(cmd, str) else ' '.join(cmd)}")
        return rc

    def _watchdog(self, pr, idle_s, dirs):
        """stop the process group of a download command that is silent and whose cache directories do not grow for idle_s seconds (a mirror that
        accepts the connection and never answers); the reader then sees the end of the output and the retry loop takes the next mirror"""
        import signal
        import threading
        self._last_output = time.time()

        def size():
            n = 0
            for d in dirs:
                try:
                    for e in os.scandir(d):
                        try:
                            n += e.stat().st_size
                        except OSError:
                            pass
                except OSError:
                    pass
            return n

        def watch():
            seen = size()
            while pr.poll() is None:
                time.sleep(1)
                now = size()
                if now != seen:
                    seen, self._last_output = now, time.time()
                if time.time() - self._last_output > idle_s:
                    self.log(f"no data for {idle_s:.0f} s: the server hangs; the command is stopped and tried again")
                    try:
                        os.killpg(pr.pid, signal.SIGKILL)
                    except OSError:
                        pr.kill()
                    return
        threading.Thread(target=watch, daemon=True).start()

    def write(self, rel, text, mode=0o644, append=False):
        p = os.path.join(self.target, rel.lstrip("/"))
        # /etc/portage config stays readable for every user and its directories traversable, whatever umask the installer runs with
        portageperms.ensure_dirs(os.path.dirname(p), self.target)
        mode = portageperms.config_mode(rel, mode)
        with open(p, "a" if append else "w") as f:
            f.write(text)
        os.chmod(p, mode)

    # -- stages ---------------------------------------------------------
    def ctx(self):
        from .stages import Ctx
        if not hasattr(self, "_ctx"):
            self._ctx = Ctx(self.p, self.c, efi=self.efi)
        return self._ctx

    def live_lockup_policy(self):
        """A soft lockup on the LIVE medium is reported, never turned into a panic. horcrux-core ships kernel.softlockup_panic=1
        (a hung installed host must reboot), but here a panic reboots the machine in the middle of partitioning / pool creation /
        disk encryption. A stalled vCPU (emulated guest on a loaded host, a slow USB stick) looks like a lockup to the guest: run
        67011 (ARM, TCG, encrypted ZFS install) panicked 87 minutes in on 'softlockup: hung tasks' after a 35 s stall. Only the
        running live kernel is changed (/proc/sys); the installed system keeps its own sysctl files."""
        for key, val in (("softlockup_panic", "0"), ("hung_task_panic", "0")):
            path = PROC_SYS_KERNEL + key
            try:
                if os.path.exists(path) and open(path).read().strip() != val:
                    with open(path, "w") as f:
                        f.write(val)
                    self.log(f"live medium: kernel.{key}=0 for the duration of the install (a stall is logged, not a panic)")
            except OSError as e:
                self.log(f"warning: could not set kernel.{key}=0 on the live medium: {e}")

    def go(self):
        """Run every stage in sequence (stages.APPLY_ORDER); TUI, GUI and the answer file all come through here."""
        from . import stages
        c, p = self.c, self.p
        self.live_lockup_policy()
        from . import dlwait
        dlwait.clear(self)          # a cancel of an earlier run in this live session must not end this one
        if testmachine.requested(c):
            testmachine.normalize(c)
            self.log("WARNING: " + testmachine.WARNING)
        self.log(f"== live-installer: {p['title']} ({c['install_type']}) on {', '.join(c['disks'])} ({'UEFI' if self.efi else 'BIOS'}), fs={c['fs']}")
        bad = secretcheck.reuse_problems(c, unverifiable=lambda who: self.log(f"warning: the password hash of {who} could not be checked against the disk passphrase here"))
        if bad:      # before anything touches the disk; in-memory comparison only, nothing secret is logged
            raise InstallError("refusing to install: " + " ".join(bad))
        if p.get("encryption") == "tpm-or-none":
            self.log("Disk encryption: " + (c.get("enc_why") or "none"))
        from . import machineprofile
        self.hw_layers = machineprofile.choose_layers(self)
        c["_hw_layers"] = [l["id"] for l in self.hw_layers]
        if self.hw_layers:
            self.log("hardware support layers: " + ", ".join(c["_hw_layers"]))
        bad = machineprofile.kernel_preflight(self, self.hw_layers)
        if bad:          # before the disk is touched
            raise InstallError("refusing to install (nothing was written to the disk): " + "; ".join(bad))
        if self.t2:
            from . import t2
            t2.preflight(self, layer_kernel=any(l["id"] == "apple-t2" and l.get("kernel", {}).get("packages") for l in self.hw_layers))
            t2.capture_firmware(self)   # the Mac's own Wi-Fi/BT firmware, read BEFORE the disk (and its EFI partition) is erased
        stages.run_stages(self)
        self.selftest_network()
        self.prog(100, "Done")

    # per-stage entry points (stages.Stage.apply calls stage_<id>)
    def release_stale_target(self):
        """an earlier attempt that was interrupted (Ctrl+C in the copy step, installer restarted) leaves the target mounted and the LUKS volume
        open; mkfs then fails with '/dev/vda2 is mounted; will not make a filesystem here' (installer QA 2026-12-18, Patronus P-25).
        Release exactly what this installer mounted before touching the disk."""
        try:
            mounted = [l.split()[1] for l in open("/proc/mounts") if l.split()[1] == self.target or l.split()[1].startswith(self.target + "/")]
        except OSError:
            mounted = []
        if mounted:
            self.log(f"releasing {len(mounted)} mount(s) left by an interrupted earlier install attempt")
            self.run(["umount", "-R", "-l", self.target], check=False)
        if os.path.exists(f"/dev/mapper/{luksroot.MAPPER}"):
            self.log(f"closing the encrypted volume {luksroot.MAPPER} left by an interrupted earlier install attempt")
            self.run(["cryptsetup", "close", luksroot.MAPPER], check=False)

    def eix_exclude_overlays(self):
        """`-x <repo>` for every non-gentoo repository in the target's repos.conf. eix-update has no "exclude all" option (`-X` is "unknown
        option", exit 1, no cache written: nightly 54360 server-openrc-aarch64, the gate's "Did you forget to create it with eix-update?");
        `-x` also works when a name matches nothing."""
        import configparser
        T = self.target
        rc_path = f"{T}/etc/portage/repos.conf"
        files = sorted(os.path.join(rc_path, f) for f in os.listdir(rc_path)) if os.path.isdir(rc_path) else [rc_path]
        names = []
        for f in files:
            cp = configparser.RawConfigParser(strict=False)
            try:
                cp.read(f)
            except configparser.Error:
                continue
            names += [n for n in cp.sections() if n.lower() not in ("gentoo", "default")]
        args = []
        for n in dict.fromkeys(names):
            args += ["-x", n]
        return args

    def eix_update(self):
        """build eix's cache, but only from a tree it can read. The image ships an EMPTY ::gentoo (it is fetched by the machine-profile step): with
        no tree eix sources every ::horcrux ebuild itself, which cannot inherit the ::gentoo eclasses, and printed a red "ebuild failed ...
        python-single-r1.eclass could not be found by inherit()" block per package while the install still said "successful" (installer QA
        2026-12-18, H-41). Whatever eix says is captured: one plain line is logged instead of the raw failures."""
        T = self.target
        if not os.path.exists(f"{T}/usr/bin/eix-update"):
            return
        # No readable tree: index NOTHING (-x <repo> for every overlay, so no ::horcrux ebuild is sourced and nothing can fail to inherit) so eix
        # still finds a valid, empty cache. Without any cache every eix run says "Did you forget to create it with eix-update?" until the first-boot
        # sync builds the real one (nightly 14922 server-openrc-aarch64: the portage-group gate on a guest with no network).
        empty = not os.path.exists(f"{T}/var/db/repos/gentoo/profiles/categories")
        if empty:
            self.log("package search index (eix): empty for now, the Gentoo tree is fetched later (the first sync builds the full index)")
        out = []
        rc = self.run(["eix-update", "-q"] + (self.eix_exclude_overlays() if empty else []), chroot=True, check=False, line_cb=out.append)
        text = "".join(out)
        if rc != 0 or "could not be found by inherit" in text or "ebuild failed" in text:
            self.log("warning: the package search index (eix) could not be built; run eix-update once the system is on the network")

    def journal(self, stage_id):
        """after a finished stage: remember it on the new root file system once the copy is complete (resume.py)"""
        from . import resume
        self._stages_done = getattr(self, "_stages_done", [])
        if stage_id not in self._stages_done:
            self._stages_done.append(stage_id)
        if "extract" in self._stages_done and resume.eligible(self):
            resume.save(self, self._stages_done)

    def stage_disk(self):
        self.release_stale_target()
        portableswap.resolve(self)       # portable (battery / laptop chassis / desktop / Surface) = hibernate swap, server = none
        from . import resume
        rec = resume.find(self)
        if rec:
            # an earlier run of this very install stopped after the copy (a download that could not go on): keep the disk, do the rest
            self.log("== resuming the interrupted install: the disk holds the system the earlier run copied; finished stages: " + ", ".join(rec["done"]))
            self.swap_mb = self.swap_mb if self.swap_mode == "hibernate" else 0
            self.prog(12, "Mounting the disk of the interrupted install")
            self.mount()
            self.resume_done = set(rec["done"])
            self._stages_done = list(rec["done"])
            return
        self.prog(2, "Partitioning")
        self.partition()
        incomplete.mark(self)            # from here on the disk says "installation not finished" (power cut, H-30..H-32) until finish()
        self.prog(8, "Creating file systems")
        self.mkfs()
        self.prog(12, "Mounting")
        self.mount()
        if self.efi:
            incomplete.esp_notice(self, self.target + "/boot/efi")

    def stage_extract(self):
        if "extract" in getattr(self, "resume_done", ()):
            self.prog(78, "Preparing the new system (the copy is from the earlier run)")
            self.prepare_chroot()
            return
        self.prog(14, "Copying the system (this takes a few minutes)")
        self.copy_system()
        self.prog(78, "Preparing the new system")
        self.prepare_chroot()

    def stage_keymap(self):
        self.prog(79, "Language, keyboard, time zone")
        self.cfg_locale()

    def stage_hostname(self):
        self.cfg_hostname()

    def stage_rootpass(self):
        self.prog(81, "Accounts")
        self.cfg_accounts()

    def stage_netconfig(self):
        self.prog(83, "Network")
        self.configure_network()

    def stage_services(self):
        self.cfg_services()

    def stage_hardening(self):
        self.prog(85, "Hardening")
        self.cfg_hardening()
        if testmachine.requested(self.c):
            testmachine.install_payload(self)         # watchdog + never-suspend from the first boot (a lab machine must never need a power-cycle)

    def stage_role(self):
        self.cfg_role()

    def cfg_role(self):
        """role = occlumency: write the REQUEST (role.toml) and a first-boot hook; `horcrux role apply --fresh-install --emerge` does the rest
        on the first boot, when the network is up (it takes the boot environment snapshot, installs @horcrux-occlumency, writes the claim list
        for the hardware it runs on and rebuilds the initramfs; the reboot is the owner's). The installer itself changes nothing else."""
        c = self.c
        if c.get("role", "server") != "occlumency":
            return
        if c.get("fs") != "zfs":
            raise InstallError("the Occlumency role needs the ZFS file system (boot environments are its rollback)")
        lines = ['role = "occlumency"', 'source = "installer"', f"accept_network_loss = {str(bool(c.get('role_accept_network_loss'))).lower()}",
                 "lock_modules = false"]
        ho = ", ".join('"' + x.replace('"', "") + '"' for x in c.get("role_host_owned", []))
        lines.append(f"host_owned = [{ho}]")
        self.write("/etc/horcrux/role.toml", "# written by the installer (docs/OCCLUMENCY.md)\n" + "\n".join(lines) + "\n")
        self.write("/usr/libexec/horcrux-firstboot.d/50-occlumency-role", FIRSTBOOT_ROLE_HOOK, mode=0o755)

    def stage_kernel(self):
        self.prog(86, "Kernel line")
        from . import kernelline
        kernelline.apply(self, self.c.get("kernel_line", "default"), self.p)
        self.log(f"kernel line: {self.c.get('kernel_line', 'default')}")

    def stage_use_flags(self):
        self.prog(87, "Software settings (USE flags)")
        self.cfg_use_flags()

    def stage_machine(self):
        self.prog(88, "Machine profile and hardware support (binary packages)")
        from . import machineprofile
        machineprofile.stage(self)
        self.eix_update()                     # the profile step fetched the Gentoo tree: now the index can be built (skipped when it did not)

    def stage_pkgupdate(self):
        from . import pkgupdate
        r = pkgupdate.run(self)
        if r and r.get("status") in ("updated", "current"):
            self.eix_update()        # the update fetched the Gentoo tree (Patronus has no machine stage that does): the search index is built from it now

    def stage_finish(self):
        self.cfg_finish_config()
        from . import machineprofile
        machineprofile.accounts(self)          # the users exist now (desktop users are created in cfg_finish_config)
        self.prog(90, "Installing the boot loader")
        self.bootloader()
        self.prog(97, "Finishing")
        self.finish()
        self.prog(100, "Done")

    def zfs(self):
        return self.c["fs"] == "zfs"

    def luks(self):
        return luksroot.is_luks(self.c)

    def layout(self, disk):
        """Partition numbers: 1 = ESP/BIOS-boot, 2 = /boot, 3 = swap (ONLY when a portable gets hibernate swap; otherwise absent), 4 = root (xfs-luks: 1 ESP, 2 /boot, 3 = LUKS, no swap)."""
        if self.luks():
            return luksroot.layout(disk, part_path, self.efi)
        return {n: part_path(disk, n) for n in (1, 2, 3, 4)}

    def partition(self):
        if self.luks():
            return luksroot.partition_stage(self)        # swap (if any) is an LV inside the LUKS volume, made by mkfs_stage
        swap = self.swap_mb if self.swap_mode == "hibernate" else 0      # servers: no swap partition; portables: >= RAM for the image
        self.swap_mb = swap
        for di, disk in enumerate(self.c["disks"]):
            self.run(["sh", "-c", luksroot.scrub_cmd(disk)], check=False)
            first = ["-n", "1:0:+" + ("1G" if self.zfs() else "512M"), "-t", "1:ef00", "-c", "1:ESP"] if self.efi else ["-n", "1:0:+1M", "-t", "1:ef02", "-c", "1:BIOS-boot"]
            args = ["sgdisk"] + first + ["-n", "2:0:+" + ("2G" if self.zfs() else "1G"), "-t", "2:8300", "-c", "2:boot"]
            if self.zfs():
                if swap and di == 0:    # encrypted ZFS laptop: LUKS2 hibernation swap as partition 3 of the FIRST disk only (zfsswap.py); servers: zram only
                    args += zfsswap.sgdisk_part(swap, plain=testmachine.requested(self.c))
            elif swap:        # servers/firewalls/hypervisors: NO swap partition (zram only); partition 3 simply does not exist, root stays number 4
                args += ["-n", f"3:0:+{swap}M", "-t", "3:8200", "-c", "3:swap"]
            args += ["-n", "4:0:0", "-t", "4:bf00" if self.zfs() else "4:8300", "-c", "4:root", disk]
            self.run(args)
            self.run(["partprobe", disk], check=False)
        self.run("udevadm settle --timeout=20 || true", check=False)
        time.sleep(1)

    def mkfs(self):
        c = self.c
        if self.luks():
            return luksroot.mkfs_stage(self, mem_mb())
        d0 = c["disks"][0]
        L = self.layout(d0)
        for i, disk in enumerate(c["disks"]):
            l = self.layout(disk)
            if self.efi:
                self.run(["mkfs.vfat", "-F32", "-n", "ESP" if i == 0 else f"ESP{i + 1}", l[1]])
            if i and self.zfs():      # every extra drive carries its own copy of /boot (kept in sync by horcrux-boot-sync)
                self.run(["mkfs.ext4", "-F", "-q", "-L", f"boot{i + 1}", l[2]])
        self.run(["mkfs.ext4", "-F", "-q", "-L", "boot", L[2]])
        if self.swap_mb and not self.zfs():
            self.run(["mkswap", "-L", "swap", L[3]])
        if self.zfs() and self.swap_mode == "hibernate":
            zfsswap.mkswap_stage(self)        # plain swap partition on a test machine (testmachine.py)
        if c["fs"] == "ext4":
            self.run(["mkfs.ext4", "-F", "-q", "-L", "root", L[4]])
        elif c["fs"] == "xfs":
            self.run(["mkfs.xfs", "-f", "-L", "root", L[4]])
        elif c["fs"] == "zfs":
            from . import zfsroot
            zfsroot.mkpool(self)
        else:
            raise InstallError("unknown filesystem " + c["fs"])

    def mount_esp(self, dev, attempts=3):
        """Mount the freshly made ESP on <target>/boot/efi. Right after mkfs.vfat the kernel can still be re-reading the partition
        (udev change event after the zpool/mkfs writes) and mount fails once with 'wrong fs type' (nightly 14922 + 15842, zfs mirror,
        uefi-usb). Settle udev, re-read the table and retry; the last retry re-makes the (empty, new) ESP. A device that stays
        unmountable still fails the install, with blkid + dmesg in the log."""
        mnt = self.target + "/boot/efi"
        # Load vfat explicitly and name the type. Evidence (Horcrux kde-systemd 61205, Patronus server-systemd 61972, both uefi-usb boots):
        # mount(8) found no type for the new partition (blkid a moment later says vfat), so it tried only the registered types (ext4, xfs,
        # iso9660: vfat's module had never been loaded in the live system, nothing else there uses FAT) and "wrong fs type" repeated for 40 s.
        # With -t vfat the kernel loads the module itself; the explicit modprobe also registers it and prints why if that ever fails.
        self.run("grep -qw vfat /proc/filesystems || modprobe -v vfat", check=False)
        for n in range(1, attempts + 1):
            if self.run(["mount", "-t", "vfat", dev, mnt], check=False) == 0:
                return
            self.run("blkid " + dev + "; grep -w vfat /proc/filesystems || echo 'vfat NOT registered'; lsmod | grep -i fat; "
                     "uname -r; ls /lib/modules; modprobe -v vfat; dmesg | tail -n 12", check=False)
            if n == attempts:
                break
            self.run("udevadm settle --timeout=20 || true", check=False)
            time.sleep(2 * n)
            if n == attempts - 1:
                self.run(["mkfs.vfat", "-F32", "-n", "ESP", dev], check=False)
        self.run(["mount", "-t", "vfat", dev, mnt])

    def mount(self):
        c = self.c
        if self.luks():
            return luksroot.mount_stage(self)
        L = self.layout(c["disks"][0])
        os.makedirs(self.target, exist_ok=True)
        if self.zfs():
            from . import zfsroot
            zfsroot.mount(self)
        else:
            self.run(["mount", L[4], self.target])
        os.makedirs(self.target + "/boot", exist_ok=True)
        self.run(["mount", L[2], self.target + "/boot"])
        if self.efi:
            os.makedirs(self.target + "/boot/efi", exist_ok=True)
            self.mount_esp(L[1])
        if self.zfs():
            zfsroot.mount_rest(self)
        if self.swap_mb and not self.zfs():
            self.run(["swapon", L[3]], check=False)

    def find_squashfs(self):
        # rd.live.ram=1 (medium on the target disk, e.g. an ISO file staged on a spare partition) copies the image to /run/initramfs/squashed.img
        for pth in SQUASHFS_CANDIDATES:
            if os.path.exists(pth):
                return pth
        label = read("/etc/live-iso-volid")
        if label:
            rc, dev = sh(["blkid", "-L", label])
            if rc == 0:
                os.makedirs("/run/live-src", exist_ok=True)
                if sh(["mount", "-o", "ro", dev.strip(), "/run/live-src"])[0] == 0 and os.path.exists("/run/live-src/LiveOS/squashfs.img"):
                    return "/run/live-src/LiveOS/squashfs.img"
        raise InstallError("cannot find the live medium's squashfs.img (was the stick removed?)")

    def copy_system(self):
        img = self.find_squashfs()
        self.log("system image: " + img)
        last = [0]

        def cb(line):
            s = line.strip()
            if s.isdigit():
                pct = int(s)
                if pct != last[0]:
                    last[0] = pct
                    self.prog(14 + int(pct * 0.64), f"Copying the system: {pct}%")
            elif s:
                self.log(s)
        self.run(["unsquashfs", "-percentage", "-f", "-d", self.target, img], line_cb=cb)

    # -- configuration -------------------------------------------------------
    def prepare_chroot(self):
        T = self.target
        for d in ("dev", "proc", "sys", "run"):
            os.makedirs(f"{T}/{d}", exist_ok=True)
        for src in ("dev", "proc", "sys"):
            self.run(["mount", "--rbind", "/" + src, f"{T}/{src}"], check=False)
            self.run(["mount", "--make-rslave", f"{T}/{src}"], check=False)
        # the skip / cancel files of a waiting download (dlwait.py): one directory, seen from the live system (a person at a shell, the screens)
        # and from the download commands that run inside the new system
        os.makedirs("/run/horcrux-download", exist_ok=True)
        os.makedirs(f"{T}/run/horcrux-download", exist_ok=True)
        if not os.path.ismount(f"{T}/run/horcrux-download"):
            self.run(["mount", "--bind", "/run/horcrux-download", f"{T}/run/horcrux-download"], check=False)

    def cfg_locale(self):
        c, T = self.c, self.target
        self.write("/etc/timezone", c["timezone"] + "\n")
        if c.get("wifi_country") and self.p.get("country_file"):
            self.write(self.p["country_file"], c["wifi_country"] + "\n")
        if os.path.exists(f"{T}/usr/share/zoneinfo/{c['timezone']}"):
            lt = f"{T}/etc/localtime"
            if os.path.lexists(lt):
                os.unlink(lt)
            os.symlink(f"/usr/share/zoneinfo/{c['timezone']}", lt)
        self.write("/etc/conf.d/keymaps", f'keymap="{c["keymap"]}"\n')
        self.write("/etc/env.d/02locale", f'LANG="{c["locale"]}"\n')
        if initsys.target_init(T) == "systemd":
            # systemd reads the console keymap and the locale from its own files (systemd-vconsole-setup, systemd-localed)
            self.write("/etc/vconsole.conf", f'KEYMAP={c["keymap"]}\n')
            self.write("/etc/locale.conf", f'LANG={c["locale"]}\n')
        self.run(["env-update"], chroot=True, check=False)
        # ALWAYS generate: a stage3 ships an empty locale.gen, so LANG=en_US.UTF-8 alone gives GTK
        # "Locale not supported by C library" in the desktop session
        if c["locale"] != "C.UTF-8":
            self.write("/etc/locale.gen", f"{c['locale']} UTF-8\nen_US.UTF-8 UTF-8\n", append=True)
            self.run(["locale-gen"], chroot=True, check=False)

    def cfg_hostname(self):
        host = self.c["hostname"].lower()
        short = host.split(".")[0]
        self.write("/etc/hostname", short + "\n")
        self.write("/etc/conf.d/hostname", f'hostname="{short}"\n')
        self.write("/etc/hosts", f"127.0.0.1 localhost\n::1 localhost\n127.0.1.1 {host} {short}\n")

    def cfg_accounts(self):
        c, p, T = self.c, self.p, self.target
        name = p["name"]
        if self.zfs():
            # the pool was created on the live system: give the installed system the same host id
            if os.path.exists("/etc/hostid"):
                shutil.copy("/etc/hostid", f"{T}/etc/hostid")
            # the initramfs imports the root pool BEFORE the installed /etc/hostid is readable: it must carry the same file, for this
            # initramfs and every one a kernel update builds (dracut's zfs module installs it hostonly-only, so force it)
            from . import zfsroot
            self.write("/etc/dracut.conf.d/92-horcrux-hostid.conf", zfsroot.HOSTID_DRACUT_CONF)
            for svc in ("zfs-import", "zfs-mount"):
                initsys.enable(self, svc, "boot")
        if c["root_hash"]:
            self.run(["chpasswd", "-e"], chroot=True, input_=f"root:{c['root_hash']}\n")
        elif c["root_password"]:
            self.run(["chpasswd"], chroot=True, input_=f"root:{c['root_password']}\n")
        else:
            self.run(["passwd", "-l", "root"], chroot=True)
        keys = [k.strip() for k in c["ssh_keys"] if k.strip()]
        if keys:
            self.write("/root/.ssh/authorized_keys", "\n".join(keys) + "\n", 0o600)
            os.chmod(f"{T}/root/.ssh", 0o700)
        # web UI = system users (PAM): the administrator account lives in /etc/passwd, in wheel + horcrux-admin
        if p.get("web_auth") == "pam" and c.get("install_type", "server") != "desktop" and c.get("user_name"):
            from . import desktop
            desktop.create_user(self)
        # eix answers only from its cache: build it now so `eix` works for the administrator from the first login (the post-sync
        # hooks of eix and horcrux-firstboot refresh it once the tree is synced)
        self.eix_update()
        # every later `emerge --sync` (the update fetches the tree) refreshes it too: without the hook the index built from the empty tree
        # stays empty and `eix portage` says "No matches found" for the administrator (Patronus fresh-install runs 65283 / 67236)
        self.write("/etc/portage/postsync.d/50-eix-update", EIX_POSTSYNC, 0o755)
        # legacy first-boot web password file (products whose web UI keeps its own accounts, e.g. Patronus)
        pf = p.get("admin_password_file")
        if c["web_password"] and pf:
            self.write(pf, c["web_password"] + "\n", 0o600)
            owner = p.get("admin_password_owner", "root")
            self.run(["chown", f"{owner}:{owner}" if owner != "root" else "root:root", pf], chroot=True, check=False)
            if p.get("admin_password_cleanup", True):
                self.write("/etc/local.d/50-installer-firstboot.start", FIRSTBOOT.format(port=p["web_port"], files=pf), 0o755)
        if c["email"]:
            self.write(f"/etc/{name}/notify-email", c["email"] + "\n", 0o644)

    def cfg_services(self):
        c, p = self.c, self.p
        # live-only services are not wanted on the installed system
        for s_ in ("live-installer",):
            initsys.disable(self, s_, "default")
        # the live image's dracut config (dmsquash-live, hostonly=no) must not stay: every kernel update on the installed system would build a
        # live-ISO initramfs. The zfs module is added by 06-zfs.conf, the machine's own settings by the other dracut.conf.d files.
        try:
            os.remove(os.path.join(self.target, "etc/dracut.conf.d/live.conf"))
        except OSError:
            pass
        if initsys.target_init(self.target) == "systemd":
            # live-image-only systemd settings: the live tty1 program (getty@tty1 drop-in) and the in-RAM journal
            for f in (initsys.GETTY_DROPIN_DIR + "/00-live.conf", "etc/systemd/journald.conf.d/50-live.conf"):
                try:
                    os.remove(os.path.join(self.target, f))
                except OSError:
                    pass
            os.makedirs(os.path.join(self.target, "var/log/journal"), exist_ok=True)     # persistent journal on the installed system
            # a fresh machine id for the installed system (generated at its first boot)
            with open(os.path.join(self.target, "etc/machine-id"), "w"):
                pass
        from . import desktop as _desktop
        vm_off = _desktop.vm_services_held_back(c)
        for s_ in p["services"]:
            if s_ == "sshd" or s_ in c["services_off"] or s_ in vm_off:
                continue
            initsys.enable(self, s_, "default")
        # second line of defence for the network: before dhcpcd, every boot (dhcpcd.conf layout, ports found again by MAC)
        if initsys.installed(self, "live-netfix"):
            initsys.enable(self, "live-netfix", "boot")
        self.cfg_clock()
        # serial console keeps working when the installer was driven over a serial line
        if arch.serial_console():
            initsys.enable(self, "live-serial", "default")

    def cfg_clock(self):
        """Installed system: read the hardware clock at boot and write it back when the machine stops (hwclock replaces swclock) when the
        machine has an RTC; chrony keeps it right afterwards (rtcsync) and steps a months-off clock at the first network (makestep + the
        dhcpcd exit hook /etc/dhcpcd.exit-hook). A board without an RTC keeps swclock."""
        T = self.target
        if initsys.target_init(T) == "systemd":
            # systemd: the kernel reads the RTC at boot (CONFIG_RTC_HCTOSYS) and chrony writes it back (rtcsync); the RTC holds UTC
            if os.path.exists("/dev/rtc0"):
                self.write("/etc/adjtime", "0.0 0 0.0\n0\nUTC\n")
            return
        if os.path.exists("/dev/rtc0") and os.path.exists(f"{T}/etc/init.d/hwclock"):
            self.write("/etc/conf.d/hwclock", '# written by live-installer: the hardware clock holds UTC\nclock="UTC"\nclock_hctosys="YES"\nclock_systohc="YES"\n')
            self.run(["rc-update", "del", "swclock", "boot"], chroot=True, check=False)
            self.run(["rc-update", "add", "hwclock", "boot"], chroot=True, check=False)

    def cfg_hardening(self):
        c, T = self.c, self.target
        # ---- sshd: key-only unless the operator opted in ----
        # A drop-in, never an edit of /etc/ssh/sshd_config: that file belongs to net-misc/openssh, and editing it left a
        # ._cfg0000_sshd_config conflict on every openssh update. Gentoo's stock sshd_config only Includes sshd_config.d/*.conf
        # (no active directives of its own) and the first match wins, so SSHD_DROPIN (00-...) beats every package drop-in;
        # package-owned drop-ins are left untouched.
        self.write(SSHD_DROPIN, sshd_hardening(c["ssh_password_auth"]))
        (initsys.enable if c["ssh_enabled"] else initsys.disable)(self, "sshd", "default")
        if c["sysctl_hardening"]:
            self.write("/etc/sysctl.d/90-live-installer-hardening.conf", SYSCTL_HARDENING)
        # a server has no OpenRC user services: pam_openrc would start user.<admin> at the first console login and print a failure (H-25)
        if c.get("install_type", "server") != "desktop" and initsys.target_init(T) == "openrc":
            pam = T + initsys.PAM_SYSTEM_LOGIN
            if os.path.exists(pam):
                with open(pam) as f:
                    cur = f.read()
                new_text = initsys.pam_openrc_off(cur)
                if new_text != cur:
                    self.write(initsys.PAM_SYSTEM_LOGIN, new_text)
        # post-install console menu: login first (default) or OPNsense-style open console
        if c.get("console_open"):
            self.write("/etc/live-installer/console-open", "1\n")
            # The open console IS the menu: kernel INFO lines printed later (loop/overlay/module loads, ~20 s after boot) scroll its header
            # off the 24-row serial console (run 3242 console-menu-shown). Only errors reach the console; dmesg and the journal keep everything.
            self.write("/etc/sysctl.d/10-live-installer-console.conf", CONSOLE_OPEN_SYSCTL)
            initsys.set_tty1(T, "--noclear -n -l /usr/libexec/console-menu-session")

    def cfg_use_flags(self):
        from . import useflags
        c = self.c
        meta = useflags.load_meta()
        flags = useflags.effective_choices(meta, self.p, c["use"]) if meta else dict(c["use"].get("flags", {}))
        if flags:
            self.write("/etc/portage/package.use/00-live-installer", useflags.package_use_text(flags))
            if meta:
                imp = useflags.impact(meta, flags)
                self.write("/etc/live-installer/use-rebuild-pending",
                           "".join(f"{pk}\n" for pk, _m in imp["list"]))
                self.log(useflags.summary_line(meta, flags))
        self.write("/etc/live-installer/use-preset", c["use"].get("preset", "recommended") + "\n")

    def cfg_finish_config(self):
        c, p = self.c, self.p
        self.write("/etc/live-installer/install-type", c["install_type"] + "\n")
        # The installed system's login text is owned by sys-apps/horcrux-motd (dynamic motd + pre-login banner). The live medium's motd is not
        # in the image at all (the live session writes it into RAM at boot), but a stale copy from an older image must never survive an install.
        self.run(["rm", "-f", "/etc/motd"], chroot=True, check=False)
        self.write("/etc/live-installer/installed", time.strftime("%FT%TZ", time.gmtime()) + "\n")
        # Portage's graphics settings (VIDEO_CARDS, binary-package-safe pins, the Intel VA-API generation) from the GPUs of THIS machine, read through the chroot's
        # /sys bind mount. --force: the chroot has no booted init of its own. A failure never stops the install: first boot and every tree sync run it again.
        self.run(["/usr/sbin/horcrux-gpu", "apply", "--force"], chroot=True, check=False)
        if c.get("install_type", "server") != "desktop" and not c["root_hash"] and not c["root_password"] and has_login_user(c):
            # root stays locked: the console menu is reached by the administrator through sudo (etc/profile.d/console-menu.sh)
            self.write("/etc/live-installer/root-locked", "1\n")
        self.hw_profile, self.hw_model = (None, None)
        if c.get("hw", "auto") != "none":
            hp, hm = hwprofile.detect()
            if c.get("hw", "auto") not in ("auto", "none"):
                hp = next((x for x in hwprofile.load_profiles() if x.get("id") == c["hw"]), hp)
            self.hw_profile, self.hw_model = hp, hm
            if hp:
                self.log(f"hardware profile: {hp['id']} / {(hm or {}).get('id', 'generic')}")
        sshunlock.prepare(self)         # opt-in remote unlock config, BEFORE any initramfs is built (LUKS builds it in configure_stage)
        if initsys.installed(self, "zram-swap"):     # compressed RAM swap: the ONLY swap on servers/firewalls (no swap partition, no swapfile)
            initsys.enable(self, "zram-swap", "default")
        if not self.luks() and not self.zfs():
            # plain xfs / ext4: root, /boot and the ESP by UUID. Without these lines /boot (its own partition, the one GRUB reads) is NOT mounted on the installed
            # system, so every kernel update lands in the root file system's empty /boot and the machine keeps booting the old kernel (QEMU gate
            # package-contents-complete showed 74 missing /boot files on XFS)
            Lp = self.layout(c["disks"][0])
            self.write("/etc/fstab", plain_fstab_text(c["fs"], fsuuid(Lp[4]), fsuuid(Lp[2]), fsuuid(Lp[1]) if self.efi else "", self.efi))
        if self.swap_mode == "hibernate" and not self.luks() and not self.zfs():
            self.swap_dev = self.layout(c["disks"][0])[3]
            portableswap.prepare(self)
            self.write("/etc/fstab", portableswap.fstab_line("UUID=" + self.swap_uuid), append=True)
            portableswap.rebuild_initramfs(self)
        if self.luks():
            luksroot.configure_stage(self)
        if self.hw_profile:
            hwprofile.apply_profile(self, self.hw_profile, self.hw_model)
        self.profile_extras()

        desk = bool(self.hw_profile and self.hw_profile.get("defaults", {}).get("desktop"))      # a hardware profile with a desktop (Surface) may need the GUI libraries
        if not TYPE_KEEP_GUI.get(c["install_type"], False) and not desk:
            self.strip_live_gui()

    def strip_live_gui(self):
        """The graphical installer stack is live-only on a Server: remove it from the installed system.

        Portage cannot run in the target (the tree is not shipped), so unmerge by hand from the package
        database: delete every file a package's CONTENTS lists, empty directories, then its database entry."""
        T = self.target
        lst = os.path.join(T, "etc/live-installer/live-only-packages")
        if not os.path.exists(lst):
            return
        pkgs = [x.strip().lstrip("=") for x in open(lst).read().split() if "/" in x]
        removed = 0
        # a file that is ALSO listed by a package that stays (the glib giomodule.cache is recorded by glib and by gio-module packages) must not be deleted with
        # the live-only one: the installed server's package database would then list a missing file (QEMU gate package-contents-complete, 2026-11-04)
        keep_paths = set()
        pkgdir = os.path.join(T, "var/db/pkg")
        for cat in (os.listdir(pkgdir) if os.path.isdir(pkgdir) else []):
            for pn in os.listdir(os.path.join(pkgdir, cat)):
                if f"{cat}/{pn}" in pkgs:
                    continue
                try:
                    for line in open(os.path.join(pkgdir, cat, pn, "CONTENTS"), errors="replace"):
                        if line.startswith("obj "):
                            keep_paths.add(" ".join(line.rstrip("\n").split(" ")[1:-2]))
                        elif line.startswith("sym "):
                            keep_paths.add(line[4:].split(" -> ")[0])
                except OSError:
                    pass
        for pf in pkgs:
            vdb = os.path.join(T, "var/db/pkg", pf)
            contents = os.path.join(vdb, "CONTENTS")
            if not os.path.exists(contents):
                continue
            dirs = []
            for line in open(contents, errors="replace"):
                parts = line.rstrip("\n").split(" ")
                if parts[0] in ("obj", "sym") and len(parts) > 1:
                    path = parts[1]
                    if parts[0] == "sym":
                        path = line.split(" ", 1)[1].split(" -> ")[0]
                    if path in keep_paths:
                        continue
                    try:
                        os.unlink(os.path.join(T, path.lstrip("/")))
                        removed += 1
                    except OSError:
                        pass
                elif parts[0] == "dir" and len(parts) > 1:
                    dirs.append(line.rstrip("\n").split(" ", 1)[1])
            for d in sorted(dirs, key=len, reverse=True):
                try:
                    os.rmdir(os.path.join(T, d.lstrip("/")))
                except OSError:
                    pass
            shutil.rmtree(vdb, ignore_errors=True)
        self.log(f"removed the live-only graphical installer stack: {len(pkgs)} packages, {removed} files")
        for f in ("etc/live-installer/live-only-packages",):
            try:
                os.unlink(os.path.join(T, f))
            except OSError:
                pass

    def profile_extras(self):
        """T2 Mac profile, desktop profile, ZFS boot-environment config (new modules, see t2.py / desktop.py / zfsroot.py)"""
        from . import t2, desktop
        # hardware profile: a machine without a UART (keep_serial_console = false) keeps console=tty0 only, so the passphrase prompt is on the
        # screen; the profile's kernel_cmdline (backlight, nvidia-drm, ...) goes on the boot-environment kernel line too
        serial_ok = not (self.hw_profile and self.hw_profile.get("defaults", {}).get("keep_serial_console") is False)
        self.cmdline_extra = " ".join(x for x in ((arch.console_args() if serial_ok else ""),
                                                  " ".join(hwprofile.kernel_cmdline(self.hw_profile, self.hw_model)),
                                                  str(self.c.get("kernel_cmdline") or "").strip()) if x)
        self.kernel_glob = "*"
        hib = self.zfs() and self.swap_mode == "hibernate"
        if hib:
            zfsswap.prepare(self)         # dracut modules + resume/unlock kernel args, BEFORE t2.apply builds the initramfs
        if self.t2:
            t2.apply(self)
        if self.c.get("install_type") == "desktop":
            desktop.apply(self)
        if self.zfs():
            from . import zfsroot
            zfsroot.configure(self, self.cmdline_extra, self.kernel_glob)
        if hib:
            zfsswap.finish_config(self)   # fstab swap line, resume device, initramfs check (rebuilt here unless T2 did it)
        if self.zfs():
            from . import zfsroot
            zfsroot.ensure_initramfs_hostid(self)     # whichever step built the initramfs (or none did): it must hold the pool's hostid

    def configure_network(self):
        c, p = self.c, self.p
        dh = ["# written by live-installer"]
        wifi = c.get("wifi")
        mgmt = [("mgmt", "Management")] if p["network_mode"] != "wan-lan" else [("wan", "WAN"), ("lan", "LAN")]
        # bonds / VLANs / a management network / PPPoE: the product's own network stack creates and addresses them at the
        # first boot from the bootstrap file (write_roles); the system dhcpcd gets no static block for them
        store_net = netvirt.store_network(p, c)
        if store_net and netvirt.device(c["lan"]):
            # Exclude the static LAN before the manager's very first start. The
            # interfaces applier replaces this block when port roles change.
            dh = ["# BEGIN patronus-managed", "noipv4ll", "denyinterfaces " + netvirt.device(c["lan"]),
                  "# END patronus-managed"] + dh
        for key, _lbl in mgmt:
            n = c[key]
            if not n.get("iface") or store_net:
                continue
            ifc = n["iface"]
            if key == "mgmt":
                netlayout.ensure(n, p)
                ifc = netlayout.l3_iface(n) or ifc
                self.configure_mgmt_link(n)
                dh += [l for l in netlayout.render_dhcpcd(n).splitlines()]
            if n.get("mode") == "static":
                dh += ["", f"interface {ifc}", f"static ip_address={n['address']}"]
                if n.get("gateway"):
                    dh.append(f"static routers={n['gateway']}")
                if n.get("dns"):
                    dh.append("static domain_name_servers=" + " ".join(re.split(r"[\s,]+", n["dns"].strip())))
        if wifi:
            dh += ["", "# Wi-Fi: wpa_supplicant (started by dhcpcd's hook on the Wi-Fi interface) + dhcpcd, or NetworkManager on a desktop"]
        existing = read(f"{self.target}/etc/dhcpcd.conf")
        generated = "\n".join(dh) + "\n"
        conf = generated + existing if store_net else (existing + "\n" if existing else "") + generated
        if p["network_mode"] == "wan-lan":
            # the LAN/OPT ports are addressed by the product, never by the system dhcpcd: noipv4ll + denyinterfaces in the GLOBAL part
            # (a denyinterfaces line below an `interface` block is silently ignored by dhcpcd)
            conf = netdiag.dhcpcd_normalise(conf, deny=[x for x in [netvirt.device(c["lan"]) or c["lan"].get("iface")] + list(c.get("opt") or []) if x])
        self.write("/etc/dhcpcd.conf", conf)
        if wifi and initsys.installed(self, "NetworkManager"):
            # NetworkManager machine (desktop editions, Surface profile; wpa_supplicant backend, iwd is not enabled there): carry the Wi-Fi over as an NM keyfile that is NOT pinned to the live
            # system's interface name (wlan0 vs wlp1s0 differs on the installed system), mode 600, autoconnect
            write_nm_wifi_profile(self.target, wifi["ssid"], wifi.get("psk", ""))
        elif wifi:
            # server / no NetworkManager: wpa_supplicant.conf holds the network, dhcpcd starts wpa_supplicant for the interface and does DHCP.
            # No iwd, no extra service on either init.
            write_wifi_profile(self.target, wifi["ssid"], wifi.get("psk", ""))
        if initsys.installed(self, "NetworkManager") and c.get("mgmt", {}).get("mode") != "static" and not has_nm_ethernet_profile(self.target):
            self.log("NetworkManager: " + write_nm_wired_dhcp_profile(self.target) + " (DHCP on any wired adapter, also one plugged in after the install)")
        n_pinned = strip_pinned_interfaces(self.target)
        if n_pinned:
            self.log(f"removed the pinned interface-name from {n_pinned} NetworkManager profile(s)")
        if p["network_mode"] == "wan-lan":
            self.write_roles()
        self.write_update_channel()
        self.write_update_policy()

    def selftest_network(self):
        """Before the installer reports success: read back what it wrote for the network and prove it is what the installed system needs.
        Repairs the dhcpcd.conf layout itself; refuses (InstallError, plain words) only for what would leave the box unreachable."""
        c, p, T = self.c, self.p, self.target
        if not os.path.isdir(T):
            return
        bad, warn = [], []
        path = f"{T}/etc/dhcpcd.conf"
        txt = read(path)
        if p["network_mode"] == "wan-lan":
            lan = c["lan"].get("iface") or ""
            deny = [x for x in [netvirt.device(c["lan"]) or lan] + list(c.get("opt") or []) if x]
            probs = netdiag.dhcpcd_problems(txt, deny)
            if probs:
                self.write("/etc/dhcpcd.conf", netdiag.dhcpcd_normalise(txt, deny=deny))
                probs = netdiag.dhcpcd_problems(read(path), deny)
                self.log("self-test: dhcpcd.conf layout repaired")
            bad += [x for x in probs]
            # compare the kernel devices, not the raw ports: WAN and LAN may sit on ONE bond/port as different VLANs (bond0.20 vs bond0.30)
            wan = netvirt.device(c["wan"]) or c["wan"].get("iface") or ""
            if wan and wan == (netvirt.device(c["lan"]) or lan):
                bad.append("WAN and LAN are the same port")
            if lan and (netdiag.is_link_local(c["lan"].get("address", "")) or not c["lan"].get("address")) and not netvirt.device(c["lan"]):
                warn.append("the LAN port has no address of its own: LAN clients will not get an address")
            ports = read(f"{T}/etc/live-installer/ports.json")
            try:
                rec = json.loads(ports or "{}")
            except ValueError:
                rec = {}
            if lan and not (rec.get("LAN") or {}).get("mac"):
                warn.append("the MAC address of the LAN port was not recorded: a renamed port cannot be found again at boot")
        if not initsys.exists("live-netfix", T) and not initsys.exists("live-netfix", "/"):
            warn.append("the boot-time network repair service is not part of this image")
        for w in warn:
            self.log("self-test: warning: " + w)
        if bad:
            raise InstallError("network self-test failed, the installed system would not come up on the network: " + "; ".join(bad))
        self.log("self-test: network configuration read back from the installed system and verified")

    def write_update_policy(self):
        """the update track and policy picked at install: a drop-in the installed system imports into its database on first use (updpolicy.py)"""
        if not updpolicy.enabled(self.p):
            return
        rel = self.p["update_policy_file"]
        path = self.target + rel
        os.makedirs(os.path.dirname(path), exist_ok=True)
        open(path, "w").write(updpolicy.render(self.c, self.p))
        os.chmod(path, 0o644)
        self.log(f"update setting: {updpolicy.summary(self.c)} ({rel})")

    def write_update_channel(self):
        """the update channel picked at install, into the product's config file ([update] channel; updchan.py)"""
        from . import updchan
        ch = self.c.get("update_channel", "")
        if not (updchan.enabled(self.p) and ch):
            return
        rel = self.p["update_channel_file"]
        path = self.target + rel
        txt = open(path).read() if os.path.exists(path) else ""
        st = os.stat(path) if os.path.exists(path) else None
        open(path, "w").write(updchan.apply_toml(txt, ch))
        if st:
            os.chown(path, st.st_uid, st.st_gid)
            os.chmod(path, st.st_mode & 0o7777)
        self.log(f"update channel: {ch} ({rel} [update])")

    def configure_mgmt_link(self, n):
        """bond / VLAN of the management link for the target's own network stack (layer 3 stays with dhcpcd, see netlayout.py);
        desktop installs hand the whole link to NetworkManager. Also records the layout for the product (API, declarative export)."""
        p = self.p
        if not netlayout.is_plain(n):
            self.log("management link: " + netlayout.describe(n))
        for line in netlayout.write_target(self.target, n, initsys.target_init(self.target),
                                           lambda cmd: self.run(cmd, chroot=True, check=False),
                                           netlayout.default(p, "record").format(name=p.get("name", "horcrux")),
                                           nm=self.c.get("install_type") == "desktop"):
            self.log("management link: " + line)

    def write_roles(self):
        c = self.c
        path = f"{self.target}/etc/patronus/patronus.toml"
        txt = open(path).read() if os.path.exists(path) else ""
        wan = c["wan"].get("iface") or (c["wifi"] and c["wifi"].get("iface")) or ""
        lan = c["lan"].get("iface") or ""
        from .consolemenu import apply_roles
        if netvirt.store_network(self.p, c):
            open(path, "w").write(netvirt.apply_bootstrap(txt, c))
            self.log("first-boot network written to /etc/patronus/patronus.toml: " + "; ".join(netvirt.plan_lines(c)[:-1]))
        else:
            open(path, "w").write(apply_roles(txt, wan, lan, c.get("opt") or []))
        if c.get("opt"):
            self.log("OPT interfaces: " + ", ".join(f"OPT{i}={o}" for i, o in enumerate(c["opt"], 1)))
        self.run(["chgrp", "patronus", "/etc/patronus/patronus.toml"], chroot=True, check=False)
        self.run(["chmod", "0640", "/etc/patronus/patronus.toml"], chroot=True, check=False)
        # role -> name + MAC: a NIC that gets another name after the install (new kernel, other slot) is found again by its MAC
        mac = {n["name"]: n.get("mac", "") for n in sh_nics()}
        roles = {k: v for k, v in [("WAN", wan), ("LAN", lan)] + [(f"OPT{i}", o) for i, o in enumerate(c.get("opt") or [], 1)] if v}
        self.write("/etc/live-installer/ports.json", json.dumps({r: {"name": n, "mac": mac.get(n) or read(f"/sys/class/net/{n}/address")}
                                                               for r, n in roles.items()}, indent=1) + "\n")

    # -- boot loader ------------------------------------------------------------------
    def bootloader(self):
        c, p, T = self.c, self.p, self.target
        name = p["name"]
        L = self.layout(c["disks"][0])
        serial_ok = not (self.hw_profile and self.hw_profile.get("defaults", {}).get("keep_serial_console") is False)
        # a tablet has no UART: its LUKS prompt must be on tty0; a desktop install on a LUKS root keeps the UART but puts tty0 LAST (/dev/console = the screen)
        extra = arch.console_args(screen_last=(c.get("install_type") == "desktop" and self.luks())) if serial_ok else ""
        extra = " ".join(x for x in (extra, luksroot.grub_cmdline_stage(self) if self.luks() else "",
                                     " ".join(hwprofile.kernel_cmdline(self.hw_profile, self.hw_model)),
                                     str(c.get("kernel_cmdline") or "").strip(),
                                     portableswap.kernel_args(self) if not self.luks() else "") if x)
        self.write("/etc/default/grub", "\n".join([
            f'GRUB_DISTRIBUTOR="{p["title"]}"', 'GRUB_TIMEOUT=3', f'GRUB_CMDLINE_LINUX="{extra}"',
            'GRUB_DISABLE_OS_PROBER=true', 'GRUB_GFXPAYLOAD_LINUX=keep',
            # every kernel a top-level entry: GRUB's `fallback` (entry numbers, /etc/grub.d/11_horcrux_unattended) cannot reach into a submenu
            'GRUB_DISABLE_SUBMENU=y',
        ] + (['GRUB_TERMINAL="console serial"', f'GRUB_SERIAL_COMMAND="{arch.grub_serial_lines()}"'] if arch.grub_serial_lines() and serial_ok else [])) + "\n")
        for dev in L.values():
            self.run(f"blkid -s UUID -o value {dev}", check=False)
        self.run("udevadm trigger --subsystem-match=block --action=change; udevadm settle --timeout=10; true", check=False)
        from . import secureboot
        sb = secureboot.active(self)
        c["secure_boot_used"] = sb
        if self.efi:
            for i, disk in enumerate(c["disks"]):
                if i and self.zfs():
                    continue          # extra drives: own /boot copy + ESP via horcrux-boot-sync (zfsroot.write_grubcfg)
                l = self.layout(disk)
                mnt = "/boot/efi" if i == 0 else f"/boot/efi{i + 1}"
                if i:
                    os.makedirs(f"{T}{mnt}", exist_ok=True)
                    self.run(["mount", l[1], T + mnt])
                if sb:
                    # Secure Boot chain: shim -> our signed GRUB (all modules embedded) -> signed kernel; grub-install would put an
                    # unsigned GRUB there. The ESP grub.cfg finds this disk's /boot by UUID.
                    secureboot.install_esp(self, T + mnt, fsuuid(l[2]))
                else:
                    self.run(["grub-install", f"--target={arch.boot()['efi_target']}", f"--efi-directory={mnt}", f"--bootloader-id={p['title']}", "--removable"], chroot=True)
            if sb:
                secureboot.finish(self)
        else:
            incomplete.release(self)      # grub-install keeps boot code that is already there: take the notice out for the moment
            for disk in c["disks"]:
                self.run(["grub-install", "--target=i386-pc", disk], chroot=True)
            incomplete.park(self)         # grub-install replaced the notice: until the last step a cut must still say "not finished"
        if self.luks():
            return self.bootloader_luks(L)
        fsfix = fsuuid(L[4]) if not self.zfs() else ""
        if self.zfs():
            from . import zfsroot
            zfsroot.write_grubcfg(self)
        else:
            self.run(["grub-mkconfig", "-o", "/boot/grub/grub.cfg"], chroot=True)
            if fsfix:
                self.run(["sed", "-i", f"s#root={L[4]}\\b#root=UUID={fsfix}#g", f"{T}/boot/grub/grub.cfg"], check=False)
            # a device name in root= would break on the next boot when disks reorder
            if self.run(["grep", "-q", f"root={L[4]}", f"{T}/boot/grub/grub.cfg"], check=False) == 0:
                raise InstallError("grub.cfg still names a device in root=")

    def bootloader_luks(self, L):
        """grub-mkconfig for root-on-LUKS: /boot is a plain ext4 partition, the kernel line carries rd.luks.* + root=/dev/mapper"""
        T = self.target
        self.run(["grub-mkconfig", "-o", "/boot/grub/grub.cfg"], chroot=True)
        cfg = open(f"{T}/boot/grub/grub.cfg").read()
        if "rd.luks.uuid=" not in cfg:
            raise InstallError("grub.cfg has no rd.luks.uuid: the installed system could not unlock its root")
        if not any(os.path.exists(f"{T}/boot/{n}") for n in os.listdir(f"{T}/boot") if n.startswith("initramfs-")):
            raise InstallError("no initramfs in /boot")

    def write_zfs_grubcfg(self, L):
        from . import zfsroot
        T = self.target
        kver = sorted(f for f in os.listdir(f"{T}/lib/modules"))[-1]
        extra = arch.console_args()
        boot_uuid = fsuuid(L[2])
        gs = arch.grub_serial_lines()
        serial = (gs + "\nterminal_input console serial\nterminal_output console serial\n") if gs else ""
        cfg = f"""# generated by live-installer (root on ZFS: grub-mkconfig cannot probe it)
set timeout=3
{serial}insmod part_gpt
insmod ext2
search --no-floppy --fs-uuid --set=root {boot_uuid}
menuentry "{self.p['title']} (ZFS root)" {{
    linux /vmlinuz-{kver} root=ZFS={zfsroot.pool_name(self.c)}/ROOT{zfsroot.force_arg(self, kver)} ro {extra}
    initrd /initramfs-{kver}.img
}}
"""
        self.write("/boot/grub/grub.cfg", cfg)
        self.log("wrote a static grub.cfg for ZFS root, kernel " + kver)

    def finish(self):
        T = self.target
        # the installed system must not boot with a months-off hardware clock (chrony has no sources before the network is up)
        try:
            from . import rtc
            rtc.sync(self.log)
        except Exception as e:  # never fail an install over the clock
            self.log(f"rtc: skipped ({e})")
        incomplete.write_done_marker(self)
        self.run("sync", check=False)
        for d in ("dev", "proc", "sys", "run/horcrux-download"):
            self.run(["umount", "-R", "-l", f"{T}/{d}"], check=False)
        self.run(f"umount -R {T}/boot 2>/dev/null; true", check=False)
        if self.zfs():
            from . import zfsroot
            zfsroot.finish(self)
        else:
            self.run(["umount", "-R", T], check=False)
        if self.luks():
            luksroot.finish_stage(self)
        incomplete.clear(self)            # the very last act: the disk no longer says "not finished"
        self.log("install finished")


def sh_nics():
    try:
        return list_nics()
    except OSError:
        return []


def fsuuid(dev):
    rc, out = sh(["blkid", "-s", "UUID", "-o", "value", dev])
    return out.strip() if rc == 0 else ""


def plain_fstab_text(fs, root_uuid, boot_uuid, esp_uuid, efi=True):
    """/etc/fstab of a plain xfs/ext4 install (pure: unit tested). No swap line (zram only); /tmp is tmpfs like the xfs-luks layout."""
    opts = "noatime"
    lines = ["# written by live-installer (" + fs + ")", f"UUID={root_uuid}\t/\t{fs}\t{opts}\t0 1", f"UUID={boot_uuid}\t/boot\text4\t{opts}\t0 2"]
    if efi and esp_uuid:
        lines.append(f"UUID={esp_uuid}\t/boot/efi\tvfat\tumask=0077,{opts}\t0 2")
    lines.append("tmpfs\t/tmp\ttmpfs\tdefaults,nosuid,nodev\t0 0")
    return "\n".join(lines) + "\n"


TYPE_KEEP_GUI = {"server": False, "desktop": True}

SSHD_DROPIN = "/etc/ssh/sshd_config.d/00-horcrux-installer.conf"


def sshd_hardening(password_auth):
    """sshd settings of the install choice, written as a drop-in (sshd: first match wins, 00- sorts before every package drop-in)."""
    if password_auth:
        hard = "PermitRootLogin yes\nPasswordAuthentication yes\n"
    else:
        hard = "PermitRootLogin prohibit-password\nPasswordAuthentication no\n"
    return ("# written by live-installer (install choice: SSH password login "
            + ("on" if password_auth else "off") + "); /etc/ssh/sshd_config stays the stock openssh file\n"
            + hard + "KbdInteractiveAuthentication no\nPermitEmptyPasswords no\n")


CONSOLE_OPEN_SYSCTL = "# live-installer: open console menu: only kernel errors on the console\nkernel.printk = 3 4 1 3\n"

SYSCTL_HARDENING = """# live-installer: Server hardening (not applied to a Desktop install)
kernel.kptr_restrict = 2
kernel.dmesg_restrict = 1
kernel.unprivileged_bpf_disabled = 1
net.core.bpf_jit_harden = 2
fs.protected_hardlinks = 1
fs.protected_symlinks = 1
fs.protected_fifos = 2
fs.protected_regular = 2
net.ipv4.tcp_syncookies = 1
net.ipv4.conf.all.accept_redirects = 0
net.ipv4.conf.default.accept_redirects = 0
net.ipv4.conf.all.send_redirects = 0
net.ipv4.conf.all.accept_source_route = 0
net.ipv6.conf.all.accept_redirects = 0
"""

FIRSTBOOT = """#!/bin/sh
# one-shot: remove the first-boot web-admin password file once the service is up
( n=0
  while [ $n -lt 300 ]; do
    if ss -ltn 2>/dev/null | grep -q ':{port} '; then
      sleep 5; rm -f {files}; rm -f /etc/local.d/50-installer-firstboot.start; exit 0
    fi
    sleep 2; n=$((n+2))
  done ) >/dev/null 2>&1 &
"""


def login_rows(c, p):
    """the 'how do I sign in' lines of the finish screen (GUI and text installer): what the installed system really has"""
    user = c.get("user_name") or ""
    if p.get("web_auth") == "pam" and user:
        login = (user, "the password you set for this user (the web UI signs in system users)")
    else:
        login = ("admin", "the password you just set")
    if c.get("root_password") or c.get("root_hash"):
        console = "root  /  " + ("the root password you set" if user else "the same password")
    elif user:
        console = f"root is locked: sign in as {user} and use sudo"
    else:
        console = "root  /  the same password"
    return [("Login", login[0] + "  /  " + login[1]), ("Console", console)]


def web_url(p, host):
    """scheme://host[:port]/ - the port only when it is not the scheme's standard one (443 for https, 80 for http)"""
    scheme = p.get("web_scheme", "https")
    port = int(p.get("web_port", 443))
    std = 443 if scheme == "https" else 80
    return f"{scheme}://{host}" + ("" if port == std else f":{port}") + "/"

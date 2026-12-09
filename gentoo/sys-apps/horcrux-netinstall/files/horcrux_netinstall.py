#!/usr/bin/env python3
"""horcrux-netinstall: network install service for Horcrux machines (proxyDHCP + TFTP + HTTP(S)).

Safe by default: a machine that network-boots is told to boot its local disk ("exit" to the firmware) unless an agent has
ARMED exactly that machine. An arm is one-shot and expires; the answer file (disk passphrase, password hashes) is handed out
once, to the machine that was armed, over TLS with a per-install one-time token, and wiped from the server right after.

Flow
  firmware PXE (proxyDHCP from dnsmasq, the router's DHCP is untouched) -> TFTP shimx64.efi -> grubx64.efi (= our signed iPXE)
  or the boot stub stick (same iPXE) -> DHCP -> GET http://<server>:8080/ni/v1/boot.ipxe?mfr=..&product=..&serial=..&uuid=..&mac=..
  -> the server matches the DMI strings against /etc/horcrux-netinstall/machines/*.toml and prints a banner:
       unknown machine / not armed  -> "boot the local disk in 5 s" + exit
       armed                         -> kernel + initramfs (from the verified published ISO) + netaddon.cpio (NIC drivers + curl
                                        from the same image, a dracut hook) + a fresh one-time token
  -> the hook pulls the live squashfs (sha256-checked) and, over HTTPS (pinned CA), the answer file + profile bundle with the
     token into /run (tmpfs), then the stock installer runs `horcrux.answers=/run/netinstall/answer.toml` unattended; the
     installer re-checks the answer's own [match] (DMI) before any disk is touched.

Files (all paths from /etc/horcrux-netinstall/netinstall.toml, see DEFAULTS)
  /etc/horcrux-netinstall/machines/<host>.toml      inventory: hostname, edition, [match] dmi = {...}, macs = [...], [boot]
  /var/lib/horcrux-netinstall/state/<host>.json     armed state (no secrets: only the sha256 of the token)
  /var/lib/horcrux-netinstall/secrets/<host>/       answer.toml + bundle.tar while armed (0600, dir 0700), wiped after use
  /var/lib/horcrux-netinstall/images/<edition>/     vmlinuz, initramfs.img, squashfs.img, netaddon.cpio, meta.json
  /var/lib/horcrux-netinstall/tftp/                 shimx64.efi, grubx64.efi, mmx64.efi, undionly.kpxe (signed boot payload)
  /var/log/horcrux-netinstall/audit.log             JSON lines: arm, disarm, boot decisions, deliveries, wipes (no secrets)
"""
import argparse
import datetime as _dt
import hashlib
import hmac
import http.server
import io
import ipaddress
import json
import os
import re
import secrets
import shutil
import socket
import socketserver
import ssl
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.parse

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover - python < 3.11
    tomllib = None

VERSION = "1"
CONF = os.environ.get("HORCRUX_NETINSTALL_CONF", "/etc/horcrux-netinstall/netinstall.toml")
DEFAULTS = {
    "listen_ip": "",                 # the server's LAN address (required for serve / dnsmasq)
    "lan_cidr": "",                  # only clients in this network are served (required)
    "http_port": 8080,               # boot scripts + public boot files (kernel, initramfs, squashfs, netaddon)
    "https_port": 8443,              # answer + bundle (token, TLS, pinned CA)
    "interface": "",                 # dnsmasq interface (proxyDHCP + TFTP)
    "machines_dir": "/etc/horcrux-netinstall/machines",
    "data_dir": "/var/lib/horcrux-netinstall",
    "log_dir": "/var/log/horcrux-netinstall",
    "tls_dir": "/etc/horcrux-netinstall/tls",
    "download_url": "https://horcrux.errant.solutions/download",
    "keyring_dir": "/usr/share/horcrux-netinstall/keys",
    "default_ttl_s": 7200,           # an arm expires after 2 h unless --ttl says otherwise
    "max_ttl_s": 86400,
    "banner_wait_s": 5,
    "ram_margin_mb": 1536,           # the hook refuses when RAM < squashfs + this
    "stub_writer": "/usr/libexec/horcrux-netinstall/write-stub.sh",
    "stub_image": "/var/lib/horcrux-netinstall/tftp/horcrux-netinstall-stub.img",
}
# DMI keys iPXE can report (query parameter -> /sys/class/dmi/id name). A [match] with any other key cannot be checked by the
# server: `check` refuses it (the installer still checks the answer file's own [match]).
QUERY_DMI = {"mfr": "sys_vendor", "product": "product_name", "serial": "product_serial", "uuid": "product_uuid"}
MAC_RE = re.compile(r"^[0-9a-f]{2}(:[0-9a-f]{2}){5}$")
HOST_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,62}$")
EDITION_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,40}$")
ANSWER_RUN = "/run/netinstall/answer.toml"     # where the hook puts the answer (the installer reads it from there)
BUNDLE_RUN = "/run/netinstall/bundle.tar"
SQUASH_RUN = "/run/initramfs/squashfs.img"     # dmsquash-live root file (one of the installer's SQUASHFS_CANDIDATES)
STAGES = ("armed", "booting", "delivered")


class NIError(Exception):
    pass


# ----------------------------------------------------------------------------------------------------------------------------
# config + inventory
# ----------------------------------------------------------------------------------------------------------------------------
def _toml_load(path):
    if tomllib is None:
        raise NIError("python 3.11+ (tomllib) is required")
    with open(path, "rb") as f:
        return tomllib.load(f)


def load_conf(path=None):
    c = dict(DEFAULTS)
    p = path or CONF
    if os.path.exists(p):
        raw = _toml_load(p)
        unknown = set(raw) - set(DEFAULTS)
        if unknown:
            raise NIError(f"{p}: unknown keys {sorted(unknown)}")
        c.update(raw)
    return c


def norm(s):
    return re.sub(r"\s+", " ", (s or "").strip()).lower()


def norm_mac(m):
    m = (m or "").strip().lower().replace("-", ":")
    return m if MAC_RE.match(m) else ""


def machine_problems(m, name=None):
    p = []
    h = m.get("hostname", "")
    if not HOST_RE.match(h or ""):
        p.append(f"hostname {h!r} is not a plain host name")
    if name and h != name:
        p.append(f"hostname {h!r} differs from the file name {name!r}")
    if not EDITION_RE.match(m.get("edition", "") or ""):
        p.append("edition missing or invalid")
    mt = m.get("match")
    if not isinstance(mt, dict) or not isinstance(mt.get("dmi"), dict) or not mt["dmi"]:
        p.append("[match] dmi = { ... } is required (the machine is recognised by its DMI strings)")
    else:
        bad = [k for k in mt["dmi"] if k not in QUERY_DMI.values()]
        if bad:
            p.append(f"[match] dmi keys {bad} cannot be reported by iPXE (use {sorted(QUERY_DMI.values())})")
        if not any(k in mt["dmi"] for k in ("product_serial", "product_uuid")) and not mt.get("macs"):
            p.append("[match] needs product_serial or product_uuid (or macs): vendor+model alone matches every unit of that model")
        for k, v in mt["dmi"].items():
            if not isinstance(v, str) or not v.strip():
                p.append(f"[match] dmi {k} must be a non-empty string")
    for x in (mt or {}).get("macs", []) if isinstance(mt, dict) else []:
        if not norm_mac(x):
            p.append(f"[match] macs: {x!r} is not a MAC address")
    b = m.get("boot", {})
    if not isinstance(b, dict):
        p.append("[boot] must be a table")
    elif "kernel_args" in b and (not isinstance(b["kernel_args"], str) or any(ch in b["kernel_args"] for ch in "\n\r\"'`$;&|<>")):
        p.append("[boot] kernel_args may only hold plain kernel arguments")
    return p


def load_machines(conf):
    d = conf["machines_dir"]
    out = {}
    if not os.path.isdir(d):
        return out
    for fn in sorted(os.listdir(d)):
        if not fn.endswith(".toml"):
            continue
        name = fn[:-5]
        m = _toml_load(os.path.join(d, fn))
        probs = machine_problems(m, name)
        if probs:
            raise NIError(f"machines/{fn}: " + "; ".join(probs))
        out[name] = m
    return out


def ident_from_query(q):
    return {QUERY_DMI[k]: q.get(k, "") for k in QUERY_DMI}


def dmi_match(rule, ident):
    """every key of rule['dmi'] equals the reported string (case/space-insensitive); uuids compare without dashes"""
    for k, v in rule.get("dmi", {}).items():
        a, b = norm(ident.get(k, "")), norm(v)
        if k == "product_uuid":
            a, b = a.replace("-", ""), b.replace("-", "")
        if not a or a != b:
            return False
    return True


def find_machine(machines, ident):
    """(name, machine) when exactly one inventory entry matches, else (None, reason)"""
    hits = [(n, m) for n, m in machines.items() if dmi_match(m["match"], ident)]
    if len(hits) == 1:
        return hits[0]
    return None, ("no inventory entry matches" if not hits else "more than one inventory entry matches: " + ",".join(n for n, _ in hits))


# ----------------------------------------------------------------------------------------------------------------------------
# state, secrets, audit
# ----------------------------------------------------------------------------------------------------------------------------
_lock = threading.RLock()


def _now():
    return time.time()


def _iso(t):
    return _dt.datetime.fromtimestamp(t, _dt.timezone.utc).astimezone().isoformat(timespec="seconds") if t else ""


def _mkdir(p, mode):
    os.makedirs(p, mode=mode, exist_ok=True)
    os.chmod(p, mode)


def _paths(conf, host=None):
    d = conf["data_dir"]
    p = {"state": os.path.join(d, "state"), "secrets": os.path.join(d, "secrets"), "images": os.path.join(d, "images"),
         "tftp": os.path.join(d, "tftp")}
    if host:
        p["state_file"] = os.path.join(p["state"], host + ".json")
        p["secret_dir"] = os.path.join(p["secrets"], host)
    return p


def audit(conf, event, **kw):
    _mkdir(conf["log_dir"], 0o750)
    rec = {"time": _iso(_now()), "event": event}
    rec.update({k: v for k, v in kw.items() if v is not None})
    line = json.dumps(rec, sort_keys=True)
    fd = os.open(os.path.join(conf["log_dir"], "audit.log"), os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o640)
    try:
        os.write(fd, (line + "\n").encode())
    finally:
        os.close(fd)
    print("audit " + line, file=sys.stderr, flush=True)


def read_state(conf, host):
    p = _paths(conf, host)["state_file"]
    try:
        with open(p) as f:
            return json.load(f)
    except FileNotFoundError:
        return {"host": host, "armed": False}


def write_state(conf, host, st):
    p = _paths(conf, host)
    _mkdir(p["state"], 0o700)
    tmp = p["state_file"] + ".tmp"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump(st, f, indent=1, sort_keys=True)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, p["state_file"])


def wipe_file(path):
    """overwrite with zeros, fsync, unlink (the answer holds the disk passphrase)"""
    try:
        n = os.path.getsize(path)
    except FileNotFoundError:
        return False
    with open(path, "r+b", buffering=0) as f:
        left = n
        while left > 0:
            k = min(left, 1 << 20)
            f.write(b"\0" * k)
            left -= k
        os.fsync(f.fileno())
    os.unlink(path)
    return True


def wipe_secrets(conf, host):
    d = _paths(conf, host)["secret_dir"]
    wiped = []
    if os.path.isdir(d):
        for fn in sorted(os.listdir(d)):
            if wipe_file(os.path.join(d, fn)):
                wiped.append(fn)
        os.rmdir(d)
    return wiped


def disarm(conf, host, reason, by=None):
    with _lock:
        st = read_state(conf, host)
        was = st.get("armed", False)
        wiped = wipe_secrets(conf, host)
        st.update({"armed": False, "stage": None, "token_sha256": None, "token_ip": None, "disarmed_at": _iso(_now()),
                   "disarm_reason": reason})
        write_state(conf, host, st)
    audit(conf, "disarm", host=host, reason=reason, by=by, was_armed=was, wiped=wiped)
    return st


def expire_sweep(conf):
    """disarm (and wipe) every arm whose expiry passed"""
    d = _paths(conf)["state"]
    n = 0
    if not os.path.isdir(d):
        return 0
    for fn in os.listdir(d):
        if fn.endswith(".json"):
            host = fn[:-5]
            st = read_state(conf, host)
            if st.get("armed") and st.get("expires", 0) <= _now():
                disarm(conf, host, "expired")
                n += 1
    return n


def answer_problems(raw, has_bundle):
    p = []
    if not isinstance(raw.get("match"), dict) or not raw["match"].get("dmi"):
        p.append("the answer file must carry [match] dmi = {...} (the installer re-checks the machine before touching a disk)")
    src = (raw.get("profile") or {}).get("source")
    if has_bundle and src != BUNDLE_RUN:
        p.append(f'with a profile bundle the answer file needs [profile] source = "{BUNDLE_RUN}"')
    if not has_bundle and src and not str(src).startswith("https://"):
        p.append(f"[profile] source {src!r} is not reachable from a network install (give the bundle with --bundle)")
    if (raw.get("media") or {}).get("consume"):
        pass  # harmless: no answers volume is involved, the server wipes its copy after delivery
    return p


def arm(conf, machines, host, answer_bytes, bundle_bytes=None, ttl_s=None, by=None):
    if host not in machines:
        raise NIError(f"{host}: not in the inventory ({conf['machines_dir']}/{host}.toml)")
    ttl = int(ttl_s or conf["default_ttl_s"])
    if not 60 <= ttl <= int(conf["max_ttl_s"]):
        raise NIError(f"ttl {ttl} s outside 60..{conf['max_ttl_s']}")
    try:
        raw = tomllib.loads(answer_bytes.decode())
    except Exception as e:  # noqa
        raise NIError(f"the answer file does not parse: {e}")
    probs = answer_problems(raw, bundle_bytes is not None)
    m = machines[host]
    # the answer's [match] and the inventory must describe the same machine (no arm of host A with host B's answer)
    if not probs and not dmi_match(raw["match"], {k: v for k, v in m["match"]["dmi"].items()}) and \
            not dmi_match(m["match"], {k: v for k, v in raw["match"]["dmi"].items()}):
        probs.append("the answer file's [match] dmi does not describe the inventory machine")
    if (raw.get("global") or {}).get("hostname", host).split(".")[0] != host:
        probs.append(f"the answer file's hostname is not {host}")
    if probs:
        raise NIError("; ".join(probs))
    img = os.path.join(_paths(conf)["images"], m["edition"], "meta.json")
    if not os.path.exists(img):
        raise NIError(f"edition {m['edition']} is not imported (horcrux-netinstall import {m['edition']})")
    with _lock:
        wipe_secrets(conf, host)
        d = _paths(conf, host)["secret_dir"]
        _mkdir(_paths(conf)["secrets"], 0o700)
        _mkdir(d, 0o700)
        for fn, data in (("answer.toml", answer_bytes), ("bundle.tar", bundle_bytes)):
            if data is None:
                continue
            fd = os.open(os.path.join(d, fn), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            with os.fdopen(fd, "wb") as f:
                f.write(data)
                f.flush()
                os.fsync(f.fileno())
        st = read_state(conf, host)
        st.update({"host": host, "armed": True, "stage": "armed", "armed_at": _iso(_now()), "armed_by": by or "",
                   "expires": _now() + ttl, "expires_at": _iso(_now() + ttl), "edition": m["edition"],
                   "token_sha256": None, "token_ip": None, "has_bundle": bundle_bytes is not None,
                   "answer_sha256": hashlib.sha256(answer_bytes).hexdigest()[:12]})
        write_state(conf, host, st)
    audit(conf, "arm", host=host, by=by, ttl_s=ttl, edition=m["edition"], bundle=bundle_bytes is not None)
    return st


# ----------------------------------------------------------------------------------------------------------------------------
# boot decisions (iPXE script)
# ----------------------------------------------------------------------------------------------------------------------------
def _ipxe_text(s):
    """a value that is safe inside an iPXE echo line (no setting expansion, no command separators)"""
    return re.sub(r"[^A-Za-z0-9 ._:/,()+@=-]", "?", str(s))[:120]


def banner(lines):
    out = ["echo", "echo ================ Horcrux netinstall ================"]
    out += ["echo " + _ipxe_text(l) for l in lines]
    out.append("echo ====================================================")
    return out


def local_boot_script(conf, lines):
    w = int(conf["banner_wait_s"])
    return "\n".join(["#!ipxe"] + banner(lines + [f"Action  : boot the next device (local disk) in {w} s"]) +
                     [f"sleep {w}", "exit", ""])


def kernel_cmdline(meta, machine, conf, token, ip, mask, mac):
    base = meta["cmdline"]                       # the ISO's "Automated install" line, root replaced (import_iso)
    srv = f"https://{conf['listen_ip']}:{conf['https_port']}"
    extra = (machine.get("boot") or {}).get("kernel_args", "")
    args = [base, f"horcrux.answers={ANSWER_RUN}", f"horcrux.netinstall={srv}", f"horcrux.netinstall.token={token}",
            f"horcrux.netinstall.http_port={int(conf['http_port'])}", f"horcrux.netinstall.ip={ip}/{mask}", f"horcrux.netinstall.mac={mac}", f"horcrux.netinstall.edition={meta['edition']}",
            f"horcrux.netinstall.sha256={meta['squashfs_sha256']}", f"horcrux.netinstall.size={meta['squashfs_size']}",
            f"horcrux.netinstall.ram_margin_mb={int(conf['ram_margin_mb'])}"]
    if extra:
        args.append(extra)
    return " ".join(args)


def mask_bits(mask):
    try:
        return ipaddress.IPv4Network("0.0.0.0/" + mask).prefixlen
    except ValueError:
        return None


def boot_decision(conf, machines, q, client_ip, neigh_mac=None):
    """(script text, decision dict). Never raises for client input: anything odd = local boot."""
    ident = ident_from_query(q)
    who = " / ".join(x for x in (q.get("mfr", ""), q.get("product", ""), q.get("serial", "")) if x) or "no DMI strings"
    w = int(conf["banner_wait_s"])
    name, m = find_machine(machines, ident)
    if name is None:
        return local_boot_script(conf, [f"Machine : unknown ({who})", f"State   : not in the inventory ({m})"]), \
            {"decision": "local", "why": "unknown", "detail": m, "ident": who}
    st = read_state(conf, name)
    head = [f"Machine : {name} (matched by DMI: {who})"]
    if st.get("armed") and st.get("expires", 0) <= _now():
        disarm(conf, name, "expired")
        st = read_state(conf, name)
    if not st.get("armed"):
        return local_boot_script(conf, head + ["State   : not armed"]), {"decision": "local", "why": "not-armed", "host": name}
    macs = [norm_mac(x) for x in m["match"].get("macs", [])]
    seen = {x for x in (norm_mac(q.get("mac", "")), norm_mac(neigh_mac or "")) if x}
    if macs and not (seen & set(macs)):
        return local_boot_script(conf, head + ["State   : armed, but this NIC is not one of the MAC addresses of this machine: refused"]), \
            {"decision": "local", "why": "mac-mismatch", "host": name, "seen_macs": ",".join(sorted(seen))}
    if neigh_mac and norm_mac(q.get("mac", "")) and norm_mac(neigh_mac) != norm_mac(q.get("mac", "")):
        return local_boot_script(conf, head + ["State   : armed, but the request did not come from the NIC it names: refused"]), \
            {"decision": "local", "why": "mac-spoof", "host": name}
    bits = mask_bits(q.get("netmask", ""))
    ip = q.get("ip", "")
    try:
        ok_ip = ipaddress.IPv4Address(ip) == ipaddress.IPv4Address(client_ip)
    except ValueError:
        ok_ip = False
    if not ok_ip or bits is None or not norm_mac(q.get("mac", "")):
        return local_boot_script(conf, head + ["State   : armed, but the boot request lacks its own IP/netmask/MAC: refused"]), \
            {"decision": "local", "why": "bad-request", "host": name}
    meta_p = os.path.join(_paths(conf)["images"], m["edition"], "meta.json")
    try:
        with open(meta_p) as f:
            meta = json.load(f)
    except (OSError, ValueError):
        return local_boot_script(conf, head + [f"State   : armed, but edition {m['edition']} is not imported on the server"]), \
            {"decision": "local", "why": "no-image", "host": name}
    token = secrets.token_urlsafe(32)
    with _lock:
        st = read_state(conf, name)
        if not st.get("armed") or st.get("stage") == "delivered":
            return local_boot_script(conf, head + ["State   : not armed"]), {"decision": "local", "why": "not-armed", "host": name}
        reissue = st.get("stage") == "booting"
        st.update({"stage": "booting", "token_sha256": hashlib.sha256(token.encode()).hexdigest(), "token_ip": client_ip,
                   "token_mac": norm_mac(q.get("mac", "")), "boot_at": _iso(_now())})
        write_state(conf, name, st)
    plat = q.get("platform", "")
    base = f"http://{conf['listen_ip']}:{conf['http_port']}/ni/v1/files/{m['edition']}"
    cmd = kernel_cmdline(meta, m, conf, token, ip, bits, norm_mac(q.get("mac", "")))
    lines = head + [f"State   : ARMED for reinstall (until {st.get('expires_at', '?')})",
                    f"Action  : ERASE the internal disk and install {m['edition']} in {w} s",
                    "          (power the machine off now to cancel)"]
    s = ["#!ipxe"] + banner(lines) + [f"sleep {w}"]
    if plat == "efi":
        # shim verifies the kernel against the enrolled key when Secure Boot is on (and simply runs it when it is off)
        s.append(f"shim {base}/shimx64.efi || goto failed")
    s += [f"kernel {base}/vmlinuz {cmd} || goto failed", f"initrd {base}/initramfs.img || goto failed",
          f"initrd {base}/netaddon.cpio || goto failed", "boot || goto failed", ":failed",
          "echo Horcrux netinstall: loading the installer failed: booting the next device in 10 s", "sleep 10", "exit", ""]
    return "\n".join(s), {"decision": "install", "host": name, "edition": m["edition"], "reissued_token": reissue}


def take_secret(conf, host, kind, token, client_ip):
    """bytes of answer.toml / bundle.tar for a valid token from the bound IP, or raise NIError (logged)"""
    fn = {"answer": "answer.toml", "bundle": "bundle.tar"}[kind]
    with _lock:
        st = read_state(conf, host)
        if not st.get("armed") or st.get("stage") != "booting" or not st.get("token_sha256"):
            raise NIError("not armed / no install in progress")
        if st.get("expires", 0) <= _now():
            disarm(conf, host, "expired")
            raise NIError("arm expired")
        if not hmac.compare_digest(hashlib.sha256(token.encode()).hexdigest(), st["token_sha256"]):
            raise NIError("wrong token")
        if client_ip != st.get("token_ip"):
            raise NIError("token used from another address")
        p = os.path.join(_paths(conf, host)["secret_dir"], fn)
        if not os.path.exists(p):
            raise NIError(f"{kind} already delivered")
        with open(p, "rb") as f:
            data = f.read()
        wipe_file(p)
        st.setdefault("delivered", []).append(kind)
        left = [x for x in os.listdir(_paths(conf, host)["secret_dir"])] if os.path.isdir(_paths(conf, host)["secret_dir"]) else []
        if not left:
            # one-shot: everything handed out -> disarmed; the next network boot of this machine boots its disk
            os.rmdir(_paths(conf, host)["secret_dir"])
            st.update({"armed": False, "stage": "delivered", "token_sha256": None, "delivered_at": _iso(_now()),
                       "disarm_reason": "delivered (one-shot)"})
        write_state(conf, host, st)
    audit(conf, "deliver", host=host, kind=kind, ip=client_ip, bytes=len(data), disarmed=not left)
    return data


def host_for_token(conf, token):
    h = hashlib.sha256(token.encode()).hexdigest()
    d = _paths(conf)["state"]
    for fn in os.listdir(d) if os.path.isdir(d) else []:
        if fn.endswith(".json"):
            st = read_state(conf, fn[:-5])
            if st.get("token_sha256") and hmac.compare_digest(st["token_sha256"], h):
                return fn[:-5]
    return None


# ----------------------------------------------------------------------------------------------------------------------------
# HTTP(S) server
# ----------------------------------------------------------------------------------------------------------------------------
def neighbour_mac(ip, arp="/proc/net/arp"):
    try:
        with open(arp) as f:
            for line in f.read().splitlines()[1:]:
                x = line.split()
                if len(x) >= 4 and x[0] == ip and x[3] != "00:00:00:00:00:00":
                    return x[3].lower()
    except OSError:
        pass
    return None


PUBLIC_FILES = {"vmlinuz", "initramfs.img", "netaddon.cpio", "squashfs.img", "shimx64.efi"}


class Handler(http.server.BaseHTTPRequestHandler):
    server_version = "horcrux-netinstall/" + VERSION
    conf = None
    secure = False
    arp = "/proc/net/arp"

    def log_message(self, fmt, *a):  # noqa - one line per request on stderr (supervise-daemon log)
        sys.stderr.write("%s %s\n" % (self.client_address[0], fmt % a))

    def _send(self, code, body, ctype="text/plain; charset=utf-8"):
        b = body.encode() if isinstance(body, str) else body
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(b)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(b)

    def _lan_ok(self):
        try:
            return ipaddress.ip_address(self.client_address[0]) in ipaddress.ip_network(self.conf["lan_cidr"], strict=False)
        except ValueError:
            return False

    def do_HEAD(self):  # noqa
        self.do_GET()

    def do_GET(self):  # noqa
        conf = self.conf
        if not self._lan_ok():
            audit(conf, "refused", ip=self.client_address[0], path=self.path.split("?")[0], why="outside lan_cidr")
            return self._send(403, "outside the install LAN\n")
        u = urllib.parse.urlsplit(self.path)
        q = {k: v[0] for k, v in urllib.parse.parse_qs(u.query, keep_blank_values=True).items()}
        ip = self.client_address[0]
        try:
            if u.path == "/ni/v1/boot.ipxe" and not self.secure:
                machines = load_machines(conf)
                text, dec = boot_decision(conf, machines, q, ip, neighbour_mac(ip, self.arp))
                # one dict: a decision key can never collide with the request fields (a collision was a TypeError = server error)
                audit(conf, "boot", **{"ip": ip, "mac": q.get("mac"), "platform": q.get("platform"), **dec})
                return self._send(200, text)
            m = re.match(r"^/ni/v1/files/([a-z0-9-]+)/([a-z0-9._-]+)$", u.path)
            if m and EDITION_RE.match(m.group(1)) and m.group(2) in PUBLIC_FILES:
                return self._file(os.path.join(_paths(conf)["images"], m.group(1), m.group(2)))
            if u.path in ("/ni/v1/answer", "/ni/v1/bundle") and self.secure:
                tok = (self.headers.get("Authorization") or "").removeprefix("Bearer ").strip()
                host = host_for_token(conf, tok) if tok else None
                if not host:
                    audit(conf, "refused", ip=ip, path=u.path, why="unknown token")
                    return self._send(403, "no\n")
                try:
                    data = take_secret(conf, host, u.path.rsplit("/", 1)[1], tok, ip)
                except NIError as e:
                    audit(conf, "refused", ip=ip, path=u.path, host=host, why=str(e))
                    return self._send(403, "no\n")
                return self._send(200, data, "application/octet-stream")
            if u.path == "/ni/v1/ping":
                return self._send(200, "horcrux-netinstall " + VERSION + "\n")
        except Exception as e:  # noqa - a server bug must still answer something harmless
            audit(conf, "error", ip=ip, path=u.path, error=str(e)[:200])
            if u.path == "/ni/v1/boot.ipxe":
                return self._send(200, local_boot_script(conf, ["State   : server error (see the audit log)"]))
            return self._send(500, "error\n")
        return self._send(404, "not found\n")

    def _file(self, p):
        try:
            f = open(p, "rb")
        except OSError:
            return self._send(404, "not found\n")
        with f:
            size = os.fstat(f.fileno()).st_size
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(size))
            self.end_headers()
            if self.command == "HEAD":
                return
            try:
                self.wfile.flush()
                if not self.secure:
                    self.connection.sendfile(f)
                else:
                    shutil.copyfileobj(f, self.wfile, 1 << 20)
            except (BrokenPipeError, ConnectionResetError):
                pass


class _Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def make_servers(conf, arp="/proc/net/arp"):
    ip = conf["listen_ip"] or "0.0.0.0"
    h = type("H", (Handler,), {"conf": conf, "secure": False, "arp": arp})
    hs = type("HS", (Handler,), {"conf": conf, "secure": True, "arp": arp})
    s1 = _Server((ip, int(conf["http_port"])), h)
    s2 = _Server((ip, int(conf["https_port"])), hs)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    ctx.load_cert_chain(os.path.join(conf["tls_dir"], "server.pem"), os.path.join(conf["tls_dir"], "server.key"))
    s2.socket = ctx.wrap_socket(s2.socket, server_side=True)
    return s1, s2


def serve(conf):
    for k in ("listen_ip", "lan_cidr"):
        if not conf[k]:
            raise NIError(f"{k} is not set in {CONF}")
    load_machines(conf)          # fail early on a broken inventory
    s1, s2 = make_servers(conf)
    for s in (s1, s2):
        threading.Thread(target=s.serve_forever, daemon=True).start()
    audit(conf, "serve", http=f"{conf['listen_ip']}:{conf['http_port']}", https=f"{conf['listen_ip']}:{conf['https_port']}")
    while True:
        time.sleep(30)
        try:
            expire_sweep(conf)
        except Exception as e:  # noqa
            print(f"sweep: {e}", file=sys.stderr)


# ----------------------------------------------------------------------------------------------------------------------------
# dnsmasq (proxyDHCP + TFTP only: never a DHCP server of its own)
# ----------------------------------------------------------------------------------------------------------------------------
def tftp_problems(conf):
    """dnsmasq serves TFTP as an unprivileged user: every directory up to the TFTP root must be traversable by others and every
    boot file readable, or it refuses to start ('TFTP directory ... inaccessible') and the proxyDHCP never runs"""
    tftp = _paths(conf)["tftp"]
    out = []
    if not os.path.isdir(tftp):
        return [f"{tftp} is missing (run: horcrux-netinstall init)"]
    d = os.path.abspath(tftp)
    while True:
        if not os.stat(d).st_mode & 0o001:
            out.append(f"{d} is not traversable by the dnsmasq user (needs o+x; run: horcrux-netinstall init)")
        if d == os.path.dirname(d):
            break
        d = os.path.dirname(d)
    for n in os.listdir(tftp):
        p = os.path.join(tftp, n)
        if os.path.isfile(p) and not os.stat(p).st_mode & 0o004:
            out.append(f"{p} is not readable by the dnsmasq user")
    return out


def render_dnsmasq(conf):
    net = ipaddress.ip_network(conf["lan_cidr"], strict=False)
    if not conf["interface"] or not conf["listen_ip"]:
        raise NIError("interface and listen_ip are required")
    tftp = _paths(conf)["tftp"]
    lines = [
        "# generated by horcrux-netinstall render-dnsmasq - do not edit",
        "# proxyDHCP ONLY: this never hands out addresses (the router's DHCP stays the only DHCP server); no DNS (port=0)",
        "port=0",
        f"interface={conf['interface']}",
        "bind-interfaces",
        "except-interface=lo",
        f"dhcp-range={net.network_address},proxy,{net.netmask}",
        "dhcp-no-override",
        "log-dhcp",
        "# iPXE (our stub / chained iPXE) identifies itself with user class iPXE",
        "dhcp-userclass=set:ipxe,iPXE",
        "# UEFI x86-64 firmware PXE -> Microsoft-signed shim -> grubx64.efi from the same TFTP directory (= our signed iPXE)",
        'pxe-service=tag:!ipxe,x86-64_EFI,"Horcrux netinstall",shimx64.efi',
        'pxe-service=tag:!ipxe,BC_EFI,"Horcrux netinstall",shimx64.efi',
        "# legacy BIOS PXE (dnsmasq appends .0: undionly.0 is a copy of undionly.kpxe)",
        'pxe-service=tag:!ipxe,x86PC,"Horcrux netinstall",undionly',
        "# iPXE itself only needs the server address (proxydhcp/next-server); its embedded script asks /ni/v1/boot.ipxe",
        f'pxe-service=tag:ipxe,x86-64_EFI,"Horcrux netinstall",ipxe-noop,{conf["listen_ip"]}',
        f'pxe-service=tag:ipxe,BC_EFI,"Horcrux netinstall",ipxe-noop,{conf["listen_ip"]}',
        f'pxe-service=tag:ipxe,x86PC,"Horcrux netinstall",ipxe-noop,{conf["listen_ip"]}',
        "enable-tftp",
        f"tftp-root={tftp}",
        "tftp-max=50",
        "",
    ]
    text = "\n".join(lines)
    check_dnsmasq_text(text)
    return text


def check_dnsmasq_text(text):
    """refuse anything that could make this a second DHCP server or a DNS server on the LAN"""
    for line in text.splitlines():
        s = line.strip()
        if s.startswith("dhcp-range=") and ",proxy" not in s:
            raise NIError(f"refused: {s} is not a proxy range")
        if s.startswith("port=") and s != "port=0":
            raise NIError("refused: dnsmasq must not serve DNS (port=0)")
        if s.startswith(("dhcp-host=", "dhcp-option=3", "dhcp-option=option:router", "dhcp-authoritative")):
            raise NIError(f"refused: {s}")
    if "port=0" not in text.splitlines():
        raise NIError("refused: port=0 missing")


# ----------------------------------------------------------------------------------------------------------------------------
# ISO import: verify, extract, build netaddon.cpio
# ----------------------------------------------------------------------------------------------------------------------------
def run(cmd, **kw):
    return subprocess.run(cmd, check=True, **kw)


def gpg_verify(keyring_dir, sig, data):
    g = tempfile.mkdtemp(prefix="hxni-gpg-")
    try:
        keys = [os.path.join(keyring_dir, k) for k in sorted(os.listdir(keyring_dir)) if k.endswith((".asc", ".gpg"))]
        if not keys:
            raise NIError(f"no release keys in {keyring_dir}")
        env = dict(os.environ, GNUPGHOME=g)
        run(["gpg", "--batch", "-q", "--import"] + keys, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        r = subprocess.run(["gpg", "--batch", "--status-fd", "1", "--verify", sig, data], env=env, capture_output=True, text=True)
        if r.returncode != 0 or not re.search(r"^\[GNUPG:\] (GOODSIG|VALIDSIG) ", r.stdout, re.M):
            raise NIError(f"signature {os.path.basename(sig)} does not verify with the release key")
    finally:
        shutil.rmtree(g, ignore_errors=True)


def sha256_file(p):
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def fetch(url, dest):
    run(["curl", "-sSfL", "--retry", "5", "--proto", "=https", "-o", dest, url])


def verified_iso(conf, edition, work, iso=None, sums=None, sig=None):
    name = f"horcrux-{edition}-openrc-daily-x86_64.iso"
    if iso is None:
        iso, sums, sig = (os.path.join(work, x) for x in (name, name + ".sha256", name + ".sha256.asc"))
        for p in (sums, sig):
            fetch(conf["download_url"].rstrip("/") + "/" + os.path.basename(p), p)
        fetch(conf["download_url"].rstrip("/") + "/" + name, iso)
    gpg_verify(conf["keyring_dir"], sig, sums)
    want = open(sums).read().split()[0].lower()
    got = sha256_file(iso)
    if not hmac.compare_digest(want, got):
        raise NIError(f"{os.path.basename(iso)}: sha256 {got} does not match the signed {want}")
    return iso, got


def iso_extract(iso, inner, dest):
    run(["xorriso", "-osirrox", "on", "-indev", iso, "-extract", inner, dest], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


GRUB_ENTRY = re.compile(r'menuentry "[^"]*Automated install[^"]*"[^{]*\{\s*linux\s+/boot/vmlinuz\s+([^\n]+)\n')


def auto_cmdline(grub_cfg):
    """the ISO's own 'Automated install' kernel line (screen console variant), root= switched to the downloaded squashfs"""
    m = GRUB_ENTRY.search(grub_cfg)
    if not m:
        raise NIError("the ISO's grub.cfg has no 'Automated install' entry")
    args = [a for a in m.group(1).split() if not a.startswith(("root=", "console="))]
    if not any(a.endswith(".autoinstall=1") for a in args):
        raise NIError("the 'Automated install' entry has no <proj>.autoinstall=1")
    return " ".join([f"root=live:{SQUASH_RUN}"] + args)


# NIC drivers the hook loads (same list as the installed system's ssh-unlock initramfs, plus virtio/e1000 for VMs)
NIC_MODULES = ("e1000e e1000 igb igc ixgbe r8169 r8152 r8153_ecm tg3 bnx2 atlantic ax88179_178a asix cdc_ncm cdc_ether cdc_eem "
               "usbnet smsc95xx lan78xx virtio_net").split()
ADDON_BINS = ("usr/bin/curl", "usr/bin/ip", "usr/bin/sha256sum", "usr/bin/stat")
MOD_INDEX = ("modules.dep", "modules.dep.bin", "modules.alias", "modules.alias.bin", "modules.symbols", "modules.symbols.bin",
             "modules.builtin", "modules.builtin.bin", "modules.builtin.modinfo", "modules.order", "modules.softdep",
             "modules.devname", "modules.builtin.alias.bin", "modules.weakdep")
LIB_DIRS = ("usr/lib64", "lib64", "usr/lib", "lib")


def elf_needed(data):
    """DT_NEEDED names of an ELF64 little-endian file (empty for anything else)"""
    if data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        return []
    e_phoff, = struct.unpack_from("<Q", data, 0x20)
    e_phentsize, e_phnum = struct.unpack_from("<HH", data, 0x36)
    dyn = None
    loads = []
    for i in range(e_phnum):
        o = e_phoff + i * e_phentsize
        p_type, _flags, p_offset, p_vaddr, _pa, p_filesz = struct.unpack_from("<IIQQQQ", data, o)
        if p_type == 2:
            dyn = (p_offset, p_filesz)
        elif p_type == 1:
            loads.append((p_vaddr, p_offset, p_filesz))
    if not dyn:
        return []
    needed, strtab = [], None
    for i in range(dyn[1] // 16):
        tag, val = struct.unpack_from("<qQ", data, dyn[0] + i * 16)
        if tag == 0:
            break
        if tag == 1:
            needed.append(val)
        elif tag == 5:
            strtab = val
    if strtab is None:
        return []
    for va, off, sz in loads:
        if va <= strtab < va + sz:
            stroff = strtab - va + off
            break
    else:
        return []
    out = []
    for n in needed:
        e = data.index(b"\0", stroff + n)
        out.append(data[stroff + n:e].decode())
    return out


class Squash:
    """read files out of a squashfs image with unsquashfs (no mount, no root needed)"""

    def __init__(self, img, work):
        self.img, self.root = img, os.path.join(work, "sq")
        os.makedirs(self.root, exist_ok=True)
        lst = subprocess.run(["unsquashfs", "-lc", "-d", "", img], capture_output=True, text=True, check=True).stdout
        self.files = set(l.lstrip("/") for l in lst.splitlines() if l.strip())

    def get(self, paths):
        paths = [p for p in paths if p]
        if paths:
            subprocess.run(["unsquashfs", "-f", "-q", "-n", "-d", self.root, self.img] + paths, check=True,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def path(self, p):
        return os.path.join(self.root, p)

    def resolve(self, p, depth=0):
        """real (non-symlink) path inside the image for p, extracting what is needed"""
        if depth > 20:
            raise NIError(f"symlink loop at {p}")
        parts = p.split("/")
        for i in range(1, len(parts) + 1):
            head = "/".join(parts[:i])
            if not os.path.lexists(self.path(head)):
                self.get([head]) if i == len(parts) else None
            if os.path.islink(self.path(head)):
                t = os.readlink(self.path(head))
                t = t.lstrip("/") if t.startswith("/") else os.path.normpath(os.path.join(os.path.dirname(head), t))
                return self.resolve("/".join([t] + parts[i:]), depth + 1)
        if not os.path.exists(self.path(p)):
            self.get([p])
        return p


def find_lib(sq, name):
    for d in LIB_DIRS:
        p = f"{d}/{name}"
        if p in sq.files:
            return p
    return None


def addon_files(sq, kver):
    """{path in initramfs: (path in image, mode)} for the netaddon cpio"""
    out = {}
    todo = list(ADDON_BINS)
    seen = set()
    while todo:
        p = todo.pop()
        if p in seen:
            continue
        seen.add(p)
        real = sq.resolve(p)
        with open(sq.path(real), "rb") as f:
            data = f.read()
        out[p] = (real, 0o755)
        if real != p:
            out[real] = (real, 0o755)
        for n in elf_needed(data):
            lp = find_lib(sq, n)
            if not lp:
                raise NIError(f"{p}: library {n} not found in the image")
            todo.append(lp)
    md = f"usr/lib/modules/{kver}"
    if md + "/modules.dep" not in sq.files:
        md = f"lib/modules/{kver}"
    sq.get([f"{md}/{x}" for x in MOD_INDEX if f"{md}/{x}" in sq.files])
    dep = open(sq.path(f"{md}/modules.dep")).read()
    deps = {}
    for line in dep.splitlines():
        k, _, v = line.partition(":")
        deps[k] = v.split()
    byname = {os.path.basename(k).split(".ko")[0].replace("-", "_"): k for k in deps}
    want, mods = [byname[m] for m in NIC_MODULES if m in byname], set()
    while want:
        k = want.pop()
        if k not in mods:
            mods.add(k)
            want += deps.get(k, [])
    sq.get([f"{md}/{k}" for k in sorted(mods)])
    for k in sorted(mods):
        out[f"{md}/{k}"] = (f"{md}/{k}", 0o644)
    for x in MOD_INDEX:
        if os.path.exists(sq.path(f"{md}/{x}")):
            out[f"{md}/{x}"] = (f"{md}/{x}", 0o644)
    return out, sorted(os.path.basename(k) for k in mods)


def cpio_newc(entries):
    """entries: [(name, mode, data bytes | None for dir)] -> deterministic newc archive bytes"""
    b = io.BytesIO()
    ino = 1

    def hdr(name, mode, size):
        nonlocal ino
        n = name.encode() + b"\0"
        h = "070701" + "".join("%08X" % v for v in (ino, mode, 0, 0, 1, 0, size, 0, 0, 0, 0, len(n), 0))
        ino += 1
        b.write(h.encode() + n)
        b.write(b"\0" * ((4 - (110 + len(n)) % 4) % 4))

    dirs = set()
    for name, _m, _d in entries:
        parts = name.split("/")[:-1]
        for i in range(1, len(parts) + 1):
            dirs.add("/".join(parts[:i]))
    for d in sorted(dirs):
        hdr(d, stat.S_IFDIR | 0o755, 0)
    for name, mode, data in sorted(entries):
        hdr(name, stat.S_IFREG | mode, len(data))
        b.write(data)
        b.write(b"\0" * ((4 - len(data) % 4) % 4))
    hdr("TRAILER!!!", 0, 0)
    return b.getvalue()


def build_addon(sq, kver, hook_text, ca_pem):
    files, mods = addon_files(sq, kver)
    entries = []
    for dst, (src, mode) in files.items():
        with open(sq.path(src), "rb") as f:
            entries.append((dst, mode, f.read()))
    entries.append(("var/lib/dracut/hooks/cmdline/25-horcrux-netinstall.sh", 0o755, hook_text.encode()))
    entries.append(("etc/horcrux-netinstall-ca.pem", 0o644, ca_pem))
    entries.append(("etc/horcrux-netinstall-modules", 0o644, ("\n".join(NIC_MODULES) + "\n").encode()))
    return cpio_newc(entries), mods


def kver_of(sq):
    ks = sorted({p.split("/")[3] for p in sq.files if re.match(r"^usr/lib/modules/[^/]+/modules\.dep$", p)})
    if len(ks) != 1:
        raise NIError(f"expected exactly one kernel in the image, found {ks}")
    return ks[0]


HOOK = "/usr/share/horcrux-netinstall/netinstall-hook.sh"
if not os.path.exists(HOOK):  # running from a source tree
    HOOK = os.path.join(os.path.dirname(os.path.abspath(__file__)), "netinstall-hook.sh")


def import_iso(conf, edition, iso=None, sums=None, sig=None, hook=HOOK):
    if not EDITION_RE.match(edition):
        raise NIError("bad edition")
    images = _paths(conf)["images"]
    _mkdir(images, 0o755)
    work = tempfile.mkdtemp(prefix="hxni-import-", dir=images)
    try:
        iso, iso_sha = verified_iso(conf, edition, work, iso, sums, sig)
        new = os.path.join(work, "out")
        os.makedirs(new)
        for inner, fn in (("/boot/vmlinuz", "vmlinuz"), ("/boot/initramfs.img", "initramfs.img"), ("/boot/grub/grub.cfg", "grub.cfg"),
                          ("/LiveOS/squashfs.img", "squashfs.img"), ("/EFI/BOOT/BOOTX64.EFI", "shimx64.efi")):
            iso_extract(iso, inner, os.path.join(new, fn))
        cmd = auto_cmdline(open(os.path.join(new, "grub.cfg")).read())
        sq = Squash(os.path.join(new, "squashfs.img"), work)
        kver = kver_of(sq)
        with open(os.path.join(conf["tls_dir"], "ca.pem"), "rb") as f:
            ca = f.read()
        cpio, mods = build_addon(sq, kver, open(hook).read(), ca)
        with open(os.path.join(new, "netaddon.cpio"), "wb") as f:
            f.write(cpio)
        meta = {"edition": edition, "iso_sha256": iso_sha, "kernel": kver, "cmdline": cmd, "imported_at": _iso(_now()),
                "squashfs_sha256": sha256_file(os.path.join(new, "squashfs.img")),
                "squashfs_size": os.path.getsize(os.path.join(new, "squashfs.img")), "nic_modules": mods}
        for fn in os.listdir(new):
            os.chmod(os.path.join(new, fn), 0o644)
        with open(os.path.join(new, "meta.json"), "w") as f:
            json.dump(meta, f, indent=1, sort_keys=True)
        dst = os.path.join(images, edition)
        old = dst + ".old"
        shutil.rmtree(old, ignore_errors=True)
        if os.path.exists(dst):
            os.rename(dst, old)
        os.rename(new, dst)
        shutil.rmtree(old, ignore_errors=True)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    audit(conf, "import", edition=edition, iso_sha256=iso_sha, kernel=kver)
    return meta


def install_boot_payload(conf, tar_path, sums_sig=None):
    """unpack the signed boot payload (shim, iPXE, undionly, stub image) into the TFTP root after checking SHA256SUMS"""
    tftp = _paths(conf)["tftp"]
    _mkdir(tftp, 0o755)
    work = tempfile.mkdtemp(prefix="hxni-payload-")
    try:
        with tarfile.open(tar_path) as t:
            for m in t.getmembers():
                n = m.name[2:] if m.name.startswith("./") else m.name
                if m.isdir() and n in ("", "."):
                    continue                    # the tar's own top directory ("./", as tools/netinstall-stub writes it)
                if not m.isfile() or not n or "/" in n or n.startswith("."):
                    raise NIError(f"payload member {m.name!r} refused")
            t.extractall(work, filter="data") if hasattr(tarfile, "data_filter") else t.extractall(work)  # noqa: S202
        sums = os.path.join(work, "SHA256SUMS")
        if sums_sig:
            gpg_verify(conf["keyring_dir"], sums_sig, sums)
        listed = {}
        with open(sums) as f:
            sums_lines = f.read().splitlines()
        for line in sums_lines:
            h, _, n = line.partition("  ")
            listed[n.strip()] = h
        for n, h in listed.items():
            if not hmac.compare_digest(sha256_file(os.path.join(work, n)), h):
                raise NIError(f"payload {n}: sha256 mismatch")
        for need in ("shimx64.efi", "grubx64.efi", "undionly.kpxe"):
            if need not in listed:
                raise NIError(f"payload lacks {need}")
        for n in listed:
            shutil.copy(os.path.join(work, n), os.path.join(tftp, n))
            os.chmod(os.path.join(tftp, n), 0o644)
        shutil.copy(os.path.join(tftp, "undionly.kpxe"), os.path.join(tftp, "undionly.0"))
    finally:
        shutil.rmtree(work, ignore_errors=True)
    audit(conf, "payload", files=sorted(listed))
    return sorted(listed)


def init_tls(conf):
    d = conf["tls_dir"]
    _mkdir(d, 0o750)
    if os.path.exists(os.path.join(d, "server.pem")):
        return False
    if not conf["listen_ip"]:
        raise NIError("listen_ip must be set before the TLS certificate is made")
    with tempfile.TemporaryDirectory() as t:
        ext = os.path.join(t, "ext")
        with open(ext, "w") as f:
            f.write(f"subjectAltName=IP:{conf['listen_ip']}\nextendedKeyUsage=serverAuth\nbasicConstraints=CA:FALSE\n")
        old = os.umask(0o077)
        try:
            run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", "3650",
                 "-subj", "/CN=horcrux-netinstall CA", "-keyout", os.path.join(d, "ca.key"), "-out", os.path.join(d, "ca.pem"),
                 "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            run(["openssl", "req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes",
                 "-subj", "/CN=horcrux-netinstall", "-keyout", os.path.join(d, "server.key"), "-out", os.path.join(t, "csr")],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            run(["openssl", "x509", "-req", "-in", os.path.join(t, "csr"), "-CA", os.path.join(d, "ca.pem"), "-CAkey",
                 os.path.join(d, "ca.key"), "-CAcreateserial", "-days", "3650", "-extfile", ext, "-out", os.path.join(d, "server.pem")],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        finally:
            os.umask(old)
    os.chmod(os.path.join(d, "ca.pem"), 0o644)
    return True


# ----------------------------------------------------------------------------------------------------------------------------
# status + CLI
# ----------------------------------------------------------------------------------------------------------------------------
def status(conf, host=None):
    machines = load_machines(conf)
    hosts = [host] if host else sorted(machines)
    out = []
    for h in hosts:
        if h not in machines:
            raise NIError(f"{h}: not in the inventory")
        st = read_state(conf, h)
        if st.get("armed") and st.get("expires", 0) <= _now():
            disarm(conf, h, "expired")
            st = read_state(conf, h)
        sd = _paths(conf, h)["secret_dir"]
        out.append({"host": h, "edition": machines[h]["edition"], "armed": bool(st.get("armed")), "stage": st.get("stage"),
                    "expires_at": st.get("expires_at") if st.get("armed") else None, "armed_by": st.get("armed_by"),
                    "last_boot": st.get("boot_at"), "delivered_at": st.get("delivered_at"), "disarm_reason": st.get("disarm_reason"),
                    "secrets_on_server": sorted(os.listdir(sd)) if os.path.isdir(sd) else []})
    return out


def _read_arm_tar(stream):
    """stdin tar with answer.toml [+ bundle.tar] (so secrets never travel in argv)"""
    data = stream.read()
    ans = bun = None
    with tarfile.open(fileobj=io.BytesIO(data)) as t:
        for m in t.getmembers():
            if m.isfile() and m.name.lstrip("./") == "answer.toml":
                ans = t.extractfile(m).read()
            elif m.isfile() and m.name.lstrip("./") == "bundle.tar":
                bun = t.extractfile(m).read()
    if ans is None:
        raise NIError("the tar on stdin has no answer.toml")
    return ans, bun


def make_stub(conf, target, image=None, writer=None):
    """write the generic boot stub to a removable USB stick through the guarded writer (refuses anything else)"""
    image = image or conf["stub_image"]
    writer = writer or conf["stub_writer"]
    if not target.startswith("/dev/disk/by-id/"):
        raise NIError("give the stick as /dev/disk/by-id/usb-...")
    size = os.path.getsize(image)
    sha = sha256_file(image)
    run(["bash", writer, "check", target])
    with open(image, "rb") as f:
        run(["bash", writer, "write", target, str(size), sha], stdin=f)
    audit(conf, "make-stub", target=target, sha256=sha, bytes=size)


def main(argv=None):
    ap = argparse.ArgumentParser(prog="horcrux-netinstall", description=__doc__.split("\n")[0])
    ap.add_argument("--conf", default=None)
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("check", help="validate config + inventory")
    sub.add_parser("init", help="make directories and the TLS CA/certificate")
    sub.add_parser("serve", help="run the HTTP (boot) + HTTPS (answers) server")
    sub.add_parser("render-dnsmasq", help="print the proxyDHCP + TFTP dnsmasq config")
    p = sub.add_parser("import", help="verify a published ISO and prepare its network boot files")
    p.add_argument("edition")
    p.add_argument("--iso")
    p.add_argument("--sha256", dest="sums")
    p.add_argument("--sig")
    p = sub.add_parser("payload", help="install the signed boot payload (shim, iPXE, stub image) into the TFTP root")
    p.add_argument("tar")
    p.add_argument("--sig", help="detached release-key signature of SHA256SUMS")
    p = sub.add_parser("arm", help="arm a machine: reads a tar with answer.toml [+ bundle.tar] on stdin")
    p.add_argument("host")
    p.add_argument("--ttl", type=int)
    p.add_argument("--by", default=os.environ.get("SUDO_USER") or os.environ.get("USER", ""))
    p = sub.add_parser("disarm")
    p.add_argument("host")
    p.add_argument("--by", default=os.environ.get("SUDO_USER") or os.environ.get("USER", ""))
    p = sub.add_parser("status")
    p.add_argument("host", nargs="?")
    p.add_argument("--json", action="store_true")
    p = sub.add_parser("audit")
    p.add_argument("--tail", type=int, default=50)
    p = sub.add_parser("make-stub", help="write the boot stub to a USB stick (guarded)")
    p.add_argument("target")
    p.add_argument("--image")
    a = ap.parse_args(argv)
    conf = load_conf(a.conf)
    try:
        if a.cmd == "check":
            ms = load_machines(conf)
            for k in ("listen_ip", "lan_cidr", "interface"):
                if not conf[k]:
                    raise NIError(f"{k} is not set")
            render_dnsmasq(conf)
            bad = tftp_problems(conf)
            if bad:
                raise NIError("; ".join(bad))
            print(f"ok: {len(ms)} machine(s): {', '.join(sorted(ms)) or '-'}")
        elif a.cmd == "init":
            # data_dir 0711: dnsmasq drops to an unprivileged user and must traverse it to tftp/ (images/ is public too);
            # nothing can be listed, and state/ + secrets/ stay 0700 on their own
            _mkdir(conf["data_dir"], 0o711)
            for k, mode in (("state", 0o700), ("secrets", 0o700), ("images", 0o755), ("tftp", 0o755)):
                _mkdir(_paths(conf)[k], mode)
            _mkdir(conf["log_dir"], 0o750)
            print("tls: " + ("created" if init_tls(conf) else "exists"))
        elif a.cmd == "serve":
            serve(conf)
        elif a.cmd == "render-dnsmasq":
            sys.stdout.write(render_dnsmasq(conf))
        elif a.cmd == "import":
            m = import_iso(conf, a.edition, a.iso, a.sums, a.sig)
            print(json.dumps({k: m[k] for k in ("edition", "iso_sha256", "kernel", "squashfs_size")}))
        elif a.cmd == "payload":
            print(" ".join(install_boot_payload(conf, a.tar, a.sig)))
        elif a.cmd == "arm":
            ans, bun = _read_arm_tar(sys.stdin.buffer)
            st = arm(conf, load_machines(conf), a.host, ans, bun, a.ttl, a.by)
            print(f"armed {a.host} until {st['expires_at']} (one-shot)")
        elif a.cmd == "disarm":
            disarm(conf, a.host, "disarmed by hand", a.by)
            print(f"disarmed {a.host}")
        elif a.cmd == "status":
            rows = status(conf, a.host)
            if a.json:
                print(json.dumps(rows, indent=1))
            else:
                for r in rows:
                    print(f"{r['host']:<16} {'ARMED' if r['armed'] else 'not armed':<10} stage={r['stage'] or '-':<10} "
                          f"expires={r['expires_at'] or '-'} last_boot={r['last_boot'] or '-'} delivered={r['delivered_at'] or '-'} "
                          f"secrets_on_server={','.join(r['secrets_on_server']) or 'none'}")
        elif a.cmd == "audit":
            p = os.path.join(conf["log_dir"], "audit.log")
            lines = open(p).read().splitlines() if os.path.exists(p) else []
            print("\n".join(lines[-a.tail:]))
        elif a.cmd == "make-stub":
            make_stub(conf, a.target, a.image)
    except NIError as e:
        print(f"horcrux-netinstall: {e}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())

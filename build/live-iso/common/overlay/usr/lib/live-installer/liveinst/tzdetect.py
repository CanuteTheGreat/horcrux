"""Default time zone for the installed system: never a silent UTC on a desktop.

Order (first hit wins, every source is validated against the zoneinfo database):
  1. the live system's own zone (/etc/timezone, the /etc/localtime link) when it is not UTC
  2. a DHCP lease that carries the tz-database name (RFC 4833 option 101, `dhcpcd -U` / NetworkManager leases)
  3. network location of the public address (HTTPS, 3 s, only with a default route; switch off with horcrux.geoip=0 on the
     kernel command line or LIVEINST_GEOIP=0; the answer is only a default, the user can change it on the first screen)
detect() returns (zone, source) or (None, ""). Nothing here raises and nothing blocks longer than a few seconds.
"""
import json
import os
import re
import subprocess
import urllib.request

ZONEINFO = os.environ.get("LIVEINST_ZONEINFO", "/usr/share/zoneinfo")
_UTC = {"", "UTC", "Etc/UTC", "Etc/UCT", "UCT", "Zulu", "Etc/Zulu", "Universal", "Etc/Universal", "Factory", "localtime", "Etc/GMT", "GMT"}
GEO_URLS = ("https://ipwho.is/?fields=timezone,success", "https://worldtimeapi.org/api/ip")


def valid(zone):
    """a zone name that exists in the zoneinfo database (Area/Location, no path tricks)"""
    if not zone or zone in _UTC or not re.fullmatch(r"[A-Za-z][A-Za-z0-9_+-]*(/[A-Za-z0-9_+-]+){1,2}", zone):
        return False
    return os.path.isfile(os.path.join(ZONEINFO, zone))


def live_zone(root="/"):
    try:
        z = open(os.path.join(root, "etc/timezone")).read().strip()
        if valid(z):
            return z
    except OSError:
        pass
    try:
        t = os.readlink(os.path.join(root, "etc/localtime"))
        z = t.split("zoneinfo/", 1)[1] if "zoneinfo/" in t else ""
        if valid(z):
            return z
    except OSError:
        pass
    return None


def dhcp_zone(run=None):
    """tz-database name from a DHCP lease (dhcpcd prints new_tzdb=..., NetworkManager lease files hold `tzdb`)"""
    run = run or (lambda cmd: subprocess.run(cmd, capture_output=True, text=True, timeout=5).stdout)
    try:
        ifs = [n for n in os.listdir("/sys/class/net") if n != "lo"]
    except OSError:
        ifs = []
    for n in ifs:
        try:
            out = run(["dhcpcd", "-U", n])
        except Exception:  # noqa
            continue
        m = re.search(r"(?:new_)?tzdb='?([A-Za-z0-9_+/-]+)'?", out or "")
        if m and valid(m.group(1)):
            return m.group(1)
    return None


def has_default_route():
    try:
        return any(l.split()[1] == "00000000" for l in open("/proc/net/route").read().splitlines()[1:] if len(l.split()) > 2)
    except (OSError, IndexError):
        return False


def geoip_off():
    if os.environ.get("LIVEINST_GEOIP") == "0":
        return True
    try:
        return "horcrux.geoip=0" in open("/proc/cmdline").read().split()
    except OSError:
        return False


def geo_zone(fetch=None):
    if geoip_off() or (fetch is None and not has_default_route()):
        return None
    fetch = fetch or (lambda url: urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "live-installer"}), timeout=3).read(65536))
    for url in GEO_URLS:
        try:
            d = json.loads(fetch(url))
            z = (d.get("timezone") or {}).get("id") if isinstance(d.get("timezone"), dict) else d.get("timezone")
            if valid(z):
                return z
        except Exception:  # noqa
            continue
    return None


def detect(root="/", run=None, fetch=None):
    z = live_zone(root)
    if z:
        return z, "this live system"
    z = dhcp_zone(run)
    if z:
        return z, "the network (DHCP)"
    z = geo_zone(fetch)
    if z:
        return z, "your network location"
    return None, ""


def apply_default(c, desktop, **kw):
    """set the interactive default in config c: a detected zone, else UTC on a server and 'not chosen yet' ('') on a desktop"""
    z, src = detect(**kw)
    if z:
        c["timezone"], c["tz_source"] = z, src
    elif desktop:
        c["timezone"], c["tz_source"] = "", "unresolved"
    else:
        c["tz_source"] = "default"
    return c["timezone"]

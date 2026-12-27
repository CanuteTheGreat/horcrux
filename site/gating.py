"""Download-variant gating for the product site. Pure logic + one network helper; no third-party imports.

A systemd image is listed only if its .iso AND .iso.sha256 exist on the GitHub `daily` release. The ISO pipeline
uploads assets only after every QEMU test passed, so existence == tested. OpenRC rows are always listed.
"""
import json, os, sys, urllib.request

def release_assets(repo, tag="daily", timeout=15):
    """Asset names of the release, or None if unknown. DL_ASSETS_JSON=<file> (JSON list of names) overrides the
    network (local testing). Never raises."""
    fake = os.environ.get("DL_ASSETS_JSON")
    if fake:
        return set(json.load(open(fake)))
    try:
        req = urllib.request.Request(f"https://api.github.com/repos/CanuteTheGreat/{repo}/releases/tags/{tag}",
                                     headers={"Accept": "application/vnd.github+json", "User-Agent": "site-build"})
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return {a["name"] for a in json.load(r)["assets"]}
    except Exception as e:  # unreachable API, rate limit, bad JSON: fall back to OpenRC only
        print(f"WARNING: cannot read GitHub release assets ({e}); listing OpenRC variants only", file=sys.stderr)
        return None

def systemd_name(openrc_iso):
    assert "-openrc-" in openrc_iso, openrc_iso
    return openrc_iso.replace("-openrc-", "-systemd-", 1)

def systemd_listed(iso, assets):
    """True only if the systemd twin's .iso and .iso.sha256 are both present in `assets` (None = unknown)."""
    if not assets:
        return False
    s = systemd_name(iso)
    return s in assets and s + ".sha256" in assets

def openrc_listed(iso, assets):
    """An OpenRC row is listed when the release is unknown (None: keep the old behaviour) or both its .iso and
    .iso.sha256 exist. An edition whose first build has not passed yet (XFCE) must not link a 404."""
    if assets is None:
        return True
    return iso in assets and iso + ".sha256" in assets

def evidence_name(iso):
    return iso[:-4] + "-test-evidence.tgz"


def asset_dates(repo, tag="daily", timeout=15):
    """{asset name: 'YYYY-MM-DD HH:MM' (UTC, upload time)} of the release, {} if unknown. DL_DATES_JSON=<file> overrides the network. Never raises.
    The daily ISOs are rebuilt once a night (live-iso-nightly.yml): the download page shows when the linked file was built."""
    fake = os.environ.get("DL_DATES_JSON")
    if fake:
        return json.load(open(fake))
    try:
        req = urllib.request.Request(f"https://api.github.com/repos/CanuteTheGreat/{repo}/releases/tags/{tag}",
                                     headers={"Accept": "application/vnd.github+json", "User-Agent": "site-build"})
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return {a["name"]: (a.get("updated_at") or a.get("created_at") or "")[:16].replace("T", " ") for a in json.load(r)["assets"]}
    except Exception:
        return {}


# --- build date + commit of each published image, read from the published files themselves -------------------------------------
# The release carries <image>.cdx.json for every ISO: a CycloneDX document made FROM the ISO by the publish job (common/sbom.py): the ISO's
# SHA-256, the commit it was built from (component version) and the image's own build date (`image:built` = the ISO 9660 volume creation
# date). The page trusts it only when its hash equals the published <image>.sha256; otherwise it falls back to the upload time and says so.
import datetime as _dt
import re as _re

STALE_DAYS = 21  # a new image is built once a WEEK and only when something in the image changed (2026-12-26): an image is old only when 3 weekly builds were missed


def _fetch(url, timeout=30, limit=16 << 20):
    req = urllib.request.Request(url, headers={"User-Agent": "site-build"})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        data = r.read(limit + 1)
    if len(data) > limit:
        raise ValueError("too big")
    return data


def parse_image_doc(sbom_bytes, sha_text):
    """(built 'YYYY-MM-DDTHH:MM:SSZ', commit, how) from a published SBOM, or None when it is not this ISO's document
    (hash differs from the published .sha256) or lacks a date. how: 'image' (the ISO's own creation date) or 'sbom' (document time)."""
    try:
        doc = json.loads(sbom_bytes)
        comp = doc["metadata"]["component"]
        want = (sha_text or "").split()[0].lower() if sha_text and sha_text.split() else ""
        have = [h["content"].lower() for h in comp.get("hashes", []) if h.get("alg") == "SHA-256"]
        if not want or want not in have:
            return None
        props = {p["name"]: p["value"] for p in doc["metadata"].get("properties", [])}
        commit = props.get("image:commit") or comp.get("version") or ""
        if not _re.fullmatch(r"[0-9a-f]{7,40}", commit):
            commit = ""
        if props.get("image:built"):
            return props["image:built"], commit, "image"
        if doc["metadata"].get("timestamp"):
            return doc["metadata"]["timestamp"], commit, "sbom"
    except (ValueError, KeyError, TypeError, IndexError):
        pass
    return None


def image_info(repo, tag="daily", timeout=30):
    """{iso asset name: {"built": 'YYYY-MM-DDTHH:MM:SSZ', "commit": str, "how": 'image'|'sbom'|'upload'}} for every daily ISO of the release,
    {} if unknown. DL_INFO_JSON=<file> overrides the network. Never raises."""
    fake = os.environ.get("DL_INFO_JSON")
    if fake:
        return json.load(open(fake))
    out = {}
    try:
        req = urllib.request.Request(f"https://api.github.com/repos/CanuteTheGreat/{repo}/releases/tags/{tag}",
                                     headers={"Accept": "application/vnd.github+json", "User-Agent": "site-build"})
        with urllib.request.urlopen(req, timeout=timeout) as r:
            assets = {a["name"]: a for a in json.load(r)["assets"]}
    except Exception as e:
        print(f"WARNING: cannot read GitHub release ({e}); no build dates", file=sys.stderr)
        return {}
    for name, a in sorted(assets.items()):
        if not (name.endswith(".iso") and "-daily-" in name):
            continue
        up = (a.get("updated_at") or a.get("created_at") or "")[:19]
        info = {"built": up + "Z" if up else "", "commit": "", "how": "upload"}
        sb, sh = assets.get(name[:-4] + ".cdx.json"), assets.get(name + ".sha256")
        if sb and sh:
            try:
                got = parse_image_doc(_fetch(sb["browser_download_url"], timeout), _fetch(sh["browser_download_url"], timeout, 4096).decode("ascii", "replace"))
                if got:
                    info = {"built": got[0], "commit": got[1], "how": got[2]}
            except Exception as e:
                print(f"WARNING: {name}: cannot read its SBOM ({e}); showing the upload time", file=sys.stderr)
        out[name] = info
    return out


def _parse_utc(s):
    return _dt.datetime.strptime(s[:19], "%Y-%m-%dT%H:%M:%S").replace(tzinfo=_dt.timezone.utc)


def age_text(built, now):
    """'3 hours ago' / '2 days 5 hours ago' (plain, from the build date to `now`)."""
    secs = int((now - _parse_utc(built)).total_seconds())
    if secs < 0:
        secs = 0
    d, h = secs // 86400, secs % 86400 // 3600
    if d:
        return f"{d} day{'s' if d != 1 else ''} {h} hour{'s' if h != 1 else ''} ago"
    if h:
        return f"{h} hour{'s' if h != 1 else ''} ago"
    return "less than an hour ago"


def is_stale(built, now, days=STALE_DAYS):
    return (now - _parse_utc(built)) > _dt.timedelta(days=days)


def build_note_html(info, now, repo_url, asof):
    """The line under a download button: build date, commit and age; plain 'old' warning past STALE_DAYS. info = image_info()[iso] or None.
    The site ships no scripts, so the age is the one at page build time (`asof`); the page is rebuilt every 6 hours."""
    import html as _h
    if not info or not info.get("built"):
        return '<span class="aux built">build date unknown</span>'
    b = info["built"]
    when = b[:10] + " " + b[11:16] + " UTC"
    how = "built" if info["how"] in ("image", "sbom") else "uploaded"
    c = info.get("commit") or ""
    com = f' &middot; commit <a href="{_h.escape(repo_url)}/commit/{c}"><code>{c[:10]}</code></a>' if c else ""
    s = (f'<span class="aux built">image {how} {when}{com} &middot; {age_text(b, now)} (as of {asof})</span>'
         f'<span class="aux pkgs">The installation fetches the newest packages (needs a network); the image date above is only the installer and base system.</span>')
    if is_stale(b, now):
        s += (f'<span class="aux stale"><strong>This image is old:</strong> it is {age_text(b, now).replace(" ago", "")} old, '
              f'more than {STALE_DAYS} days: the weekly build has not been published for 3 weeks (it failed its tests or did not run). The installer still fetches the newest packages.</span>')
    return s

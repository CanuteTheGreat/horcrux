"""Download-variant gating for the product site. Pure logic + one network helper; no third-party imports.

A systemd image is listed only if its .iso AND .iso.sha256 exist on the GitHub `daily` release. The ISO pipeline
uploads assets only after every QEMU test passed, so existence == tested. OpenRC rows are always listed.
"""
import json, os, sys, time, urllib.error, urllib.parse, urllib.request
from concurrent.futures import ThreadPoolExecutor

# --- reading the release: never a hard failure, never a guess --------------------------------------------------------------------
# 2026-12-31: anonymous GitHub API calls from the shared runner address are limited to 60 an hour; a 403 turned into "no assets" and every systemd row
# into "coming soon" (horcrux ci.yml 72561, patronus deploy-site 72491). Now:
#   * the API answer is read ONCE per release and kept (the page used to ask three times);
#   * if the API says no, the release DOWNLOAD links are asked (HEAD on <release>/download/<name>: not part of the API quota) for every name the page can show;
#   * if that fails too, the LAST KNOWN list is kept and a warning printed: first the snapshot the site itself published at its last deploy (our own store),
#     then the one committed beside this file (site/release-snapshot.json). An unreadable answer is never read as "not published";
#   * checks that run on every push (SITE_ASSETS_SOURCE=cache) do not use the network for GitHub at all: they read those two snapshots only.
HERE = os.path.dirname(os.path.abspath(__file__))
BASELINE = os.path.join(HERE, "release-snapshot.json")      # committed: {"saved": "YYYY-MM-DD", "releases": {tag: {"assets": [names]}}}
SNAPSHOT_FILE = "release-snapshot.json"                       # what the deployed site publishes (site/dist/release-snapshot.json): our own store
SNAPSHOT_MAX_AGE_DAYS = 14
UA = {"User-Agent": "site-build"}
_API = {}        # (repo, tag) -> {asset name: asset json} or the exception the API gave
_SNAP = {}       # where-from cache of the two snapshots
SOURCE = {}      # tag -> "api" | "probe" | "own-site" | "baseline" | "none": how this build knows the asset list (what snapshot_text() may publish as fresh)
LISTS = {}       # tag -> sorted names, as known by this build


def _warn(msg):
    print("WARNING: " + msg, file=sys.stderr)


def _token_headers():
    t = os.environ.get("GH_READ_TOKEN") or os.environ.get("GITHUB_API_TOKEN") or ""
    return {"Authorization": "Bearer " + t} if t else {}


def _api_release(repo, tag, timeout=15):
    """{name: asset json} of the release through the API; one request per release for the whole build. Raises what the API raised."""
    key = (repo, tag)
    if key not in _API:
        try:
            req = urllib.request.Request(f"https://api.github.com/repos/CanuteTheGreat/{repo}/releases/tags/{tag}",
                                         headers={"Accept": "application/vnd.github+json", **UA, **_token_headers()})
            with urllib.request.urlopen(req, timeout=timeout) as r:
                _API[key] = {a["name"]: a for a in json.load(r)["assets"]}
        except Exception as e:
            _API[key] = e
    v = _API[key]
    if isinstance(v, Exception):
        raise v
    return v


def _probe(repo, tag, candidates, timeout=20):
    """Which of `candidates` exist on the release, asked through the public download links (HEAD, redirects followed): no API quota. A name that answers 404
    is absent; ANY other answer (429, 5xx, no network) means the question was not answered: None, never a guess."""
    def one(n):
        try:
            req = urllib.request.Request(f"https://github.com/CanuteTheGreat/{repo}/releases/download/{tag}/{urllib.parse.quote(n)}", method="HEAD", headers=UA)
            urllib.request.urlopen(req, timeout=timeout).close()
            return n, True
        except urllib.error.HTTPError as e:
            return (n, False) if e.code == 404 else (n, None)
        except Exception:
            return n, None
    with ThreadPoolExecutor(8) as ex:
        res = list(ex.map(one, sorted(set(candidates))))
    if any(v is None for _, v in res):
        return None
    return {n for n, v in res if v}


def _parse_snapshot(text):
    d = json.loads(text)
    if not isinstance(d, dict) or not isinstance(d.get("releases"), dict):
        raise ValueError("not a release snapshot")
    return d


def _snapshot(repo):
    """(snapshot dict, 'own-site' | 'baseline') or (None, 'none'): the site's own last published list when it is younger than SNAPSHOT_MAX_AGE_DAYS and
    answers, else the committed one."""
    if repo in _SNAP:
        return _SNAP[repo]
    got = (None, "none")
    if os.environ.get("SITE_SNAPSHOT_URL", "x") != "":
        url = os.environ.get("SITE_SNAPSHOT_URL") or f"https://{repo}.errant.solutions/{SNAPSHOT_FILE}"
        try:
            req = urllib.request.Request(url, headers=UA)
            with urllib.request.urlopen(req, timeout=10) as r:
                d = _parse_snapshot(r.read(4 << 20))
            age = (time.time() - time.mktime(time.strptime(d.get("saved", "1970-01-01"), "%Y-%m-%d"))) / 86400
            if age <= SNAPSHOT_MAX_AGE_DAYS:
                got = (d, "own-site")
            else:
                _warn(f"the site's own release snapshot is {age:.0f} days old; not used")
        except Exception as e:
            _warn(f"cannot read the site's own release snapshot ({e})")
    if got[0] is None:
        try:
            got = (_parse_snapshot(open(BASELINE).read()), "baseline")
        except Exception as e:
            _warn(f"cannot read the committed release snapshot {BASELINE} ({e})")
    _SNAP[repo] = got
    return got


def _from_snapshot(repo, tag):
    d, where = _snapshot(repo)
    if d is None or tag not in d["releases"]:
        return None, where, ""
    return set(d["releases"][tag]["assets"]), where, d.get("saved", "")


def release_assets(repo, tag="daily", timeout=15, candidates=None):
    """Asset names of the release, or None if truly unknown (no API, no download-link answer, no snapshot). DL_ASSETS_JSON=<file> (JSON list of names)
    overrides everything (local testing). SITE_ASSETS_SOURCE=cache: the two snapshots only, no GitHub (checks that run on every push). Never raises.
    `candidates`: every name the page can link; they are asked through the download links when the API refuses."""
    fake = os.environ.get("DL_ASSETS_JSON")
    if fake:
        return set(json.load(open(fake)))
    if os.environ.get("SITE_ASSETS_SOURCE") == "cache":
        names, where, saved = _from_snapshot(repo, tag)
        SOURCE[tag] = where if names is not None else "none"
        LISTS[tag] = sorted(names or [])
        return names
    try:
        names = set(_api_release(repo, tag, timeout))
        SOURCE[tag], LISTS[tag] = "api", sorted(names)
        return names
    except Exception as e:
        why = f"{e}"
    if candidates:
        got = _probe(repo, tag, candidates)
        if got is not None:
            _warn(f"the GitHub API refused ({why}); the {tag} asset list was read through the download links instead")
            SOURCE[tag], LISTS[tag] = "probe", sorted(got)
            return got
    names, where, saved = _from_snapshot(repo, tag)
    if names is not None:
        _warn(f"cannot read GitHub release assets ({why}); keeping the last known list of {tag} ({where}, saved {saved})")
        SOURCE[tag], LISTS[tag] = where, sorted(names)
        return names
    _warn(f"cannot read GitHub release assets ({why}) and there is no last known list; the {tag} downloads are shown as not checked")
    SOURCE[tag] = "none"
    return None


def snapshot_text(repo):
    """The text of site/dist/release-snapshot.json (our own store): this build's list when it was read from GitHub (API or download links) today, else the
    snapshot it started from unchanged, so a stale list ages out instead of being re-dated by a build that only copied it."""
    import datetime
    today = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d")
    fresh = [t for t, w in SOURCE.items() if w in ("api", "probe")]
    old = None if fresh and len(fresh) == len(SOURCE) else _snapshot(repo)[0]      # nothing to keep: no need to ask for the old one
    rel = dict((old or {}).get("releases", {}))
    saved = (old or {}).get("saved", today)
    for t in fresh:
        rel[t] = {"assets": LISTS[t]}
    if fresh and len(fresh) == len(SOURCE):
        saved = today
    return json.dumps({"saved": saved, "releases": rel}, indent=1, sort_keys=True) + "\n"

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
    """{asset name: 'YYYY-MM-DD HH:MM' (UTC, upload time)} of the release, {} if unknown. DL_DATES_JSON=<file> overrides the network. Never raises."""
    fake = os.environ.get("DL_DATES_JSON")
    if fake:
        return json.load(open(fake))
    try:
        return {n: (a.get("updated_at") or a.get("created_at") or "")[:16].replace("T", " ") for n, a in _api_release(repo, tag, timeout).items()}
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
    if os.environ.get("SITE_ASSETS_SOURCE") == "cache":
        return {}
    try:
        assets = _api_release(repo, tag, timeout)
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

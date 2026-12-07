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

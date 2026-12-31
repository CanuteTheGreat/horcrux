#!/usr/bin/env python3
"""image-stale.py IMAGE: does the PUBLISHED image (netvm, usbvm or audiovm) need a rebuild because a package in it has a newer published version?

The image is assembled from published packages (the newest the binhost has at build time: on purpose, a security fix in Patronus, busybox or alsa-utils must
reach the image). Nothing in the repo changes when one publishes, so the scheduled run of occlumency-images.yml asks this script:
reads the newest published image archive (GitHub `daily` release), takes the package list from its signed manifest, and compares every package with
the newest version of the same package in the binhost's index. Prints `stale: <why>` and exits 0 when a rebuild is needed (also when no image has been
published yet), prints `fresh` and exits 1 otherwise. Network errors are NOT "fresh": they exit 2 so the run is red and someone sees it.
usage: image-stale.py netvm|usbvm|audiovm [--index URL] [--release URL] [--max-age-days N]
--max-age-days: also stale when the published image is older than N days (the weekly rebuild: a signed image is never older than a week, so the host's "newest accepted" moves on).
"""
import argparse, io, json, re, sys, tarfile, time, urllib.request

def get(url, n=60):
    req = urllib.request.Request(url, headers={"User-Agent": "image-stale"})
    return urllib.request.urlopen(req, timeout=n).read()

def vkey(v):  # enough of Gentoo's version order for sorting versions of ONE package: numbers, _pNNN suffixes, -rN
    return [(0, int(x)) if x.isdigit() else (1, x) for x in re.findall(r"\d+|[a-z]+", v)]

def split(cpv):  # app-misc/ca-certificates-20260816.3.131.1-r1 -> (app-misc/ca-certificates, 20260816.3.131.1-r1)
    m = re.match(r"^(.*?)-(\d.*)$", cpv)
    return (m.group(1), m.group(2)) if m else (cpv, "")

def newest_in_index(text):
    best = {}
    for line in text.splitlines():
        if line.startswith("CPV: "):
            n, v = split(line[5:].strip())
            if n not in best or vkey(v) > vkey(best[n]):
                best[n] = v
    return best

ap = argparse.ArgumentParser()
ap.add_argument("image", choices=["netvm", "usbvm", "audiovm"])
ap.add_argument("--index", default="https://binhost.errant.solutions/amd64/openrc/Packages")
ap.add_argument("--release", default="https://api.github.com/repos/CanuteTheGreat/horcrux/releases/tags/daily")
ap.add_argument("--max-age-days", type=float, default=0)
a = ap.parse_args()
try:
    assets = json.loads(get(a.release))["assets"]
    pn = f"horcrux-{a.image}-image-"
    tars = sorted((x for x in assets if re.fullmatch(re.escape(pn) + r"\d.*\.tar", x["name"])),
                  key=lambda x: vkey(x["name"][len(pn):-4]))
    if not tars:
        print(f"stale: no {a.image} image has been published yet"); sys.exit(0)
    last = tars[-1]
    tf = tarfile.open(fileobj=io.BytesIO(get(last["browser_download_url"], 600)))
    manifest = json.load(tf.extractfile("manifest.json"))
    idx = newest_in_index(get(a.index, 120).decode())
except Exception as e:  # noqa
    print(f"error: {e}", file=sys.stderr); sys.exit(2)
why = []
if "vmlinuz" not in [f.get("name") for f in manifest.get("files", [])]:
    why.append("the image has no kernel of its own (vmlinuz is not in its signed manifest)")
if manifest.get("kind") != f"{a.image}-image":
    why.append(f"the published archive is of kind {manifest.get('kind')!r}")
for cpv in manifest["packages"]:
    n, v = split(cpv)
    if n in idx and vkey(idx[n]) > vkey(v):
        why.append(f"{n} {v} -> {idx[n]}")
age = (time.time() - manifest.get("created", 0)) / 86400
if a.max_age_days and age > a.max_age_days:
    why.append(f"the published image is {age:.1f} days old (rebuilt at least every {a.max_age_days:g})")
if why:
    print(f"stale: {last['name']} was built with older packages: " + "; ".join(why)); sys.exit(0)
print(f"fresh: {last['name']} has the newest published version of all {len(manifest['packages'])} packages"); sys.exit(1)

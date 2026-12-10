#!/usr/bin/env python3
"""ci-variant-unchanged.py <image-id>   exit 0 = this image's last daily PASSED and nothing that goes into the image changed since: do not build it again.
exit 1 = build (no/red marker, marker older than 7 days = the weekly full sweep, API/git trouble, or an ISO-relevant path changed).

Used by the nightly (ci-already-published.sh, schedule runs only) so a night with only docs/mobile/site changes, or a change to one desktop
variant's private layer, builds just what it affects instead of every image (the 7 images are ~1900 kvm job-minutes). Anything not known to be
irrelevant counts as relevant. Run from the checkout root (HEAD = $GITHUB_SHA)."""
import json, os, re, subprocess, sys, time, urllib.request
from datetime import datetime

SWEEP_DAYS = 7
# top-level paths that never end up in an ISO (the app crates, gentoo/, build/ and everything not listed are relevant)
IRRELEVANT = re.compile(r"^(docs|site|examples|positioning|horcrux-ios|horcrux-mobile|horcrux-mobile-android|horcrux-desktop|terraform-provider-horcrux)/|^(?!build/|gentoo/|deploy/).*\.md$"
                        r"|^\.forgejo/workflows/(?!live-iso)|^ci/(?!iso-|gen-|sysctl-guard|apt-install|check-iso)|^build/live-iso/project/variants/(surface|surface-kernel|t2)/")


def chain(image, root="."):
    """DE variant layers an image is built from (project/variants/<v>/requires), core always"""
    de = image.rsplit("-", 2)[0].rsplit("-", 1)[0] if image.count("-") >= 2 else image      # xfce-openrc-x86_64 -> xfce; server-systemd-aarch64 -> server
    out = {"core"}
    if de != "server":
        todo = [de]
        while todo:
            v = todo.pop()
            if v in out:
                continue
            out.add(v)
            try:
                todo += open(os.path.join(root, "build/live-iso/project/variants", v, "requires")).read().split()
            except OSError:
                pass
    return out


def relevant(path, image, layers):
    if IRRELEVANT.search(path):
        return False
    m = re.match(r"^build/live-iso/project/variants/([^/]+)/", path)
    if m:
        return m.group(1) in layers
    return True


def main():
    image = sys.argv[1]
    srv, repo, sha = (os.environ.get(k, "") for k in ("GITHUB_SERVER_URL", "GITHUB_REPOSITORY", "GITHUB_SHA"))
    if not (srv and repo and sha):
        return 1
    req = urllib.request.Request(f"{srv}/api/v1/repos/{repo}/releases/tags/daily-status-{image}")
    try:
        b = json.loads(json.load(urllib.request.urlopen(req, timeout=30)).get("body") or "{}")
        prev, when = b.get("sha", ""), datetime.fromisoformat(b["time"].replace("Z", "+00:00")).timestamp()
    except Exception as e:
        print(f"{image}: no usable status marker ({e}): build"); return 1
    if b.get("result") != "pass" or not re.fullmatch(r"[0-9a-f]{40}", prev):
        print(f"{image}: last daily was {b.get('result')}: build"); return 1
    if time.time() - when > SWEEP_DAYS * 86400:
        print(f"{image}: last passing daily is older than {SWEEP_DAYS} days: weekly full sweep, build"); return 1
    r = subprocess.run(["git", "fetch", "-q", "--depth=1", "origin", prev], capture_output=True, text=True)
    if r.returncode:
        print(f"{image}: cannot fetch {prev[:8]}: build"); return 1
    d = subprocess.run(["git", "diff", "--name-only", prev, "HEAD"], capture_output=True, text=True)
    if d.returncode:
        print(f"{image}: git diff failed: build"); return 1
    files = [f for f in d.stdout.splitlines() if f]
    layers = chain(image)
    hit = [f for f in files if relevant(f, image, layers)]
    if hit:
        print(f"{image}: {len(hit)} of {len(files)} changed files since {prev[:8]} go into the image (e.g. {hit[0]}): build"); return 1
    print(f"{image}: passed at {prev[:8]}; the {len(files)} files changed since touch nothing in this image: skip (full sweep after {SWEEP_DAYS} days)")
    return 0


if __name__ == "__main__":
    sys.exit(main())

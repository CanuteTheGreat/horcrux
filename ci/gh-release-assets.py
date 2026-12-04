#!/usr/bin/env python3
"""gh-release-assets.py RELEASE_ID : every asset of a GitHub release (all pages) as one JSON list of
{"id", "name", "size", "digest"} on stdout (ci/publish-console.sh). Env: GH_RELEASE_TOKEN, GH_REPO
(default CanuteTheGreat/horcrux). A failed request is an error (exit 1), never a short list."""
import json
import os
import sys
import time
import urllib.request


def get(url, token):
    last = None
    for attempt in range(5):
        try:
            req = urllib.request.Request(url, headers={
                "Authorization": "Bearer " + token, "Accept": "application/vnd.github+json",
                "X-GitHub-Api-Version": "2022-11-28", "User-Agent": "horcrux-publish-console"})
            with urllib.request.urlopen(req, timeout=60) as r:
                return json.load(r)
        except Exception as e:  # transient API errors: retry, then fail loudly
            last = e
            time.sleep(5 * (attempt + 1))
    raise SystemExit(f"gh-release-assets: {url}: {last}")


def main():
    rid = sys.argv[1]
    token = os.environ["GH_RELEASE_TOKEN"]
    repo = os.environ.get("GH_REPO", "CanuteTheGreat/horcrux")
    out, page = [], 1
    while True:
        a = get(f"https://api.github.com/repos/{repo}/releases/{rid}/assets?per_page=100&page={page}", token)
        if not a:
            break
        out += [{"id": x["id"], "name": x["name"], "size": x["size"], "digest": x.get("digest") or ""} for x in a]
        page += 1
    json.dump(out, sys.stdout)


if __name__ == "__main__":
    main()

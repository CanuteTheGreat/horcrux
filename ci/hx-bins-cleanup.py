#!/usr/bin/env python3
"""Delete this run's hx-bins-api / hx-bins-ws artifacts once every job that uses them has finished green (Ron 2026-12-23: CI
artifacts are kept far too long; the two sets are ~25 GB/day and only the Test shards of the SAME run read them).

Called by the last job of ci.yml (`hx-bins-cleanup`, `if: always()`) with the results of the jobs it needs:

  hx-bins-cleanup.py --api URL --run RUN_ID --token-env TOKEN --builds RESULT --shards RESULT

  * shards "success" and both builds "success"  -> delete the artifacts of this run (Forgejo's own API, DELETE
    /repos/{o}/{r}/actions/artifacts/{id}; Forgejo removes the files itself in its next cleanup_actions pass)
  * anything else (a shard failed or was cancelled, a build failed, skipped) -> KEEP them. A re-run of the failed shard then
    finds them (download-artifact in the shard reads them again) and re-running that shard re-runs this job after it, which
    deletes them once the shard is green. Kept artifacts still expire after 1 day (retention-days: 1 on the uploads).
  * Never fails the run: a delete that does not work is a warning (the 1-day retention is the backstop).

Only artifacts named in NAMES and belonging to RUN_ID are ever touched.
"""
import argparse
import json
import os
import sys
import time
import urllib.error
import urllib.request

NAMES = ("hx-bins-api", "hx-bins-ws")


def call(method, url, token, tries=4):
    last = None
    for i in range(tries):
        try:
            req = urllib.request.Request(url, method=method, headers={"Authorization": "token " + token})
            with urllib.request.urlopen(req, timeout=60) as r:
                body = r.read()
            return json.loads(body) if body and method == "GET" else None
        except urllib.error.HTTPError as e:
            if e.code in (404, 410):
                return None if method == "DELETE" else []
            last = e
        except Exception as e:  # network/5xx: retry
            last = e
        time.sleep(2 * (i + 1))
    raise RuntimeError(f"{method} {url}: {last}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--api", required=True)
    ap.add_argument("--run", required=True)
    ap.add_argument("--token-env", default="TOKEN")
    ap.add_argument("--builds", required=True, help="comma separated results of the build jobs")
    ap.add_argument("--shards", required=True, help="result of the consumer jobs")
    a = ap.parse_args()
    token = os.environ.get(a.token_env, "")
    if not token:
        print("::warning::no token: artifacts stay until their 1-day retention ends")
        return 0
    results = a.builds.split(",") + [a.shards]
    if any(r != "success" for r in results):
        print(f"keeping {', '.join(NAMES)}: results {results} (a failed/cancelled job may be re-run and must find them again)")
        return 0
    try:
        arts = call("GET", f"{a.api}/actions/runs/{a.run}/artifacts", token) or []
        arts = arts.get("artifacts", []) if isinstance(arts, dict) else arts
    except Exception as e:
        print(f"::warning::cannot list the run's artifacts ({e}); they expire after 1 day")
        return 0
    n = freed = 0
    for art in arts:
        if art.get("name") not in NAMES or art.get("expired"):
            continue
        try:
            call("DELETE", f"{a.api}/actions/artifacts/{art['id']}", token)
            n += 1
            freed += int(art.get("size_in_bytes") or 0)
            print(f"deleted {art['name']} (id {art['id']}, {int(art.get('size_in_bytes') or 0) / 1e6:.0f} MB)")
        except Exception as e:
            print(f"::warning::could not delete {art['name']} {art['id']}: {e}")
    print(f"hx-bins cleanup: {n} artifact(s), {freed / 1e6:.0f} MB released")
    return 0


sys.exit(main())

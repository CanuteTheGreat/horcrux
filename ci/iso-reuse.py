#!/usr/bin/env python3
"""iso-reuse.py: use the handoff artifacts of an EARLIER nightly run instead of building (live-iso-nightly.yml input reuse_run).

  iso-reuse.py check --run ID --only img[,img...]   validate the source run + artifacts; writes reuse_sha=<build commit> to $GITHUB_OUTPUT
  iso-reuse.py fetch --run ID --name ARTIFACT --dest DIR    download one artifact of that run and unpack it into DIR

Why: a build costs hours; when only the TEST side was wrong (stale harness) the images are fine. The dispatched commit supplies the
harness (tests, publish scripts); the images are published under the BUILD's commit (ci-run.sh reads REUSE_SHA through GITHUB_SHA).
Refused: a run that is not of THIS repo (the API is repo-scoped: an id of another repo is 404), not live-iso-nightly.yml, not on main, not
scheduled/dispatched, an image without an unexpired handoff + build-phase artifact, a build phase that did not pass.
Env: GITHUB_REPOSITORY, GITHUB_SERVER_URL, FORGEJO_TOKEN (read access to the repo's Actions API), GITHUB_OUTPUT. --api overrides the base (tests).
"""
import argparse, io, json, os, re, shutil, sys, tempfile, urllib.error, urllib.request, zipfile

WORKFLOW = "live-iso-nightly.yml"
IMG_RE = re.compile(r"^[a-z0-9]+(-[a-z0-9]+)*-(openrc|systemd)-(x86_64|aarch64)$")


def die(msg):
    print(f"::error::reuse_run refused: {msg}", file=sys.stderr)
    sys.exit(1)


def base(a):
    if a.api:
        return a.api.rstrip("/")
    srv = os.environ.get("GITHUB_SERVER_URL", "https://git.canutethegreat.com")
    repo = os.environ.get("GITHUB_REPOSITORY") or die("GITHUB_REPOSITORY not set")
    return f"{srv}/api/v1/repos/{repo}"


def req(url, stream=False):
    h = {}
    if os.environ.get("FORGEJO_TOKEN"):
        h["Authorization"] = "token " + os.environ["FORGEJO_TOKEN"]
    return urllib.request.urlopen(urllib.request.Request(url, headers=h), timeout=120)


def getj(url):
    try:
        return json.load(req(url))
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return None
        die(f"API {url.split('/api/v1')[-1]} answered {e.code}")


def run_info(api, rid):
    if not re.fullmatch(r"[0-9]{1,9}", rid or ""):
        die(f"'{rid}' is not a run id")
    r = getj(f"{api}/actions/runs/{rid}")
    if not r:
        die(f"run {rid} does not exist in this repository (another repo's run id is not accepted)")
    if r.get("workflow_id") != WORKFLOW:
        die(f"run {rid} is {r.get('workflow_id')}, not {WORKFLOW}")
    if r.get("prettyref") != "main":
        die(f"run {rid} ran on '{r.get('prettyref')}', only main nightlies are accepted")
    if r.get("trigger_event") not in ("schedule", "workflow_dispatch"):
        die(f"run {rid} was triggered by '{r.get('trigger_event')}', not a nightly (schedule/dispatch)")
    sha = r.get("commit_sha", "")
    if not re.fullmatch(r"[0-9a-f]{40}", sha):
        die(f"run {rid} has no full commit sha")
    return r


def artifacts(api, rid):
    out = {}
    rows = []
    for page in range(1, 40):   # the API pages at 30 (newest first): a busy nightly has more, and the oldest handoff is on the LAST page
        d = getj(f"{api}/actions/runs/{rid}/artifacts?page={page}")
        d = d.get("artifacts", []) if isinstance(d, dict) else (d or [])
        if not d:
            break
        rows += d
    for a in rows:
        if a.get("expired"):
            continue
        if a["name"] not in out or a["id"] > out[a["name"]]["id"]:
            out[a["name"]] = a
    return out


def unpack(api, art, dest):
    os.makedirs(dest, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=dest, suffix=".zip", delete=False) as f:
        tmp = f.name
        with req(f"{api}/actions/artifacts/{art['id']}/zip") as r:
            shutil.copyfileobj(r, f, 1 << 20)
    try:
        with zipfile.ZipFile(tmp) as z:
            z.extractall(dest)
    finally:
        os.unlink(tmp)


def check_parts(api, a, imgs):
    """reuse_shards: the shards NOT re-run must already be green in an earlier run of the SAME handoff (the source run itself or a reuse run of it)"""
    nmap = dict(x.split("=") for x in a.nshards_map.split(",") if "=" in x)
    if not (a.parts_run and a.shards and imgs and imgs[0] in nmap):
        die("reuse_shards needs reuse_parts_run and a known image")
    a.nshards = int(nmap[imgs[0]])
    if len(imgs) != 1:
        die("reuse_shards works on one image at a time")
    img = imgs[0]
    pr = run_info(api, a.parts_run)
    arts = artifacts(api, a.parts_run)
    # Reuse runs dispatched before run-name existed carry the plain nightly title. They are accepted only if they were dispatched
    # after the source run and built nothing themselves (no own handoff of this image): they can only have tested a reused handoff.
    legacy = ((pr.get("title") or "") == "Live ISO nightly (all variants)" and pr.get("trigger_event") == "workflow_dispatch"
              and int(a.parts_run) > int(a.run) and f"{img}-handoff" not in arts)
    if a.parts_run != a.run and not legacy and not (pr.get("title") or "").startswith(f"Live ISO reuse of run {a.run} ({img})"):
        die(f"parts run {a.parts_run} is not a reuse run of run {a.run} for {img} (title '{pr.get('title')}')")
    rerun = {int(x) for x in re.split(r"[,\s]+", a.shards) if x}
    if not rerun or any(k < 1 or k > a.nshards for k in rerun):
        die(f"shards '{a.shards}' out of range 1..{a.nshards}")
    for k in range(1, a.nshards + 1):
        if k in rerun:
            continue
        nm = f"{img}-p-t{k}"
        if nm not in arts:
            die(f"parts run {a.parts_run} has no unexpired artifact '{nm}' (shard {k} not green there or expired)")
        with tempfile.TemporaryDirectory() as t:
            unpack(api, arts[nm], t)
            js = [os.path.join(dp, f) for dp, _, fs in os.walk(t) for f in fs if f == f"phase-t{k}.json"]
            if not js or json.load(open(js[0])).get("result") != "pass":
                die(f"{nm} of run {a.parts_run} did not pass")
    print(f"ok: shards {sorted(set(range(1, a.nshards + 1)) - rerun)} of {img} are green in run {a.parts_run}")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("cmd", choices=["check", "fetch"])
    p.add_argument("--run", required=True)
    p.add_argument("--only", default="")
    p.add_argument("--name")
    p.add_argument("--dest")
    p.add_argument("--api")
    p.add_argument("--parts-run", default="", help="check: run whose green test shards stand in for the shards that are not re-run")
    p.add_argument("--shards", default="", help="check: comma list of the shard numbers that ARE re-run (the others come from --parts-run)")
    p.add_argument("--nshards-map", default="", help="check: img=count,... (from the generator)")
    a = p.parse_args()
    api = base(a)
    r = run_info(api, a.run)
    if a.cmd == "fetch":
        art = artifacts(api, a.run).get(a.name) or die(f"run {a.run} has no unexpired artifact '{a.name}'")
        unpack(api, art, a.dest)
        print(f"fetched {a.name} of run {a.run} (build commit {r['commit_sha'][:10]}) into {a.dest}")
        return
    imgs = [i for i in re.split(r"[,\s]+", a.only) if i]
    if not imgs:
        die("give the image(s) in `only` (one dispatch per image)")
    arts = artifacts(api, a.run)
    for img in imgs:
        if not IMG_RE.match(img):
            die(f"'{img}' is not an image id")
        for nm in (f"{img}-handoff", f"{img}-p-build"):
            if nm not in arts:
                die(f"run {a.run} has no unexpired artifact '{nm}' (build not finished, failed, or the artifact expired)")
        with tempfile.TemporaryDirectory() as t:
            unpack(api, arts[f"{img}-p-build"], t)
            js = [os.path.join(dp, f) for dp, _, fs in os.walk(t) for f in fs if re.fullmatch(r"phase-build\.json", f)]
            if not js:
                die(f"{img}: the build phase of run {a.run} left no phase-build.json")
            ph = json.load(open(js[0]))
            if ph.get("result") != "pass":
                die(f"{img}: the build phase of run {a.run} did not pass ({ph.get('failed_step')})")
    if a.parts_run or a.shards:
        check_parts(api, a, imgs)
    print(f"ok: run {a.run} (main nightly, build commit {r['commit_sha']}) has green handoffs for: {' '.join(imgs)}")
    if os.environ.get("GITHUB_OUTPUT"):
        with open(os.environ["GITHUB_OUTPUT"], "a") as f:
            f.write(f"reuse_sha={r['commit_sha']}\n")


if __name__ == "__main__":
    main()

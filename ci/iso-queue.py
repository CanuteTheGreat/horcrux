#!/usr/bin/env python3
"""iso-queue.py: the one place that knows what an ISO nightly run covers, whether a newer queued run supersedes it, and how long a run takes.

  iso-queue.py gate  [--out FILE]   no-stacking gate of the nightly (called by ci/iso-nightly-gate.sh gate): decides go=yes|no, prints sel=<selection>
  iso-queue.py eta   [variant...]   honest queue position + ETA for a run that would be dispatched now (used by ci/iso-dispatch.py)
Environment: GITHUB_API_URL/GITHUB_SERVER_URL + GITHUB_REPOSITORY (+ FORGEJO_TOKEN), GITHUB_RUN_NUMBER (gate), ISO_ONLY / ISO_VARIANT /
ISO_MODE (the gate's own dispatch inputs), ISO_QUEUE_FIXTURE=<json> (offline tests: {"runs": [...], "variants": [...], "now": epoch}).

A run's SELECTION is the set of variant ids it builds: the dispatch inputs `only` + `variant` (comma lists; a token matches every id that contains
all its '-' parts: `xfce` = xfce-openrc-x86_64, `server-systemd` = both archs, `aarch64` = every arm64 image), empty = ALL. Its MODE is `daily`
(publishes) or `dry`; a scheduled run is ALL + daily. Run A COVERS run B when A's selection contains B's and A's mode is at least B's (daily >= dry).
"""
import json, os, re, statistics, sys, time, urllib.request

NIGHTLY = "live-iso-nightly.yml"


def api_get(path):
    base = os.environ.get("GITHUB_SERVER_URL", "https://git.canutethegreat.com").rstrip("/")
    h = {"User-Agent": "iso-queue/1"}
    if os.environ.get("FORGEJO_TOKEN"):
        h["Authorization"] = "token " + os.environ["FORGEJO_TOKEN"]
    req = urllib.request.Request(f"{base}/api/v1/repos/{os.environ['GITHUB_REPOSITORY']}/{path}", headers=h)
    return json.load(urllib.request.urlopen(req, timeout=30))


def load():
    """(runs, variant ids, now). Runs of every status, newest first, as the Forgejo API returns them."""
    fx = os.environ.get("ISO_QUEUE_FIXTURE")
    if fx:
        d = json.load(open(fx)); return d["runs"], d["variants"], d.get("now", time.time())
    runs = []
    for st in ("running", "waiting", "blocked", "success", "failure"):
        try:
            runs += api_get(f"actions/runs?status={st}&limit=50").get("workflow_runs", [])
        except Exception as e:
            print(f"::warning::iso-queue: API {st}: {e}", file=sys.stderr)
    wf = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".forgejo", "workflows")
    ids = sorted(re.sub(r"^live-iso-|\.yml$", "", f) for f in os.listdir(wf) if re.fullmatch(r"live-iso-.+-.+-.+\.yml", f))
    return runs, ids, time.time()


def ts(v):
    if v in (None, "", 0):
        return 0.0
    if isinstance(v, (int, float)):
        return float(v) if v > 0 else 0.0
    from datetime import datetime
    return datetime.fromisoformat(v).timestamp()


def resolve(tokens, ids):
    """tokens -> (set of ids, unknown tokens); no tokens = ALL"""
    toks = [t.strip() for t in re.split(r"[,\s]+", tokens or "") if t.strip()]
    if not toks:
        return set(ids), []
    out, bad = set(), []
    for t in toks:
        parts = set(t.split("-"))
        m = {i for i in ids if i == t or parts <= set(i.split("-"))}
        (out.update(m) if m else bad.append(t))
    return out, bad


def inputs_of(run):
    try:
        return (json.loads(run.get("event_payload") or "{}").get("inputs") or {})
    except Exception:
        return {}


def describe(run, ids):
    """(selection set, mode) of a run"""
    if run.get("trigger_event") == "workflow_dispatch":
        i = inputs_of(run)
        sel, _ = resolve(",".join(x for x in (i.get("only"), i.get("variant")) if x), ids)
        return sel, (i.get("mode") or "dry")
    return set(ids), "daily"


def covers(a, b, ids):
    sa, ma = describe(a, ids); sb, mb = describe(b, ids)
    return sb <= sa and (ma == "daily" or mb != "daily")


def idx(r):
    return int(r.get("index_in_repo") or str(r.get("html_url", "")).rstrip("/").rsplit("/", 1)[-1] or 0)


def label(r, ids):
    s, m = describe(r, ids)
    return f"run {idx(r)} ({'all' if s == set(ids) else ','.join(sorted(s))}; {m}; {r.get('trigger_event')}; {r.get('status')})"


def wall_estimate(runs, ids, sel):
    """median wall minutes of recent finished nightlies of the same SHAPE (all variants vs the same number of variants), None without history"""
    allv = sel == set(ids)
    xs = []
    for r in runs:
        if r.get("workflow_id") != NIGHTLY or r.get("status") not in ("success", "failure"):
            continue
        a, b = ts(r.get("started")), ts(r.get("stopped"))
        s, _ = describe(r, ids)
        if not (a and b and b > a) or (b - a) < 20 * 60:       # a skipped/superseded run ends in seconds: not a measurement
            continue
        if (s == set(ids)) == allv and (allv or len(s) == len(sel)):
            xs.append((b - a) / 60)
    return statistics.median(xs[:8]) if xs else None


def queue_ahead(runs, ids, now, me=None):
    """nightly (and other ISO) runs that run before a new one: [(run, remaining minutes or None)]"""
    ahead = []
    for r in sorted(runs, key=idx):
        if not str(r.get("workflow_id", "")).startswith("live-iso") or r.get("status") not in ("running", "waiting", "blocked"):
            continue
        if me is not None and idx(r) == me:
            continue
        sel, _ = describe(r, ids)
        est = wall_estimate(runs, ids, sel)
        st = ts(r.get("started")) if r.get("status") == "running" else 0
        rem = None if est is None else (max(est - (now - st) / 60, 15.0) if st else est)
        ahead.append((r, rem))
    return ahead


def cmd_gate(out):
    runs, ids, now = load()
    me = int(os.environ.get("GITHUB_RUN_NUMBER") or 0)
    only, variant, mode = os.environ.get("ISO_ONLY", ""), os.environ.get("ISO_VARIANT", ""), os.environ.get("ISO_MODE", "")
    sel, bad = resolve(",".join(x for x in (only, variant) if x), ids)
    lines, go, reason = [], "yes", "clear"
    def emit(k, v):
        print(f"{k}={v}")
        if out:
            open(out, "a").write(f"{k}={v}\n")
    if bad:
        print(f"::error::unknown variant {bad}; valid ids: {', '.join(ids)} (a token matches every id that contains all its '-' parts, e.g. xfce, server-systemd, aarch64)")
        emit("go", "no"); emit("reason", "unknown variant"); emit("sel", ""); return 1
    allv = sel == set(ids)
    emit("sel", "all" if allv else "," + ",".join(sorted(sel)) + ",")
    mine = next((r for r in runs if idx(r) == me and r.get("workflow_id") == NIGHTLY), None) or {"trigger_event": "workflow_dispatch" if mode else "schedule",
                                                                                                "event_payload": json.dumps({"inputs": {"only": only, "variant": variant, "mode": mode}})}
    busy = [r for r in runs if str(r.get("workflow_id", "")).startswith("live-iso") and idx(r) != me and r.get("status") == "running"]
    sup = [r for r in runs if r.get("workflow_id") == NIGHTLY and idx(r) > me and r.get("status") in ("waiting", "blocked") and covers(r, mine, ids)]
    if busy:
        go, reason = "no", "another ISO run is still going (no stacking): " + "; ".join(label(r, ids) for r in busy)
    elif sup:
        go, reason = "no", "superseded: the newer queued " + label(sup[0], ids) + " builds everything this run would"
    emit("go", go); emit("reason", reason.replace("\n", " "))
    summ = os.environ.get("GITHUB_STEP_SUMMARY")
    behind = [r for r in runs if r.get("workflow_id") == NIGHTLY and idx(r) > me and r.get("status") in ("waiting", "blocked")]
    msg = f"### ISO nightly gate: {'GO' if go == 'yes' else 'SKIP'}\n- this run: {'all variants' if allv else ', '.join(sorted(sel))}; mode {describe(mine, ids)[1]}\n- {reason}\n"
    if behind and go == "yes":
        msg += "- queued behind this run: " + "; ".join(label(r, ids) for r in behind) + "\n"
    print(("::notice::" if go == "yes" else "::warning::") + reason)
    if summ:
        open(summ, "a").write(msg)
    return 0


def cmd_eta(tokens):
    runs, ids, now = load()
    sel, bad = resolve(",".join(tokens), ids)
    if bad:
        print(f"unknown variant {bad}; valid ids: {', '.join(ids)}"); return 2
    ahead = queue_ahead(runs, ids, now)
    est = wall_estimate(runs, ids, sel)
    tot, unknown = 0.0, False
    print(f"selection: {'ALL' if sel == set(ids) else ', '.join(sorted(sel))}")
    for r, rem in ahead:
        print(f"  ahead: {label(r, ids)}  ~{'?' if rem is None else '%d min' % rem} left")
        if rem is None: unknown = True
        else: tot += rem
    if est is None:
        print("ETA: no finished comparable run in the history, cannot estimate"); return 0
    print(f"this run alone: ~{est:.0f} min (median wall time of the last finished runs of this shape)")
    print(f"ETA: starts in ~{tot:.0f} min{'+ (unknown runs ahead)' if unknown else ''}, finishes in ~{tot + est:.0f} min ({(tot + est) / 60:.1f} h)")
    return 0


if __name__ == "__main__":
    a = sys.argv[1:]
    if a[:1] == ["gate"]:
        sys.exit(cmd_gate(a[a.index("--out") + 1] if "--out" in a else None))
    if a[:1] == ["eta"]:
        sys.exit(cmd_eta(a[1:]))
    print(__doc__); sys.exit(2)

#!/usr/bin/env python3
"""Offline self-test of iso-queue.py (the no-stacking / supersede / ETA logic) with fixture runs. Exit 1 on a failure."""
import importlib.util, json, os, sys
spec = importlib.util.spec_from_file_location("q", os.path.join(os.path.dirname(os.path.abspath(__file__)), "iso-queue.py"))
q = importlib.util.module_from_spec(spec); spec.loader.exec_module(q)
IDS = ["server-openrc-x86_64", "xfce-openrc-x86_64", "server-systemd-aarch64", "server-openrc-aarch64"]
def run(n, status, trig="workflow_dispatch", variant="", mode="daily", started=0, stopped=0):
    return {"index_in_repo": n, "html_url": f"x/runs/{n}", "workflow_id": q.NIGHTLY, "status": status, "trigger_event": trig,
            "event_payload": json.dumps({"inputs": {"variant": variant, "mode": mode}}), "started": started, "stopped": stopped}
bad = []
def check(name, cond):
    print(("ok   " if cond else "FAIL ") + name)
    if not cond: bad.append(name)
check("token xfce -> xfce-openrc-x86_64 only", q.resolve("xfce", IDS)[0] == {"xfce-openrc-x86_64"})
check("token aarch64 -> both arm images", q.resolve("aarch64", IDS)[0] == {"server-systemd-aarch64", "server-openrc-aarch64"})
check("unknown token reported", q.resolve("kde", IDS)[1] == ["kde"])
check("empty = all", q.resolve("", IDS)[0] == set(IDS))
a, b = run(5, "waiting"), run(6, "waiting", variant="xfce")
check("all-run covers xfce-run", q.covers(a, b, IDS)); check("xfce-run does not cover all-run", not q.covers(b, a, IDS))
check("dry does not cover daily", not q.covers(run(7, "waiting", mode="dry"), run(8, "waiting", mode="daily"), IDS))
check("schedule run = all + daily", q.describe({"trigger_event": "schedule"}, IDS) == (set(IDS), "daily"))
# wall estimate ignores skipped runs (< 20 min) and other shapes
hist = [run(1, "success", started=1000, stopped=1000 + 4 * 3600), run(2, "success", started=1000, stopped=1060), run(3, "success", variant="xfce", started=1000, stopped=4600)]
check("wall estimate all = 240 min", q.wall_estimate(hist, IDS, set(IDS)) == 240)
check("wall estimate xfce = 60 min", q.wall_estimate(hist, IDS, {"xfce-openrc-x86_64"}) == 60)
check("no history -> None", q.wall_estimate([], IDS, set(IDS)) is None)
# gate: a running ISO run blocks; a newer covering queued run supersedes; otherwise go
def gate(runs, me, **env):
    f = "/tmp/iso-queue-fixture.%d.json" % os.getpid(); json.dump({"runs": runs, "variants": IDS, "now": 0}, open(f, "w"))
    out = "/tmp/iso-queue-out.%d" % os.getpid(); open(out, "w").close()
    os.environ.update(ISO_QUEUE_FIXTURE=f, GITHUB_RUN_NUMBER=str(me), ISO_ONLY="", ISO_VARIANT=env.get("variant", ""), ISO_MODE=env.get("mode", "daily"))
    rc = q.cmd_gate(out); d = dict(l.split("=", 1) for l in open(out).read().splitlines()); os.remove(f); os.remove(out); return rc, d
rc, d = gate([run(10, "running", started=1), run(11, "waiting")], 11); check("running run in flight -> go=no", d["go"] == "no")
rc, d = gate([run(10, "waiting"), run(11, "waiting")], 10); check("older queued run covered by newer -> superseded", d["go"] == "no" and "superseded" in d["reason"])
rc, d = gate([run(10, "waiting", variant="xfce"), run(11, "waiting")], 11); check("newer all-run is not blocked by an older xfce run", d["go"] == "yes")
rc, d = gate([run(10, "success"), run(11, "waiting", variant="xfce")], 11, variant="xfce"); check("alone -> go, sel=,xfce-openrc-x86_64,", d["go"] == "yes" and d["sel"] == ",xfce-openrc-x86_64,")
rc, d = gate([run(11, "waiting")], 11, variant="kde"); check("unknown variant fails with list", rc == 1 and d["go"] == "no")
sys.exit(1 if bad else 0)

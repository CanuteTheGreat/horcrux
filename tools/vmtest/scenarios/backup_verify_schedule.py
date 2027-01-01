"""The backups check themselves and somebody hears of a bad one: ON A REAL INSTALLED HORCRUX (stage A of the prepared images: an OLD installation,
so "on by default after the update" is tested on an existing database), with the manager under test dropped in.

    python3 -m vmtest run scenarios/backup_verify_schedule.py --arg base=BASE.qcow2 --arg key=BASE.key --arg bin=/path/horcrux-api --arg cli=/path/horcrux
        --arg repo=/path/horcrux-checkout --out DIR

What every `check` in result.json proves:
  1. the settings are ON after the manager is replaced (no row in the old database = the defaults), and can be changed and read back by the CLI
  2. seven guests with data, each backed up (three with the dedup store, four as tar.zst); one is left whole as the control
  3. a chunk is emptied, one is cut off, one has a flipped bit; an archive is emptied, one is cut off, one has a flipped bit
  4. the window is shortened to "now ... now + 20 min" (CLI); the SCHEDULED run verifies every backup by itself (nobody presses Verify) and finds all six
  5. the verify runs in the idle IO class (read from /proc while it runs)
  6. the alert path: a webhook notification channel receives ONE message per bad backup, with the words "make a new backup of <guest> now"
  7. `horcrux backup verify-status` and GET /api/backups/verify-status say 6 failed, 6 open alarms; /metrics has the gauges
  8. the manager is restarted: nothing is verified twice, the alarms are still open and nobody is told again
  9. a new backup of each bad guest: the closing messages arrive (one per bad backup), the alarms are closed, the status says 0 open
Not covered: a long verify over a window edge (unit tests), a real NFS/remote storage.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import http.server
import functools
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Nic, NodeSpec, Test  # noqa: E402
from vmtest.recipes import PW  # noqa: E402

HTTP_PORT = 18102
SINK_PORT = 18103
DEDUP = ["g1", "g2", "g3", "g7"]      # g7 stays whole
TAR = ["g4", "g5", "g6"]
HOW = {"g1": "empty", "g2": "cut", "g3": "flip", "g4": "empty", "g5": "cut", "g6": "flip"}

SINK = r"""#!/usr/bin/env python3
import http.server, sys
class H(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        n = int(self.headers.get("content-length") or 0)
        body = self.rfile.read(n).decode("utf-8", "replace")
        open("/tmp/sink.log", "a").write(body.replace("\n", " ") + "\n")
        self.send_response(200); self.end_headers(); self.wfile.write(b"ok")
    do_PUT = do_POST
    def log_message(self, *a): pass
http.server.ThreadingHTTPServer(("0.0.0.0", %d), H).serve_forever()
""" % SINK_PORT

DAMAGE = r"""#!/usr/bin/env python3
import glob, json, os, sys
guest, how = sys.argv[1], sys.argv[2]
idx = sorted(glob.glob("/var/lib/horcrux/storage/local/dump/*-%s-*" % guest))
idx = [p for p in idx if not p.endswith(".partial") and "/.hxchunks/" not in p]
assert len(idx) == 1, idx
p = idx[0]
if p.endswith(".hxidx"):
    d = json.load(open(p))
    f = max(d["files"], key=lambda f: f["size"])
    h = f["chunks"][0]
    p = os.path.join(os.path.dirname(p), ".hxchunks", h[0:2], h[2:4], h)
size = os.path.getsize(p)
if how == "empty":
    open(p, "wb").close()
elif how == "cut":
    os.truncate(p, size // 2)
else:
    with open(p, "r+b") as fh:
        fh.seek(size // 2); b = fh.read(1); fh.seek(size // 2); fh.write(bytes([b[0] ^ 0x10]))
print(p, how, size)
"""


def define(args):
    base, key = args["base"], args["key"]
    node = NodeSpec(name="hx", mem=int(args.get("mem", 3072)), cpus=2, firmware="uefi", cpu="host", disks=[Disk(path=base)],
                    nics=[Nic("user", forwards={"ssh": 22, "web": 443})], ssh_key=key, console="none", boot_timeout=900)

    def run(m):
        n = m.hx
        out = m.out
        env = f"HX_API=https://127.0.0.1:443 HX_USER=hxadmin HX_PASS='{PW}' "

        def hx(method, path, body=None, ok=True):
            c = f"{env}python3 /root/hx_node.py api {method} {path}" + (f" '{json.dumps(body)}'" if body is not None else "")
            r = json.loads(n.succeed(c, timeout=300).strip().splitlines()[-1])
            if ok and r["status"] >= 300:
                raise AssertionError(f"{method} {path}: {r}")
            return r

        def cli(cmd, timeout=300):
            return n.execute(f"{env}horcrux {cmd} 2>&1", timeout)

        def status():
            return hx("GET", "/backups/verify-status")["body"]

        def healthy(t=300):
            n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, t, 3, "api health")

        m.phase("the old installation boots (an overlay of the prepared stage A image)")
        n.start()
        n.wait_for_ssh(900)
        n.wait_for_unit("horcrux-api", 300)

        m.phase("the manager under test and the CLI are dropped in")
        d = tempfile.mkdtemp(prefix="hxbv-")
        for src, name in ((args["bin"], "horcrux-api"), (args["cli"], "horcrux"), (os.path.join(args["repo"], "horcrux-api/tests/hx_node.py"), "hx_node.py")):
            try:
                os.link(src, os.path.join(d, name))
            except OSError:
                shutil.copy(src, os.path.join(d, name))
        open(os.path.join(d, "sink.py"), "w").write(SINK)
        open(os.path.join(d, "damage.py"), "w").write(DAMAGE)
        h = http.server.ThreadingHTTPServer(("0.0.0.0", HTTP_PORT), functools.partial(http.server.SimpleHTTPRequestHandler, directory=d))
        h.RequestHandlerClass.log_message = lambda *a, **k: None
        threading.Thread(target=h.serve_forever, daemon=True).start()
        try:
            for f, dst, mode in (("horcrux-api", "/tmp/horcrux-api.new", "755"), ("horcrux", "/tmp/horcrux.new", "755"), ("hx_node.py", "/root/hx_node.py", "755"),
                                 ("sink.py", "/root/sink.py", "755"), ("damage.py", "/root/damage.py", "755")):
                n.succeed(f"curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/{f} -o {dst} && chmod {mode} {dst}", timeout=900)
        finally:
            h.shutdown()
            shutil.rmtree(d, ignore_errors=True)
        old = n.succeed("horcrux-api --version 2>&1 | head -1; true").strip()
        n.stop_unit("horcrux-api")
        n.succeed("install -m755 /tmp/horcrux-api.new /usr/bin/horcrux-api && install -m755 /tmp/horcrux.new /usr/bin/horcrux")
        n.start_unit("horcrux-api")
        n.wait_for_unit("horcrux-api", 120)
        healthy(240)
        m.note("old-manager-replaced", True, old)

        m.phase("1. on by default on an existing installation")
        st = status()
        m.check("verify-is-on-after-the-update", st["enabled"] is True and st["window"] == "02:00-05:00", json.dumps(st)[:300])
        rc, txt = cli("backup verify-schedule")
        m.check("cli-shows-the-settings", rc == 0 and '"byte_budget_gb": 200' in txt and '"enabled": true' in txt, txt[-300:])
        rc, txt = cli("backup verify-schedule --budget-gb 150 --repeat-alarm-days 0")
        sched = hx("GET", "/backups/verify-schedule")["body"]
        m.check("cli-changes-the-settings-and-the-web-api-reads-them", rc == 0 and sched["byte_budget_gb"] == 150, txt[-200:])
        rc, txt = cli("backup verify-schedule --window 25:00-05:00")
        m.check("a-wrong-window-is-refused", rc != 0, txt[-200:])
        cli("backup verify-schedule --budget-gb 200")

        m.phase("2. seven guests with data and a backup of each")
        n.succeed("mkdir -p /var/lib/horcrux/images /var/lib/horcrux/backups; cd /root; for g in g1 g2 g3 g4 g5 g6 g7; do mkdir -p seed/$g; "
                  "head -c 24000000 /dev/urandom > seed/$g/blob.bin; seq 1 2000 > seed/$g/n.txt; truncate -s 64M /var/lib/horcrux/images/$g.img; "
                  "mkfs.ext4 -q -F -d seed/$g /var/lib/horcrux/images/$g.img; done", timeout=600)
        br = n.succeed("for b in /sys/class/net/*/bridge; do basename $(dirname $b); done | head -1").strip()
        for g in DEDUP + TAR:
            hx("DELETE", f"/vms/{g}", ok=False)
            hx("POST", "/vms", {"id": g, "name": g, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 256, "disk_size": 1, "status": "stopped",
                               "display": {"protocol": "none"}, "hardware": {"nets": [{"bridge": br, "model": "virtio"}] if br else []}})
            hx("POST", f"/vms/{g}/import-disk", {"source": f"/var/lib/horcrux/images/{g}.img"})
        for g in DEDUP:
            rc, txt = cli(f"backup create {g} --mode stop --compression dedup --storage local", 900)
            m.check(f"backup-{g}-dedup", rc == 0, txt[-200:])
        for g in TAR:
            rc, txt = cli(f"backup create {g} --mode stop --compression zstd --storage local", 900)
            m.check(f"backup-{g}-tar", rc == 0, txt[-200:])
        st = status()
        m.check("nothing-was-verified-by-itself-yet", st["backups"] == 7 and st["never_verified"] == 7 and st["failed"] == 0, json.dumps(st)[:300])

        m.phase("3. the alert path: a webhook channel on the guest")
        n.succeed("(setsid python3 /root/sink.py </dev/null >/tmp/sink.out 2>&1 &); sleep 1")
        ip = n.succeed("ip -4 route get 10.0.2.2 | sed -n 's/.* src \\([0-9.]*\\).*/\\1/p' | head -1").strip()
        ch = hx("POST", "/alerts/notifications", {"type": "webhook", "name": "sink", "enabled": True, "min_severity": "info",
                                                  "config": {"url": f"http://{ip}:{SINK_PORT}/alert", "method": "POST", "headers": [], "auth_token": None}}, ok=False)
        m.check("webhook-channel-added", ch["status"] < 300, json.dumps(ch)[:200])

        m.phase("4. damage: an emptied, a cut-off and a bit-flipped chunk; an emptied, a cut-off and a bit-flipped archive")
        for g, how in HOW.items():
            n.succeed(f"python3 /root/damage.py {g} {how}")
        n.succeed("sync")

        m.phase("5. the scheduled run: window shortened to now .. now + 20 min (CLI); a watcher reads the IO class of the verify thread")
        n.succeed("rm -f /tmp/ioclass.log; (setsid sh -c 'for i in $(seq 1 6000); do p=$(pgrep -x horcrux-api | head -1); [ -n \"$p\" ] && "
                  "for t in /proc/$p/task/*; do if grep -q hx-verify $t/comm 2>/dev/null; then echo \"$(ionice -p $(basename $t))\" >> /tmp/ioclass.log; fi; done; sleep 0.05; done' "
                  "</dev/null >/dev/null 2>&1 &)")
        start = n.succeed("date -d '-2 min' +%H:%M").strip()
        end = n.succeed("date -d '+20 min' +%H:%M").strip()
        rc, txt = cli(f"backup verify-schedule --window {start}-{end}")
        m.check("window-shortened-by-the-cli", rc == 0 and start in txt and end in txt, txt[-200:])
        n.wait_until(lambda: (status()["last_run"] or {}).get("checked", 0) >= 7, 900, 10, "the scheduled run to verify all seven")
        st = status()
        m.check("scheduled-run-verified-every-backup-by-itself", st["verified_ok"] + st["failed"] == 7 and st["never_verified"] == 0, json.dumps(st)[:400])
        m.check("found-all-six-damaged", st["failed"] == 6 and st["verified_ok"] == 1, f"failed={st['failed']} ok={st['verified_ok']}")
        m.check("six-open-alarms-with-advice", len(st["open_alarms"]) == 6, json.dumps(st["open_alarms"])[:400])
        ioclass = n.succeed("sort /tmp/ioclass.log | uniq -c | head -3; true")
        m.check("verify-ran-in-the-idle-io-class", "idle" in ioclass and "best-effort" not in ioclass and "none" not in ioclass, ioclass.strip()[:200])

        m.phase("6. told once")
        n.wait_until(lambda: int(n.succeed("grep -c 'cannot be restored' /tmp/sink.log; true").strip().splitlines()[-1] or 0) >= 6, 180, 5, "six alarm messages at the webhook")
        time.sleep(45)
        sink = n.succeed("cat /tmp/sink.log; true")
        open(os.path.join(out, "sink-after-run.log"), "w").write(sink)
        bad = [l for l in sink.splitlines() if "cannot be restored" in l]
        m.check("one-alarm-per-bad-backup", len(bad) == 6, f"{len(bad)} messages")
        m.check("every-guest-named-once", all(sum(f"of {g} " in l for l in bad) == 1 for g in HOW), "")
        m.check("text-says-what-to-do", all("ake a new backup of" in l and "horcrux backup create" in l for l in bad), bad[0][:300] if bad else "")

        m.phase("7. status without the web page")
        rc, txt = cli("backup verify-status")
        m.check("cli-verify-status", rc == 0 and '"failed": 6' in txt, txt[-300:])
        # download-allow: reads the test machine's own metrics page over loopback, nothing is stored or run
        prom = n.succeed("curl -sk -H \"Authorization: Bearer $(cat /tmp/hx-token-https___127.0.0.1_443)\" https://127.0.0.1/metrics; true")
        gauge = lambda name: next((float(l.rsplit(" ", 1)[1]) for l in prom.splitlines() if l.startswith(name + " ")), None)  # noqa: E731
        m.check("metrics-verify-failed-is-6", gauge("horcrux_backup_verify_failed") == 6.0, str(gauge("horcrux_backup_verify_failed")))
        m.check("metrics-oldest-verified-age-is-there", gauge("horcrux_backup_oldest_verified_age_seconds") is not None, str(gauge("horcrux_backup_oldest_verified_age_seconds")))
        before = {b["id"]: b["verified_at"] for b in hx("GET", "/backups")["body"]}

        m.phase("8. restart of the service: nothing twice, nobody told again")
        n.succeed(n.init.restart("horcrux-api"), timeout=300)
        n.wait_for_unit("horcrux-api", 120)
        healthy(240)
        time.sleep(90)
        after = {b["id"]: b["verified_at"] for b in hx("GET", "/backups")["body"]}
        m.check("nothing-verified-twice-after-restart", before == after, "")
        st = status()
        m.check("alarms-survived-the-restart", len(st["open_alarms"]) == 6 and st["failed"] == 6, json.dumps(st)[:200])
        sink2 = n.succeed("grep -c 'cannot be restored' /tmp/sink.log; true").strip().splitlines()[-1]
        m.check("nobody-told-again", int(sink2) == 6, sink2)

        m.phase("9. the next good backup of each guest closes its alarm")
        # the cheap check belongs to backup jobs: one job run per bad guest makes the new backup and checks it
        for g in HOW:
            comp = "dedup" if g in DEDUP else "zstd"
            hx("POST", "/backup-jobs", {"id": f"job-{g}", "schedule": "0 0 1 1 *", "targets": [g], "mode": "stop", "compression": comp, "enabled": False,
                                        "retention": {}}, ok=False)
            time.sleep(1.1)
            r = hx("POST", f"/backup-jobs/job-{g}/run", ok=False)
            m.note(f"job-{g}-ran", r["status"] < 300, json.dumps(r)[:200])
        n.wait_until(lambda: int(n.succeed("grep -c 'good again' /tmp/sink.log; true").strip().splitlines()[-1] or 0) >= 6, 300, 5, "six closing messages")
        st = status()
        m.check("alarms-closed", len(st["open_alarms"]) == 0, json.dumps(st["open_alarms"])[:300])
        closing = n.succeed("grep 'good again' /tmp/sink.log; true").splitlines()
        open(os.path.join(out, "sink-final.log"), "w").write(n.succeed("cat /tmp/sink.log; true"))
        m.check("one-closing-message-per-bad-backup", len(closing) == 6, f"{len(closing)}")
        n.power_off()

    return Test("backup-verify-schedule", nodes=[node], run=run, timeout=int(args.get("timeout", 5400)),
                description="backups verify themselves on a real install, an alarm once per bad backup, a closing message")

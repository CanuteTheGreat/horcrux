"""Migration of a REAL OLD installation (not a fresh one) to the Occlumency role's guest model, and the way back.

    python3 -m vmtest run scenarios/migrate_old_install.py --arg iso=/path/OLD.iso [--arg fs=zfs|ext4|xfs] [--arg bin=/path/horcrux]
        [--arg update=1] [--arg cuts=1] [--arg mode=uefi] --out DIR

What it proves (each is a `check` in result.json, and nothing else is claimed):
  1. an OLD published image installs and boots; several guests with DATA (ext4 disks with random files) are created through its own API
  2. the NORMAL update (`emerge -vuUND --with-bdeps=y @world`, then a reboot) alone never switches the machine: no manifest, no role file,
     the same guests, the same disk bytes, sshd still on
  3. `horcrux role migrate check` changes nothing and says in plain words what it will do (ZFS) or why it cannot (not ZFS: "no safe way back")
  4. `migrate start` adopts the guests in place: same guest rows, same disk bytes and same files inside the disks, restore point written
  5. `migrate back` returns every guest to an ordinary guest; a change made to a guest in between (memory) is kept
  6. POWER CUT (QEMU SIGKILL) at every engine step, before and after the step's effect, for the migration AND for the way back:
     after the reboot `resume` finishes and the data is still identical
`bin` = a `horcrux` CLI built from the branch (stands in for the package until the package is published); without it the packaged one is used.
Not covered: host hardening and the network card hand-over (they wait for the network VM), real hardware, clusters (see cluster_rolling in docs).
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Nic, NodeSpec, Test  # noqa: E402
from vmtest.node import Timeout  # noqa: E402
from vmtest.recipes import PROJECTS, PW, make_answers, unattended_install  # noqa: E402

LOGDIR = "/var/log/migrate-test"
HTTP_PORT = 18097
MIGRATE_STAGES = ["snapshot", "stage", "shared-state", "restore-point", "adopt", "verify"]
BACK_STAGES = ["snapshot", "stage", "restore-nets", "unadopt", "finish", "verify"]
GUESTS = ["web", "db", "tv"]


def define(args):
    project = "horcrux"
    P = PROJECTS[project]
    mode, fs = args.get("mode", "uefi"), args.get("fs", "zfs")
    answers, key = make_answers(project, fs=fs, disks=["/dev/vda"], preset=args.get("preset", "recommended"))
    node = NodeSpec(name=project, mem=int(args.get("mem", 6144)), cpus=int(args.get("cpus", 4)), iso=args["iso"], iso_media="usb", firmware=mode,
                    disks=[Disk(args.get("disk", "60G"))], extra_drives=[(answers, "usb")],
                    nics=[Nic("user", forwards={"ssh": 22, "web": P["port"]})], ssh_key=key, console="none", boot_timeout=420, cpu="host")

    def run(m):
        n = m[project]
        out = m.out
        env = f"HX_API=https://127.0.0.1:{P['port']} HX_USER={P['web_user']} HX_PASS='{PW}' "
        cli = "horcrux"

        def bg(name, cmd, timeout):
            n.succeed(f"mkdir -p {LOGDIR}; rm -f {LOGDIR}/{name}.rc; (setsid sh -c '{cmd} > {LOGDIR}/{name}.log 2>&1; echo $? > {LOGDIR}/{name}.rc' </dev/null >/dev/null 2>&1 &)")
            n.wait_until(lambda: n.execute(f"test -s {LOGDIR}/{name}.rc", 30)[0] == 0, timeout, 10, name)
            rc = int(n.succeed(f"cat {LOGDIR}/{name}.rc").strip())
            n.get_file(f"{LOGDIR}/{name}.log", os.path.join(out, f"migrate-{name}.log"))
            return rc, open(os.path.join(out, f"migrate-{name}.log"), errors="replace").read()

        def hx(method, path, body=None, ok=True):
            c = f"{env}python3 /root/hx_node.py api {method} {path}" + (f" '{json.dumps(body)}'" if body is not None else "")
            r = json.loads(n.succeed(c, timeout=300).strip().splitlines()[-1])
            if ok and r["status"] >= 300:
                raise AssertionError(f"{method} {path}: {r}")
            return r

        def boot_again():
            n.start()
            n.wait_for_ssh(600)
            n.wait_for_unit(P["svc"], 300)
            n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 240, 3, "api health")

        # ---------------------------------------------------------------- 1. the old install
        m.phase("install from the OLD image")
        unattended_install(m, n, install_timeout=int(args.get("install_timeout", 5400)))
        n.start()
        m.check("old-image-boots", n.q.expect(r"login:", n.T(420)), "")
        n.wait_for_ssh(120)
        n.wait_for_unit(P["svc"], 300)
        n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 240, 3, "api health")
        init = n.init.name
        rootfs = n.succeed("findmnt -no FSTYPE /").strip()
        before = n.succeed("cat /etc/os-release | head -5; uname -r; qlist -Iv app-emulation/horcrux-bin sys-apps/horcrux-be 2>&1; which horcrux-be zfs 2>&1")
        open(os.path.join(out, "migrate-old-install.txt"), "w").write(before)
        m.note("old-install-state", True, f"init={init} rootfs={rootfs}\n" + before[:700])

        # ---------------------------------------------------------------- 2. guests with data (through the OLD api)
        m.phase("guests with data")
        d = tempfile.mkdtemp(prefix="hxmig-")
        shutil.copy(os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../../horcrux-api/tests/hx_node.py"), d)
        binpath = args.get("bin")
        if binpath:
            os.link(binpath, os.path.join(d, "horcrux")) if os.stat(binpath).st_dev == os.stat(d).st_dev else shutil.copy(binpath, os.path.join(d, "horcrux"))
        srv = subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", d, "--bind", "0.0.0.0"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            time.sleep(1)
            n.succeed(f"curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/hx_node.py -o /root/hx_node.py && chmod 755 /root/hx_node.py", timeout=120)
            # the CLI under test is fetched LATER (after the update): the update must not depend on it
        finally:
            srv.terminate()
        seed = r"""set -e
mkdir -p /root/seed; cd /root/seed
for g in web db tv; do
  rm -rf $g; mkdir -p $g/docs $g/bin
  head -c 3145728 /dev/urandom > $g/docs/blob1.bin
  head -c 700001 /dev/urandom > $g/docs/blob2.bin
  head -c 65536 /dev/urandom > $g/bin/tool
  seq 1 5000 > $g/docs/numbers.txt
  echo "guest $g created $(date +%s)" > $g/README
  truncate -s 64M /root/$g.img
  mkfs.ext4 -q -F -d $g /root/$g.img
done
"""
        n.succeed(seed, timeout=300)
        # a bridge the OLD install really has (this image: incusbr0, virbr0), not one we invent
        br = n.succeed("for b in /sys/class/net/*/bridge; do basename $(dirname $b); done | head -1").strip()
        m.note("guest-bridge", bool(br), br)
        n.succeed("mkdir -p /var/lib/horcrux/images; for g in web db tv; do mv /root/$g.img /var/lib/horcrux/images/$g.img; done")
        for g in GUESTS:
            hx("DELETE", f"/vms/{g}", ok=False)
            hx("POST", "/vms", {"id": g, "name": g, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 256, "disk_size": 1, "status": "stopped",
                               "display": {"protocol": "none"}, "hardware": {"nets": [{"bridge": br, "model": "virtio"}]}})
            hx("POST", f"/vms/{g}/import-disk", {"source": f"/var/lib/horcrux/images/{g}.img"})
        snaps = [hx("POST", f"/vms/{g}/snapshots", {"name": "before-migrate", "description": "seed", "include_memory": False}, ok=False)["status"] for g in GUESTS]
        m.note("seeded-snapshots", all(s < 300 for s in snaps), f"snapshot create statuses {snaps}")
        hx("POST", "/firewall/rules", {"name": "allow-web", "action": "Accept", "protocol": "Tcp", "source": "any", "destination": "any", "port": 8080, "enabled": True}, ok=False)

        sigscript = r"""set -e
g=$1; p=$(python3 /root/hx_node.py api GET /vms/$g | python3 -c 'import json,sys; print(json.loads(sys.stdin.read())["body"]["disks"][0]["path"])')
echo "disk $(sha256sum $p | cut -d' ' -f1)"
qemu-img convert -O raw $p /tmp/sig.raw
mkdir -p /mnt/sig; mount -o ro,loop,noload /tmp/sig.raw /mnt/sig
echo "files $(cd /mnt/sig && find . -type f -not -path './lost+found/*' -exec sha256sum {} + | sort -k2 | sha256sum | cut -d' ' -f1) $(cd /mnt/sig && find . -type f -not -path './lost+found/*' | wc -l)"
umount /mnt/sig; rm -f /tmp/sig.raw
"""
        n.succeed(f"cat > /root/sig.sh <<'EOS'\n{sigscript}\nEOS\nchmod 755 /root/sig.sh")

        def collect():
            """everything the owner would notice: guests (without runtime-only fields), firewall rules, the bytes and files of every disk, sshd, api"""
            c = {}
            vms = hx("GET", "/vms")["body"]
            c["vms"] = sorted(({k: v.get(k) for k in ("id", "name", "memory", "cpus", "disks", "hardware")} for v in vms if v["id"] in GUESTS), key=lambda x: x["id"])
            c["firewall"] = hx("GET", "/firewall/rules", ok=False)["body"]
            c["snapshots"] = {g: hx("GET", f"/vms/{g}/snapshots", ok=False)["body"] for g in GUESTS}
            c["data"] = {g: n.succeed(f"{env}/root/sig.sh {g}", timeout=300).strip().splitlines() for g in GUESTS}
            c["sshd"] = n.execute("test -f /run/sshd.pid -o -S /run/sshd.sock; pgrep -x sshd >/dev/null", 30)[0] == 0
            return c

        def same(a, b, ignore=()):
            return {k: v for k, v in a.items() if k not in ignore} == {k: v for k, v in b.items() if k not in ignore}

        def diff_note(a, b):
            return "; ".join(k for k in a if a[k] != b.get(k))

        orig = collect()
        m.check("guests-with-data-created", len(orig["vms"]) == len(GUESTS) and all(len(v) == 2 for v in orig["data"].values()), json.dumps(orig["data"])[:600])

        # ---------------------------------------------------------------- 3. the normal update alone
        def nothing_switched(tag):
            rc, o = n.execute("ls /var/lib/horcrux/migrate/manifest.json /etc/horcrux/role.toml /etc/horcrux/occlumency 2>&1; grep -s occlumency /etc/horcrux/role.toml; true", 30)
            ok = "No such file" in o and "role = " not in o
            return ok, o

        if args.get("update", "1") not in ("", "0"):
            m.phase("the NORMAL update (emerge @world) and a reboot")
            # A careful owner waits for the first boot to finish: it syncs the Portage tree in the background (emerge-webrsync into the LIVE tree) and a second
            # `emaint sync` at the same time left the tree without its profiles ("make.profile is not a symlink", run 64276: gnome + server legs) or hung
            # for the whole hour (baseline ext4 leg). The packages of this image only take the lock from r11 on (horcrux-firstboot), so the old image is waited for.
            def firstboot_over():
                return n.execute("! pgrep -f '[h]orcrux-firstboot' >/dev/null && ! pgrep -x emerge-webrsync >/dev/null", 30)[0] == 0
            try:
                n.wait_until(firstboot_over, int(args.get("firstboot_timeout", 2700)), 15, "the first boot (tree sync) to finish")
            except Timeout:
                m.note("first-boot-still-running", False, n.execute("tail -c 1500 /var/log/horcrux-firstboot.log", 30)[1])
            try:
                n.get_file("/var/log/horcrux-firstboot.log", os.path.join(out, "migrate-firstboot.log"))
            except Exception:
                pass
            m.note("first-boot-finished", firstboot_over(), n.execute("tail -c 600 /var/log/horcrux-firstboot.log", 30)[1])
            # a failed or hung sync is tried again like upgrade_path does (a mirror caught mid-update, a stalled rsync): the log of every try is kept
            rc, log = 1, ""
            for i in range(3):
                name = "emerge-sync" if i == 0 else f"emerge-sync-retry{i}"
                try:
                    rc, log = bg(name, "emaint sync -a", int(args.get("sync_timeout", 1500)))
                except Timeout:
                    rc, log = 124, n.execute(f"tail -c 600 {LOGDIR}/{name}.log", 30)[1]
                    n.execute("pkill -x emaint; pkill -x rsync; sleep 2; pkill -9 -x emaint; pkill -9 -x rsync; true", 60)
                if rc == 0:
                    break
                m.note(f"emaint-sync-try-{i + 1}-failed", False, log[-500:])
                n.execute("rm -rf /var/db/repos/gentoo/.tmp-unverified-download-quarantine", 30)
                time.sleep(120)
            m.check("emaint-sync-ok", rc == 0, log[-600:])
            rc, log = bg("emerge-world", "emerge -vuUND --with-bdeps=y @world", int(args.get("update_timeout", 14400)))
            m.check("normal-update-applied", rc == 0, log[-600:])
            rc, log = bg("etc-update", "etc-update --automode -5 || dispatch-conf || true", 600)
            n.execute("reboot", 10)
            time.sleep(20)
            n.q.expect(r"login:", n.T(900))
            n.wait_for_ssh(600)
            n.wait_for_unit(P["svc"], 300)
            n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 300, 3, "api health after the update")
            after = collect()
            ok, o = nothing_switched("update")
            m.check("update-alone-never-switches", ok and same(orig, after), f"switched files: {o[:300]} | differs: {diff_note(orig, after)}")
            m.check("update-keeps-guest-data", same(orig["data"], after["data"]), diff_note(orig["data"], after["data"]))
            orig = after
        else:
            m.note("update-skipped", True, "update=0: no normal update was run in this leg")

        # ---------------------------------------------------------------- 4. the CLI under test
        if binpath:
            srv = subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", d, "--bind", "0.0.0.0"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                time.sleep(1)
                n.succeed(f"curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/horcrux -o /usr/local/bin/horcrux-migrate-cli && chmod 755 /usr/local/bin/horcrux-migrate-cli", timeout=900)
            finally:
                srv.terminate()
            cli = "/usr/local/bin/horcrux-migrate-cli"
        shutil.rmtree(d, ignore_errors=True)
        rc, o = n.execute(f"{cli} role migrate --help", 30)
        if not (rc == 0 and "check" in o) and not binpath and time.strftime("%Y-%m-%d", time.gmtime()) < args.get("strict_after", "2026-12-30"):
            # the binhost has not published a horcrux package with `role migrate` yet: until strict_after this leg only reports it (never silently green after that date)
            m.note("migrate-cli-not-published-yet", True, f"the updated system's `horcrux` has no `role migrate`; becomes a hard failure after {args.get('strict_after', '2026-12-30')}\n{o[:200]}")
            return
        m.check("migrate-cli-present", rc == 0 and "check" in o, o[:300])

        # ---------------------------------------------------------------- 5. check: read-only, plain words
        m.phase("check")
        stat_before = n.succeed("find /etc/horcrux -printf '%p %s %T@\\n' | sort | sha256sum")
        rc, text = n.execute(f"{cli} role migrate check", 120)
        open(os.path.join(out, "migrate-check.txt"), "w").write(text)
        rcj, js = n.execute(f"{cli} role migrate check --json", 120)
        rep = json.loads(js) if js.strip().startswith("{") else {}
        stat_after = n.succeed("find /etc/horcrux -printf '%p %s %T@\\n' | sort | sha256sum")
        zfs = rootfs == "zfs"
        m.check("check-says-nothing-changed", "Nothing has been changed." in text and stat_before == stat_after, text[-200:])
        m.check("check-lists-every-guest", all(g in text for g in GUESTS), text[:400])
        if zfs:
            m.check("check-go-on-zfs", rc == 0 and rep.get("verdict") in ("GO", "GO-WITH-WARNINGS"), f"rc={rc} {text[:500]}")
        else:
            m.check("check-refuses-non-zfs-in-plain-words", rc == 2 and "no safe way back" in text and rep.get("verdict") == "NO-GO", f"rc={rc} {text[:500]}")
            m.check("non-zfs-nothing-changed", same(orig, collect()), "")
            return

        # ---------------------------------------------------------------- 6. migrate, change something, go back
        def status():
            return json.loads(n.succeed(f"{cli} role migrate status --json"))

        m.phase("migrate (adopt in place)")
        rc, o = bg("start", f"{cli} role migrate start --label db=work --label tv=personal", 1800)
        m.check("migrate-start-done", rc == 0 and status()["phase"] == "adopted", o[-500:])
        mig = collect()
        m.check("guests-identical-after-migrate", same(orig, mig), diff_note(orig, mig))
        st = status()
        m.check("labels-chosen-never-silent", {g["name"]: g["text"] for g in st["guests"]} == {"web": "UNTRUSTED", "db": "WORK", "tv": "PERSONAL"}, json.dumps(st["guests"])[:400])
        m.check("restore-point-written", n.execute("test -s /var/lib/horcrux/migrate/restore/COMPLETE && test -s /var/lib/horcrux/migrate/restore/horcrux.db", 30)[0] == 0, "")
        m.check("record-on-own-dataset", n.execute("findmnt -no SOURCE /var/lib/horcrux/migrate | grep -q horcrux-migrate", 30)[0] == 0, n.execute("findmnt /var/lib/horcrux/migrate", 30)[1])
        hx("PUT", "/vms/db/config", {"memory": 384})
        changed = collect()
        m.check("change-made-while-migrated", [v["memory"] for v in changed["vms"] if v["id"] == "db"] == [384], "")
        m.phase("way back")
        rc, o = bg("back", f"{cli} role migrate back", 900)
        back = collect()
        m.check("way-back-done", rc == 0 and status()["phase"] == "back" and not any(g["adopted"] for g in status()["guests"]), o[-500:])
        m.check("way-back-keeps-change-since", same(changed, back), diff_note(changed, back))
        m.check("way-back-data-identical", same(orig["data"], back["data"]), diff_note(orig["data"], back["data"]))
        hx("PUT", "/vms/db/config", {"memory": 256})
        base = collect()

        # ---------------------------------------------------------------- 7. power cut at every step
        if args.get("cuts", "1") in ("", "0"):
            m.note("cuts-skipped", True, "cuts=0")
            return

        def paused_marker(when, stage, timeout=300):
            pat = f"paused-{when}-{stage}"
            n.wait_until(lambda: n.execute(f"ls /var/lib/horcrux/convert/*/{pat} 2>/dev/null | grep -q .", 30)[0] == 0, timeout, 2, pat)

        def cut_cycle(kind, when, stage):
            """start (or back) paused at WHEN:STAGE, pull the power, boot, resume, compare"""
            verb = "start --label db=work" if kind == "migrate" else "back"
            n.execute(f"rm -f /var/lib/horcrux/convert/*/paused-*", 30)
            n.succeed(f"(HX_CONVERT_PAUSE={when}:{stage} setsid {cli} role migrate {verb} > {LOGDIR}/cut.log 2>&1 </dev/null &)")
            paused_marker(when, stage)
            n.crash()
            boot_again()
            rc, o = n.execute(f"{cli} role migrate resume", 1800)
            ph = status()["phase"]
            want = "adopted" if kind == "migrate" else "back"
            got = collect()
            ok = rc == 0 and ph == want and same(base, got, ignore=()) and not (kind == "migrate" and not all(g["adopted"] or g["becomes"] != "domain" for g in status()["guests"]))
            m.check(f"power-cut-{kind}-{when}-{stage}", ok, f"rc={rc} phase={ph} differs={diff_note(base, got)} {o[-300:]}")
            return ok

        results = []
        for stage in MIGRATE_STAGES:
            for when in ("before", "after"):
                if stage == "verify" and when == "after":
                    continue
                results.append(cut_cycle("migrate", when, stage))
                # back to the ordinary state for the next cycle
                n.succeed(f"{cli} role migrate back", timeout=900)
                n.succeed("true")
        # way back cuts start from an adopted machine
        for stage in BACK_STAGES:
            for when in ("before", "after"):
                if stage == "verify" and when == "after":
                    continue
                n.succeed(f"{cli} role migrate start --label db=work", timeout=1800)
                results.append(cut_cycle("back", when, stage))
        m.check("power-cut-at-every-step", all(results) and len(results) >= 20, f"{sum(results)}/{len(results)} cycles ok")

    return Test(f"migrate-old-install-{fs}-{mode}", nodes=[node], run=run, timeout=int(args.get("test_timeout", 36000)),
                description="old image -> (normal update) -> migrate check/start/back -> power cut at every step, guest data compared")

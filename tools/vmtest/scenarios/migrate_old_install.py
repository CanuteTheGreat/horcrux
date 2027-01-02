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
  7. (arg `api`) THE CONSOLE FRAME on that same machine: a `horcrux-api` built from the branch is put on the updated system the way the package would
     be (the binary the init script runs is replaced, the service restarted); before the migration a guest's console page is unchanged (no
     trust bar, no frame: the update alone does not turn the frame on), after `migrate start` the console page of every adopted guest carries the
     label its owner chose (text and colour) and the frame, a guest the owner kept as a server workload says NO DOMAIN LABEL, after `migrate back` the
     pages are plain again. The hostile-guest tests of the picture itself are frames_e2e / frames_guest_e2e (Chromium); here only what depends on
     the migrated installation is checked, from the page the migrated node really serves.

PREPARED IMAGES (vmtest/imgstore.py, vmtest/imgchain.py, tools/vmtest/chains/migrate-old-installs.json): the road is cut into stages, each one a stored image,
and a leg starts from an overlay of the last stage it does not test itself:
    A  the published image installed, first boot finished                (stage=A, recipes.build_stage_a)
    B  A + guests with data + tree sync + the bridge                     (stage=B base=A)
    C  B + horcrux-restore-dev                                           (stage=C base=B)
    D  C + the NORMAL update (@world), etc-update, reboot, its checks    (stage=D base=C)
    -  the leg itself: check, start, back, power cuts                    (from_stage=D)
The recipe of a stage is the text between its `# >>> recipe: X` and `# <<< recipe: X` lines (+ `common`) and it is part of the key of the image, so an
edit of a step makes THAT stage and every later one rebuild (and its checks run again in the job); the checks of a stage that was taken from the store
ran when it was built. The daily run (VMT_IMG_FRESH=1) builds every stage again from the published image. Without `base`/`stage` the whole road
runs in one job, as before (frames-migrated-install: arg update=0).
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


ORDER = "ABCD"


def define_base(args):
    """stage=A: STAGE A (vmtest/imgstore.py): the old image installed with this scenario's answer file, first boot finished, powered off, flattened into out_base."""
    from vmtest.recipes import build_stage_a
    project, P = "horcrux", PROJECTS["horcrux"]
    fs, mode = args.get("fs", "zfs"), args.get("mode", "uefi")
    answers, key = make_answers(project, fs=fs, disks=["/dev/vda"], preset=args.get("preset", "recommended"))
    node = NodeSpec(name=project, mem=int(args.get("mem", 6144)), cpus=int(args.get("cpus", 4)), iso=args["iso"], iso_media="usb", firmware=mode,
                    disks=[Disk(args.get("disk", "60G"))], extra_drives=[(answers, "usb")],
                    nics=[Nic("user", forwards={"ssh": 22, "web": P["port"]})], ssh_key=key, console="none", boot_timeout=420, cpu="host")

    def run_base(m):
        build_stage_a(m, m[project], args["out_base"], args["out_key"], key, install_timeout=int(args.get("install_timeout", 5400)),
                      firstboot_timeout=int(args.get("firstboot_timeout", 2700)))
    return Test(f"migrate-old-install-base-{fs}", nodes=[node], run=run_base, timeout=7200, description="stage A: the old image installed and first-booted")


def define(args):
    if args.get("stage") == "A":
        return define_base(args)
    project = "horcrux"
    P = PROJECTS[project]
    mode, fs = args.get("mode", "uefi"), args.get("fs", "zfs")
    base = args.get("base")                    # a prepared stage (imgstore): an overlay of it is booted, nothing before that stage runs again
    base_stage = args.get("base_stage", "A") if base else ""
    stage = args.get("stage", "")              # builder: run the road up to this stage, power off, write out_base/out_key
    from_stage = args.get("from_stage", "")    # consumer: the leg itself (no building), the base must be this stage
    if base and not (stage or from_stage) and base_stage != "A":
        raise ValueError("base=... needs stage=B|C|D (build the next stage) or from_stage=X (the leg itself)")
    have = ORDER.index(base_stage) if base else -1            # stages already inside the base
    upto = ORDER.index(stage) if stage else len(ORDER) - 1   # the last stage this job builds
    if stage and ORDER.index(stage) <= have:
        raise ValueError(f"stage {stage} is not after the base stage {base_stage}")
    if from_stage and base_stage != from_stage:
        raise ValueError(f"from_stage={from_stage} but the base is stage {base_stage}")
    seg = lambda x: have < ORDER.index(x) <= upto  # noqa: E731   this job runs the steps of stage x
    tail = not stage                                           # the leg itself (check, migrate, back, cuts)
    if base:
        node = NodeSpec(name=project, mem=int(args.get("mem", 6144)), cpus=int(args.get("cpus", 4)), iso=None, iso_media="usb", firmware=mode,
                        disks=[Disk(path=base)], extra_drives=[], nics=[Nic("user", forwards={"ssh": 22, "web": P["port"]})], ssh_key=args["key"],
                        console="none", boot_timeout=420, cpu="host")
    else:
        answers, key = make_answers(project, fs=fs, disks=["/dev/vda"], preset=args.get("preset", "recommended"))
        node = NodeSpec(name=project, mem=int(args.get("mem", 6144)), cpus=int(args.get("cpus", 4)), iso=args["iso"], iso_media="usb", firmware=mode,
                        disks=[Disk(args.get("disk", "60G"))], extra_drives=[(answers, "usb")],
                        nics=[Nic("user", forwards={"ssh": 22, "web": P["port"]})], ssh_key=key, console="none", boot_timeout=420, cpu="host")

    def run(m):
        # >>> recipe: common
        n = m[project]
        out = m.out
        env = f"HX_API=https://127.0.0.1:{P['port']} HX_USER={P['web_user']} HX_PASS='{PW}' "
        cli = "horcrux"

        def bg(name, cmd, timeout, patient=0):
            n.succeed(f"mkdir -p {LOGDIR}; rm -f {LOGDIR}/{name}.rc; (setsid sh -c '{cmd} > {LOGDIR}/{name}.log 2>&1; echo $? > {LOGDIR}/{name}.rc' </dev/null >/dev/null 2>&1 &)")
            done = lambda: n.execute(f"test -s {LOGDIR}/{name}.rc", 30)[0] == 0
            try:
                n.wait_until(done, timeout, 10, name)
            except Timeout:
                # keep the guest's log of a step that ran out of time (run 68136: restore-dev hit 3600 s and nothing was kept to say why)
                n.execute(f"tail -c 200000 {LOGDIR}/{name}.log > /tmp/{name}.tail", 30)
                try:
                    n.get_file(f"/tmp/{name}.tail", os.path.join(out, f"migrate-{name}.timeout.log"))
                except Exception:
                    pass
                # a merge that is still alive and still writing is slow, not stuck (restore-dev merges hundreds of binaries and source-builds the ones
                # with no binary; upgrade_path.py waits the same way, nightly 16022); only a quiet, idle log is a stall
                if not patient:
                    raise
                # no clock limit while it progresses (run 72583, current-kde-openrc-zfs: 293 of 464 binaries merged at 3600 s, a fixed count of rounds ran out
                # while it was still merging): it ends when the step is done, or when the log has stopped growing and nothing of the merge is alive any more
                # (the job's own timeout is the outer bound)
                while True:
                    sz = n.execute(f"stat -c %s {LOGDIR}/{name}.log", 30)[1].strip()
                    time.sleep(300)
                    if done():
                        break
                    if n.execute(f"stat -c %s {LOGDIR}/{name}.log", 30)[1].strip() == sz and n.execute("pgrep -f '[e]build\\.sh|[e]merge --|[h]orcrux-restore-dev' >/dev/null", 30)[0] != 0:
                        raise
            rc = int(n.succeed(f"cat {LOGDIR}/{name}.rc").strip())
            # the .rc is the result; the log is evidence. Something in the update (run 19118: etc-update after the world update) can remove it:
            # a missing log must not turn a finished step into a harness error, so say so in its place.
            if n.execute(f"test -f {LOGDIR}/{name}.log", 30)[0] == 0:
                n.get_file(f"{LOGDIR}/{name}.log", os.path.join(out, f"migrate-{name}.log"))
            else:
                open(os.path.join(out, f"migrate-{name}.log"), "w").write(f"(log {LOGDIR}/{name}.log vanished; rc={rc}; dir: {n.execute(f'ls -la {LOGDIR}', 30)[1]})\n")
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

        binpath = args.get("bin")
        do_update = args.get("update", "1") not in ("", "0")
        if stage and not do_update:
            raise ValueError("a prepared stage is the road WITH the update (update=0 is only for the frames workflow, which runs the whole road)")

        sigscript = r"""set -e
g=$1; p=$(python3 /root/hx_node.py api GET /vms/$g | python3 -c 'import json,sys; print(json.loads(sys.stdin.read())["body"]["disks"][0]["path"])')
echo "disk $(sha256sum $p | cut -d' ' -f1)"
qemu-img convert -O raw $p /tmp/sig.raw
mkdir -p /mnt/sig; mount -i -t ext4 -o ro,loop,noload /tmp/sig.raw /mnt/sig
echo "files $(cd /mnt/sig && find . -type f -not -path './lost+found/*' -exec sha256sum {} + | sort -k2 | sha256sum | cut -d' ' -f1) $(cd /mnt/sig && find . -type f -not -path './lost+found/*' | wc -l)"
umount /mnt/sig; rm -f /tmp/sig.raw
"""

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

        def diff_note(a, b, ignore=()):
            """which key, which guest and which line differ, with both values (never just the key: run 72583 said only `data`)"""
            out = []
            for k in a:
                if k in ignore or a[k] == b.get(k):
                    continue
                va, vb = a[k], b.get(k)
                if isinstance(va, dict) and isinstance(vb, dict):
                    for g in sorted(set(va) | set(vb)):
                        if va.get(g) == vb.get(g):
                            continue
                        x, y = va.get(g), vb.get(g)
                        if isinstance(x, list) and isinstance(y, list):
                            for i in range(max(len(x), len(y))):
                                p, q = (x[i] if i < len(x) else None), (y[i] if i < len(y) else None)
                                if p != q:
                                    out.append(f"{k}/{g} line {i} ({str(p or q).split(' ')[0]}): {str(p)[:90]} -> {str(q)[:90]}")
                        else:
                            out.append(f"{k}/{g}: {json.dumps(x)[:120]} -> {json.dumps(y)[:120]}")
                else:
                    out.append(f"{k}: {json.dumps(va)[:160]} -> {json.dumps(vb)[:160]}")
            return "; ".join(out)[:1800]

        OWNER_KEYS = ("id", "vm_id", "name", "description", "created_at", "parent_snapshot", "vm_state", "memory_included", "memory_snapshot")

        def snap_list(v):
            return [x for x in (v if isinstance(v, list) else v.get("snapshots", []) if isinstance(v, dict) else []) if isinstance(x, dict)]

        def snap_owner(per_guest):
            """per guest: the owner's part of every snapshot (identity, name, time, state, disks held: name + type, never sizes of a newer measure)"""
            out = {}
            for g, v in per_guest.items():
                rows = []
                for x in snap_list(v):
                    row = {k: x.get(k) for k in OWNER_KEYS}
                    row["disks"] = sorted((d.get("disk_id"), d.get("snapshot_name"), str(d.get("storage_type"))) for d in x.get("disk_snapshots", []) if isinstance(d, dict))
                    rows.append(row)
                out[g] = sorted(rows, key=lambda r: str(r["id"]))
            return out

        def snap_diff(a, b):
            """the failure text: every owner key that differs with both values, and the keys only one answer has"""
            lines = []
            for g in a:
                ra = {str(x.get("id")): x for x in snap_list(a[g])}
                rb = {str(x.get("id")): x for x in snap_list(b.get(g))}
                for i in sorted(set(ra) | set(rb)):
                    if i not in ra or i not in rb:
                        lines.append(f"{g}/{i}: {'LOST' if i in ra else 'NEW'}")
                        continue
                    for k in sorted(set(ra[i]) | set(rb[i])):
                        if ra[i].get(k) != rb[i].get(k):
                            tag = "owner" if k in OWNER_KEYS or k == "disk_snapshots" else "other"
                            lines.append(f"{g}/{ra[i].get('name')} {tag} key {k}: {json.dumps(ra[i].get(k))[:160]} -> {json.dumps(rb[i].get(k))[:160]}")
            return "; ".join(lines)[:1500] or "all owner fields equal"

        # the newer API may describe a snapshot with more fields than the old one: the guests, their disks' bytes and files, the rules and
        # the snapshot NAMES must be the same (run 20622: the update alone changed the snapshot bodies, `differs: snapshots`, nothing was lost)
        names = lambda c: {g: sorted(str(x.get("name")) if isinstance(x, dict) else str(x) for x in (v if isinstance(v, list) else v.get("snapshots", []) if isinstance(v, dict) else []))  # noqa: E731
                           for g, v in c["snapshots"].items()}

        def stable(a, b):
            return same(a, b, ignore=("snapshots",)) and names(a) == names(b)


        def nothing_switched(tag):
            rc, o = n.execute("ls /var/lib/horcrux/migrate/manifest.json /etc/horcrux/role.toml /etc/horcrux/occlumency 2>&1; grep -s occlumency /etc/horcrux/role.toml; true", 30)
            ok = "No such file" in o and "role = " not in o
            return ok, o

        def save_orig():
            """what the machine looked like before the update, kept INSIDE the image: a later stage compares with it (the checks of the update need the state from before the bridge)"""
            import base64
            b = base64.b64encode(json.dumps(orig).encode()).decode()
            n.succeed(f"echo {b} | base64 -d > /root/mig-orig.json", timeout=60)

        def load_orig():
            return json.loads(n.succeed("cat /root/mig-orig.json", timeout=60))

        # ---------------------------------------------------------------- 1. the old install (the daily full road) or an overlay of a prepared stage
        if not base:
            m.phase("install from the OLD image")
            # update=False: the install must stay the OLD one (upgrade_path.py does the same); this scenario runs the normal update itself (step 3). The harness's
            # pre-update to "the newest packages of today" (3 binary @world passes, 413 packages) ran out of its 3600 s on run 19949 (baseline ext4) and made the old
            # install no longer old.
            unattended_install(m, n, install_timeout=int(args.get("install_timeout", 5400)), update=False)   # vmtest: install-ok (the daily full road; stage A is built by define_base)
            n.start()
            m.check("old-image-boots", n.q.expect(r"login:", n.T(420)), "")
            n.wait_for_ssh(120)
        else:
            m.phase(f"the OLD image as prepared (stage {base_stage}): an overlay of it, nothing before that stage runs again")
            n.start()
            n.wait_for_ssh(600)     # a prepared image on a busy host (run 73158: login in 1 min, ssh not there after 120 s)
            m.check("old-image-boots", n.execute("true", 30)[0] == 0, f"overlay of the prepared stage {base_stage}")
        n.wait_for_unit(P["svc"], 300)
        n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 240, 3, "api health")
        init = n.init.name
        rootfs = n.succeed("findmnt -no FSTYPE /").strip()
        before = n.succeed("cat /etc/os-release | head -5; uname -r; qlist -Iv app-emulation/horcrux-bin sys-apps/horcrux-be 2>&1; which horcrux-be zfs 2>&1")
        open(os.path.join(out, "migrate-old-install.txt"), "w").write(before)
        m.note("old-install-state", True, f"init={init} rootfs={rootfs}\n" + before[:700])
        orig = load_orig() if have >= ORDER.index("B") else None
        # <<< recipe: common

        # >>> recipe: B
        if seg("B"):
            # ---------------------------------------------------------------- 2. guests with data (through the OLD api)
            m.phase("guests with data")
            d = tempfile.mkdtemp(prefix="hxmig-")
            shutil.copy(os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../../horcrux-api/tests/hx_node.py"), d)
            srv = subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", d, "--bind", "0.0.0.0"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                time.sleep(1)
                n.succeed(f"curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/hx_node.py -o /root/hx_node.py && chmod 755 /root/hx_node.py", timeout=120)
                # the CLI under test is fetched LATER (after the update): the update must not depend on it
            finally:
                srv.terminate()
            shutil.rmtree(d, ignore_errors=True)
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

            n.succeed(f"cat > /root/sig.sh <<'EOS'\n{sigscript}\nEOS\nchmod 755 /root/sig.sh")
            orig = collect()
            m.check("guests-with-data-created", len(orig["vms"]) == len(GUESTS) and all(len(v) == 2 for v in orig["data"].values()), json.dumps(orig["data"])[:600])
            if do_update:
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
                if rc != 0 and "Manifest verification failed" in log:
                    # run 72583 (gnome OpenRC): the rsync mirror (154.73.32.x) served a tree whose signed top Manifest did not match (dev-lang/R/Manifest missing), 3 times in
                    # a row; Portage keeps the old tree (quarantine), so a user is only told "sync failed". The signed daily snapshot from the distfiles mirrors is the other way in.
                    m.note("emaint-sync-mirror-inconsistent", True, log[-500:])
                    rc, log = bg("emerge-webrsync", "emerge-webrsync", int(args.get("sync_timeout", 1500)))
                m.check("emaint-sync-ok", rc == 0, log[-600:])
                # An image installed before the update fixes (baseline 20261218, horcrux-core-1-r14) still has /usr/include stripped and its own old
                # horcrux-restore-dev (run 19949: this tool existed, so the first version of this bridge was skipped) does not give back every header: the
                # world update source-builds zfs / mutter and stops at "libudev.h / pixman.h: No such file" (runs 19473, 19949 and 20141, baseline legs).
                # That is the documented bridge for a system installed before the fixes (upgrade_path.py does the same): the configuration/update packages
                # first (they carry the newest restore-dev), then the development files; the plain world update follows. Recorded as a note, never hidden.
                brc, blog = bg("bridge", "emerge -1uv --color=n sys-apps/horcrux-repo-config sys-apps/horcrux-autoupdate sys-apps/horcrux-core", 1800)
                m.check("bridge-installs", brc == 0, blog[-800:])
                m.note("bridge-changed-packages", True, "packages merged by the bridge: " + str(len(re.findall(r">>> Installing", blog))))
            if stage:
                save_orig()
        # <<< recipe: B

        # >>> recipe: C
        if seg("C") and do_update:
            if n.execute("test -x /usr/sbin/horcrux-restore-dev", 30)[0] == 0:
                t_rd = int(n.succeed("date +%s").strip())
                n.execute("rm -f /tmp/rd-vmstat.log /tmp/rd-busy.log; (setsid vmstat -n 10 > /tmp/rd-vmstat.log 2>&1 </dev/null &)", 30)
                # the busiest three processes every 15 s (time stamp first): which program is the one busy thread of the first minutes (the tool's own scan, Portage planning, a merge)?
                n.execute("(setsid sh -c 'while :; do echo \"== $(date +%s)\"; ps -eo pcpu,etimes,args --sort=-pcpu | sed -n 2,4p | cut -c1-170; sleep 15; done' > /tmp/rd-busy.log 2>&1 </dev/null &)", 30)     # CPU, I/O wait and blocks in/out while it works: is it CPU, disk or the network?
                rrc, rlog = bg("restore-dev", "/usr/sbin/horcrux-restore-dev", 3600, patient=24)
                m.check("restore-dev-after-bridge", rrc == 0, rlog[-1200:])
                # WHERE THE TIME GOES (item 2 of the prepared-image work: 36 min measured for ~450 binaries, target 12): emerge.log has a time stamp at the start and the end of every
                # merge. Said as a note (never a check): packages merged, wall time, the sum of the merges (sum > wall = merges overlapped), the most that ran at once,
                # the slowest ones; the version of horcrux-core that ran (r27 = --jobs) and the options it used
                prof = n.execute("python3 - %d <<'PYEOF'\nimport re, sys, collections\nt0 = int(sys.argv[1]); st = {}; spans = []\nfor ln in open('/var/log/emerge.log', errors='replace'):\n    m = re.match(r'(\\d+):\\s+(>>> emerge|::: completed emerge) \\((\\d+) of (\\d+)\\) (\\S+)', ln)\n    if not m or int(m.group(1)) < t0: continue\n    t, kind, pkg = int(m.group(1)), m.group(2), m.group(5)\n    if kind == '>>> emerge': st[pkg] = t\n    elif pkg in st: spans.append((st.pop(pkg), t, pkg))\nif not spans: print('no merges in emerge.log'); sys.exit(0)\nev = sorted([(a, 1) for a, b, p in spans] + [(b, -1) for a, b, p in spans]); cur = peak = 0\nfor t, d in ev:\n    cur += d; peak = max(peak, cur)\nfirst, last = min(a for a, b, p in spans), max(b for a, b, p in spans)\nbusy = sum(b - a for a, b, p in spans)\nslow = sorted(spans, key=lambda x: x[0] - x[1])[:6]\nprint('merged=%%d wall=%%ds sum_of_merges=%%ds max_at_once=%%d first_to_last=%%ds' %% (len(spans), last - first, busy, peak, last - first))\nprint('slowest: ' + ', '.join('%%s %%ds' %% (p, b - a) for a, b, p in slow))\nPYEOF\nqlist -Iv sys-apps/horcrux-core; grep -h -E '^(EMERGE_DEFAULT_OPTS|FEATURES)=' /etc/portage/make.conf; nproc; free -m | sed -n 2p" % t_rd, 120)[1]
                vs = n.execute("pkill -f '[w]hile :; do echo'; pkill -x vmstat; awk 'NR>2 {n++; us+=$13; sy+=$14; id+=$15; wa+=$16; st+=$17; bi+=$9; bo+=$10; r+=$1; b+=$2} END {if (n) printf \"vmstat %d samples: cpu us=%d%% sy=%d%% id=%d%% wa=%d%% st=%d%%  blocked=%.1f runnable=%.1f  bi=%d bo=%d blocks/s\\n\", n, us/n, sy/n, id/n, wa/n, st/n, b/n, r/n, bi/n, bo/n}' /tmp/rd-vmstat.log; grep -c . /var/log/horcrux-restore-dev.log; tail -5 /var/log/horcrux-restore-dev.log | cut -c1-200", 60)[1]
                m.note("restore-dev-time-profile", True, (prof + "\n" + vs)[-1800:])
                try:
                    n.get_file("/tmp/rd-vmstat.log", os.path.join(out, "migrate-restore-dev-vmstat.log"))
                    n.get_file("/tmp/rd-busy.log", os.path.join(out, "migrate-restore-dev-busy.log"))
                    n.execute("cp /var/log/emerge.log /tmp/rd-emerge.log; tail -c 3000000 /tmp/rd-emerge.log > /tmp/rd-emerge.tail", 60)
                    n.get_file("/tmp/rd-emerge.tail", os.path.join(out, "migrate-restore-dev-emerge.log"))
                except Exception:
                    pass
        # <<< recipe: C

        # >>> recipe: D
        if seg("D") and do_update:
            rc, log = bg("emerge-world", "emerge -vuUND --with-bdeps=y @world", int(args.get("update_timeout", 14400)))
            if rc == 0:
                m.check("normal-update-applied", True, log[-300:])
            else:
                from vmtest.packages import explain_update
                # the package and why first: the last 600 chars of an emerge log hide it (run 65590: fwupd failed in configure, 15 min earlier)
                m.check("normal-update-applied", False, (explain_update(log) or "no recognised cause") + " | " + log[-150:].replace("\n", " | "))
            rc, log = bg("etc-update", "etc-update --automode -5 || dispatch-conf || true", 600)
            n.execute("reboot", 10)
            time.sleep(20)
            n.q.expect(r"login:", n.T(120))   # a hint only: the ssh wait below decides. A 900 s wait here cost 15 min per reboot when the console no longer prints the prompt (run 443127: 6 reboots, 90 of 190 min)
            n.wait_for_ssh(600)
            n.wait_for_unit(P["svc"], 300)
            n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 300, 3, "api health after the update")
            after = collect()
            ok, o = nothing_switched("update")
            m.check("update-alone-never-switches", ok and same(orig, after, ignore=("snapshots",)), f"switched files: {o[:300]} | differs: {diff_note(orig, after, ignore=('snapshots',))}")
            if orig["snapshots"] != after["snapshots"]:
                m.note("update-changed-snapshot-bodies", True, f"names kept; before {json.dumps(orig['snapshots'])[:500]} after {json.dumps(after['snapshots'])[:500]}")
            m.check("update-keeps-guest-data", same(orig["data"], after["data"]), diff_note(orig["data"], after["data"]))
            # what belongs to the owner in a snapshot: its identity, name, time, state, the disks it holds. A newer version may ANSWER with more fields (e.g. settings_saved,
            # false for a snapshot made by an older version): those are listed in the text but are no failure.
            so, sa = snap_owner(orig["snapshots"]), snap_owner(after["snapshots"])
            m.check("update-keeps-snapshots", so == sa and all(so.values()), snap_diff(orig["snapshots"], after["snapshots"]))
            # a snapshot must still WORK after the update: ruin the first megabyte of a guest disk (stopped guest), restore the seeded snapshot, the guest data are the original again
            g0 = GUESTS[0]
            sid = next((x.get("id") for x in snap_list(after["snapshots"].get(g0)) if x.get("name") == "before-migrate"), None)
            p0 = n.succeed(f"{env}python3 /root/hx_node.py api GET /vms/{g0} | python3 -c 'import json,sys; print(json.loads(sys.stdin.read())[\"body\"][\"disks\"][0][\"path\"])'").strip()
            n.succeed(f"qemu-io -f $(qemu-img info --output=json {p0} | python3 -c 'import json,sys; print(json.load(sys.stdin)[\"format\"])') -c 'write -P 0x5a 0 1M' {p0}", timeout=120)
            # the ruined image has no file system any more: sig.sh cannot mount it (runs 69779, mount: fuseblk 'noload'), so only the disk bytes are compared
            ruined = ["disk " + n.succeed(f"sha256sum {p0} | cut -d' ' -f1").strip()]
            r = hx("POST", f"/vms/{g0}/snapshots/{sid}/restore", {}, ok=False)
            restored = n.succeed(f"{env}/root/sig.sh {g0}", timeout=300).strip().splitlines()
            m.check("snapshot-restore-after-update", sid is not None and r["status"] < 300 and ruined[0] != orig["data"][g0][0] and restored[1:] == orig["data"][g0][1:],
                    f"snapshot {sid} restore status {r['status']} {json.dumps(r['body'])[:200]} | files before {orig['data'][g0][1:]} | after ruin {ruined[1:]} | after restore {restored[1:]}")
            # A restore rewrites the raw disk of `web` (the qcow2 is rolled back, the bytes are not the old ones, the files in it are). So from here on the base is
            # what the machine looks like NOW: first prove that nothing but that one disk hash moved, then every later step must keep this base bit for bit.
            first = after
            orig = collect()
            only_web_disk = all(orig["data"][g][1:] == first["data"][g][1:] for g in GUESTS) and all(orig["data"][g] == first["data"][g] for g in GUESTS if g != g0)
            m.check("restore-changed-only-the-disk-hash-of-" + g0, only_web_disk and orig["data"][g0][0] != first["data"][g0][0] and same(first, orig, ignore=("data", "snapshots")) and names(first) == names(orig),
                    f"{diff_note(first['data'], orig['data'])} | other keys: {diff_note(first, orig, ignore=('data', 'snapshots'))}")
            if stage:
                save_orig()
        # <<< recipe: D
        if tail and not do_update:
            m.note("update-skipped", True, "update=0: no normal update was run in this leg")

        # >>> recipe: finish
        if stage:
            # the stage is done. Give back what the system freed (package caches: the binaries of this road, distfiles, build dirs; then TRIM, which reaches the qcow2 because the
            # builders run with VMT_DISCARD=1): the image that is kept was 22.7 GB for D, 17 GB of it what the update had downloaded and deleted
            n.execute("rm -rf /var/cache/binpkgs/* /var/cache/distfiles/* /var/tmp/portage/* /var/tmp/ccache/* 2>/dev/null; sync", 600)
            trim = n.execute("if [ \"$(findmnt -no FSTYPE /)\" = zfs ]; then for p in $(zpool list -H -o name); do zpool trim -w $p 2>&1; done; else fstrim -av 2>&1; fi; sync; df -h / | tail -1", 1500)[1]
            m.note(f"stage-{stage}-trimmed", True, trim[-400:])
            # the stage is done: a clean power off, the disk flattened into the base the store keeps, the ssh key the answer file authorises next to it
            n.execute("sync; poweroff", 15)
            m.check(f"stage-{stage}-powered-off", n.q.wait_exit(n.T(300)), "clean power off before the disk is copied")
            subprocess.check_call(["qemu-img", "convert", "-O", "qcow2", n.disks[0], args["out_base"]])
            shutil.copyfile(args["key"], args["out_key"])
            os.chmod(args["out_key"], 0o600)
            m.check(f"stage-{stage}-written", os.path.getsize(args["out_base"]) > 1 << 29, args["out_base"])
            m.note(f"stage-{stage}-size", True, f"{os.path.getsize(args['out_base']) >> 20} MB flattened")
            return
        # <<< recipe: finish
        if have >= ORDER.index("D"):
            # the leg itself starts from a stored stage D: prove the image is in the state that was recorded when it was built, then go on from there
            stored, orig = orig, collect()
            m.check("prepared-image-as-recorded", stable(stored, orig), diff_note(stored, orig, ignore=("snapshots",)))

        # ---------------------------------------------------------------- 3b. the changed package arrives (console frame)
        apipath = args.get("api")

        def console_page(vm):
            r = hx("GET", f"/console/{vm}/hxc", ok=False)
            body = r["body"] if isinstance(r["body"], str) else json.dumps(r["body"])
            return r["status"], body

        def frame_of(vm):
            """what a NATIVE viewer (desktop, Android, iOS) draws for this VM: the node's answer of GET /console/<vm>/hxc/frame"""
            r = hx("GET", f"/console/{vm}/hxc/frame", ok=False)
            return r["status"], (r["body"] if isinstance(r["body"], dict) else {})

        def bar_of(html):
            """(text, colour) of the host's trust bar in a served console page, or None when the page has no bar"""
            t = re.search(r'id="trust"[^>]*>(.*?)</div>', html, re.S)
            c = re.search(r"--trust-bg:\s*(#[0-9a-fA-F]{6})", html)
            return (re.sub(r"<[^>]+>", " ", t.group(1)).split() if t else None, c.group(1).lower() if c else None)

        if apipath:
            m.phase("the changed package (console frame) arrives, like an update")
            d2 = tempfile.mkdtemp(prefix="hxapi-")
            try:
                os.link(apipath, os.path.join(d2, "horcrux-api")) if os.stat(apipath).st_dev == os.stat(d2).st_dev else shutil.copy(apipath, os.path.join(d2, "horcrux-api"))
                srv = subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", d2, "--bind", "0.0.0.0"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                try:
                    time.sleep(1)
                    n.succeed(f"curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/horcrux-api -o /root/horcrux-api.new && chmod 755 /root/horcrux-api.new", timeout=1800)
                finally:
                    srv.terminate()
            finally:
                shutil.rmtree(d2, ignore_errors=True)
            rc, o = n.execute("ldd /root/horcrux-api.new | grep 'not found'", 60)
            m.check("changed-api-links-on-the-old-install", rc != 0, o[:300])
            n.succeed("cp -p /usr/bin/horcrux-api /root/horcrux-api.packaged")
            svc = P["svc"]
            stop, start = n.init.stop(svc), n.init.start(svc)
            n.succeed(f"{stop}; install -m 755 /root/horcrux-api.new /usr/bin/horcrux-api; {start}", timeout=300)
            n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 300, 3, "api health with the changed package")
            st0, html0 = console_page("web")
            stf, fr0 = frame_of("web")
            m.check("native-update-alone-no-frame-on-a-host-without-domains", stf == 200 and fr0.get("mode") == "none", f"status {stf}; {fr0}")
            m.check("update-alone-no-frame-on-a-host-without-domains", st0 == 200 and 'id="trust"' not in html0 and "NO DOMAIN LABEL" not in html0, f"status {st0}; bar={bar_of(html0)}")
            after = collect()
            m.check("changed-package-keeps-guests-and-data", stable(orig, after),
                    f"{diff_note(orig, after)} | snapshots before {json.dumps(orig['snapshots'])[:300]} after {json.dumps(after['snapshots'])[:300]}")
            orig = after  # from here on the NEW api describes the guests (compared with itself)

            # An install from before the update-policy fix needs TWO normal updates (measured in a VM from the published image): the first brings the new
            # horcrux-autoupdate (it applies the new policy, says "run the update once more" and makes the next hourly run due: state file run-again), the second
            # brings the newest horcrux-bin. The second is the scheduled run (`horcrux-autoupdate cron`, what the hourly timer calls), no forced unmask, no hand-made emerge.
            _, st1 = n.execute("qlist -Iv app-emulation/horcrux-bin sys-apps/horcrux-autoupdate sys-apps/horcrux-core; ls /etc/portage/package.mask/ 2>&1; test -e /var/lib/horcrux-autoupdate/run-again && echo run-again-set", 60)
            m.note("after-first-update", True, st1[-700:])
            def bin_versions():
                _, t = n.execute("echo best=$(portageq best_visible / app-emulation/horcrux-bin 2>&1); echo have=$(qlist -Iv app-emulation/horcrux-bin 2>&1)", 60)
                return (re.search(r"best=(\S+)", t) or [None, ""])[1], (re.search(r"have=(\S+)", t) or [None, ""])[1], t
            best_v, have_v, best = bin_versions()
            if best_v != have_v:
                rc2, log2 = bg("scheduled-update", "horcrux-autoupdate cron; horcrux-autoupdate status", int(args.get("update_timeout", 14400)), patient=24)
                m.note("second-update-by-the-scheduled-run", True, log2[-600:])
                n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 600, 5, "api health after the second update")
                after2 = collect()
                m.check("second-update-keeps-guests-and-data", same(orig["data"], after2["data"]) and snap_owner(orig["snapshots"]) == snap_owner(after2["snapshots"]),
                        diff_note(orig["data"], after2["data"]) + " | " + snap_diff(orig["snapshots"], after2["snapshots"]))
                orig = after2
                best_v, have_v, best = bin_versions()
                m.check("horcrux-bin-newest-after-second-update", best_v == have_v and bool(have_v), f"{best[-300:]} | {log2[-400:]}")
            else:
                m.note("no-second-update-needed", True, best[-300:])

        # ---------------------------------------------------------------- 4. the CLI under test
        if binpath:
            d = tempfile.mkdtemp(prefix="hxmig-")
            os.link(binpath, os.path.join(d, "horcrux")) if os.stat(binpath).st_dev == os.stat(d).st_dev else shutil.copy(binpath, os.path.join(d, "horcrux"))
            srv = subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", d, "--bind", "0.0.0.0"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                time.sleep(1)
                n.succeed(f"curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/horcrux -o /usr/local/bin/horcrux-migrate-cli && chmod 755 /usr/local/bin/horcrux-migrate-cli", timeout=900)
            finally:
                srv.terminate()
                shutil.rmtree(d, ignore_errors=True)
            cli = "/usr/local/bin/horcrux-migrate-cli"
        rc, o = n.execute(f"{cli} role migrate --help", 30)
        if not (rc == 0 and "check" in o) and not binpath and time.strftime("%Y-%m-%d", time.gmtime()) < args.get("strict_after", "2026-12-30"):
            # the binhost has not published a horcrux package with `role migrate` yet: until strict_after this leg only reports it (never silently green after that date)
            m.note("migrate-cli-not-published-yet", True, f"the updated system's `horcrux` has no `role migrate`; becomes a hard failure after {args.get('strict_after', '2026-12-30')}\n{o[:200]}")
            return
        diag = ""
        if not (rc == 0 and "check" in o) and not binpath:
            # say why the updated machine has no `role migrate`: what is installed, what Portage would do with horcrux-bin now, what the wait holds, which repo carries it
            _, diag = n.execute("qlist -Iv app-emulation/horcrux-bin; echo --pretend; emerge -pv --usepkg --getbinpkg --nodeps app-emulation/horcrux-bin 2>&1 | tail -6; echo --best; portageq best_visible / app-emulation/horcrux-bin 2>&1; echo --ebuilds; ls /var/db/repos/horcrux/app-emulation/horcrux-bin 2>&1 | tail -3; echo --wait; horcrux-wait-binary status 2>&1 | head -8; echo --world; grep -c horcrux /var/lib/portage/world", 120)
        m.check("migrate-cli-present", rc == 0 and "check" in o, o[:300] + "\n" + diag[-1500:])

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
            now = collect()
            m.check("non-zfs-nothing-changed", same(orig, now), diff_note(orig, now))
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
        if apipath:
            want = {"web": (["UNTRUSTED"], "#c62828"), "db": (["WORK"], "#1565c0"), "tv": (["PERSONAL"], "#2e7d32")}
            for g, (txt, col) in want.items():
                stg, htmlg = console_page(g)
                bar = bar_of(htmlg)
                m.check(f"adopted-guest-console-has-owner-label-{g}", stg == 200 and bar[0] and all(t in bar[0] for t in txt) and bar[1] == col and 'id="trust-frame"' in htmlg,
                        f"status {stg}; bar={bar}")
            # the same through the route the native viewers use: trust NAME (the client has the palette), text, name, verified
            want_native = {"web": ("red", "UNTRUSTED"), "db": ("blue", "WORK"), "tv": ("green", "PERSONAL")}
            for g, (trust, txt) in want_native.items():
                stn, fr = frame_of(g)
                m.check(f"native-adopted-guest-frame-{g}", stn == 200 and fr.get("mode") == "domain" and fr.get("trust") == trust and fr.get("text") == txt and fr.get("verified") is True,
                        f"status {stn}; {fr}")
            # a guest nobody adopted on a migrated machine is told apart, not silently plain
            hx("POST", "/vms", {"id": "plain", "name": "plain", "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 128, "disk_size": 1, "status": "stopped",
                               "display": {"protocol": "none"}, "hardware": {"nets": []}}, ok=False)
            stp, htmlp = console_page("plain")
            m.check("not-adopted-guest-says-no-domain-label", stp == 200 and "NO DOMAIN LABEL" in htmlp, f"status {stp}")
            stn, frn = frame_of("plain")
            m.check("native-not-adopted-guest-says-no-domain-label", stn == 200 and frn.get("mode") == "nodomain", f"status {stn}; {frn}")
            hx("DELETE", "/vms/plain", ok=False)
            stk, _ = (lambda r: (r["status"], r["body"]))(hx("POST", "/console/web/hxc/asks/00", {"answer": "allow"}, ok=False))
            m.check("ask-route-answers-no-to-a-question-nobody-asked", stk in (400, 404), f"status {stk}")
        hx("PUT", "/vms/db/config", {"memory": 384})
        changed = collect()
        m.check("change-made-while-migrated", [v["memory"] for v in changed["vms"] if v["id"] == "db"] == [384], "")
        m.phase("way back")
        rc, o = bg("back", f"{cli} role migrate back", 900)
        back = collect()
        m.check("way-back-done", rc == 0 and status()["phase"] == "back" and not any(g["adopted"] for g in status()["guests"]), o[-500:])
        m.check("way-back-keeps-change-since", same(changed, back), diff_note(changed, back))
        m.check("way-back-data-identical", same(orig["data"], back["data"]), diff_note(orig["data"], back["data"]))
        if apipath:
            stb, htmlb = console_page("db")
            stn, frn = frame_of("db")
            m.check("native-way-back-frame-is-plain-again", stn == 200 and frn.get("mode") == "none", f"status {stn}; {frn}")
            m.check("way-back-console-is-plain-again", stb == 200 and 'id="trust"' not in htmlb and "NO DOMAIN LABEL" not in htmlb, f"status {stb}; bar={bar_of(htmlb)}")
        hx("PUT", "/vms/db/config", {"memory": 256})
        baseline = collect()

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
            ok = rc == 0 and ph == want and same(baseline, got, ignore=()) and not (kind == "migrate" and not all(g["adopted"] or g["becomes"] != "domain" for g in status()["guests"]))
            m.check(f"power-cut-{kind}-{when}-{stage}", ok, f"rc={rc} phase={ph} differs={diff_note(baseline, got)} {o[-300:]}")
            return ok

        results = []
        for step_name in MIGRATE_STAGES:
            for when in ("before", "after"):
                if step_name == "verify" and when == "after":
                    continue
                results.append(cut_cycle("migrate", when, step_name))
                # back to the ordinary state for the next cycle
                n.succeed(f"{cli} role migrate back", timeout=900)
                n.succeed("true")
        # way back cuts start from an adopted machine
        for step_name in BACK_STAGES:
            for when in ("before", "after"):
                if step_name == "verify" and when == "after":
                    continue
                n.succeed(f"{cli} role migrate start --label db=work", timeout=1800)
                results.append(cut_cycle("back", when, step_name))
        m.check("power-cut-at-every-step", all(results) and len(results) >= 20, f"{sum(results)}/{len(results)} cycles ok")

    return Test(f"migrate-old-install-{fs}-{mode}", nodes=[node], run=run, timeout=int(args.get("test_timeout", 36000)),
                description="old image -> (normal update) -> migrate check/start/back -> power cut at every step, guest data compared")


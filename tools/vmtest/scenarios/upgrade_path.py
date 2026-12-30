"""Upgrade path: an INSTALLED Horcrux from an OLD image stays current with the plain Gentoo workflow (Ron 2026-12-07: "All gentoo based projects
should be able to run emerge and update normally without having to use a new image").

    python3 -m vmtest run scenarios/upgrade_path.py --arg iso=/path/OLD.iso [--arg fs=zfs|ext4] [--arg sync=1] [--arg mode=uefi]

ISO -> unattended install -> first boot -> `emaint sync -a` (binhost-only when sync=0) -> `emerge -vuUND --with-bdeps=y @world` (Ron's standard
command, without -a) must resolve with NO blocker / autounmask / manual USE step, install from the signed binhost, leave no pending config
merges, keep the kernel + initramfs + boot entries consistent, keep the previous boot entry, restart the product, and the reboot must come up
on the newest installed kernel with the services healthy.

The pass/fail evidence is the set of `check` steps; every raw log is copied to the run's artifact dir (upgrade-*.log) for reading.
"""
import json
import os
import re
import shutil
import subprocess
import sys
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Nic, NodeSpec, Test  # noqa: E402
from vmtest.recipes import PROJECTS, make_answers, unattended_install  # noqa: E402
from vmtest.node import Timeout  # noqa: E402
from vmtest import binhost as bh  # noqa: E402

LOGDIR = "/var/log/upgrade-test"


# a package build or merge is running in the guest (rc 0 = busy): a log that stopped growing is only a stall when nothing of that kind is alive
# ([x] keeps pgrep from matching the very ssh shell that carries this pattern)
BUSY = "pgrep -f '[e]build\\.sh|[e]merge --|[h]orcrux-restore-dev' >/dev/null"


def define(args):
    project = "horcrux"
    P = PROJECTS[project]
    mode, fs = args.get("mode", "uefi"), args.get("fs", "zfs")
    do_sync = args.get("sync", "1") not in ("", "0")
    answers, key = make_answers(project, fs=fs, disks=["/dev/vda"], preset=args.get("preset", "recommended"))
    node = NodeSpec(name=project, mem=int(args.get("mem", 6144)), cpus=int(args.get("cpus", 6)), iso=args["iso"], iso_media="usb", firmware=mode,
                    disks=[Disk(args.get("disk", "60G"))], extra_drives=[(answers, "usb")],
                    nics=[Nic("user", forwards={"ssh": 22, "web": P["port"]})], ssh_key=key, console="none", boot_timeout=420)

    def run(m):
        n = m[project]
        out = m.out

        def bg(name, cmd, timeout, patient=0):
            """run a long command detached in the guest (ssh calls are short); returns (rc, log text)"""
            n.succeed(f"mkdir -p {LOGDIR}; rm -f {LOGDIR}/{name}.rc; (setsid sh -c '{cmd} > {LOGDIR}/{name}.log 2>&1; echo $? > {LOGDIR}/{name}.rc' </dev/null >/dev/null 2>&1 &)")
            done = lambda: n.execute(f"test -s {LOGDIR}/{name}.rc", 30)[0] == 0
            try:
                n.wait_until(done, timeout, 10, name)
            except Timeout:
                # keep the guest's log of a step that ran out of time (nightly 16022: restore-dev-explicit hit 3600 s and nothing was kept to say why)
                n.execute(f"tail -c 200000 {LOGDIR}/{name}.log > /tmp/{name}.tail", 30)
                try:
                    n.get_file(f"/tmp/{name}.tail", os.path.join(out, f"upgrade-{name}.timeout.log"))
                except Exception:
                    pass
                # a merge that is still alive and still writing is slow, not stuck (restore-dev merges hundreds of binaries, then source-builds
                # providers with no binary: 16022 had it busy past 3600 s); only a quiet, idle log is a stall
                if not patient:
                    raise
                for _ in range(patient):
                    sz = n.execute(f"stat -c %s {LOGDIR}/{name}.log", 30)[1].strip()
                    time.sleep(300)
                    if done():
                        break
                    if n.execute(f"stat -c %s {LOGDIR}/{name}.log", 30)[1].strip() == sz and n.execute(BUSY, 30)[0] != 0:
                        raise
                else:
                    raise
            rc = int(n.succeed(f"cat {LOGDIR}/{name}.rc").strip())
            n.get_file(f"{LOGDIR}/{name}.log", os.path.join(out, f"upgrade-{name}.log"))
            return rc, open(os.path.join(out, f"upgrade-{name}.log"), errors="replace").read()

        m.phase("install from the OLD image")
        unattended_install(m, n, install_timeout=int(args.get("install_timeout", 5400)), update=False)   # the OLD image on purpose: the scenario itself runs the update path
        n.start()
        m.check("old-image-boots", n.q.expect(r"login:", n.T(420)), "")
        n.wait_for_ssh(120)
        n.wait_for_unit(P["svc"], 300)
        before = n.succeed("cat /etc/os-release; uname -r; qlist -Iv sys-apps/horcrux-release app-emulation/horcrux-bin sys-kernel/gentoo-kernel-bin sys-kernel/installkernel 2>&1; ls /boot; cat /etc/portage/repos.conf/*.conf | grep -E '^(\\[|sync-uri|location)'")
        open(os.path.join(out, "upgrade-before.txt"), "w").write(before)
        m.note("old-image-state", True, before[:900])
        # Did the OLD IMAGE ship sys-apps/horcrux-gpu? Asked here, before the config bridge or any restore step can pull it in as a dependency (run 15559: the
        # bridge installed it, the old late check said "present", the VIDEO_CARDS transition below was never converged and the second pass kept one package)
        gpu_before = n.succeed("test -x /usr/sbin/horcrux-gpu && echo yes || echo no").strip() == "yes"
        n.succeed("emerge --info 2>/dev/null | grep -E '^(PORTAGE_BINHOST|FEATURES|ACCEPT_KEYWORDS|PKGDIR)=' | cut -c1-200 > /tmp/info; cat /tmp/info", timeout=120)

        if args.get("hold"):
            # debugging: keep the freshly installed old system running; ssh -i <out>/key -p <port> root@127.0.0.1 ; `touch <out>/hold.stop` ends it
            os.system(f"cp {key} {m.out}/key; chmod 600 {m.out}/key")
            open(os.path.join(m.out, "hold.port"), "w").write(str(n.ports["ssh"]))
            while not os.path.exists(os.path.join(m.out, "hold.stop")):
                time.sleep(5)
            return

        m.phase("network reachable from the installed system")
        rc, o = n.execute("getent hosts git.canutethegreat.com github.com | head -3; curl -sS -o /dev/null -m 20 -w '%{http_code}' https://github.com/ ", 60)
        m.check("guest-has-internet", rc == 0, o)

        # ---- binhost readiness: read what the binhosts publish; never build anything here ----
        lag_deadline = time.time() + int(args.get("lag_wait", 10800))     # total time the run may wait for the binhosts to catch up with the tree
        PLAN_CMD = "emerge -vpuUND --with-bdeps=y --color=n @world"
        arriving_lanes = set()      # binhost lanes this update adds to the guest (a package of the plan ships their binrepos.conf)

        def guest_index_urls():
            """Packages URL of every binhost the guest consults now (the retired Backblaze URL of an old image maps to the same lane on the new host)"""
            urls = []
            for u in bh.binrepo_uris(n.execute("cat /etc/portage/binrepos.conf/* 2>/dev/null", 60)[1]):
                lane = bh.lane_of(u)
                urls.append(f"https://binhost.errant.solutions/{lane}/Packages" if lane else u + "/Packages")
            return sorted(set(urls))

        def upstream_tree_epoch():
            try:
                t = subprocess.run(["rsync", "-q", "--timeout=60", "rsync://rsync.gentoo.org/gentoo-portage/metadata/timestamp.chk", "/tmp/upstream-timestamp.chk"], capture_output=True, text=True, timeout=120)
                return bh.tree_epoch(open("/tmp/upstream-timestamp.chk").read()) if t.returncode == 0 else None
            except Exception:  # noqa: BLE001
                return None

        def lanes_state():
            lanes = sorted({bh.lane_of(u) for u in bh.binrepo_uris(n.execute("cat /etc/portage/binrepos.conf/* 2>/dev/null", 60)[1]) if bh.lane_of(u)}) or ["amd64/openrc"]
            return {lane: bh.lane_status(lane) for lane in lanes}

        m.phase("binhost ready (status.json of the lanes this system uses; no builds)")
        want = upstream_tree_epoch()
        if want is None:
            m.note("upstream-tree-timestamp-unreadable", False, "rsync of metadata/timestamp.chk failed on the test host: waiting only for the lanes' complete flag")
        unreadable = 0
        while True:
            st = lanes_state()
            # a lane's tree_epoch only advances when a build was needed (an unrelated tree change builds nothing: observed 4 h behind with nothing missing), so it is
            # evidence, not a gate; what the tree needs is judged by the plan's source builds after the sync
            behind = [lane for lane, v in st.items() if not bh.lane_ready(v)]
            unreadable = unreadable + 1 if all(v is None for v in st.values()) else 0
            if not behind or time.time() > lag_deadline or unreadable >= 3:     # status.json unreachable 3x: no signal to wait on, the post-sync plan check still judges
                break
            m.note("waiting-for-binhost", True, f"lanes not complete: {behind}; upstream tree {want}; " + json.dumps({k: (v or {}).get("tree_epoch") for k, v in st.items()}))
            time.sleep(300)
        m.note("binhost-ready-before-sync", not behind, json.dumps({k: {"complete": (v or {}).get("complete"), "tree_epoch": (v or {}).get("tree_epoch"), "published_utc": (v or {}).get("published_utc")} for k, v in st.items()}) + f" upstream tree {want}")

        index_down = []     # set when the binhost index stayed unreadable after retries

        def settle(tag):
            """plan the update and judge its source builds. LAG (the binhosts do not carry the version yet): wait for them, bounded, re-syncing the tree when a binhost
            is already AHEAD of it. REAL (the exact version is published but Portage compiles it): never waited out. Returns (rc, plan, classification|None)"""
            k = 0
            cache = {}

            def vercmp(a, b):
                if (a, b) not in cache:
                    rc_, o_ = n.execute(f"python3 -c 'import portage,sys; print(portage.vercmp(sys.argv[1], sys.argv[2]))' {a} {b}", 60)
                    cache[(a, b)] = int(o_.strip().splitlines()[-1]) if rc_ == 0 and o_.strip() else 0
                return cache[(a, b)]
            while True:
                k += 1
                rc, plan = bg(f"{tag}" if k == 1 else f"{tag}-r{k}", PLAN_CMD, 1500)
                if rc != 0:
                    return rc, plan, None
                err = None
                for attempt in range(6):    # the binhost front end answers 5xx (e.g. 530) for minutes at times (nightly 60222): that is not a verdict on the update
                    try:
                        texts = [bh.http_get(u).decode("utf8", "replace") for u in guest_index_urls()]
                        idx = [bh.parse_index(t) for t in texts]
                        idxu = [bh.parse_index_use(t) for t in texts]
                        err = None
                        break
                    except Exception as e:  # noqa: BLE001
                        err = e
                        m.note(f"binhost-index-unreadable-{tag}-{attempt + 1}", False, repr(e))
                        time.sleep(120)
                if err is not None:
                    index_down.append(repr(err))
                    return rc, plan, None
                arriving, arriving_raw = [], {}
                for cp in sorted({bh.split_cpv(c)[0] for c, r in bh.plan_source_cpvs(plan) if r == "horcrux"}):
                    uris = n.execute(f"cat /var/db/repos/horcrux/{cp}/files/*.conf 2>/dev/null", 30)[1]
                    for lane in sorted({bh.lane_of(u) for u in bh.binrepo_uris(uris)} - {None}):
                        if f"https://binhost.errant.solutions/{lane}/Packages" not in guest_index_urls():
                            try:
                                arriving.append(bh.parse_index_use(bh.http_get(f"https://binhost.errant.solutions/{lane}/Packages").decode("utf8", "replace")))
                                arriving_raw[lane] = arriving[-1]
                                arriving_lanes.add(lane)
                            except Exception as e:  # noqa: BLE001
                                m.note(f"binhost-index-unreadable-{lane}", False, repr(e))
                cls = bh.classify_source_builds(plan, idx, vercmp, arriving=arriving, use_indexes=idxu)
                if cls["real"] or not cls["lag"] or time.time() > lag_deadline:
                    return rc, plan, cls
                m.note(f"binhost-lag-{tag}-{k}", False, "no binary published yet for: " + ", ".join(f"{c} ({w})" for c, w in cls["lag"][:12]))
                if any(w == "ahead" for _, w in cls["lag"]):
                    bg(f"resync-{tag}-{k}", "emaint sync -a", 3000)      # a binhost has a NEWER version than this tree: the tree is the stale side
                else:
                    t_end = time.time() + 900
                    while time.time() < t_end:
                        time.sleep(120)
                        try:
                            now = [bh.parse_index(bh.http_get(u).decode("utf8", "replace")) for u in guest_index_urls()]
                            now_lanes = [bh.parse_index_use(bh.http_get(f"https://binhost.errant.solutions/{lane}/Packages").decode("utf8", "replace")) for lane in sorted(arriving_lanes)]
                        except Exception:  # noqa: BLE001
                            continue

                        def present(c, why):
                            cp_, v_ = bh.split_cpv(c)
                            if why == "dep":
                                return True
                            if why == "lane":
                                return any(c in lane_idx for lane_idx in now_lanes)
                            return any(v_ in i.get(cp_, ()) for i in now)
                        if all(present(c, w) for c, w in cls["lag"]):
                            break
                n.execute("rm -f /var/cache/binhost/*/Packages", 30)       # make Portage read the binhost index again, not its cached copy

        # strict ("an image that carries the fixes must update with the plain commands") only means something for an image built after the fixes landed
        carries_fix = n.execute("test -x /usr/sbin/horcrux-restore-dev", 20)[0] == 0
        strict = bool(args.get("strict")) and carries_fix
        m.note("image-carries-the-update-fixes", carries_fix, "strict mode is on" if strict else "strict mode off: this image predates the fixes (the bridge is expected)")

        m.phase("emaint sync" if do_sync else "binhost-only (no sync)")
        if do_sync:
            for i in range(6):    # a rotating rsync mirror can serve a half-updated tree (mkdir / Manifest errors): Gentoo's advice is to run it again
                name = "sync" if i == 0 else f"sync{i + 1}"
                try:
                    rc, log = bg(name, "emaint sync -a", 900)
                except Timeout:
                    # `emaint sync` also runs the post-sync hook (horcrux-restore-dev: a binary merge of hundreds of packages, 20+ min): killing it
                    # mid-merge left pipewire/pango half installed (nightly 13358: sync killed at "Installing 148 of 312", then the update's qemu build
                    # lacked spa/param headers and gtk+ postinst lacked libpangocairo). Only a sync whose log stopped growing is stalled.
                    for _ in range(24):          # up to 2 h more while the log keeps growing
                        sz1 = n.execute(f"stat -c %s {LOGDIR}/{name}.log", 30)[1].strip()
                        time.sleep(300)
                        if n.execute(f"test -s {LOGDIR}/{name}.rc", 30)[0] == 0:
                            break
                        # a quiet compile (zfs, libass: tens of minutes with no output) is not a stall; nightly 15251 current: the log sat still 300 s
                        # while the hook built zfs, the kill below cut the merge in half, libnghttp3.so.9 was gone and git/curl never worked again
                        if n.execute(f"stat -c %s {LOGDIR}/{name}.log", 30)[1].strip() == sz1 and n.execute(BUSY, 30)[0] != 0:
                            break
                    if n.execute(f"test -s {LOGDIR}/{name}.rc", 30)[0] == 0:
                        rc = int(n.succeed(f"cat {LOGDIR}/{name}.rc").strip())
                        n.get_file(f"{LOGDIR}/{name}.log", os.path.join(out, f"upgrade-{name}.log"))
                        log = open(os.path.join(out, f"upgrade-{name}.log"), errors="replace").read()
                        if rc == 0:
                            break
                        m.note(f"emaint-sync-try-{i + 1}-failed", False, log[-500:])
                        time.sleep(240)
                        continue
                    # a stalled rsync mirror connection hangs emaint with no exit (nightly run 12713: 1800s, rc never written): kill it and try again like a failed sync
                    n.execute("pkill -f 'emaint sync' ; pkill rsync; sleep 2; pkill -9 -f 'emaint sync'; pkill -9 rsync; true", 60)
                    rc, log = 124, n.execute(f"tail -c 500 {LOGDIR}/{name}.log", 30)[1]
                if rc == 0:
                    break
                m.note(f"emaint-sync-try-{i + 1}-failed", False, log[-500:])
                n.execute("rm -rf /var/db/repos/gentoo/.tmp-unverified-download-quarantine", 30)
                time.sleep(240)
            m.check("emaint-sync-ok", rc == 0, log[-600:])

        if args.get("overlay"):
            # test a branch's overlay (gentoo/ of this repo, as a tar) before it is merged: laid over the synced horcrux repo
            import functools
            import http.server
            import threading
            d = os.path.dirname(os.path.abspath(args["overlay"]))
            srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(http.server.SimpleHTTPRequestHandler, directory=d))
            threading.Thread(target=srv.serve_forever, daemon=True).start()
            n.succeed(f"curl -fsS http://10.0.2.2:{srv.server_address[1]}/{os.path.basename(args['overlay'])} | tar -x -C /var/db/repos/horcrux && rm -rf /var/db/repos/horcrux/metadata/md5-cache", timeout=300)
            m.note("branch-overlay-applied", True, args["overlay"])

        # evidence for the restore step (the post-sync hook runs --quiet): what a second run still wants to restore, and whether pipewire's headers are back
        # (nightly 13488: qemu's source build lacked spa/param/audio/format-utils.h after a complete sync)
        m.note("restore-dev-after-sync", True, n.execute("/usr/sbin/horcrux-restore-dev --dry-run 2>&1 | tail -15; echo ---; ls -d /usr/include/spa-0.2 /usr/include/pipewire-0.3 2>&1; qlist -Iv media-video/pipewire libnghttp3 net-misc/curl 2>&1; ls /usr/lib64/libnghttp3.so* 2>&1", 300)[1][-1500:])

        if do_sync and carries_fix:
            # The post-sync hook (`horcrux-restore-dev --quiet`, never fails the sync, logs nothing) can skip silently: nightly 15042 current had the hook
            # return in ~40 s (sync 285 s, against 2400 s when it merges the binaries) and the update's criu-4.1-r1 source build then lacked
            # protobuf-c/protobuf-c.h, as harfbuzz/qemu did in 14238/14569. A dry run right after the sync still plans the restore (the plan resolves), so
            # the skip was transient at hook time. Record whether the hook gave the headers back, then run the same installed tool once, verbosely: the
            # documented restore step, idempotent, and its output is the evidence the quiet hook never leaves. The update below stays strict.
            hdr = n.execute("ls /usr/include/unicode/uscript.h /usr/include/spa-0.2/spa/param/audio/format-utils.h /usr/include/protobuf-c/protobuf-c.h 2>&1 | head -5", 60)[1]
            hook_ok = "No such file" not in hdr
            m.note("restore-dev-hook-restored-headers", hook_ok, hdr[-400:])
            if not hook_ok:
                # the explicit restore compiles whatever has no binary yet (icu, pipewire: an hour or more): do not start it while the binhosts lag the tree
                settle("plan-pre-restore")
                rrc, rlog = bg("restore-dev-explicit", "/usr/sbin/horcrux-restore-dev", 3600, patient=24)
                m.note("restore-dev-explicit-after-sync", rrc == 0, f"rc={rrc}\n" + rlog[-1500:])

        m.phase("the standard update command resolves with no manual step")
        def judge(plan):
            bad = []
            for pat, what in ((r"blocked by|Blocked Packages|\d+ blocks? \((?!all satisfied)[^)]*\)", "blocker"),   # a SATISFIED soft block ("Conflict: 1 block (all satisfied)", [blocks b ] qtsvg<6.12.1 vs qtbase-6.12.1-r2) is resolved by Portage's own merge order: no manual step
                              (r"necessary changes to your configuration|The following keyword changes|The following USE changes|REQUIRED_USE|masked by:|slot conflict|no ebuilds built with USE", "autounmask/mask/USE step"),
                              (r"The following update has been skipped", "update skipped (unsatisfied dependency)")):
                if re.search(pat, plan):
                    bad.append(what)
            # '!!!' lines are only a problem when they are not Portage's informational notice about binaries built against an older tree
            if [ln for ln in plan.splitlines() if ln.startswith("!!!") and "binary packages have been ignored due to changed dependencies" not in ln]:
                bad.append("emerge '!!!' warning")
            return bad

        rc, plan, cls = settle("plan")
        problems = judge(plan) if rc == 0 else ["plan rc=%d" % rc]
        bridged = []

        def bridge():
            """the documented repair of a system installed before the fixes: the configuration packages first, then the missing development files"""
            if bridged:
                return
            bridged.append(1)
            brc, blog = bg("bridge", "emerge -1uv --color=n sys-apps/horcrux-repo-config sys-apps/horcrux-autoupdate sys-apps/horcrux-core", 1800)
            m.check("bridge-installs", brc == 0, blog[-800:])
            if n.execute("test -x /usr/sbin/horcrux-restore-dev", 20)[0] == 0:
                rrc, rlog = bg("restore-dev", "/usr/sbin/horcrux-restore-dev", 3600, patient=24)
                m.note("restore-dev", rrc == 0, rlog[-1200:])

        if problems and args.get("bridge", "1") != "0":
            # a system installed before its configuration package carried the fix cannot resolve the world: record it, apply the documented bridge
            m.note("plan-needed-the-config-bridge", False, ", ".join(problems) + "\n" + plan[-1500:])
            m.check("no-bridge-needed-on-this-image", not strict, "strict: an image that carries the fixes must update with the plain commands")
            bridge()
            rc, plan, cls = settle("plan2")
            problems = judge(plan) if rc == 0 else ["plan rc=%d" % rc]
        m.check("plan-resolves-rc0", rc == 0, plan[-1800:])
        m.check("plan-no-blocker-keyword-or-use-step", not problems, ", ".join(problems) + "\n" + plan[-1800:])
        # the test cannot judge the plan's source builds without the index: an unreadable binhost is the binhost's fault, never a silent pass
        m.check("binhost-index-readable", not index_down, "CAUSE=binhost-lag: the binhost index stayed unreadable after retries: " + "; ".join(index_down) + "\n" + plan[-800:])
        if cls is not None and cls["real"]:
            # Evidence for a "real" source build, taken BEFORE the check ends the run (nightly 20391: Portage planned [ebuild rR] x11-wm/mutter-50.6 although
            # the binhost publishes exactly that version with the plan's USE and subslots; only plan[-1500:] reached the log, so the cause stayed unproven):
            # the FULL plan reason (what causes the rebuild), the installed vs published build of each real package, and whether Portage takes the binary
            # when asked for it alone or with --rebuilt-binaries.
            atoms = " ".join(sorted({bh.split_cpv(c)[0] for c in cls["real"]}))
            probe = r"""
for p in "$@"; do echo "== installed $p"; for d in /var/db/pkg/$p-[0-9]*; do [ -d "$d" ] || continue
  echo "$d"; for f in SLOT BUILD_TIME BUILD_ID repository USE; do echo "$f=$(cat $d/$f 2>/dev/null)"; done
  echo "slot-op deps: $(grep -o '[^ ]*:[^ ]*/[^ ]*=' $d/RDEPEND 2>/dev/null)"; done; done
echo "== installed subslots of what the plan names as the cause"
for p in media-libs/harfbuzz media-libs/libdisplay-info dev-libs/libinput x11-libs/libxcb gnome-base/gnome-desktop media-libs/glycin media-video/pipewire x11-misc/colord; do
  for d in /var/db/pkg/$p-[0-9]*; do [ -d "$d" ] && echo "$d $(cat $d/SLOT) build=$(cat $d/BUILD_ID 2>/dev/null)"; done; done
echo "== emerge -pv --usepkgonly --nodeps $*"; emerge -pv --color=n --usepkgonly --nodeps "$@" 2>&1 | tail -12
echo "== plan with --rebuilt-binaries"
emerge -vpuUND --with-bdeps=y --color=n --rebuilt-binaries @world 2>&1 | grep -E '^\[(ebuild|binary).*(mutter|harfbuzz|libxcb|libinput|libdisplay)' | cut -c1-200
"""
            n.succeed("cat > /tmp/real-evidence.sh <<'EOS'\n" + probe + "EOS", timeout=60)
            ev = n.execute("sh /tmp/real-evidence.sh " + atoms, 1500)[1]
            why = plan[plan.find("causing rebuilds") - 40:][:2500] if "causing rebuilds" in plan else "(plan has no 'causing rebuilds' section)"
            ev += "\n== plan, why Portage rebuilds\n" + why
            m.note("real-source-build-evidence", False, ev[-6000:])
        if cls is not None:
            # REAL: the exact version is published by a binhost this system uses, yet Portage compiles it (USE or keyword mismatch). Never waited out.
            m.check("no-source-build-of-a-published-binary", not cls["real"], "CAUSE=real: " + ", ".join(cls["real"]) + "\n" + plan[-1500:])
            # LAG: still no binary after the bounded wait = the binhost pipeline did not keep up with the tree (the cause is labelled so it is not mistaken for a product bug)
            m.check("binhost-carries-the-tree", not cls["lag"], "CAUSE=binhost-lag (waited up to the lag_wait budget): " + ", ".join(f"{c} ({w})" for c, w in cls["lag"]))
            if cls["transition"]:
                m.note("one-time-source-builds-until-the-update-adds-its-binhost-lane", True, f"lanes {sorted(arriving_lanes)}: " + ", ".join(cls["transition"]))
            m.note("expected-source-builds", True, ", ".join(cls["expected"])[:1500])
        nb = len(re.findall(r"^\[binary", plan, re.M))
        ne = len(re.findall(r"^\[ebuild", plan, re.M))
        m.note("plan-binary-vs-source", True, f"{nb} binary, {ne} ebuild (source builds). Source builds listed:\n" + "\n".join(re.findall(r"^\[ebuild[^\n]*", plan, re.M))[:1500])
        if strict:
            # the shared plain-update check (ci/plain-update-check.py, vendored from the binhost repo): an image that carries the fixes plans 0 source builds of ::gentoo
            # except the ones ci/plain-update-allow.txt names with a reason and a date. A surprise compile is red here, whatever the binhost-lag classification said.
            _ci = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "ci")
            _pf = os.path.join(out, "plain-update-plan.txt")
            with open(_pf, "w") as _f:
                _f.write(plan)
            _r = subprocess.run([sys.executable, os.path.join(_ci, "plain-update-check.py"), _pf, "--allow", os.path.join(_ci, "plain-update-allow.txt"),
                                 "--ignore-repo", "horcrux", "--ignore-bin"], capture_output=True, text=True)
            m.check("plain-update-check", _r.returncode == 0, "CAUSE=surprise-source-build: " + _r.stdout[-1500:])
        if args.get("max_source") is not None:
            m.check("plan-mostly-binary", ne <= int(args["max_source"]), f"{ne} source builds > {args['max_source']}")

        m.phase("a ZFS boot environment / snapshot exists before the update (rollback path)")
        if fs == "zfs":
            be0 = n.succeed("zfs list -H -o name -t snapshot,filesystem -r rpool/ROOT 2>&1 | head -20; ls /usr/sbin/horcrux-be* /usr/bin/horcrux-be* 2>&1 | head; ls /etc/portage/bashrc /etc/portage/env 2>&1 | head -4")
            m.note("be-state-before", True, be0)

        k_old = n.succeed("uname -r").strip()    # the kernel the old image runs: a rollback entry only exists when the update brought a different one
        USERCFG = "/etc/default/grub /etc/ssh/sshd_config /etc/portage/make.conf /etc/conf.d/horcrux-api /etc/hostname /etc/fstab"
        md_before = n.succeed(f"md5sum {USERCFG} 2>/dev/null; true")
        m.phase("emerge -vuUND --with-bdeps=y @world (the real run)")
        t0 = time.time()
        rc, log = bg("update", "emerge -vuUND --with-bdeps=y --color=n @world", 7200)
        m.note("update-seconds", True, f"{int(time.time() - t0)} s")
        def capture_buildlogs(note, fname):
            """the failed builds' own logs (the emerge output is quiet): the evidence of WHY. Taken BEFORE a strict check can end the run (run 13166: the
            strict 'no bridge needed' check raised first and the harfbuzz compile error was never recorded)"""
            bl = n.execute("for f in /var/tmp/portage/*/*/temp/build.log; do echo \"== $f\"; grep -a -n -i -E 'error|not found|fatal|cannot|No such|NO$' $f | tail -25 | cut -c1-260; done 2>/dev/null | head -250", 120)[1]
            open(os.path.join(out, fname), "w").write(bl)
            m.note(note, False, bl[:2500])

        if rc != 0 and args.get("bridge", "1") != "0" and not bridged:
            m.note("update-needed-the-bridge", False, log[-1200:])
            capture_buildlogs("plain-update-failed-build-logs", "upgrade-buildlogs-plain.txt")
            # why the post-sync restore did not give the failed build its headers (nightlies 14238/14569: harfbuzz needs unicode/uscript.h, qemu needs
            # headers; the same restore works on the live root): the hook, its plan, the package database record and the files, in full
            dg = n.execute("ls -l /etc/portage/postsync.d/ /usr/sbin/horcrux-restore-dev 2>&1; echo ---header; ls -l /usr/include/unicode/uscript.h /usr/include/spa-0.2 2>&1 | head -5; "
                           "echo ---vdb-icu; grep -c '/usr/include' /var/db/pkg/dev-libs/icu-*/CONTENTS 2>&1; "
                           "echo ---dry-run; /usr/sbin/horcrux-restore-dev --dry-run 2>&1 | cut -c1-600 | head -40; "
                           "echo ---plan-source-builds; emerge -pq -uUND --with-bdeps=y @world 2>&1 | grep '^\\[ebuild' | cut -c1-140; "
                           "echo ---df; df -h / /var /var/tmp /usr 2>&1; echo ---restore-log; ls -la /var/log/horcrux* 2>&1 | head; grep -a -h -i 'restore' /var/log/emerge.log 2>/dev/null | tail -5", 400)[1]
            open(os.path.join(out, "upgrade-restore-diag.txt"), "w").write(dg)
            m.note("restore-dev-diagnosis", False, dg[:2500])
            m.check("no-bridge-needed-on-this-image", not strict, "strict: the plain update failed on an image that carries the fixes")
            bridge()
            rc, log = bg("update2", "emerge -vuUND --with-bdeps=y --color=n @world", 7200)
        if rc != 0:
            capture_buildlogs("failed-build-logs", "upgrade-buildlogs.txt")
        m.check("update-rc0", rc == 0, log[-2500:])
        if arriving_lanes and cls is not None and cls["transition"]:
            have = n.execute("cat /etc/portage/binrepos.conf/* 2>/dev/null", 60)[1]
            m.check("update-adds-the-binhost-lane-it-compiled-for", all(f"/{lane}" in have for lane in arriving_lanes), f"expected {sorted(arriving_lanes)} in binrepos.conf after the update:\n{have[-800:]}")
        after_cmd = ("uname -r; ls -1 /boot; ls -1 /usr/src /lib/modules; find /etc -name '._cfg*' -o -name '.#*' 2>/dev/null | head -20; "
                     "echo --PENDING-WORLD; emerge -pvuUND --with-bdeps=y --color=n @world 2>&1 | tail -25; echo --NEWS; eselect news count new 2>&1")
        after = n.succeed(after_cmd, timeout=600)
        open(os.path.join(out, "upgrade-after.txt"), "w").write(after)
        m.note("after-update", True, after[:1500])
        # config protection: Portage leaves ._cfg files for the files the user may have edited; what the nightly autoupdate does with them is `etc-update --preen`
        # (trivial changes only). Nothing the user owns may be replaced silently, by either.
        left0 = n.succeed("find /etc -name '._cfg*' 2>/dev/null | sort").split()
        n.succeed("etc-update --preen >/dev/null 2>&1; true", timeout=300)
        left = n.succeed("find /etc -name '._cfg*' 2>/dev/null | sort").split()
        open(os.path.join(out, "upgrade-cfg.txt"), "w").write("before preen:\n" + "\n".join(left0) + "\nafter preen:\n" + "\n".join(left) + "\n")
        m.note("config-files-pending", True, f"{len(left0)} ._cfg files after emerge, {len(left)} after etc-update --preen (left for the administrator: " + ", ".join(sorted({os.path.dirname(x) for x in left}))[:300] + ")")
        md_after = n.succeed(f"md5sum {USERCFG} 2>/dev/null; true")
        # a file that did not exist before (the update installs its stock copy) is new, not overwritten; one that existed and now differs is the bug
        mb = {ln.split()[-1]: ln.split()[0] for ln in md_before.splitlines() if ln.strip()}
        ma = {ln.split()[-1]: ln.split()[0] for ln in md_after.splitlines() if ln.strip()}
        changed = sorted(f for f in mb if ma.get(f) != mb[f])
        m.note("user-config-created-by-update", True, ", ".join(sorted(set(ma) - set(mb))) or "none")
        m.check("no-silent-overwrite-of-user-config", not changed, "before:\n" + md_before + "after:\n" + md_after + "changed: " + ", ".join(changed))
        # timeout: the VM default is 60 s; a dependency resolution after a big update on the TCG/loaded VM took longer (baseline run 17264, exit 124) -
        # a harness limit, not a pending package; the assertion below is unchanged
        pend_cmd = "emerge -pvuUND --with-bdeps=y --color=n @world 2>&1 | grep '^\\[ebuild'; true"
        pend_lines = [ln for ln in n.succeed(pend_cmd, timeout=900).splitlines() if ln.strip()]
        # One-time transition: an image that predates sys-apps/horcrux-gpu gets it in this very update, and its postinst then sets VIDEO_CARDS from the
        # hardware (a VM: no intel). Packages merged earlier in the same run (horcrux-video-accel) were resolved with the profile's VIDEO_CARDS, so Portage
        # lists them as a flag-change reinstall ("R", VIDEO_CARDS flags starred) that the next update performs. That is by design and is not a stuck
        # update: allow exactly those lines, run that next update now and require the pass after it to be empty. Anything else stays a failure.
        video_only = bool(pend_lines) and all(re.match(r"\[ebuild\s+R\s*\]", ln) and re.search(r'VIDEO_CARDS="[^"]*\*', ln) for ln in pend_lines)
        if pend_lines and not gpu_before and video_only:
            m.note("second-pass-gpu-transition", True, "horcrux-gpu arrived with this update and changed VIDEO_CARDS; converging once:\n" + "\n".join(pend_lines)[:1500])
            rc2, log2 = bg("update3", "emerge -vuUND --with-bdeps=y --color=n @world", 3600)
            m.check("gpu-transition-converge-rc0", rc2 == 0, log2[-1500:])
            pend_lines = [ln for ln in n.succeed(pend_cmd, timeout=900).splitlines() if ln.strip()]
        pend = str(len(pend_lines))
        m.check("second-pass-is-empty", pend in ("0", ""), f"{pend} packages still pending after the update")

        # Preserved libraries (2026-12-26, sci-misc/comfyui): a package that bundles binaries (-bin, venv) and links a SYSTEM library it does not depend
        # on is offered for rebuild by @preserved-rebuild for ever once that library's package drops it, because the rebuild bundles the same file. The
        # update above never ran @preserved-rebuild, depclean or any check of that kind, and no test image carries such a package with an old library.
        # So: ONE `emerge @preserved-rebuild` must leave nothing preserved and nothing to rebuild, and no package of ours may need a library from outside
        # its own dependency tree.
        m.phase("@preserved-rebuild once, then empty; bundled binaries need only their dependencies")
        prc, plog = bg("preserved", "emerge -v --color=n @preserved-rebuild", 3600)
        m.check("preserved-rebuild-rc0", prc == 0, plog[-1500:])
        # only real plan lines count: the binhost plugin prints "[ctg-binhost] Local copy of remote index is up-to-date ..." (run 66113: that line alone failed
        # this step with 0 registry entries and an empty plan)
        left = n.execute("emerge -pq --color=n @preserved-rebuild 2>&1 | grep -E '^\\[(ebuild|binary|uninstall|blocks)'; true", 300)[1].strip()
        reg = n.execute("python3 -c \"import json;print(len(json.load(open('/var/lib/portage/preserved_libs_registry'))))\" 2>/dev/null || echo 0", 60)[1].strip()
        m.check("preserved-rebuild-empty-after-one-run", not re.search(r"^\[(ebuild|binary|uninstall|blocks)", left, re.M) and reg in ("0", ""), f"still pending after ONE run (registry entries: {reg}):\n{left}")
        n.put_file(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "preserved-libs-check", "bundled_needed_check.py"), "/tmp/bundled_needed_check.py", "755")
        brc, bout = n.execute("python3 /tmp/bundled_needed_check.py 2>&1", 600)
        m.check("bundled-packages-need-only-their-dependencies", brc == 0, bout[-2500:])
        m.note("depclean-after-update", True, n.execute("emerge -pc --color=n 2>&1 | tail -4", 600)[1][-600:])

        m.phase("kernel, initramfs and boot entries")
        kv = n.succeed("ls -1 /lib/modules | sort -V | tail -1").strip()
        k = n.succeed(f"ls -1 /boot | tr '\\n' ' '; echo; "
                      f"for f in /boot/initramfs-*; do echo $f; timeout 150 lsinitrd $f 2>/dev/null | grep -c -E 'zfs.ko|zfs\\.ko' ; done; "
                      f"find /boot /efi /boot/efi -name 'grub.cfg' -o -name 'loader.conf' -o -path '*loader/entries/*.conf' 2>/dev/null | head; "
                      f"grep -h -E 'menuentry |linux ' /boot/grub/grub.cfg 2>/dev/null | cut -c1-160 | head -20", timeout=600)
        open(os.path.join(out, "upgrade-boot.txt"), "w").write(k)
        m.note("boot-artifacts", True, k[:1800])
        m.check("newest-modules-have-matching-initramfs-and-entry", kv and kv in k, f"newest modules dir {kv}\n{k}")
        if fs == "zfs":
            m.check("newest-initramfs-has-zfs", re.search(rf"initramfs-{re.escape(kv)}[^\n]*\n[1-9]", k) is not None or re.search(r"\n[1-9]\d*\n", k) is not None, k)

        def reboot_and_wait():
            n.succeed("sync")
            try:
                n.execute("reboot", timeout=15)
            except Exception:    # noqa: BLE001 - the connection drops with the guest
                pass
            n.ssh_ok = n.shell_ready = False
            time.sleep(25)
            n.wait_for_ssh(600)
            n.wait_for_unit(P["svc"], 600)
            n.wait_until(lambda: n.http("web", P["health"])[0] == 200, 600, 5, "web health 200")
            return n.succeed("uname -r").strip()

        m.phase("reboot 1: the trial boot of the new kernel (GRUB next_entry, previous kernel stays the known-good default)")
        env0 = n.succeed("grub-editenv /boot/grub/grubenv list 2>&1; true")
        m.note("grubenv-before-reboot", True, env0)
        k1 = reboot_and_wait()
        m.check("first-reboot-boots-the-newest-installed-kernel", k1 in kv or kv in k1, f"running {k1}, newest {kv}\ngrubenv before:\n{env0}")
        m.check("product-healthy-after-reboot", True, P["health"])
        fl = n.succeed(n.init.failed_all())
        m.check("no-failed-services-after-reboot", not fl.strip(), fl)

        m.phase("the new kernel is confirmed good (horcrux-be mark-good) and becomes the default: reboot 2 boots it again")
        n.wait_until(lambda: "hx_be_tries=x" not in n.execute("grub-editenv /boot/grub/grubenv list 2>&1", 30)[1]
                     and kv in n.execute("cat /boot/be/*/good 2>/dev/null", 30)[1], 900, 15, "mark-good: tries cleared and the running kernel recorded as known-good")
        m.note("be-state-after-mark-good", True, n.execute("cat /boot/be/*/good; ls /boot/be/*/kernels; grep -n -E 'default=|set default' /boot/grub/grub.cfg | head", 30)[1])
        env1 = n.succeed("grub-editenv /boot/grub/grubenv list 2>&1; true")
        m.note("grubenv-after-mark-good", True, env1)
        k2 = reboot_and_wait()
        m.check("second-reboot-boots-the-new-kernel-as-default", k2 in kv or kv in k2, f"running {k2}, newest {kv}\ngrubenv:\n{env1}")
        if k_old == kv:
            m.note("previous-kernel-entry-kept-for-rollback", True, f"not applicable: the update did not change the kernel ({kv})")
        else:
            m.check("previous-kernel-entry-kept-for-rollback", n.execute("grep -c 'previous kernel' /boot/grub/grub.cfg", 30)[1].strip() not in ("", "0"), "")
        m.phase("the owner's choice: the update did not switch the machine, and `horcrux role migrate check` works and changes nothing (docs/MIGRATE-TO-OCCLUMENCY.md)")
        sw = n.execute("ls /var/lib/horcrux/migrate/manifest.json 2>&1; grep -s 'role = ' /etc/horcrux/role.toml; true", 30)[1]
        m.check("update-alone-never-switches", "No such file" in sw and "occlumency" not in sw, sw)
        rc_mc, o_mc = n.execute("horcrux role migrate check", 120)
        if "unrecognized subcommand" in o_mc or "unexpected argument" in o_mc:
            m.note("migrate-check-not-in-this-package-yet", True, "the binhost's horcrux package has no `role migrate` yet; becomes a hard check once it is published")
        else:
            m.check("migrate-check-runs-after-update", "Nothing has been changed." in o_mc and rc_mc in (0, 2), o_mc[-400:])
            m.check("migrate-check-says-why-in-plain-words-or-go", ("Verdict: GO" in o_mc) or ("cannot do it yet" in o_mc and "because" in o_mc.lower()) or ("Verdict: NO-GO" in o_mc), o_mc[:400])
        n.power_off()
        shutil.rmtree(os.path.dirname(key), ignore_errors=True)

    return Test(f"upgrade-path-{fs}-{mode}", nodes=[node], run=run, timeout=int(args.get("test_timeout", 28800)),
                description="old image -> emaint sync -> emerge -vuUND @world -> boot entries/initramfs -> reboot -> healthy")

"""The supervisor package and both image packages, installed on an installed Horcrux host from the PUBLIC binhost and the PUBLIC overlay, the way a user does it.

    python3 -m vmtest run scenarios/occlumency_public_install.py --arg base=BASE.qcow2 --arg key=BASE.key --arg init=openrc|systemd --arg judge=tools/svcvm/public-install-judge.sh
        --arg relkey=keys/release-signing.asc --out DIR

The machine is STAGE A of the prepared images (vmtest/imgstore.py, the lineage of the move-card workflow: a published image installed, first boot finished; every run takes a throw-away overlay).
Nothing is placed by hand: no CI artifact, no key of ours, no throw-away key, no binhost setting. Steps, as docs/OCCLUMENCY-QUICKSTART.md says:
  1. `emaint sync` (the overlay) and the ordinary binary-only update (the update-first rule of the guide)
  2. `emerge --getbinpkg --usepkgonly sys-apps/horcrux-svcvm`   (the image packages and the release key package come with it)
  3. tools/svcvm/public-install-judge.sh on the machine: newest of the lane, the overlay names the installed version, the pinned key is the RELEASE key, both manifests verify against it, files match.
A package without a binary fails step 2: that is a finding, not something to work around. Not covered: real hardware; that the images boot (occlumency-svcvm.yml does that from the same packages)."""
import base64
import json
import os
import sys
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Nic, NodeSpec, Test  # noqa: E402

# the guide's update (same line as occlumency_whole_path.py)
EX = '--usepkg-exclude "sys-apps/horcrux-* net-misc/horcrux-* app-emulation/horcrux-* sec-keys/openpgp-keys-errantsolutions"'
UPDATE_CMD = (f"emerge --getbinpkg --usepkgonly {EX} --verbose --update --deep --newuse @world && "
              f"emerge --getbinpkg --usepkgonly {EX} --oneshot --update app-emulation/horcrux-bin")
INSTALL_CMD = "emerge --getbinpkg --usepkgonly sys-apps/horcrux-svcvm"


def define(args):
    base, key, init = args["base"], args["key"], args["init"]
    hx = NodeSpec(name="hx", mem=int(args.get("mem", 4096)), cpus=3, firmware="uefi", cpu="host", disks=[Disk(path=base)],
                  nics=[Nic("user", forwards={"ssh": 22})], ssh_key=key, console="none", boot_timeout=900)

    def run(m):
        H, out = m.hx, m.out

        def ssh(cmd, timeout=60):
            for _ in range(8):       # 255 = the machine is busy or restarts sshd
                r = H.execute(cmd, timeout)
                if r[0] != 255:
                    return r
                time.sleep(10)
            return r

        def bg(name, cmd, timeout):
            """a long command on the machine in the background (an ssh session of hours is not kept): its log and its exit code are files"""
            d = "/var/log/public-install"
            b64 = base64.b64encode(f"( {cmd} ) > {d}/{name}.log 2>&1\necho $? > {d}/{name}.rc\n".encode()).decode()
            H.succeed(f"mkdir -p {d}; rm -f {d}/{name}.rc; echo {b64} | base64 -d > {d}/{name}.sh; (setsid sh {d}/{name}.sh </dev/null >/dev/null 2>&1 &)")
            H.wait_until(lambda: ssh(f"test -s {d}/{name}.rc", 30)[0] == 0, timeout, 15, name)
            rc = int(ssh(f"cat {d}/{name}.rc", 30)[1].strip() or 1)
            H.get_file(f"{d}/{name}.log", os.path.join(out, f"{name}.log"))
            return rc, open(os.path.join(out, f"{name}.log"), errors="replace").read()

        m.phase("the installed host")
        m.start_all()
        H.wait_for_ssh(900)
        have = "openrc" if ssh("test -x /sbin/openrc-run")[0] == 0 else "systemd"
        m.check("init-system", have == init, have)
        m.phase("the overlay and the ordinary binary-only update")
        rc, log = bg("sync", "emaint sync -a", 1800)
        m.check("emaint-sync", rc == 0, log[-400:])
        rc, log = bg("update", UPDATE_CMD, 7200)
        m.check("update-binary-only", rc == 0, log[-600:])
        m.phase("emerge --getbinpkg --usepkgonly sys-apps/horcrux-svcvm")
        rc, log = bg("install", INSTALL_CMD, 3600)
        m.check("install-svcvm-from-the-public-binhost", rc == 0, log[-800:])
        m.phase("judge what was installed")
        H.put_file(args["judge"], "/tmp/judge.sh", "755")
        H.put_file(args["relkey"], "/tmp/release-signing.asc", "644")
        rc, log = bg("judge", f"bash /tmp/judge.sh {init} /tmp/pi /tmp/release-signing.asc", 900)
        H.get_file("/tmp/pi/result.json", os.path.join(out, "judge.json"))
        d = json.load(open(os.path.join(out, "judge.json")))
        for c in d["checks"]:
            m.check("judge." + c["name"], c["ok"], c["detail"])
        json.dump({"init": init, "ok": d["ok"], "versions": d.get("versions", {})}, open(os.path.join(out, "public-install.json"), "w"), indent=1)

    return Test("occlumency-public-install", nodes=[hx], run=run, timeout=14400,
                description="supervisor and image packages installed from the public binhost and overlay on an installed host")

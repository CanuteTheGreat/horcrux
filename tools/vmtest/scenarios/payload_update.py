"""The gate before a payload is published (.forgejo/workflows/payload-daily.yml, job `check`): the NEW horcrux-bin installed over the newest
PUBLISHED one on a real installation, OpenRC or systemd. A red result publishes nothing.

    python3 -m vmtest run scenarios/payload_update.py --arg iso=/path/horcrux-server-<init>-daily-x86_64.iso --arg tarball=/path/horcrux-manager-x86_64.tar.zst
        --arg ebuild_dir=/path/dir-with-the-candidate-horcrux-bin-<pv>.ebuild-and-files/ --arg pv=<candidate version> --arg old_pv=<newest published version>
        --arg commit=<sha the tarball was built from> [--arg fs=zfs|ext4]

What it proves (every line is a `check` in result.json):
  1. the published image installs and boots; two guests with data (ext4 disks with random files), a firewall rule and a changed
     /etc/horcrux/config.toml value are created through its own API/files
  2. the installed horcrux-bin is the newest published one (brought there by the normal sync + emerge when the image is older)
  3. the candidate is installed with a normal `emerge -1` from a local repository (tarball via HORCRUX_MANAGER_TARBALL: the exact bytes that would
     be published): version, files of the package (helper, relay, UI, build-info of THIS commit), units/init scripts of the running init system
  4. the update does not switch anything: the manager is not restarted by the emerge, the helper is installed but not running, the host's own
     conf.d / config.toml values stay
  5. after the restart of the service (what the next boot or the host's updater does): the service comes up, /api/health answers, the CLI answers
     (`horcrux --version`, a command that talks to the API as the admin), `horcrux role migrate` is there
  6. the data stays: guest rows, firewall rule, every disk's bytes, the config value
Not covered: a reboot, clusters, helper switched on (docs/HORCRUX-PRIVILEGES.md has its own lanes).
"""
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
import http.server
import functools

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Nic, NodeSpec, Test  # noqa: E402
from vmtest.recipes import PROJECTS, PW, make_answers, unattended_install  # noqa: E402

GUESTS = ["web", "db"]
HTTP_PORT = 18098


def last(out, n=60):
    """the last n lines of a command's output: a failed step always shows what the command said (never >/dev/null in this check)"""
    return "\n" + "\n".join(str(out).splitlines()[-n:])


def define(args):
    project = "horcrux"
    P = PROJECTS[project]
    fs = args.get("fs", "zfs")
    answers, key = make_answers(project, fs=fs, disks=["/dev/vda"], preset=args.get("preset", "recommended"))
    node = NodeSpec(name=project, mem=int(args.get("mem", 5120)), cpus=int(args.get("cpus", 4)), iso=args["iso"], iso_media="usb", firmware=args.get("mode", "uefi"),
                    disks=[Disk(args.get("disk", "60G"))], extra_drives=[(answers, "usb")],
                    nics=[Nic("user", forwards={"ssh": 22, "web": P["port"]})], ssh_key=key, console="none", boot_timeout=420, cpu="host")

    def run(m):
        n = m[project]
        pv, old_pv, commit = args["pv"], args["old_pv"], args["commit"]
        env = f"HX_API=https://127.0.0.1:{P['port']} HX_USER={P['web_user']} HX_PASS='{PW}' "

        def hx(method, path, body=None, ok=True):
            c = f"{env}python3 /root/hx_node.py api {method} {path}" + (f" '{json.dumps(body)}'" if body is not None else "")
            r = json.loads(n.succeed(c, timeout=300).strip().splitlines()[-1])
            if ok and r["status"] >= 300:
                raise AssertionError(f"{method} {path}: {r}")
            return r

        def healthy(t=300):
            n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, t, 3, "api health")

        m.phase("install the newest published image")
        unattended_install(m, n, install_timeout=int(args.get("install_timeout", 5400)), update=False)
        n.start()
        m.check("published-image-boots", n.q.expect(r"login:", n.T(420)), "")
        n.wait_for_ssh(120)
        n.wait_for_unit(P["svc"], 300)
        healthy(240)
        init = n.init.name
        m.note("init-system", init in ("openrc", "systemd"), init)

        # the files of this run go onto the node over the user-net gateway (10.0.2.2)
        d = tempfile.mkdtemp(prefix="hxpay-")
        here = os.path.dirname(os.path.abspath(__file__))
        os.link(args["tarball"], os.path.join(d, "horcrux-manager.tar.zst")) if os.stat(args["tarball"]).st_dev == os.stat(d).st_dev else \
            subprocess.check_call(["cp", args["tarball"], os.path.join(d, "horcrux-manager.tar.zst")])
        subprocess.check_call(["cp", os.path.join(here, "../../../horcrux-api/tests/hx_node.py"), d])
        if args.get("old_tarball"):
            subprocess.check_call(["cp", args["old_tarball"], os.path.join(d, "horcrux-manager-old.tar.zst")])
        subprocess.check_call(["tar", "-C", args["ebuild_dir"], "-cf", os.path.join(d, "repo.tar"), "."])
        h = http.server.ThreadingHTTPServer(("0.0.0.0", HTTP_PORT), functools.partial(http.server.SimpleHTTPRequestHandler, directory=d))
        h.RequestHandlerClass.log_message = lambda *a, **k: None
        threading.Thread(target=h.serve_forever, daemon=True).start()
        try:
            for f in ("hx_node.py", "horcrux-manager.tar.zst", "repo.tar"):
                n.succeed(f"curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/{f} -o /root/{f} && chmod 644 /root/{f}", timeout=900)
            n.succeed("chmod 755 /root/hx_node.py")
            if args.get("old_tarball"):
                n.succeed(f"curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/horcrux-manager-old.tar.zst -o /root/horcrux-manager-old.tar.zst && chmod 644 /root/horcrux-manager-old.tar.zst", timeout=900)
            # Portage unpacks as an unprivileged user: the tarballs must not sit in /root
            n.succeed("mkdir -p /var/tmp/pc && cp /root/horcrux-manager*.tar.zst /var/tmp/pc/ && chmod -R a+rX /var/tmp/pc")

            def setup_repo():
                n.succeed("rm -rf /root/payload-repo && mkdir -p /root/payload-repo && tar -C /root/payload-repo -xf /root/repo.tar")
                n.succeed("mkdir -p /var/db/repos/payload-check/metadata /var/db/repos/payload-check/profiles /var/db/repos/payload-check/app-emulation && "
                          "rm -rf /var/db/repos/payload-check/app-emulation/horcrux-bin && cp -a /root/payload-repo/app-emulation/horcrux-bin /var/db/repos/payload-check/app-emulation/ && "
                          "echo payload-check > /var/db/repos/payload-check/profiles/repo_name && echo 'masters = gentoo' > /var/db/repos/payload-check/metadata/layout.conf && "
                          "mkdir -p /etc/portage/repos.conf && printf '[payload-check]\\nlocation = /var/db/repos/payload-check\\npriority = 90\\nmasters = gentoo\\n' > /etc/portage/repos.conf/payload-check.conf && "
                          "mkdir -p /etc/portage/package.accept_keywords && echo \"=app-emulation/horcrux-bin-" + pv + "::payload-check **\" > /etc/portage/package.accept_keywords/payload-check")
                # a repository needs a Manifest per ebuild ("masked by: corruption" otherwise); the tarball is not a distfile, so thin manifests are empty
                n.succeed("chmod -R a+rX /var/db/repos/payload-check")   # Portage reads the ebuilds as the portage user
                n.succeed("echo 'thin-manifests = true' >> /var/db/repos/payload-check/metadata/layout.conf; "
                          "for e in /var/db/repos/payload-check/app-emulation/horcrux-bin/*.ebuild; do ebuild $e manifest >>/root/manifest.log 2>&1 || true; done; true", timeout=600)

            m.phase("the newest published horcrux-bin is installed")
            # the image finishes its first boot work (profile link, keyring, first sync hook) in the background: Portage refuses to run before that
            n.succeed("for i in $(seq 120); do [ -L /etc/portage/make.profile ] && ! pgrep -x emerge >/dev/null && ! pgrep -x emaint >/dev/null && exit 0; sleep 10; done; ls -l /etc/portage/make.profile; exit 1", timeout=1400)
            have = n.succeed("qlist -Iv app-emulation/horcrux-bin | head -1").strip()
            if have != f"app-emulation/horcrux-bin-{old_pv}":
                # an image older than the newest published package: the overlay is synced and that version emerged the normal way. Two things are kept
                # off the critical path, because they made the first two runs spend an hour in the VM for nothing: (1) a NEW install follows the Stable
                # track, in-series (docs/UPDATE-POLICY.md), whose Portage mask hides every daily build, whereas the hosts a payload is for follow the
                # daily track, so the old build is unmasked for this VM only; (2) the old tarball is served from the host (same bytes as the pinned
                # download, sha-checked by the job) instead of being pulled from GitHub through the VM's user-mode network.
                # no `emaint sync`: its post-sync hook starts the host's own update (kernel and all) and ate the whole budget; the old build's ebuild
                # (the same file the overlay carries) is in the local repo next to the candidate. The PUBLISHED overlay itself is refreshed with plain git
                # (no hook): an image can be older than a dependency of the published package (run 73132: image of Dec 18, acct-user/horcrux-relay of
                # Dec 26), which a real host gets with its next sync. A dependency the published overlay really lacks still fails here.
                rc, out = n.execute("d=$(portageq get_repo_path / horcrux) && [ -d \"$d/.git\" ] && for i in 1 2 3; do "
                                    "git -c safe.directory='*' -C \"$d\" fetch -q --depth 1 origin HEAD && git -c safe.directory='*' -C \"$d\" reset -q --hard FETCH_HEAD && "
                                    "chmod -R a+rX \"$d\" && git -c safe.directory='*' -C \"$d\" log -1 --format='overlay %h %cI' && exit 0; sleep 20; done 2>&1; exit 1", 900)
                m.check("published-overlay-refreshed", rc == 0, last(out))
                setup_repo()
                n.succeed("mkdir -p /etc/portage/package.unmask /etc/portage/package.accept_keywords && "
                          f"echo '=app-emulation/horcrux-bin-{old_pv}' > /etc/portage/package.unmask/payload-check-old && "
                          f"echo '=app-emulation/horcrux-bin-{old_pv} **' > /etc/portage/package.accept_keywords/payload-check-old")
                old_env = "HORCRUX_MANAGER_TARBALL=/var/tmp/pc/horcrux-manager-old.tar.zst " if args.get("old_tarball") else ""
                t0 = time.time()
                # Portage can refuse for a while ("profile is invalid") while the image's first-boot work still rewrites /etc/portage: try again until it takes
                loop = (f"for i in $(seq 25); do {old_env}FEATURES=-strict timeout 1500 emerge -1 --autounmask=n =app-emulation/horcrux-bin-{old_pv}::payload-check >/root/old-emerge.log 2>&1; r=$?; "
                        "grep -q 'profile is invalid' /root/old-emerge.log || break; echo \"try $i: profile not usable yet\" >>/root/old-profile.log; "
                        "ls -ld /etc/portage/make.profile >>/root/old-profile.log 2>&1; sleep 30; done; echo rc=$r; cat /root/old-profile.log 2>/dev/null | tail -6; sed -n 1,30p /root/old-emerge.log; echo ...; tail -25 /root/old-emerge.log")
                rc, out = n.execute(loop, 3000)
                open(os.path.join(m.out, "old-emerge.log"), "w").write(str(out))
                m.check("old-package-emerged", "rc=0" in str(out), f"{int(time.time() - t0)}s: {last(out)}")
                have = n.succeed("qlist -Iv app-emulation/horcrux-bin | head -1").strip()
            m.check("newest-published-installed-before", have == f"app-emulation/horcrux-bin-{old_pv}", f"have {have}, want {old_pv}")
            n.succeed(n.init.restart("horcrux-api"), timeout=300)
            healthy(240)

            m.phase("guests and settings with data")
            seed = r"""set -e
mkdir -p /root/seed; cd /root/seed
for g in web db; do rm -rf $g; mkdir -p $g/docs; head -c 2097152 /dev/urandom > $g/docs/blob.bin; seq 1 3000 > $g/docs/n.txt; echo "guest $g $(date +%s)" > $g/README
  truncate -s 48M /root/$g.img; mkfs.ext4 -q -F -d $g /root/$g.img; done
mkdir -p /var/lib/horcrux/images; for g in web db; do mv /root/$g.img /var/lib/horcrux/images/$g.img; done
"""
            n.succeed(seed, timeout=300)
            br = n.succeed("for b in /sys/class/net/*/bridge; do basename $(dirname $b); done | head -1").strip()
            for g in GUESTS:
                hx("DELETE", f"/vms/{g}", ok=False)
                hx("POST", "/vms", {"id": g, "name": g, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 256, "disk_size": 1, "status": "stopped",
                                   "display": {"protocol": "none"}, "hardware": {"nets": [{"bridge": br, "model": "virtio"}] if br else []}})
                hx("POST", f"/vms/{g}/import-disk", {"source": f"/var/lib/horcrux/images/{g}.img"})
            hx("POST", "/firewall/rules", {"name": "allow-web", "action": "Accept", "protocol": "Tcp", "source": "any", "destination": "any", "port": 8080, "enabled": True}, ok=False)
            # the admin's own settings: a changed value in config.toml and a line in the host's conf.d file must survive the package
            n.succeed("mkdir -p /etc/horcrux; touch /etc/horcrux/config.toml; grep -q '^# payload-check' /etc/horcrux/config.toml || echo '# payload-check keep-me' >> /etc/horcrux/config.toml")
            n.succeed("grep -q payload-check /etc/conf.d/horcrux-api || echo '# payload-check host line' >> /etc/conf.d/horcrux-api")

            def collect():
                c = {}
                vms = hx("GET", "/vms")["body"]
                c["vms"] = sorted(({k: v.get(k) for k in ("id", "name", "memory", "cpus", "disks")} for v in vms if v["id"] in GUESTS), key=lambda x: x["id"])
                c["firewall"] = [{k: r.get(k) for k in ("name", "action", "port")} for r in hx("GET", "/firewall/rules", ok=False)["body"] or [] if isinstance(r, dict)]
                disks = n.succeed("sha256sum /var/lib/horcrux/images/*.img | sort -k2").strip().splitlines()
                c["disks"] = disks
                c["settings"] = n.succeed("grep -c 'payload-check keep-me' /etc/horcrux/config.toml; grep -c 'payload-check host line' /etc/conf.d/horcrux-api").split()
                return c

            before = collect()
            m.check("guests-seeded", len(before["vms"]) == len(GUESTS) and len(before["disks"]) >= len(GUESTS), json.dumps(before)[:300])
            pid_before = n.succeed("pgrep -x horcrux-api | head -1").strip()

            m.phase("install the candidate over it")
            setup_repo()
            rc, out = n.execute(f"HORCRUX_MANAGER_TARBALL=/var/tmp/pc/horcrux-manager.tar.zst FEATURES=-strict emerge -1 --quiet-build --autounmask=n =app-emulation/horcrux-bin-{pv}::payload-check 2>&1 | tail -40", 3000)
            open(os.path.join(m.out, "payload-emerge.log"), "w").write(str(out))
            now = n.succeed("qlist -Iv app-emulation/horcrux-bin | head -1").strip()
            m.check("candidate-installed-by-emerge", now == f"app-emulation/horcrux-bin-{pv}", f"have {now}; emerge: {last(out)}")
            m.check("new-accounts-exist", n.execute("getent passwd horcrux >/dev/null && getent passwd horcrux-relay >/dev/null", 60)[0] == 0, "acct-user/horcrux, horcrux-relay came in as dependencies")

            files = n.succeed("for f in /usr/bin/horcrux /usr/bin/horcrux-api /usr/bin/horcrux-relay /usr/bin/horcrux-helperd /usr/share/horcrux/ui/index.html /usr/share/horcrux/build-info /etc/horcrux/helper/policy.toml; do test -e $f && echo ok $f || echo MISSING $f; done")
            m.check("package-files-present", "MISSING" not in files, files)
            bi = n.succeed("cat /usr/share/horcrux/build-info")
            m.check("build-info-is-this-commit", f"COMMIT={commit}" in bi, bi.replace("\n", " "))
            owner = n.succeed("stat -c '%U:%G %a' /etc/horcrux/helper/policy.toml /etc/horcrux/helper").replace("\n", " | ")
            m.check("helper-policy-is-root-owned", owner.startswith("root:root") and "| root:root" in owner, owner)
            unit = n.succeed("test -e /etc/init.d/horcrux-helper && echo openrc-helper; test -e /usr/lib/systemd/system/horcrux-helper.service && echo systemd-helper; "
                             "test -e /etc/init.d/horcrux-relay && echo openrc-relay; test -e /usr/lib/systemd/system/horcrux-relay.service && echo systemd-relay; true")
            want = "openrc" if init == "openrc" else "systemd"
            m.check("helper-and-relay-units-for-this-init", f"{want}-helper" in unit and f"{want}-relay" in unit, unit.replace("\n", " "))

            m.phase("the update alone switches nothing")
            pid_after = n.succeed("pgrep -x horcrux-api | head -1").strip()
            m.check("emerge-did-not-restart-the-manager", pid_before == pid_after and pid_after != "", f"{pid_before} -> {pid_after}")
            helper_up = n.execute("pgrep -x horcrux-helperd >/dev/null", 30)[0] == 0
            m.check("helper-is-installed-idle", not helper_up, "horcrux-helperd must not be running after the update")
            runs_as = n.succeed("ps -o user= -p $(pgrep -x horcrux-api | head -1)").strip()
            m.check("manager-still-runs-as-it-did", runs_as == "root", f"user {runs_as} (the unprivileged switch stays off)")
            m.check("hosts-own-settings-kept", collect()["settings"] == ["1", "1"], str(collect()["settings"]))

            m.phase("restart the service: the new manager comes up")
            n.succeed(n.init.restart("horcrux-api"), timeout=300)
            n.wait_for_unit(P["svc"], 300)
            healthy(300)
            m.check("service-up-after-restart", True, init)
            new_pid = n.succeed("pgrep -x horcrux-api | head -1").strip()
            m.check("a-new-manager-process", new_pid != pid_before, f"{pid_before} -> {new_pid}")
            ver = n.succeed("horcrux --version 2>&1 | head -3")
            m.check("cli-answers-version", pv.split("_")[0] in ver or commit[:7] in ver or "horcrux" in ver.lower(), ver.replace("\n", " "))
            lst = n.execute(f"{env}horcrux vm list 2>&1 | head -20", 120)
            m.check("cli-talks-to-the-api", lst[0] == 0 and all(g in str(lst[1]) for g in GUESTS), str(lst[1])[:300])
            role = n.execute("horcrux role migrate --help 2>&1 | head -5", 60)
            m.check("role-migrate-exists", role[0] == 0 and "migrate" in str(role[1]).lower(), str(role[1])[:200])
            chk = n.execute(f"{env}horcrux role migrate check 2>&1 | head -30", 300)
            m.check("role-migrate-check-answers-and-changes-nothing", chk[0] in (0, 1, 2) and "panicked" not in str(chk[1]) and "Traceback" not in str(chk[1]), f"rc={chk[0]} {str(chk[1])[:300]}")
            m.check("still-the-same-privilege-state", n.succeed("ps -o user= -p $(pgrep -x horcrux-api | head -1)").strip() == "root" and
                    n.execute("pgrep -x horcrux-helperd >/dev/null", 30)[0] != 0, "root manager, no helper")

            m.phase("the data stays")
            after = collect()
            for k in ("vms", "firewall", "disks", "settings"):
                m.check(f"unchanged-{k}", after[k] == before[k], f"{k}: {json.dumps(before[k])[:150]} -> {json.dumps(after[k])[:150]}")
            jr = n.execute(n.init.log("horcrux-api", 200) + " | grep -ciE 'panic|migration.*fail'; true", 60)
            m.note("no-panic-in-the-service-log", str(jr[1]).strip().splitlines()[-1:] in (["0"], []), str(jr[1])[-100:])
            n.power_off()
        finally:
            h.shutdown()
            subprocess.call(["rm", "-rf", d])

    return Test(f"payload-update-{args.get('init', 'x')}", nodes=[node], run=run, timeout=int(args.get("timeout", 9000)),
                description="new horcrux-bin over the newest published one: service, CLI, data")

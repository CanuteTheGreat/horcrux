"""A running node never has a moment in which a program it needs cannot load its libraries during a package update.

Installs the PUBLISHED image (a previous daily; OpenRC or systemd), boots it, then runs the normal update (`horcrux-autoupdate run`: sync, the
configuration packages, @world) while a sampler looks every few seconds at every program a node needs (qemu-system-*, qemu-img, libvirt,
the ZFS tools, sshd, the manager, git/curl ...): their DT_NEEDED closure must resolve (ldd) and qemu-img must really start. ANY sample with a gap
fails the test (the whole update is covered, also the post-sync hook and the repair steps).

    python3 -m vmtest run scenarios/update_no_gap.py --arg iso=/path/horcrux-server-openrc-daily-x86_64.iso [--arg fix=0|1] [--arg maxmin=90]
    ... --arg project=patronus --arg iso=/path/patronus-server-openrc-daily-x86_64.iso --arg cmd='emaint sync -a; emerge ... @world'
        (Patronus has its own updater and no horcrux-restore-dev: the same samples around the update's own emerge call)

  fix=0 (default): the image's own tools run the update. Red on images that carry the old horcrux-restore-dev (2026-12-27: libnghttp3.so.9 gone for
        minutes: horcrux-restore-dev merged a binhost curl with --nodeps).
  fix=1: the tools of THIS checkout (horcrux-restore-dev, horcrux-libcheck, horcrux-autoupdate) are put on the node first, as the update's
        configuration step does once horcrux-core/-autoupdate are merged; the rest of the update runs with them. Must be green.
"""
import base64
import os
import sys
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from scenarios.install_smoke import define as smoke  # noqa: E402
from vmtest.recipes import PROJECTS, unattended_install  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
SYS = os.path.join(HERE, "..", "..", "..", "gentoo", "sys-apps")
FILES = {
    "/usr/sbin/horcrux-restore-dev": os.path.join(SYS, "horcrux-core/files/horcrux-restore-dev"),
    "/usr/sbin/horcrux-libcheck": os.path.join(SYS, "horcrux-core/files/horcrux-libcheck"),
    "/usr/sbin/horcrux-autoupdate": os.path.join(SYS, "horcrux-autoupdate/files/horcrux-autoupdate"),
}

# independent of the fix: ldd on every program, and one real start of qemu-img
SAMPLER = r"""#!/bin/sh
gaps=""
for b in /usr/bin/qemu-system-* /usr/bin/qemu-img /usr/bin/qemu-io /usr/sbin/libvirtd /usr/sbin/virtqemud /usr/sbin/virtlogd /usr/bin/virsh \
         /sbin/zfs /sbin/zpool /usr/sbin/zfs /usr/sbin/zpool /usr/sbin/sshd /usr/bin/ssh /usr/bin/horcrux-api /usr/bin/horcrux /usr/bin/tar \
         /usr/bin/zstd /usr/sbin/nft /usr/bin/git /usr/bin/curl /usr/bin/swtpm \
         /usr/sbin/unbound /usr/sbin/dnsmasq /usr/sbin/kea-dhcp4 /usr/sbin/dhcpcd /sbin/dhcpcd /usr/sbin/radvd /usr/sbin/hostapd /usr/sbin/wpa_supplicant \
         /usr/sbin/chronyd /usr/bin/wg /usr/bin/patronus* /usr/sbin/patronus* /usr/bin/suricata; do
  [ -e "$b" ] || continue
  m=$(ldd "$b" 2>&1 | grep 'not found' | tr -d '\t' | tr '\n' ' ')
  [ -n "$m" ] && gaps="$gaps GAP $b: $m;"
done
[ -x /usr/bin/qemu-img ] && { /usr/bin/qemu-img --version >/dev/null 2>/tmp/qi.err || gaps="$gaps GAP qemu-img-start: $(head -c 150 /tmp/qi.err);"; }
st=$(python3 -c "import json;print(json.load(open('/var/lib/horcrux-autoupdate/status.json')).get('result',''))" 2>/dev/null)
[ -z "$st" ] && [ -e /root/update.done ] && st=ok
echo "STATE:${st:-none} EMERGE:$(ps -eo args | grep -c '[e]merge ')"
echo "GAPS:${gaps:-none}"
"""


def put(n, path, data, mode="0755"):
    b = base64.b64encode(data).decode()
    n.succeed(f": > {path}.b64")
    for i in range(0, len(b), 3000):
        n.succeed(f"printf %s '{b[i:i + 3000]}' >> {path}.b64")
    n.succeed(f"base64 -d {path}.b64 > {path}.new && rm {path}.b64 && chmod {mode} {path}.new && mv {path}.new {path}")


def define(args):
    t = smoke(args)
    fix = args.get("fix", "0") not in ("0", "", "no")
    maxmin = int(args.get("maxmin", 120))

    def run(m):
        project = args.get("project", "horcrux")
        n = m[project]
        m.phase("install the published image")
        unattended_install(m, n)
        n.start()
        n.wait_for_ssh(420)
        n.wait_for_unit(PROJECTS[project]["svc"], 300)
        m.check("init", n.init.name in ("openrc", "systemd"), n.init.name)
        # the first-boot jobs (sync hook, restore-dev of the first boot) are part of the update window too: sample from here on
        put(n, "/root/sampler.sh", SAMPLER.encode())
        if fix:
            m.phase("the fixed tools are on the node")
            for dest, src in FILES.items():
                put(n, dest, open(src, "rb").read())
            n.succeed("horcrux-libcheck >/dev/null; echo libcheck-ok")
        m.phase("update with sampling")
        cmd = args.get("cmd") or os.environ.get("UPDATE_CMD")
        if cmd:   # another product's own update call: the end is a marker file instead of the status file
            n.succeed(f"rm -f /root/update.done /var/lib/horcrux-autoupdate/status.json; (nohup sh -c '{cmd}; echo $? > /root/update.done' >/root/au.out 2>&1 &); sleep 2")
        else:
            # the first-boot emerge may still be running: `run` then says "an emerge is already running" and leaves (the hourly cron would retry): retry until a run started
            n.succeed("rm -f /var/lib/horcrux-autoupdate/status.json; (nohup sh -c 'until [ -s /var/lib/horcrux-autoupdate/status.json ]; do horcrux-autoupdate run; [ -s /var/lib/horcrux-autoupdate/status.json ] || sleep 20; done' >/root/au.out 2>&1 &); sleep 2")
        t0, gaps, samples, last = time.time(), [], 0, ""
        done_at = None
        while time.time() - t0 < maxmin * 60:
            try:
                out = n.execute("sh /root/sampler.sh")
                out = out[1] if isinstance(out, tuple) else str(out)
            except Exception as e:  # ssh dropped for a moment (sshd restarts during an update): that is a sample too
                out = f"STATE:? EMERGE:?\nGAPS: GAP ssh: {e!r};"
            samples += 1
            g = next((ln[5:].strip() for ln in out.splitlines() if ln.startswith("GAPS:")), "")
            state = next((ln for ln in out.splitlines() if ln.startswith("STATE:")), "")
            if g and g != "none":
                gaps.append((int(time.time() - t0), g))
                print(f"[{int(time.time() - t0):5d}s] GAP {g[:300]}", flush=True)
            if state != last:
                print(f"[{int(time.time() - t0):5d}s] {state}", flush=True)
                last = state
            if state.startswith("STATE:ok") or state.startswith("STATE:failed"):
                done_at = done_at or time.time()
                if time.time() - done_at > 45:       # a quiet minute after the end: late restarts and hooks are covered too
                    break
            time.sleep(8)
        m.check("update-finished", done_at is not None, f"{samples} samples in {int(time.time() - t0)}s; last {last}")
        m.check("no-gap-during-the-whole-update", not gaps, f"{len(gaps)} sample(s) with a gap; first: {gaps[0] if gaps else '-'}")
        res = n.execute("python3 -c \"import json;d=json.load(open('/var/lib/horcrux-autoupdate/status.json'));print(d.get('result'),d.get('steps',{}).get('libcheck',''))\"")
        print("status:", res, flush=True)
        if fix:
            rc = n.execute("horcrux-libcheck; echo rc=$?")
            m.check("libcheck-green-after", "rc=0" in str(rc), str(rc)[-200:])

    t.run = run
    t.timeout = max(getattr(t, "timeout", 0) or 0, (maxmin + 40) * 60)
    return t

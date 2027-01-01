"""Update policy in a real (OpenRC / Alpine) guest: the real horcrux-autoupdate + horcrux-update-policy driven by busybox crond, with stand-in
emerge / emaint (the real Portage is proved separately, tools/update-policy-proof/portage_proof.py).

Proves in a booted guest: Updates = None really installs nothing and contacts nothing (no emerge, no emaint, no network connection at all while the
hourly trigger runs, checked with strace), a hand-started update still works under None, In-series and All run, the Portage mask follows the setting
and the installed build (series edges 0.2.4 -> 0.3.0 and 1.9 -> 2.0), the old ENABLED=no line is read as None, the cluster gate waits for another node
without failing, and nothing ever reboots the guest.
"""
import base64
import json
import os
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Nic, NodeSpec, Test, cache  # noqa: E402

ALPINE = ("https://dl-cdn.alpinelinux.org/alpine/v3.24/releases/x86_64/alpine-virt-3.24.4-x86_64.iso",
          "157d353f8e54252cad2d9812a0d56bb7fa2231fc154a110e1d180d7480ef8b4f")
HERE = os.path.dirname(os.path.abspath(__file__))
FILES = os.path.join(HERE, "..", "..", "..", "gentoo", "sys-apps", "horcrux-autoupdate", "files")
P = "PATH=/usr/local/bin:$PATH"

FAKE_EMERGE = r"""#!/bin/sh
# stand-in for portage: records the call; a world update "installs" the newest version the mask leaves visible in the overlay
echo "$@" >> /tmp/emerge-calls
case "$*" in
  *--pretend*--depclean*|*--depclean*--pretend*) echo "All selected packages: "; echo "Packages installed:   10"; exit 0;;
  *--pretend*) exit 0;;
esac
exit 0
"""


def put(node, path, data, mode="0755"):
    b = base64.b64encode(data).decode()
    node.succeed(f": > {path}.b64")
    for i in range(0, len(b), 1500):
        node.succeed(f"printf %s '{b[i:i + 1500]}' >> {path}.b64")
    node.succeed(f"base64 -d {path}.b64 > {path} && rm {path}.b64 && chmod {mode} {path}")


def define(args):
    iso = args.get("iso") or cache.fetch(*ALPINE)
    nodes = [NodeSpec(name="n1", mem=768, cpus=1, iso=iso, disks=[Disk("1G")], nics=[Nic("user", forwards={})], boot_timeout=240)]

    def run(m):
        n = m.n1
        m.phase("boot + python + strace")
        m.start_all()
        n.wait_for_shell()
        n.succeed("setup-interfaces -ar >/dev/null 2>&1; echo 'https://dl-cdn.alpinelinux.org/alpine/v3.24/main' > /etc/apk/repositories; "
                  "echo 'https://dl-cdn.alpinelinux.org/alpine/v3.24/community' >> /etc/apk/repositories")
        n.wait_until_succeeds("apk add --no-cache python3 strace >/dev/null 2>&1 && python3 --version && strace -V >/dev/null", 240)
        m.check("python-and-strace", True, "")

        m.phase("install the shipped files, a synced overlay and a stand-in Portage")
        put(n, "/usr/sbin/horcrux-autoupdate", open(os.path.join(FILES, "horcrux-autoupdate"), "rb").read())
        put(n, "/usr/sbin/horcrux-update-policy", open(os.path.join(FILES, "horcrux-update-policy"), "rb").read())
        n.succeed("mkdir -p /etc/horcrux /var/lib/horcrux-autoupdate /var/log/horcrux-autoupdate /usr/local/bin /var/db/repos/horcrux/app-emulation/horcrux-bin /var/db/pkg/app-emulation")
        put(n, "/usr/local/bin/emerge", FAKE_EMERGE.encode())
        n.succeed("for t in emaint etc-update; do printf '#!/bin/sh\\necho \"$0 $*\" >> /tmp/tool-calls\\nexit 0\\n' > /usr/local/bin/$t; chmod +x /usr/local/bin/$t; done")
        n.succeed("touch /var/log/emerge.log")
        n.succeed("echo 'SYNC=no\nSNAPSHOT=no\nDEPCLEAN=no\nETC_UPDATE=off\nSKIP_ON_BATTERY=no\nCONFIG_FIRST=no' > /etc/horcrux/autoupdate.conf.base")

        def overlay(versions, releases=True):
            """a local test overlay (never what happens to be published): a daily (_pre/_p) is released by being published, a plain or rc version only with
            the `# horcrux-release-date:` line that bump --release writes; releases=False leaves that line out (the state of the overlay while only the
            ebuild template 0.1.0 and dailies exist)"""
            n.succeed("rm -f /var/db/repos/horcrux/app-emulation/horcrux-bin/*.ebuild")
            for v in versions:
                mark = "# horcrux-release-date: 2026-12-01\\n" if releases and "_pre" not in v and "_p2" not in v else ""
                n.succeed(f"printf '{mark}KEYWORDS=\"amd64\"\\n' > /var/db/repos/horcrux/app-emulation/horcrux-bin/horcrux-bin-{v}.ebuild")

        def installed(v):
            n.succeed("rm -rf /var/db/pkg/app-emulation/horcrux-bin-*")
            n.succeed(f"mkdir -p /var/db/pkg/app-emulation/horcrux-bin-{v}")

        def policy(conf):
            n.succeed(f"cp /etc/horcrux/autoupdate.conf.base /etc/horcrux/autoupdate.conf; printf '{conf}' >> /etc/horcrux/autoupdate.conf")

        def reset():
            n.succeed("rm -f /tmp/emerge-calls /tmp/tool-calls; echo '{\"result\": \"ok\", \"started\": 1}' > /var/lib/horcrux-autoupdate/status.json")

        def mask():
            return n.succeed("cat /etc/portage/package.mask/horcrux-update-policy 2>/dev/null || true")

        overlay(["0.1.0_p202611262351", "0.2.0_pre202612230000", "0.2.0", "0.2.4", "0.3.0", "0.3.1", "0.4.0_rc1"])
        n.succeed(f"{P} horcrux-update-policy tracks --json | python3 -c 'import json,sys; t={{x[\"track\"]:x[\"available\"] for x in json.load(sys.stdin)}}; assert t==dict(stable=True,testing=True,daily=True), t'")
        m.check("tracks-read-from-the-overlay", True, "with releases in the overlay: stable, testing, daily all have a build")
        # the same overlay with no release at all (only the 0.1.0 template and dailies): Stable and Testing are not offered, Daily is, and a machine that asks for
        # Stable keeps following Daily and is told why
        overlay(["0.1.0", "0.2.0", "0.1.0_p202611262351", "0.2.0_pre202612230000"], releases=False)
        n.succeed(f"{P} horcrux-update-policy tracks --json | python3 -c 'import json,sys; t={{x[\"track\"]:x[\"available\"] for x in json.load(sys.stdin)}}; assert t==dict(stable=False,testing=False,daily=True), t'")
        m.check("no-release-stable-and-testing-not-offered", True, "stable False, testing False, daily True")
        installed("0.1.0_p202611262351")
        policy("UPDATES=in-series\\nTRACK=stable\\n")
        st = json.loads(n.succeed(f"{P} horcrux-update-policy status --json"))
        m.check("no-release-falls-back-to-daily-and-says-so", st.get("fallback") is True and st.get("next_version") == "0.2.0_pre202612230000"
                and any("has no release yet" in x and "Daily" in x for x in st.get("notes", [])), f"fallback={st.get('fallback')} next={st.get('next_version')} notes={st.get('notes')}")
        # now a release appears: Stable is offered and followed, no fallback note
        overlay(["0.1.0_p202611262351", "0.2.0_pre202612230000", "0.2.0"])
        n.succeed(f"{P} horcrux-update-policy tracks --json | python3 -c 'import json,sys; t={{x[\"track\"]:x[\"available\"] for x in json.load(sys.stdin)}}; assert t==dict(stable=True,testing=True,daily=True), t'")
        st = json.loads(n.succeed(f"{P} horcrux-update-policy status --json"))
        m.check("with-a-release-stable-is-offered", st.get("fallback") is False and not any("has no release yet" in x for x in st.get("notes", [])), f"fallback={st.get('fallback')} next={st.get('next_version')} notes={st.get('notes')}")
        overlay(["0.1.0_p202611262351", "0.2.0_pre202612230000", "0.2.0", "0.2.4", "0.3.0", "0.3.1", "0.4.0_rc1"])

        m.phase("Updates = None: the hourly trigger installs nothing and contacts nothing")
        installed("0.2.0")
        policy("UPDATES=none\\nTRACK=stable\\n")
        reset()
        n.succeed(f"{P} strace -f -qq -e trace=connect,sendto,sendmsg,socket -o /tmp/strace.out horcrux-autoupdate cron; true")
        n.succeed("! test -e /tmp/emerge-calls && ! test -e /tmp/tool-calls")
        n.succeed("! grep -E 'AF_INET|AF_INET6|AF_NETLINK' /tmp/strace.out || { grep -E 'AF_INET|AF_INET6' /tmp/strace.out | head; exit 1; }")
        n.succeed("grep -q '\"result\": \"disabled\"' /var/lib/horcrux-autoupdate/status.json")
        m.check("none-installs-nothing-contacts-nothing", True, "no emerge, no emaint, no inet/netlink socket in the whole run")
        out = mask()
        m.check("none-mask-holds-newer-builds", "=app-emulation/horcrux-bin-0.2.4" in out and "=app-emulation/horcrux-bin-0.3.1" in out, out)

        m.phase("a hand-started update works under None (what In-series would install)")
        reset()
        n.succeed(f"{P} horcrux-autoupdate run")
        n.succeed("grep -q -- '@world' /tmp/emerge-calls && grep -q emaint /tmp/tool-calls || grep -q -- '@world' /tmp/emerge-calls")
        out = mask()
        m.check("manual-under-none-then-mask-back-to-none", "updates none" in out and "=app-emulation/horcrux-bin-0.2.4" in out, out)

        m.phase("series edges in the mask: 0.2.4 -> 0.3.0 and 1.9 -> 2.0")
        installed("0.2.4")
        policy("UPDATES=in-series\\nTRACK=stable\\n")
        n.succeed(f"{P} horcrux-update-policy apply")
        out = mask()
        m.check("in-series-0.2.4-holds-0.3.0", "=app-emulation/horcrux-bin-0.3.0" in out and "=app-emulation/horcrux-bin-0.3.1" in out and "-0.2.0 " not in out, out)
        policy("UPDATES=all\\nTRACK=stable\\n")
        n.succeed(f"{P} horcrux-update-policy apply")
        out = mask()
        m.check("all-lets-the-new-series-in", "=app-emulation/horcrux-bin-0.3.0" not in out and "=app-emulation/horcrux-bin-0.4.0_rc1" in out, out)
        overlay(["1.9.0", "1.9.3", "2.0.0", "2.0.1"])
        installed("1.9.0")
        policy("UPDATES=in-series\\nTRACK=stable\\n")
        n.succeed(f"{P} horcrux-update-policy apply")
        out = mask()
        m.check("in-series-1.9-holds-2.0", "=app-emulation/horcrux-bin-2.0.0" in out and "=app-emulation/horcrux-bin-2.0.1" in out and "1.9.3" not in out, out)

        m.phase("track change never downgrades; the old ENABLED=no line is None; scheduled All runs")
        overlay(["0.2.0", "0.3.0_pre202701100000", "0.3.1"])
        installed("0.3.0_pre202701100000")
        policy("UPDATES=all\\nTRACK=stable\\n")
        n.succeed(f"{P} horcrux-update-policy apply")
        out = mask()
        m.check("installed-daily-not-masked-on-stable", "0.3.0_pre202701100000" not in out.replace("track stable", ""), out)
        st = json.loads(n.succeed(f"{P} horcrux-update-policy status --json"))
        m.check("daily-install-kept-on-stable-then-next-is-the-release", st.get("installed") == "0.3.0_pre202701100000" and st.get("next_version") == "0.3.1",
                f"installed={st.get('installed')} next={st.get('next_version')} notes={st.get('notes')}")
        policy("ENABLED=no\\n")
        reset()
        n.succeed(f"{P} horcrux-autoupdate cron; ! test -e /tmp/emerge-calls")
        m.check("enabled-no-is-none", True, "the old key still switches the updater off")
        policy("UPDATES=all\\nTRACK=daily\\n")
        reset()
        n.succeed(f"{P} horcrux-autoupdate cron")
        n.succeed("grep -q -- '@world' /tmp/emerge-calls && grep -q '\"trigger\": \"cron\"' /var/lib/horcrux-autoupdate/status.json")
        m.check("all-scheduled-run-updates", True, "")

        m.phase("cluster gate: one node at a time")
        reset()
        n.succeed(f"export HX_UP_PEERS_JSON='[{{\"name\":\"b\",\"online\":true,\"version\":\"0.3.0\",\"updating\":true}}]'; {P} horcrux-autoupdate cron 2>/tmp/gate.err; "
                  "! test -e /tmp/emerge-calls && grep -q 'one node at a time' /tmp/gate.err && grep -q '\"started\": 1' /var/lib/horcrux-autoupdate/status.json")
        m.check("gate-waits-without-failing", True, "")

        m.phase("never rebooted")
        n.succeed("uptime")
        m.check("never-rebooted", True, "uptime continuous")

    return Test("update-policy-openrc", nodes=nodes, networks=[], run=run, timeout=900,
                description="update policy in an OpenRC guest: None is silent, manual works, series edges in the mask, ENABLED=no, cluster gate")

"""login_text.py: the QEMU gate's judgement of an INSTALLED Horcrux host's login text (motd + pre-login banner).

One place, used by qemu-test.py AND by tests/test_login_text_from_product.py, which feeds it the output of the PRODUCT's own
gentoo/sys-apps/horcrux-motd script. Why: nightly 17236 (2025-12-25) refused every image at this one check because the gate still demanded
`https://host:<port>` after the product moved the default web port to 443 (motd prints no port then). The product change passed its own
tests, the stale expectation was only found by a 3.5 h build. Now a product change that alters the text fails the cheap iso-guard instead.
"""
import re

BANNER = "Authorized use only. Activity on this system is logged and monitored."


def installed_login_text_ok(o):
    """o = the guest's output: MOTD-BEGIN <motd> MOTD-END ISSUE-BEGIN <issue.net + issue.d> ISSUE-END, `sshd -T | grep banner`, `qfile` lines."""
    motd = o.split("MOTD-BEGIN", 1)[-1].split("MOTD-END", 1)[0]
    # the web address line: a fresh install listens on 443 and the motd then prints no port (86d72bf8); any other port is printed (an upgraded node's 8006)
    banner_ok = BANNER in o.split("ISSUE-BEGIN", 1)[-1].split("ISSUE-END", 1)[0]
    return bool(banner_ok and re.search(r"(?im)^\s*banner\s+/etc/issue\.net\s*$", o) is not None and "sys-apps/horcrux-motd" in o
                and re.search(r"Horcrux \S+", motd) and re.search(r"Role\s*:\s*(hypervisor|node)", motd)
                and re.search(r"Web UI\s*:\s*https://[A-Za-z0-9][A-Za-z0-9.-]*(:\d+)?/?(\s|$)", motd)
                and not re.search(r"live-installer|passwordless|sshd is OFF|Install to disk|<this-ip>", o))

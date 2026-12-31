#!/usr/bin/env python3
"""The horcrux-svcvm package is opt-in: nothing is enabled, nothing is started, nothing is written outside what src_install lists, and the units are inert without
svcvm.toml. Run: python3 -I tools/svcvm/test_package.py"""
import os, re, sys

R = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..")
P = os.path.join(R, "gentoo", "sys-apps", "horcrux-svcvm")
eb = open(os.path.join(P, "horcrux-svcvm-1-r1.ebuild")).read()
unit = open(os.path.join(P, "files", "horcrux-svcvm.service")).read()
initd = open(os.path.join(P, "files", "horcrux-svcvm.initd")).read()
bad = []
def need(c, msg):
    if not c: bad.append(msg)

code = "\n".join(l for l in eb.splitlines() if not l.lstrip().startswith("#"))
funcs = dict(re.findall(r"^(\w+)\(\) \{\n(.*?)^\}", code, re.M | re.S))
need(set(funcs) == {"src_install", "pkg_postinst"}, f"unexpected ebuild phases {set(funcs)}")
need(re.findall(r"^\s*(\w+)", funcs["src_install"], re.M) == ["newinitd", "systemd_dounit"], "src_install installs more than the two units")
for banned in ("rc-update", "systemctl", "enable", "useradd", "enewuser", "keepdir", "doins", "newconfd", "newins", "dosbin", "dobin", "insinto"):
    need(not re.search(rf"\b{banned}\b", funcs["src_install"]), f"src_install uses {banned}")
need(not re.search(r"\b(rc-update|systemctl|rc-service)\b(?!.*elog)", "\n".join(l for l in funcs["pkg_postinst"].splitlines() if "elog" not in l)), "pkg_postinst acts instead of telling")
need("pkg_preinst" not in funcs and "pkg_config" not in funcs, "a hook that could act on the host")
need("ConditionPathExists=/etc/horcrux/occlumency/svcvm.toml" in unit, "unit is not inert without svcvm.toml")
need("KillMode=process" in unit, "an upgrade of the unit would stop the VMs")
need(re.search(r"^RestrictAddressFamilies=AF_UNIX AF_VSOCK$", unit, re.M) is not None, "address families")
caps = re.search(r"^CapabilityBoundingSet=(.*)$", unit, re.M).group(1).split()
need(not set(caps) & {"CAP_NET_ADMIN", "CAP_SYS_ADMIN", "CAP_SYS_MODULE", "CAP_SYS_PTRACE", "CAP_SYS_RAWIO", "CAP_NET_RAW"}, f"too many capabilities {caps}")
need("ExecStart=/usr/bin/horcrux svcvm run" in unit and 'command_args="svcvm run"' in initd, "units do not run `horcrux svcvm run`")
need("[ -f /etc/horcrux/occlumency/svcvm.toml ]" in initd, "OpenRC script does not look for svcvm.toml")
need(re.search(r"^KEYWORDS=\"amd64\"", eb, re.M) is not None, "keywords")
need("sys-apps/horcrux-occlumency" in eb, "RDEPEND on the role package")
need("sys-apps/horcrux-usbvm-image" in eb and "sys-apps/horcrux-audiovm-image" in eb, "RDEPEND on the two signed VM image packages")
if bad:
    print("FAIL:\n  " + "\n  ".join(bad)); sys.exit(1)
print("ok: horcrux-svcvm installs two inert units, enables nothing, writes nothing else")

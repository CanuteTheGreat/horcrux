#!/usr/bin/env python3
"""NIC identity in cloud-init seeds: match by MAC only, never by kernel name.

2026-12-06: two guests booted with their NIC renamed (eth0 -> enp0s3) while the seed's
systemd-networkd file said `Name=eth0` + MAC; networkd left the NIC unmanaged and DNS
was down for every client. This renders the seed Horcrux generates (golden file, asserted byte-for-byte by
the Rust test `network_config_matches_the_nic_by_mac_never_by_kernel_name`) with cloud-init's own
networkd renderer and fails if the [Match] section carries a name. A control run proves the check
bites: a v1 `name: eth0` + mac config (what Proxmox seeds look like) renders `Name=eth0`.
Needs the `cloud-init` CLI (CI: ubuntu container, apt install cloud-init).
"""
import json, os, subprocess, sys, tempfile, shutil

root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
golden = os.path.join(root, "ci/fixtures/cloudinit-network-config.golden")
V1 = """network:
  version: 1
  config:
    - type: physical
      name: eth0
      mac_address: "52:54:00:12:34:56"
      subnets: [{type: dhcp}]
"""

def render(src, kind):
    d = tempfile.mkdtemp()
    out = os.path.join(d, "out")
    r = subprocess.run(["cloud-init", "devel", "net-convert", "-p", src,
                        "-k", kind, "-d", out, "-D", "debian", "-O", "networkd"],
                       capture_output=True, text=True)
    if r.returncode:
        sys.exit("net-convert failed:\n" + r.stdout + r.stderr)
    files = []
    for dp, _, fs in os.walk(out):
        files += [os.path.join(dp, f) for f in fs if f.endswith(".network")]
    texts = [open(f).read() for f in files]
    shutil.rmtree(d)
    return texts

def match_section(text):
    sec, keep = [], False
    for ln in text.splitlines():
        if ln.startswith("["):
            keep = ln.strip() == "[Match]"
        elif keep and ln.strip():
            sec.append(ln.strip())
    return sec

# control: the bug must be visible with the old shape
d = tempfile.mkdtemp(); p = os.path.join(d, "v1.yaml"); open(p, "w").write(V1)
ctl = [m for t in render(p, "yaml") for m in match_section(t)]
assert any(l.startswith("Name=") for l in ctl), f"control no longer shows Name=: {ctl}"

bootcmd = os.path.join(root, "ci/fixtures/cloudinit-nic-bootcmd.golden")
line = [l for l in open(bootcmd) if l.lstrip().startswith("- [")][0].strip()[2:]
argv = json.loads(line)  # the generated seed's per-boot fixup, a JSON-compatible YAML flow list

texts = render(golden, "yaml")
sec = [m for t in texts for m in match_section(t)]
print("cloud-init renders [Match]:", sec)
assert any(l.startswith("MACAddress=52:54:00:12:34:56") for l in sec), sec

# run the fixup exactly as booted guests do, against a copy of the rendered file
nd = tempfile.mkdtemp()
open(os.path.join(nd, "10-cloud-init-nic0.network"), "w").write(texts[0])
script = argv[2].replace("/etc/systemd/network", nd)
subprocess.run([argv[0], argv[1], script], check=True)
fixed = match_section(open(os.path.join(nd, "10-cloud-init-nic0.network")).read())
print("after per-boot fixup [Match]:", fixed)
assert fixed == ["MACAddress=52:54:00:12:34:56"], fixed
print("OK: a renamed NIC (any kernel name) stays matched by MAC alone")

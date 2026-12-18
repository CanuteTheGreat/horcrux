"""Boot-time (and console "repair") network safety net, the same code both ways.

Runs before dhcpcd and the product services (init script / unit `live-netfix`), and again from console option 16 -> r:
  1. dhcpcd.conf gets its global part right (noipv4ll + denyinterfaces for the LAN/OPT ports, never below an interface block);
  2. the port roles are re-resolved by MAC address when the NIC names changed (new kernel, other slot, replaced USB NIC): the product
     config and dhcpcd.conf follow the MAC; a role whose NIC is gone is reported, never guessed;
  3. /etc/live-installer/ports.json (role -> name + MAC, written by the installer and by console option 1) is kept current;
  4. what it could not fix goes to /run/live-installer/netstate.json and the console header says it in plain words.
It never swaps WAN and LAN by itself (a wrong guess would put the firewall's LAN services on the upstream side).
"""
import json
import os
import re
import sys

from . import netdiag as ND

PORTS_JSON = "/etc/live-installer/ports.json"
DHCPCD = "/etc/dhcpcd.conf"
TOML = "/etc/patronus/patronus.toml"
LOG = "/var/log/live-netfix.log"


def read_json(path):
    try:
        with open(path) as f:
            return json.load(f)
    except (OSError, ValueError):
        return {}


def write_atomic(path, text, mode=None):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = path + ".new"
    with open(tmp, "w") as f:
        f.write(text)
    if mode is not None:
        os.chmod(tmp, mode)
    os.replace(tmp, path)


def roles_from_toml(text):
    """{ROLE: name} from patronus.toml text (WAN, LAN, OPT1..)"""
    from .consolemenu import read_roles, read_opts
    wan, lan = read_roles(text)
    out = {}
    if wan:
        out["WAN"] = wan
    if lan:
        out["LAN"] = lan
    for i, o in enumerate(read_opts(text), 1):
        out[f"OPT{i}"] = o
    return out


def rename_in_dhcpcd(text, old, new):
    """`interface old` -> `interface new` (and the console-menu markers that carry the name)"""
    t = re.sub(r"(?m)^(\s*interface\s+)%s(\s*)$" % re.escape(old), r"\g<1>%s\2" % new, text)
    t = re.sub(r"(?m)^(# (?:BEGIN|END) console-menu )%s$" % re.escape(old), r"\g<1>%s" % new, t)
    return re.sub(r"(?m)^(\s*denyinterfaces\b.*)$", lambda m: " ".join(new if w == old else w for w in m.group(1).split(" ")), t)


def record_ports(roles, path=PORTS_JSON):
    """remember role -> {name, mac} so a renamed NIC can be found again"""
    macs = ND.macs_of(roles.values())
    write_atomic(path, json.dumps({r: {"name": n, "mac": macs.get(n, "")} for r, n in roles.items() if n}, indent=1) + "\n", 0o644)


def run(profile, root="/", present=None, log=print):
    """-> {"changed": [...], "problems": [...]}; every action is a plain sentence"""
    wan_lan = profile.get("network_mode") == "wan-lan"
    changed, problems = [], []
    p = lambda x: os.path.join(root, x.lstrip("/"))
    dh = ND.read(p(DHCPCD))
    present = present if present is not None else ND.macs_of(sorted(n for n in os.listdir(p("/sys/class/net")) if n != "lo")) if os.path.isdir(p("/sys/class/net")) else {}
    roles = {}
    toml_text = ND.read(p(TOML)) if wan_lan else ""
    if wan_lan:
        roles = roles_from_toml(toml_text)
        rec = read_json(p(PORTS_JSON))
        if rec:
            new, lost = ND.remap_roles(rec, present)
            moved = {r: n for r, n in new.items() if roles.get(r) and roles[r] != n}
            for r, n in moved.items():
                old = roles[r]
                changed.append(f"{r} port {old} is now called {n} (same MAC): roles and dhcpcd.conf follow it")
                dh = rename_in_dhcpcd(dh, old, n)
                roles[r] = n
            if moved:
                from .consolemenu import apply_roles, read_opts
                opts = [roles[k] for k in sorted((k for k in roles if k.startswith("OPT")), key=lambda k: int(k[3:]))]
                write_atomic(p(TOML), apply_roles(toml_text, roles.get("WAN", ""), roles.get("LAN", ""), opts), 0o640)
                try:
                    import shutil
                    shutil.chown(p(TOML), group="patronus")
                except (LookupError, OSError, ImportError):
                    pass
            for r in lost:
                problems.append(f"The {r} network card ({rec[r].get('mac')}) is not in this machine any more. Console option 1 assigns a new one.")
        for r, n in roles.items():
            if n not in present:
                problems.append(f"The {r} port is set to {n}, but no such network port exists. Console option 1 assigns the ports again.")
    deny = [n for r, n in roles.items() if r != "WAN" and n]
    new_dh = ND.dhcpcd_normalise(dh, deny=deny) if (dh or deny) else dh
    try:
        raw = open(p(DHCPCD)).read()
    except OSError:
        raw = ""
    if new_dh != raw and new_dh:
        write_atomic(p(DHCPCD), new_dh, 0o644)
        changed.append("dhcpcd.conf: noipv4ll and denyinterfaces put in the global part" if deny else "dhcpcd.conf: layout normalised")
    if wan_lan and roles:
        try:
            record_ports(roles, p(PORTS_JSON))
        except OSError as e:
            problems.append(f"could not record the port MAC addresses: {e}")
    for c in changed:
        log("netfix: " + c)
    for x in problems:
        log("netfix: PROBLEM: " + x)
    ND.save_state([], problems, p(ND.STATE_FILE)) if problems or changed else None
    return {"changed": changed, "problems": problems, "roles": roles}


def main(argv=None):
    profile = load_profile()
    r = run(profile)
    try:
        with open(LOG, "a") as f:
            for c in r["changed"] + ["PROBLEM: " + x for x in r["problems"]]:
                f.write(c + "\n")
    except OSError:
        pass
    return 0                             # never fail the boot: this is the second line of defence, not a gate


def load_profile():
    import tomllib
    try:
        with open("/etc/live-installer/profile.toml", "rb") as f:
            return tomllib.load(f)
    except (OSError, ValueError):
        return {"network_mode": "wan-lan" if os.path.exists(TOML) else "management"}


if __name__ == "__main__":
    sys.exit(main())

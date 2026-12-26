#!/usr/bin/env python3
"""relkit: version helpers shared by the Horcrux release job and the package scripts (product-neutral: Patronus can copy it).

  relkit.py vercmp A B               print -1/0/1, Portage ordering (the same result as portage.versions.vercmp)
  relkit.py order V1 V2 ...          print the versions lowest to highest, Portage ordering
  relkit.py cargo-version            workspace version of ./Cargo.toml
  relkit.py base [VERSION]           X.Y.Z of a version such as 0.2.1-dev, 0.2.1_pre202612231310 or 0.2.1 (default: Cargo.toml)
  relkit.py set-version VERSION      write VERSION into the workspace package of Cargo.toml and into the Cargo.lock entries of the workspace crates
  relkit.py daily-pv STAMP [BASE]    Portage version of a daily build: BASE_pre<STAMP> (BASE defaults to the Cargo.toml base)
  relkit.py next-dev VERSION         the Cargo version main carries right after release VERSION: X.Y.(Z+1)-dev
  relkit.py check-order              prove the channel scheme (see docs/VERSIONING.md): every transition is an upgrade; exit 1 on a violation

Scheme (docs/VERSIONING.md): release X.Y.Z -> Portage X.Y.Z, Cargo X.Y.Z. Between releases main carries Cargo X.Y.Z-dev (the NEXT
patch number) and its daily builds are Portage X.Y.Z_pre<UTC stamp>: above the last release, below the release they lead up to.
"""
import re
import sys

SUFFIX_RANK = {"alpha": -4, "beta": -3, "pre": -2, "rc": -1, "p": 0}
_VER = re.compile(r"^(\d+(?:\.\d+)*)([a-z]?)((?:_(?:alpha|beta|pre|rc|p)\d*)*)(?:-r(\d+))?$")


def parse(v):
    m = _VER.match(v)
    if not m:
        raise ValueError("not a Portage version: %r" % v)
    nums, letter, sfx, rev = m.groups()
    sfxs = []
    for s in re.findall(r"_(alpha|beta|pre|rc|p)(\d*)", sfx or ""):
        sfxs.append((SUFFIX_RANK[s[0]], int(s[1]) if s[1] else 0))
    return nums.split("."), letter, sfxs, int(rev or 0)


def vercmp(a, b):
    """Portage's version order (portage.versions.vercmp), without the live-ebuild 9999 special case (9999 is an ordinary number)."""
    if a == b:
        return 0
    n1, l1, s1, r1 = parse(a)
    n2, l2, s2, r2 = parse(b)
    if int(n1[0]) != int(n2[0]):
        return 1 if int(n1[0]) > int(n2[0]) else -1
    for x, y in zip(n1[1:], n2[1:]):
        if x.startswith("0") or y.startswith("0"):  # a component with a leading zero compares as a decimal fraction
            x2, y2 = x.rstrip("0"), y.rstrip("0")
            if x2 != y2:
                return 1 if x2 > y2 else -1
        elif int(x) != int(y):
            return 1 if int(x) > int(y) else -1
    if len(n1) != len(n2):
        return 1 if len(n1) > len(n2) else -1
    if l1 != l2:
        return 1 if l1 > l2 else -1
    for x, y in zip(s1, s2):
        if x != y:
            return 1 if x > y else -1
    if len(s1) != len(s2):
        longer = s1 if len(s1) > len(s2) else s2
        sign = 1 if len(s1) > len(s2) else -1
        nxt = longer[min(len(s1), len(s2))]
        # an extra _p suffix makes a version higher, any other extra suffix (_alpha _beta _pre _rc) lower
        return sign if nxt[0] == SUFFIX_RANK["p"] else -sign
    if r1 != r2:
        return 1 if r1 > r2 else -1
    return 0


def sort_versions(vs):
    import functools
    return sorted(vs, key=functools.cmp_to_key(vercmp))


WS_RE = re.compile(r"(\[workspace\.package\][^\[]*?\nversion\s*=\s*\")([^\"]+)(\")")


def cargo_version(path="Cargo.toml"):
    m = WS_RE.search(open(path).read())
    if not m:
        sys.exit("no [workspace.package] version in " + path)
    return m.group(2)


def base_of(v):
    """X.Y.Z of a Cargo version (0.2.1-dev, 0.2.0) or a Portage one (0.2.1_pre2026..., 0.2.1_p..., 0.2.1-r1)."""
    m = re.match(r"^(\d+\.\d+\.\d+)", v)
    if not m:
        raise ValueError("no X.Y.Z in %r" % v)
    return m.group(1)


def next_dev(release):
    major, minor, patch = (int(x) for x in base_of(release).split("."))
    return "%d.%d.%d-dev" % (major, minor, patch + 1)


def daily_pv(stamp, base):
    if not re.fullmatch(r"\d{12}", stamp):
        raise ValueError("stamp must be YYYYMMDDHHMM (UTC): %r" % stamp)
    return "%s_pre%s" % (base, stamp)


def set_version(version, cargo="Cargo.toml", lock="Cargo.lock"):
    """Workspace version in Cargo.toml; the Cargo.lock entries of the workspace crates (those inheriting it) follow."""
    import subprocess
    s = open(cargo).read()
    m = WS_RE.search(s)
    if not m:
        sys.exit("no [workspace.package] version in " + cargo)
    open(cargo, "w").write(s[: m.start(2)] + version + s[m.end(2):])
    print("%s: %s -> %s" % (cargo, m.group(2), version))
    ws = set()
    for f in subprocess.check_output(["git", "ls-files", "*Cargo.toml"], text=True).split():
        mm = re.search(r'\[package\]\s*\nname\s*=\s*"([^"]+)"(?:[^\[]*?)\nversion\.workspace\s*=\s*true', open(f).read())
        if mm:
            ws.add(mm.group(1))
    blocks = open(lock).read().split("\n[[package]]\n")
    n = 0
    for i, b in enumerate(blocks):
        mm = re.match(r'name = "([^"]+)"\nversion = "[^"]+"', b)
        if mm and mm.group(1) in ws and "\nsource = " not in b:
            blocks[i] = re.sub(r'^(name = "[^"]+"\nversion = ")[^"]+"', r"\g<1>" + version + '"', b, count=1)
            n += 1
    open(lock, "w").write("\n[[package]]\n".join(blocks))
    print("%s: %d workspace crate(s) -> %s" % (lock, n, version))


def check_order(out=print):
    """The order table of the scheme. Every row must be strictly lower than the next one (an upgrade for Portage)."""
    rows = [
        ("0.1.0", "fallback ebuild (image built from a local tarball); lowest of all"),
        ("0.1.0_p202612232020", "OLD scheme daily (already installed everywhere)"),
        ("0.2.0_pre202612240100", "daily before the first release (Cargo 0.2.0-dev)"),
        ("0.2.0_pre202701020100", "a later daily of the same base"),
        ("0.2.0", "release 0.2.0 (first release; above every 0.1.0_p*)"),
        ("0.2.1_pre202701090100", "daily after 0.2.0 (Cargo 0.2.1-dev)"),
        ("0.2.1_pre202701150100", "a later daily"),
        ("0.2.1", "patch release"),
        ("0.2.2_pre202701220100", "daily after 0.2.1"),
        ("0.3.0", "minor release cut from the 0.2.2 dev line (dailies of 0.2.2_pre are below it)"),
        ("0.3.1_pre202702050100", "daily after 0.3.0"),
        ("0.3.1", "patch release"),
        ("1.0.0", "major"),
        ("9999", "live ebuild (unkeyworded; only an explicit =atom selects it)"),
    ]
    ok = True
    out("%-26s %s" % ("version (Portage order)", "meaning"))
    for i, (v, why) in enumerate(rows):
        out("%-26s %s" % (v, why))
        if i and vercmp(rows[i - 1][0], v) != -1:
            out("  VIOLATION: %s is not below %s" % (rows[i - 1][0], v))
            ok = False
    # the dev line a daily belongs to is the one after the last release, and releases may skip numbers (patch -> minor)
    for rel in ("0.2.0", "0.2.1", "0.3.0"):
        dev = next_dev(rel)
        pv = daily_pv("202701090100", base_of(dev))
        if not (vercmp(rel, pv) == -1):
            out("  VIOLATION: daily %s not above release %s" % (pv, rel))
            ok = False
        for nxt in ("%s" % base_of(dev), "%d.%d.0" % (int(base_of(dev).split(".")[0]), int(base_of(dev).split(".")[1]) + 1)):
            if vercmp(pv, nxt) != -1:
                out("  VIOLATION: daily %s not below the next release %s" % (pv, nxt))
                ok = False
    # the legacy 0.1.0_p* stamps are all below the first release, whatever stamp they carry
    for p in ("0.1.0_p200001010000", "0.1.0_p999912312359"):
        if vercmp(p, "0.2.0_pre202612240100") != -1 or vercmp(p, "0.2.0") != -1:
            out("  VIOLATION: legacy %s not below 0.2.0" % p)
            ok = False
    # the same Cargo number never maps to two Portage numbers: X.Y.Z-dev (daily) is below X.Y.Z (semver) as _pre is below the release (Portage)
    return ok


def main(argv):
    if len(argv) < 2:
        print(__doc__)
        return 2
    c, a = argv[1], argv[2:]
    if c == "vercmp":
        print(vercmp(a[0], a[1]))
    elif c == "order":
        if a:
            print("\n".join(sort_versions(a)))
    elif c == "cargo-version":
        print(cargo_version())
    elif c == "base":
        print(base_of(a[0] if a else cargo_version()))
    elif c == "set-version":
        set_version(a[0])
    elif c == "daily-pv":
        print(daily_pv(a[0], a[1] if len(a) > 1 else base_of(cargo_version())))
    elif c == "next-dev":
        print(next_dev(a[0]))
    elif c == "check-order":
        return 0 if check_order() else 1
    else:
        print(__doc__)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))

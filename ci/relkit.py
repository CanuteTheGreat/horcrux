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
  relkit.py format FMT [VERSION] [STAMP]
                                     the version in the rules of a target (VERSION default: Cargo.toml). FMT:
                                     deb rpm apk pacman msi driver apple android-name android-code semver portage image-pv volid
                                     (ONE function per target; no script may cut the Cargo version itself, ci/test_relkit_formats.py)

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


XCCONFIG = "horcrux-ios/Config/Version.xcconfig"
WS_RE = re.compile(r"(\[workspace\.package\][^\[]*?\nversion\s*=\s*\")([^\"]+)(\")")


def cargo_version(path=None):
    """Workspace version of ./Cargo.toml, else of the repository this script is in (callers need not cd)."""
    import os
    path = path or ("Cargo.toml" if os.path.exists("Cargo.toml") else os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "Cargo.toml"))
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
    import os
    xc = os.path.join(os.path.dirname(os.path.abspath(cargo)), XCCONFIG)
    if os.path.exists(xc):  # the iOS app's MARKETING_VERSION is the Apple form of the workspace version (X.Y.Z)
        t = open(xc).read()
        open(xc, "w").write(re.sub(r"(?m)^(MARKETING_VERSION\s*=\s*).*$", lambda m: m.group(1) + fmt_apple(version), t))
        print("%s: MARKETING_VERSION %s" % (xc, fmt_apple(version)))


# --------------------------------------------------------------------------- one function per target format
# A Cargo version is X.Y.Z (release) or X.Y.Z-dev (daily line, the NEXT release). In EVERY format a dev build must be newer than the
# last release (X.Y.(Z-1) or any lower one) and older than the release it leads up to (X.Y.Z). The formats differ in what they allow:
#   deb/rpm   `~` sorts before the end:   0.2.0~dev < 0.2.0         (dpkg --compare-versions, rpm labelCompare)
#   apk       `_pre` suffix:              0.2.0_pre < 0.2.0         (apk version -t); "-" is the release separator of an apk name
#   pacman    pkgver has no "-" or ":":   0.2.0dev < 0.2.0 (a letter run glued to the number is older; 0.2.0.dev and 0.2.0~dev are NEWER: tested)
#   msi       three numeric fields (<256.<256.<65536), only these are compared; 4th ignored: patch = 100*Z (dev) or 100*Z+50 (release)
#   driver    INF DriverVer a.b.c.d (each < 65536): X.Y.Z.0 (dev), X.Y.Z.1 (release)
#   apple     CFBundleShortVersionString / MARKETING_VERSION: only X.Y.Z; dev and release of one X.Y.Z differ by the build number (stamp)
#   android   versionName any text; versionCode an integer that grows: X*1e6 + Y*1e4 + Z*100 (+50 for the release)
#   Portage   X.Y.Z (release) / X.Y.Z_pre<stamp> (dev); images: X.Y.Z_p<stamp> (release) / X.Y.Z_pre<stamp> (dev)
_CARGO = re.compile(r"^(\d+)\.(\d+)\.(\d+)(-dev)?$")


def split_cargo(v):
    """(major, minor, patch, is_dev) of a Cargo workspace version; anything else is refused (never guessed)."""
    m = _CARGO.match(v)
    if not m:
        raise ValueError("not a Horcrux workspace version (X.Y.Z or X.Y.Z-dev): %r" % v)
    return int(m.group(1)), int(m.group(2)), int(m.group(3)), bool(m.group(4))


def fmt_deb(v):
    a, b, c, dev = split_cargo(v)
    return "%d.%d.%d%s" % (a, b, c, "~dev" if dev else "")


fmt_rpm = fmt_deb


def fmt_apk(v):
    a, b, c, dev = split_cargo(v)
    return "%d.%d.%d%s" % (a, b, c, "_pre" if dev else "")


def fmt_pacman(v):
    a, b, c, dev = split_cargo(v)
    return "%d.%d.%d%s" % (a, b, c, "dev" if dev else "")


def fmt_msi(v):
    a, b, c, dev = split_cargo(v)
    patch = 100 * c + (0 if dev else 50)
    if a > 255 or b > 255 or patch > 65535:
        raise ValueError("%s does not fit an MSI ProductVersion (<256.<256.<65536)" % v)
    return "%d.%d.%d" % (a, b, patch)


def fmt_driver(v):
    a, b, c, dev = split_cargo(v)
    if max(a, b, c) > 65535:
        raise ValueError("%s does not fit a DriverVer" % v)
    return "%d.%d.%d.%d" % (a, b, c, 0 if dev else 1)


def fmt_apple(v):
    a, b, c, _ = split_cargo(v)
    return "%d.%d.%d" % (a, b, c)


def fmt_android_name(v):
    split_cargo(v)
    return v


def fmt_android_code(v):
    a, b, c, dev = split_cargo(v)
    if b > 99 or c > 99:
        raise ValueError("%s does not fit an Android versionCode scheme" % v)
    return str(a * 1000000 + b * 10000 + c * 100 + (0 if dev else 50))


def fmt_semver(v):
    split_cargo(v)
    return v


def to_portage(v):
    """A Cargo version as a Portage version: X.Y.Z-dev is the unstamped dev line X.Y.Z_pre (below every X.Y.Z_pre<stamp>, below X.Y.Z)."""
    a, b, c, dev = split_cargo(v)
    return "%d.%d.%d%s" % (a, b, c, "_pre" if dev else "")


def fmt_image_pv(v, stamp):
    """Portage version of a published image/asset cut: X.Y.Z_pre<stamp> for a dev line, X.Y.Z_p<stamp> for a release."""
    a, b, c, dev = split_cargo(v)
    if not re.fullmatch(r"\d{12}", stamp or ""):
        raise ValueError("stamp must be YYYYMMDDHHMM (UTC): %r" % stamp)
    return "%d.%d.%d_%s%s" % (a, b, c, "pre" if dev else "p", stamp)


def fmt_volid(v):
    """ISO 9660 volume id: A-Z 0-9 _ , at most 32 characters (any version text is accepted: a user may name a build)."""
    return ("HORCRUX_" + re.sub(r"[^A-Z0-9]", "_", v.upper()))[:32]


FORMATS = {"deb": fmt_deb, "rpm": fmt_rpm, "apk": fmt_apk, "pacman": fmt_pacman, "msi": fmt_msi, "driver": fmt_driver,
           "apple": fmt_apple, "android-name": fmt_android_name, "android-code": fmt_android_code, "semver": fmt_semver, "portage": to_portage,
           "volid": fmt_volid}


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
    elif c == "format":
        fmt = a[0]
        v = a[1] if len(a) > 1 and a[1] else cargo_version()
        try:
            print(fmt_image_pv(v, a[2] if len(a) > 2 else "") if fmt == "image-pv" else FORMATS[fmt](v))
        except (KeyError, ValueError) as e:
            print("relkit: %s" % (("unknown format %s" % e) if isinstance(e, KeyError) else e), file=sys.stderr)
            return 64
    elif c == "check-order":
        return 0 if check_order() else 1
    else:
        print(__doc__)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))

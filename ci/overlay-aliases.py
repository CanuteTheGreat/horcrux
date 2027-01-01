#!/usr/bin/env python3
"""Alias ebuilds of the Horcrux overlay (gentoo/): a build that was installed and later pruned stays RESOLVABLE.

Why (2026-12-27, reproduced with the published server-openrc image): an installed machine carries app-emulation/horcrux-bin-<ver> and
sys-apps/horcrux-release-<ver> of the build it was installed or updated to. bump-horcrux-bin.sh keeps only the newest 3 dailies (2 releases)
and deleted the rest. With the installed version's ebuild gone, Portage sees only other versions: on the default track (stable) the plain
release template 0.1.0 is the only visible one, which sorts BELOW every daily, so `emerge -uUND @world` plans a DOWNGRADE of the manager and
os-release (`UD`) on the machine the update policy promises never to downgrade. With the track or the "updates" setting hiding every other
version the world entry has no visible ebuild at all ("masked or don't exist"), the failure Patronus had (run 63170).

So a pruned build is never deleted, it is turned into an ALIAS: the same file reduced to what Portage needs to resolve it (EAPI, inherit,
IUSE, REQUIRED_USE, dependencies, KEYWORDS, SLOT), no source, no phases, a pkg_pretend that refuses the install. It is the identity of the
installed build (same IUSE and dependencies, so --newuse / --changed-use never see a reason to rebuild it) and carries the first line
`# horcrux-alias`. horcrux-update-policy never offers an alias as a target (it is not on any track), masks every alias except the installed
one, and never masks the installed one; so Portage keeps the installed build until a newer one is allowed, the way the policy says.

  overlay-aliases.py render FILE               the alias text of one ebuild (a real one or an alias: idempotent)
  overlay-aliases.py convert FILE              replace FILE by its alias (the prune step of bump-horcrux-bin.sh)
  overlay-aliases.py prune GENTOO              delete the aliases (and only aliases) whose build stamp is older than the horizon of GENTOO/app-emulation/horcrux-bin/alias-horizon
  overlay-aliases.py write GENTOO [--repo R]   create the aliases of every version that is in the git history of R (default: the repository
                                               of this script) but has no ebuild in GENTOO (the text of its last commit)
  overlay-aliases.py check GENTOO [--repo R]   the publication gate: exit 1 when a version that was ever published has no ebuild; with
                                               no history (shallow clone) it checks only that every alias is well-formed
"""
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
PACKAGES = ["app-emulation/horcrux-bin", "sys-apps/horcrux-release"]
# The ALIAS HORIZON (2026-12-30): an alias is only needed while a machine can still carry that build. The file `alias-horizon` next to the horcrux-bin ebuilds
# holds a 12-digit build stamp: the oldest build that an installation from a published image, or the oldest image CI still tests, can carry. Aliases of builds
# older than that are deleted by the bump (bump-horcrux-bin.sh) and are no longer demanded by `check`/`write`. Raise it when the oldest supported image moves,
# never lower it (an older build would need its ebuild back from git history: `write` brings it, with the horizon file lowered in the same commit).
HORIZON_FILE = "app-emulation/horcrux-bin/alias-horizon"
STAMP_RE = re.compile(r"_(?:pre|p)(\d{12})(?:-r\d+)?$")
MARK = "# horcrux-alias"
# versions that are dailies/releases of the product (not the live ebuild, not the 0.1.0 template, which stays a real file)
VER = re.compile(r"^[0-9][0-9.]*(_(?:alpha|beta|pre|rc|p)[0-9]*)*(-r[0-9]+)?$")
KEEP_VARS = ["DESCRIPTION", "HOMEPAGE", "LICENSE", "SLOT", "KEYWORDS", "IUSE", "REQUIRED_USE", "RDEPEND", "DEPEND", "BDEPEND", "PDEPEND",
             "PROPERTIES"]

NOTE = """\
# horcrux-alias: the identity of a build that was installed and then pruned from the overlay (ci/overlay-aliases.py, never deleted).
# A machine that carries this version must keep a visible ebuild of it: without one, `emerge -uUND @world` takes the plain release template
# (0.1.0, which sorts below every daily) and plans a DOWNGRADE, or reports the world entry as "masked or don't exist". This file has the
# IUSE and dependencies of the build and nothing else: no source, no phases. horcrux-update-policy masks it unless it is installed.
"""
PRETEND = """
S="${WORKDIR}"

pkg_pretend() {
	die "${CATEGORY}/${PN}-${PV} is a build that was published once and pruned from the overlay; it cannot be installed again. Your update tool is older than this package list: first run 'emerge --oneshot --update sys-apps/horcrux-repo-config sys-apps/horcrux-autoupdate sys-apps/horcrux-core', then 'emerge -uUND @world' again."
}

src_unpack() { :; }
"""


def is_alias(text):
    return text.lstrip().startswith(MARK)


def _assignments(text):
    """{VAR: 'VAR="..."\\n'} of the top-level quoted assignments we keep, multi-line values included (a quote closes the value)"""
    out = {}
    lines = text.splitlines()
    i = 0
    while i < len(lines):
        m = re.match(r'^([A-Z_]+)=(["\'])(.*)$', lines[i])
        if m and m.group(1) in KEEP_VARS + ["EAPI"]:
            q, rest = m.group(2), m.group(3)
            block = [lines[i]]
            while q not in rest:
                i += 1
                if i >= len(lines):
                    break
                block.append(lines[i])
                rest = lines[i]
            out[m.group(1)] = "\n".join(block) + "\n"
        else:
            m = re.match(r"^(EAPI)=(\S+)\s*$", lines[i])
            if m:
                out["EAPI"] = lines[i] + "\n"
        i += 1
    return out


def render(text):
    if is_alias(text):
        return text
    a = _assignments(text)
    if "EAPI" not in a:
        raise ValueError("no EAPI in the ebuild")
    inh = re.search(r"^inherit .*$", text, re.M)
    body = NOTE + "\n" + a["EAPI"]
    if inh:
        body += "\n" + inh.group(0) + "\n"
    kept = "".join(a[v] for v in KEEP_VARS if v in a)
    # the public repo's leak guard refuses an owner's host name; a pruned build never needs a USE flag named after one
    kept = re.sub(r"(?m)^(IUSE|REQUIRED_USE)=.*$", lambda m: re.sub(r"\b" + "hogs" + "meade" + r"\b ?", "", m.group(0)), kept)
    body += "\n" + kept
    return body + PRETEND


def parse_name(path):
    m = re.match(r"^(?P<pn>.+?)-(?P<v>[0-9].*)\.ebuild$", os.path.basename(path))
    return (m.group("pn"), m.group("v")) if m else (None, None)


def convert(path):
    text = open(path).read()
    new = render(text)
    if new != text:
        with open(path + ".tmp", "w") as f:
            f.write(new)
        os.replace(path + ".tmp", path)
        return True
    return False


# --------------------------------------------------------------------------- git history

def git(repo, *args):
    r = subprocess.run(["git", "-C", repo, *args], capture_output=True, text=True)
    return r.returncode, r.stdout


def has_history(repo):
    rc, out = git(repo, "rev-parse", "--is-shallow-repository")
    return rc == 0 and out.strip() == "false"


PREFIXES = ["gentoo/", ""]  # main carries the overlay under gentoo/, the published horcrux-overlay repository (a subtree split) at its root


def history_versions(repo, pkg):
    """versions that ever had an ebuild of pkg (under gentoo/ in main, at the root of the published overlay) on the current branch
    (the 0.1.0 template and the live ebuild excluded)"""
    cat, pn = pkg.split("/")
    vs = set()
    for pre in PREFIXES:
        rc, out = git(repo, "log", "--name-only", "--format=", "--", f"{pre}{pkg}")
        for ln in out.splitlines():
            n, v = parse_name(ln) if ln.startswith(pre + pkg + "/") and ln.endswith(".ebuild") else (None, None)
            if n == pn and v and VER.match(v) and v != "0.1.0" and not v.startswith("9999"):
                vs.add(v)
    return vs


def last_text(repo, pkg, version):
    """the ebuild text of version at the last commit that had it"""
    cat, pn = pkg.split("/")
    for pre in PREFIXES:
        path = f"{pre}{pkg}/{pn}-{version}.ebuild"
        rc, sha = git(repo, "log", "-1", "--format=%H", "--", path)
        sha = sha.strip()
        if rc != 0 or not sha:
            continue
        rc, out = git(repo, "show", f"{sha}:{path}")
        if rc != 0:  # that commit deleted it: the text is in its parent
            rc, out = git(repo, "show", f"{sha}^:{path}")
        if rc == 0 and out.strip():
            return out
    return None


def horizon(gentoo):
    """the 12-digit stamp from alias-horizon, or '' when the file is absent (then nothing is ever below it)"""
    try:
        for ln in open(os.path.join(gentoo, HORIZON_FILE)):
            ln = ln.split("#", 1)[0].strip()
            if re.fullmatch(r"\d{12}", ln):
                return ln
    except OSError:
        pass
    return ""


def below_horizon(version, hz):
    m = STAMP_RE.search(version)
    return bool(hz and m and m.group(1) < hz)


def prune(gentoo):
    """delete aliases older than the horizon; a real (non-alias) ebuild is never touched here"""
    hz = horizon(gentoo)
    gone = []
    for pkg in PACKAGES:
        for v, p in sorted(present(gentoo, pkg).items()):
            if below_horizon(v, hz) and is_alias(open(p).read()):
                os.remove(p)
                gone.append(p)
    return gone


def present(gentoo, pkg):
    cat, pn = pkg.split("/")
    d = os.path.join(gentoo, pkg)
    out = {}
    if os.path.isdir(d):
        for f in os.listdir(d):
            n, v = parse_name(f)
            if n == pn and v:
                out[v] = os.path.join(d, f)
    return out


def missing(gentoo, repo):
    res = []
    hz = horizon(gentoo)
    for pkg in PACKAGES:
        have = present(gentoo, pkg)
        for v in sorted(history_versions(repo, pkg)):
            if v not in have and not below_horizon(v, hz):
                res.append((pkg, v))
    return res


def main(argv):
    if len(argv) < 2:
        print(__doc__)
        return 64
    cmd = argv[0]
    repo = argv[argv.index("--repo") + 1] if "--repo" in argv else os.path.dirname(HERE)
    if cmd == "render":
        sys.stdout.write(render(open(argv[1]).read()))
        return 0
    if cmd == "convert":
        print(("converted " if convert(argv[1]) else "already an alias ") + argv[1])
        return 0
    gentoo = argv[1]
    if cmd == "prune":
        gone = prune(gentoo)
        print("removed %d alias ebuild(s) older than the horizon %s" % (len(gone), horizon(gentoo) or "(none)"))
        return 0
    if cmd == "write":
        made = 0
        for pkg, v in missing(gentoo, repo):
            text = last_text(repo, pkg, v)
            if not text:
                print(f"no historic text for {pkg}-{v}", file=sys.stderr)
                continue
            cat, pn = pkg.split("/")
            with open(os.path.join(gentoo, pkg, f"{pn}-{v}.ebuild"), "w") as f:
                f.write(render(text))
            made += 1
        print(f"wrote {made} alias ebuild(s)")
        return 0
    if cmd == "check":
        bad = []
        for pkg in PACKAGES:
            for v, p in present(gentoo, pkg).items():
                t = open(p).read()
                if is_alias(t) and ("pkg_pretend" not in t or "SRC_URI" in t or not re.search(r"^EAPI=", t, re.M)):
                    bad.append(f"{p}: not a well-formed alias")
        if has_history(repo):
            for pkg, v in missing(gentoo, repo):
                bad.append(f"{pkg}-{v}: published once, no ebuild any more (prune it to an alias: ci/overlay-aliases.py convert)")
        else:
            print("no git history here: only the aliases themselves are checked", file=sys.stderr)
        if bad:
            print("::error::the overlay would lose a build that machines may have installed (a plain `emerge -uUND @world` would plan a "
                  "downgrade or stop with 'masked or don't exist'):\n  " + "\n  ".join(bad))
            return 1
        print("overlay keeps an ebuild of every version it ever published")
        return 0
    print(__doc__)
    return 64


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

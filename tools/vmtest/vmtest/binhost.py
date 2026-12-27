"""Binhost readiness for the upgrade-path test: read what the binhosts PUBLISH (status.json, Packages), never build anything.

A scheduled run that starts while a binhost lane is still catching up with a new Gentoo tree sees `[ebuild` (source build) lines for packages
whose binary is simply not there yet (qemu, criu, icu: hours of compiling, nightlies 14722/15042). That is binhost LAG, not a product bug. A
source build whose exact version IS published (Portage refused the binary: USE/keyword mismatch) is a REAL bug and is never retried.

classify_source_builds() therefore splits the plan's source builds three ways:
  expected  overlay packages (repo != gentoo), the kernel-module family that is always built on the machine, and the vendor -bin ebuilds
  lag       the binhosts do not carry that version (behind: older/none published; ahead: a NEWER version is published, so the guest tree is stale)
  real      the exact cat/pkg-version is published by a binhost the guest uses, yet Portage compiles it
"""
import json
import re
import time
import urllib.request

# Always compiled on the machine, never taken from a binhost (build/live-iso/common/portage/make.conf: kernel modules follow the running kernel)
EXPECTED_SOURCE = re.compile(r"^(sys-fs/zfs(-kmod)?|x11-drivers/nvidia-drivers|sys-kernel/[^/]+|app-emulation/virtualbox-modules|[^/]+/[^/]+-bin)-\d")   # + the -bin ebuilds (firefox-bin, rust-bin: they unpack the vendor build, no compile, never in a binhost)
LANE_RE = re.compile(r"https://binhost\.(?:errant\.solutions|canutethegreat\.com)/(\w+/\w+)|ctg-binhost/(\w+/\w+)")


def http_get(url, timeout=120, tries=3):
    last = None
    for i in range(tries):
        try:
            with urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "horcrux-upgrade-test"}), timeout=timeout) as r:
                return r.read()
        except Exception as e:  # noqa: BLE001 - network flake: retry, then report
            last = e
            time.sleep(5 * (i + 1))
    raise last


def binrepo_uris(binrepos_text):
    """sync-uri of every binrepo of /etc/portage/binrepos.conf/* (the binhosts the guest really consults)"""
    return [m.group(1).rstrip("/") for m in re.finditer(r"^\s*sync-uri\s*=\s*(\S+)", binrepos_text, re.M)]


def lane_of(uri):
    """'amd64/openrc' for a ctg binhost URI, else None (the official Gentoo binhost has no lane status)"""
    m = LANE_RE.search(uri)
    return (m.group(1) or m.group(2)) if m else None


def parse_index(text):
    """{cat/pkg: set(versions)} of a binhost `Packages` index (CPV: lines)"""
    out = {}
    for ln in text.splitlines():
        if ln.startswith("CPV: "):
            cpv = ln[5:].strip()
            m = re.match(r"(.+?)-(\d[^/]*)$", cpv)
            if m:
                out.setdefault(m.group(1), set()).add(m.group(2))
    return out


def parse_index_use(text):
    """{cat/pkg-version: [set(USE flags)]} of a `Packages` index (one set per published build of that version)"""
    out = {}
    for blk in re.split(r"\n\s*\n", text):
        cpv = re.search(r"^CPV: (\S+)", blk, re.M)
        use = re.search(r"^USE: (.*)$", blk, re.M)
        if cpv:
            out.setdefault(cpv.group(1), []).append(set(use.group(1).split()) if use else set())
    return out


def plan_use(plan, cpv):
    """(enabled, disabled) USE flags Portage prints on the `[ebuild` line of cpv (the flags the guest needs; (flag) and flag* decorations dropped)"""
    for ln in plan.splitlines():
        if re.match(r"\[ebuild[^\]]*\]\s+" + re.escape(cpv) + r"[:\s]", ln):
            m = re.search(r'\sUSE="([^"]*)"', ln)
            toks = [re.sub(r"[()*%]", "", t) for t in (m.group(1).split() if m else [])]
            return {t for t in toks if t and not t.startswith("-")}, {t[1:] for t in toks if t.startswith("-")}
    return set(), set()


def use_matches(plan, cpv, builds):
    """True when one of the published `builds` (USE sets) has every flag the plan enables and none the plan disables"""
    on, off = plan_use(plan, cpv)
    return any(on <= b and not (off & b) for b in builds)


def split_cpv(cpv):
    m = re.match(r"(.+?)-(\d[^/]*)$", cpv)
    return (m.group(1), m.group(2)) if m else (cpv, "")


def plan_source_cpvs(plan):
    """[(cat/pkg-version, repo)] of every `[ebuild` line of an `emerge -vp` listing"""
    out = []
    for ln in plan.splitlines():
        m = re.match(r"\[ebuild[^\]]*\]\s+([^\s:]+)(?::\S+?)?::(\S+)", ln)
        if m:
            out.append((m.group(1), m.group(2)))
    return out


def ignored_for_changed_deps(plan):
    """cat/pkg-version of the binaries Portage names in 'ignored due to changed dependencies' (compiled because a dependency is rebuilt)"""
    m = re.search(r"binary packages have been ignored due to changed dependencies:\s*\n(.*?)\n\s*\n", plan + "\n\n", re.S)
    return {re.sub(r"::\S+", "", ln.strip()) for ln in (m.group(1).splitlines() if m else []) if ln.strip()}


def classify_source_builds(plan, indexes, vercmp, arriving=None, use_indexes=None):
    """indexes: [{cat/pkg: set(versions)}] of the binhosts the guest uses; vercmp(a, b) -> -1/0/1 (Portage's own ordering).
    use_indexes: USE-aware indexes ({cpv: [USE sets]}) of the same binhosts (to tell a USE mismatch from a missing build).
    arriving: USE-aware indexes ({cpv: [USE sets]}) of binhost lanes that the update itself adds to the guest (a package of the plan ships their binrepos.conf):
    a build published ONLY there with exactly the USE the plan wants is a "transition" (compiled once, this update; the lane is consulted from the next plan on).
    Lag reasons: 'behind'/'ahead' (see above); 'lane' = published for the wrong USE, and the lane the update adds does not carry that version yet;
    'variant' = this version is published only for another USE set, the guest's USE set exists for another version of the package (the second variant is on its way);
    'dep' = the binary is published but Portage ignored it because a dependency of it is itself being compiled for lack of a binary (a binary built against older dependencies: the binhost rebuilds it later).
    Returns {"expected": [cpv], "lag": [(cpv, reason)], "real": [cpv], "transition": [cpv]}"""
    res = {"expected": [], "lag": [], "real": [], "transition": []}
    changed_deps = ignored_for_changed_deps(plan)
    deferred = []
    indexes_use = use_indexes or []
    for cpv, repo in plan_source_cpvs(plan):
        cp, ver = split_cpv(cpv)
        if repo != "gentoo" or EXPECTED_SOURCE.match(cpv):
            res["expected"].append(cpv)
            continue
        published = set()
        for idx in indexes:
            published |= idx.get(cp, set())
        if ver in published:
            if arriving and use_matches(plan, cpv, [b for idx in arriving for b in idx.get(cpv, [])]):
                # the lane this update adds carries exactly this build: compiled once now. Checked BEFORE 'dep': the guest does not
                # consult that lane until the update has run, so waiting for the official binary to be rebuilt can never end it
                res["transition"].append(cpv)
            elif cpv in changed_deps:
                deferred.append(cpv)
            elif arriving and not any(cpv in idx for idx in arriving) and not use_matches(plan, cpv, [b for idx in indexes_use for b in idx.get(cpv, [])]):
                res["lag"].append((cpv, "lane"))
            elif indexes_use and not use_matches(plan, cpv, [b for idx in indexes_use for b in idx.get(cpv, [])]) \
                    and use_matches(plan, cpv, [b for idx in indexes_use for k, bs in idx.items() if split_cpv(k)[0] == cp and k != cpv for b in bs]):
                # the binhost carries this version only for ANOTHER USE set, while it carries the USE set the guest wants for another version of the same package:
                # the second variant of this version is not published yet (ffmpeg-8.1.4, nightly 64108: only the server variant; the desktop one existed for 8.1.3-r1).
                # Compare USE, not only the version: this is lag, not a product bug (the updater holds such an update back, horcrux-wait-binary)
                res["lag"].append((cpv, "variant"))
            else:
                res["real"].append(cpv)
        elif any(vercmp(v, ver) > 0 for v in published):
            res["lag"].append((cpv, "ahead"))
        else:
            res["lag"].append((cpv, "behind"))
    for cpv in deferred:
        res["lag"].append((cpv, "dep"))  # the binhost has not rebuilt it against the current tree yet; bounded by lag_wait, then fails as binhost-lag
    return res


def lane_ready(status):
    """a lane that finished its last build and has nothing left to continue"""
    return bool(status) and status.get("complete") is True and not status.get("continue")


def tree_epoch(timestamp_chk):
    """epoch of a Gentoo metadata/timestamp.chk ('Wed, 23 Dec 2026 17:15:00 +0000')"""
    from email.utils import parsedate_to_datetime
    return int(parsedate_to_datetime(timestamp_chk.strip()).timestamp())


def lane_status(lane, root="https://binhost.errant.solutions"):
    try:
        return json.loads(http_get(f"{root}/{lane}/status.json", timeout=60))
    except Exception:  # noqa: BLE001
        return None

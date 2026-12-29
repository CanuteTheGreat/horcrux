#!/usr/bin/env python3
"""privgate - least-privilege gate shared by every repo's CI.

Single source: ctg-infrastructure/ci/privgate/privgate.py (repos vendor a copy
as ci/privgate.py; ctg-infrastructure tests check the copies for drift).

Refuses a unit, OpenRC init script, ebuild, Dockerfile, compose file, sudo
rule or workflow that runs as root or with broad scope, unless a line in
PRIVILEGES.md (repo root) names the file with the reason and what limits it.

PRIVILEGES.md line format (bullet or table row, fields separated by '|'):

    - path/or/glob | justified | why it needs this | what limits it
    - path/or/glob | open      | why it is like this today | owner or lane

 * justified: reason and limit are both required (>= 8 chars, not "n/a").
 * open: an existing case that is a known gap.  Honest, not approved.  An
   open line never covers a file added after the base commit, nor a finding
   kind that was not already present at the base commit.
 * An entry may restrict itself to finding kinds: "path | justified[root,caps]".

Usage:
    privgate.py [--root DIR] [--base REF] [--list] [--skeleton]
Exit 0 = clean, 1 = violations, 2 = usage error.
Stdlib only.
"""
import argparse
import fnmatch
import os
import re
import subprocess
import sys

SKIP_DIRS = {".git", "node_modules", "target", "vendor", ".venv", "venv", "__pycache__",
             "build", "dist", ".gradle", "Pods"}
MAX_BYTES = 1_000_000
BROAD_CAPS = {"CAP_SYS_ADMIN", "CAP_SYS_MODULE", "CAP_SYS_PTRACE", "CAP_SYS_RAWIO",
              "CAP_DAC_OVERRIDE", "CAP_DAC_READ_SEARCH", "CAP_SETUID", "CAP_SETGID",
              "CAP_SYS_BOOT", "CAP_MAC_ADMIN", "CAP_BPF", "CAP_PERFMON"}
PLACEHOLDER = re.compile(r"^(n/?a|none|tbd|todo|-|\?|unknown|ok|needed|required)\.?$", re.I)


def read(path):
    try:
        if os.path.getsize(path) > MAX_BYTES:
            return None
        with open(path, "rb") as f:
            b = f.read()
        if b"\0" in b[:4096]:
            return None
        return b.decode("utf-8", "replace")
    except OSError:
        return None


# ---------------------------------------------------------------- detectors
def kv_lines(text, section):
    """Yield (key, value) pairs of a systemd-style [section]."""
    cur = None
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line[0] in "#;":
            continue
        m = re.match(r"^\[(.+)\]$", line)
        if m:
            cur = m.group(1)
            continue
        if cur == section and "=" in line:
            k, v = line.split("=", 1)
            yield k.strip(), v.strip()


def check_systemd(path, text):
    if "[Service]" not in text:
        return []
    out = []
    kv = list(kv_lines(text, "Service"))
    d = dict()
    for k, v in kv:
        d[k] = v  # last wins
    is_user_unit = bool(re.search(r"(^|/)(user|systemd-user|systemd/user)(/|$)", path))
    user = d.get("User", "")
    if not is_user_unit and d.get("DynamicUser", "").lower() not in ("yes", "true", "1", "on"):
        if user in ("", "root", "0"):
            out.append(("root", "systemd service runs as root (%s)" % (user or "no User=")))
    caps = set()
    for k, v in kv:
        if k in ("AmbientCapabilities", "CapabilityBoundingSet"):
            for c in v.split():
                if not c.startswith("~") and c.upper() in BROAD_CAPS:
                    caps.add(c.upper())
    if caps:
        out.append(("caps", "broad capabilities: " + ",".join(sorted(caps))))
    if d.get("PrivateDevices", "").lower() in ("no", "false") and not is_user_unit and user in ("", "root", "0"):
        pass
    return out


def check_openrc(path, text):
    first = text.splitlines()[0] if text else ""
    if "openrc-run" not in first and "/sbin/runscript" not in first:
        return []
    if re.search(r"^\s*command_user\s*=", text, re.M) or re.search(r"(--user|--chuid|\s-[a-z]*[uc]\s+\S+)", text):
        # a drop to a non-root user; root/0 is still flagged below
        m = re.search(r"command_user\s*=\s*[\"']?([^\s\"':]+)", text)
        if m and m.group(1) in ("root", "0"):
            return [("root", "OpenRC service runs as root (command_user=root)")]
        return []
    return [("root", "OpenRC service runs as root (no command_user)")]


EBUILD_PATTERNS = [
    (r"\b(fperms|chmod)\s+(-R\s+)?([ug]\+s|[2-7][0-7]{3}\b)", "suid", "installs a setuid/setgid file"),
    (r"\bfcaps\b|\bsetcap\b", "caps", "sets file capabilities"),
    (r"sudoers", "sudo", "installs a sudo rule"),
    (r"\bpolkit\b.*\bunix-user:root\b", "root", "polkit rule for root"),
]


def check_ebuild(path, text):
    out = []
    for line in text.splitlines():
        s = line.strip()
        if s.startswith("#"):
            continue
        for pat, kind, why in EBUILD_PATTERNS:
            if re.search(pat, s):
                out.append((kind, "ebuild " + why))
    seen, uniq = set(), []
    for k, w in out:
        if (k, w) not in seen:
            seen.add((k, w))
            uniq.append((k, w))
    return uniq


def check_dockerfile(path, text):
    stages, cur = [], None
    for raw in text.splitlines():
        line = raw.strip()
        if re.match(r"^FROM\s", line, re.I):
            cur = {"user": None, "line": line}
            stages.append(cur)
        elif cur is not None:
            m = re.match(r"^USER\s+(\S+)", line, re.I)
            if m:
                cur["user"] = m.group(1)
    if not stages:
        return []
    last = stages[-1]
    u = last["user"]
    if u is None:
        return [("root", "container image runs as root (no USER in final stage)")]
    if u.split(":")[0] in ("root", "0"):
        return [("root", "container image runs as root (USER %s)" % u)]
    return []


def check_compose(path, text):
    out = []
    for raw in text.splitlines():
        line = raw.split("#", 1)[0].rstrip()
        s = line.strip()
        if re.match(r"^privileged:\s*[\"']?(true|yes)", s, re.I):
            out.append(("privileged", "compose service is privileged"))
        if re.search(r"(docker|podman)\.sock", s):
            out.append(("docker-sock", "container runtime socket mounted"))
        if re.match(r"^user:\s*[\"']?(root|0)([\"':\s]|$)", s):
            out.append(("root", "compose service user is root"))
        if re.match(r"^(network_mode|pid|ipc|userns_mode|uts):\s*[\"']?host", s):
            out.append(("host-ns", "shares a host namespace: " + s.split(":")[0]))
        if re.match(r"^-\s*[\"']?(SYS_ADMIN|ALL|SYS_MODULE|SYS_PTRACE|DAC_OVERRIDE|NET_ADMIN|NET_RAW)[\"']?$", s) and "cap" in text:
            out.append(("caps", "cap_add " + s[1:].strip(" \"'")))
        if re.match(r"^-\s*[\"']?(/|/etc|/var|/var/lib|/root|/home|/proc|/sys|/dev)[\"']?:", s):
            out.append(("host-mount", "bind mounts a broad host path: " + s[1:].split(":")[0].strip(" \"'")))
        if re.match(r"^security_opt:", s) or re.search(r"seccomp[:=]unconfined|apparmor[:=]unconfined", s):
            if "unconfined" in s:
                out.append(("privileged", "sandbox profile unconfined"))
    seen, uniq = set(), []
    for k, w in out:
        if (k, w) not in seen:
            seen.add((k, w))
            uniq.append((k, w))
    return uniq


def check_sudo(path, text):
    out = []
    for raw in text.splitlines():
        s = raw.strip()
        if not s or s.startswith("#") or s.startswith("Defaults"):
            continue
        if re.search(r"\bNOPASSWD\s*:", s):
            if re.search(r"NOPASSWD\s*:\s*ALL\s*$", s):
                out.append(("sudo", "sudo rule: passwordless ALL"))
            else:
                out.append(("sudo", "sudo rule: passwordless command(s)"))
        elif re.search(r"=\s*\([^)]*\)\s*ALL\s*$", s) or re.search(r"\bALL\s*=\s*ALL\s*$", s):
            out.append(("sudo", "sudo rule: full ALL"))
        elif re.search(r"^\S+\s+\S+\s*=", s) and "sudoers" in path:
            out.append(("sudo", "sudo rule for named commands"))
    seen, uniq = set(), []
    for k, w in out:
        if (k, w) not in seen:
            seen.add((k, w))
            uniq.append((k, w))
    return uniq


def check_sudo_in_script(path, text):
    # scripts / packaging that write a sudo rule
    if "NOPASSWD" in text and re.search(r"sudoers", text):
        return [("sudo", "script installs a passwordless sudo rule")]
    return []


def check_workflow(path, text):
    out = []
    if re.search(r"^\s*permissions:\s*write-all", text, re.M):
        out.append(("token", "workflow token is write-all"))
    elif not re.search(r"^permissions:", text, re.M):
        out.append(("token", "no top-level permissions: block (default token scope)"))
    for m in re.finditer(r"^\s*(actions|administration|id-token|repository-projects|security-events):\s*write", text, re.M):
        out.append(("token", "workflow token has %s: write" % m.group(1)))
    if re.search(r"^\s*pull_request_target\s*:", text, re.M):
        out.append(("token", "pull_request_target trigger"))
    if re.search(r"--privileged|docker\.sock|--cap-add|--pid=host|--net(work)?=host|--userns=host", text):
        out.append(("privileged", "job container is privileged / mounts the runtime socket / host namespace"))
    for m in re.finditer(r"secrets\.([A-Za-z0-9_]+)", text):
        n = m.group(1)
        if re.search(r"(ADMIN|ROOT|SUDO|(^|_)PAT($|_)|PERSONAL|FULL_?ACCESS|MASTER)", n):
            out.append(("token", "uses broad-scope secret name " + n))
    seen, uniq = set(), []
    for k, w in out:
        if (k, w) not in seen:
            seen.add((k, w))
            uniq.append((k, w))
    return uniq


def detect(rel, text):
    """Return list of (kind, why) for one file. rel uses forward slashes."""
    base = os.path.basename(rel)
    low = base.lower()
    res = []
    if re.search(r"\.(service|socket)(\.in|\.tmpl)?$", low) or re.search(r"\.service\.", low):
        res += check_systemd(rel, text)
    elif low.endswith(".ebuild"):
        res += check_ebuild(rel, text)
    elif re.match(r"^(dockerfile|containerfile)([.\-_].*)?$", low) or re.search(r"\.(dockerfile|containerfile)$", low):
        res += check_dockerfile(rel, text)
    elif re.match(r"^(docker-)?compose([.\-_].*)?\.ya?ml$", low) or re.search(r"\.compose\.ya?ml$", low):
        res += check_compose(rel, text)
    elif re.search(r"(^|/)(\.forgejo|\.github|\.gitea)/workflows/[^/]+\.ya?ml$", rel):
        res += check_workflow(rel, text)
    elif "sudoers" in rel.lower() and not low.endswith((".md", ".rst", ".txt")):
        res += check_sudo(rel, text)
    else:
        first = text.splitlines()[0] if text else ""
        if "openrc-run" in first or "/sbin/runscript" in first:
            res += check_openrc(rel, text)
        elif low.endswith((".sh", ".install", ".spec", ".postinst", ".bash")) or low in ("postinst", "preinst", "rules"):
            res += check_sudo_in_script(rel, text)
    return res


# ----------------------------------------------------------------- scanning
def git(root, *args):
    try:
        return subprocess.run(["git", "-C", root] + list(args), capture_output=True, text=True, check=True).stdout
    except (subprocess.CalledProcessError, FileNotFoundError):
        return None


def list_files(root):
    out = git(root, "ls-files", "-z")
    if out is not None:
        return [p for p in out.split("\0") if p]
    res = []
    for d, dirs, files in os.walk(root):
        dirs[:] = [x for x in dirs if x not in SKIP_DIRS]
        for f in files:
            res.append(os.path.relpath(os.path.join(d, f), root))
    return res


def scan(root, files=None):
    found = {}
    for rel in (files if files is not None else list_files(root)):
        parts = rel.split("/")
        if SKIP_DIRS & set(parts[:-1]):
            continue
        if rel == "PRIVILEGES.md" or rel.startswith("PRIVILEGES.d/"):
            continue
        p = os.path.join(root, rel)
        if not os.path.isfile(p) or os.path.islink(p):
            continue
        text = read(p)
        if text is None:
            continue
        f = detect(rel, text)
        if f:
            found[rel] = f
    return found


def resolve_base(root, base):
    if base:
        r = git(root, "rev-parse", "--verify", "-q", base + "^{commit}")
        return base if r else None
    for cand in ("origin/main", "origin/master"):
        if git(root, "rev-parse", "--verify", "-q", cand + "^{commit}"):
            mb = git(root, "merge-base", "HEAD", cand)
            if mb and mb.strip() != git(root, "rev-parse", "HEAD").strip():
                return mb.strip()
    if git(root, "rev-parse", "--verify", "-q", "HEAD^"):
        return "HEAD^"
    return None


def base_findings(root, base, rel):
    """kinds present at base for rel; None if file did not exist at base."""
    txt = git(root, "show", "%s:%s" % (base, rel))
    if txt is None:
        return None
    return {k for k, _ in detect(rel, txt)}


# --------------------------------------------------------------- PRIVILEGES
def glob_match(pat, rel):
    pat = pat.strip().strip("`")
    if pat.startswith("./"):
        pat = pat[2:]
    if pat == rel:
        return True
    rx = re.escape(pat).replace(r"\*\*/", "(?:.*/)?").replace(r"\*\*", ".*").replace(r"\*", "[^/]*").replace(r"\?", "[^/]")
    return re.fullmatch(rx, rel) is not None


def _parse_lines(text, label, entries, bare=False):
    for n, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if bare and line and not line.startswith("#"):
            line = "- " + line
        if "|" not in line or not re.match(r"^([-*]\s|\|)", line):
            continue
        line = re.sub(r"^[-*]\s+", "", line).strip().strip("|")
        f = [x.strip() for x in line.split("|")]
        if len(f) < 3 or set(f[0]) <= set("-: "):
            continue
        m = re.match(r"^(justified|open)(?:\[([^\]]*)\])?$", f[1].strip("` *").lower())
        if not m:
            continue  # header row or prose
        kinds = set(x.strip() for x in m.group(2).split(",")) if m.group(2) else None
        entries.append({"line": n, "label": label, "glob": f[0].strip("` "), "status": m.group(1), "kinds": kinds,
                        "reason": f[2] if len(f) > 2 else "", "limit": f[3] if len(f) > 3 else ""})


def parse_privileges(root):
    """Entries come from PRIVILEGES.d/*.entry (one entry per file: adding one touches no shared file, 2026-12-29) and from the
    bullet lines of PRIVILEGES.md (older branches). A file in PRIVILEGES.d that is not *.entry, or holds no valid entry, is a
    problem (red), never ignored."""
    entries, problems = [], []
    text = read(os.path.join(root, "PRIVILEGES.md"))
    if text is not None:
        _parse_lines(text, "PRIVILEGES.md", entries)
    d = os.path.join(root, "PRIVILEGES.d")
    if os.path.isdir(d):
        for fn in sorted(os.listdir(d)):
            t = read(os.path.join(d, fn))
            if not fn.endswith(".entry"):
                problems.append("PRIVILEGES.d/%s: not a *.entry file, so it is not read" % fn)
                continue
            before = len(entries)
            _parse_lines(t or "", "PRIVILEGES.d/" + fn, entries, bare=True)
            if len(entries) - before != 1:
                problems.append("PRIVILEGES.d/%s: want exactly one entry line 'path | justified|open[kinds] | reason | limit'" % fn)
    for e in entries:
        weak = lambda s: len(s.strip()) < 8 or PLACEHOLDER.match(s.strip())
        if e["status"] == "justified" and (weak(e["reason"]) or weak(e["limit"])):
            problems.append("%s:%d: 'justified' needs a real reason and a real limit (%s)" % (e["label"], e["line"], e["glob"]))
        if e["status"] == "open" and weak(e["reason"]):
            problems.append("%s:%d: 'open' needs a reason (%s)" % (e["label"], e["line"], e["glob"]))
    return entries, problems


def render(root):
    """The whole list as one document (generated, never committed: `ci/privgate.py --render`)."""
    entries, _ = parse_privileges(root)
    out = ["# PRIVILEGES (generated from PRIVILEGES.d/*.entry and PRIVILEGES.md by ci/privgate.py --render)", ""]
    for e in sorted(entries, key=lambda e: (e["glob"], e["status"])):
        k = "[%s]" % ",".join(sorted(e["kinds"])) if e["kinds"] else ""
        out.append("- %s | %s%s | %s | %s" % (e["glob"], e["status"], k, e["reason"], e["limit"]))
    return "\n".join(out) + "\n"


def evaluate(root, base=None, quiet=False):
    entries, problems = parse_privileges(root)
    found = scan(root)
    base = resolve_base(root, base)
    violations, report = [], []
    for rel, finds in sorted(found.items()):
        kinds = {k for k, _ in finds}
        old = base_findings(root, base, rel) if base else None
        for kind, why in finds:
            cover = None
            for e in entries:
                if not glob_match(e["glob"], rel):
                    continue
                if e["kinds"] is not None and kind not in e["kinds"]:
                    continue
                if e["status"] == "open":
                    if base is None:
                        cover = e  # cannot tell; trust history-less checkout
                    elif old is not None and kind in old:
                        cover = e
                    else:
                        continue
                else:
                    cover = e
                    break
            status = cover["status"] if cover else "UNCOVERED"
            report.append((rel, kind, why, status))
            if not cover:
                violations.append("%s: %s [%s] -- add a file PRIVILEGES.d/<name>.entry (one line) naming it with the reason and what limits it" % (rel, why, kind))
    violations += problems
    return violations, report


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[1])
    ap.add_argument("--root", default=".")
    ap.add_argument("--base", default=None, help="base ref for new-vs-existing (default: merge-base with origin/main|master, else HEAD^)")
    ap.add_argument("--list", action="store_true", help="print every finding and its coverage")
    ap.add_argument("--render", action="store_true", help="print the whole privilege list as one generated document")
    ap.add_argument("--skeleton", action="store_true", help="print 'open' PRIVILEGES.md lines for uncovered findings")
    a = ap.parse_args(argv)
    root = os.path.abspath(a.root)
    if not os.path.isdir(root):
        print("no such dir", root, file=sys.stderr)
        return 2
    if a.render:
        sys.stdout.write(render(root))
        return 0
    violations, report = evaluate(root, a.base)
    if a.skeleton:
        done = set()
        for rel, kind, why, status in report:
            if status == "UNCOVERED" and rel not in done:
                done.add(rel)
                ks = sorted({k for r, k, _, s in report if r == rel and s == "UNCOVERED"})
                print("- %s | open | %s | lane: least-privilege-20261222" % (rel, "; ".join(sorted({w for r, _, w, s in report if r == rel and s == "UNCOVERED"})) + " (existing, not yet narrowed)"))
        return 0
    if a.list:
        for rel, kind, why, status in report:
            print("%-9s %-14s %s: %s" % (status, kind, rel, why))
    if violations:
        print("privgate: %d violation(s)" % len(violations), file=sys.stderr)
        for v in violations:
            print("  - " + v, file=sys.stderr)
        return 1
    print("privgate: ok (%d finding(s), all named in PRIVILEGES.d / PRIVILEGES.md)" % len(report))
    return 0


if __name__ == "__main__":
    sys.exit(main())

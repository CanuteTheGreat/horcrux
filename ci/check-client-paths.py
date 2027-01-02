#!/usr/bin/env python3
"""The client builds for macOS, iOS, Windows and Android start when any crate they compile changes.

2027-01-02: horcrux-private-tmp became a dependency of the client and broke the Apple builds; the fix in that crate
then started none of them, because their path filters did not name it. This check walks the path dependencies.
"""
import pathlib, re, sys

ROOT = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()
# workflow -> the crate it builds
BUILDS = {
    "ios-app.yml": "crates/horcrux-console-ffi",
    "console-android.yml": "crates/horcrux-console-ffi",
    "console-desktop.yml": "horcrux-desktop",
    "console-desktop-release.yml": "horcrux-desktop",
}
# horcrux-common changes with almost every server change; the workflows name the one file the client uses from it.
# horcrux-turn: seen by every client through the relay tests of hx-console-e2e.yml.
EXEMPT = {"horcrux-common", "crates/horcrux-turn"}


def path_deps(crate, seen):
    section = ""
    for line in (ROOT / crate / "Cargo.toml").read_text().splitlines():
        head = re.match(r"\s*\[+([^\]]+)\]", line)
        if head:
            section = head.group(1)
        # [dependencies], [target.'...'.dependencies] and [dependencies.NAME]; not dev- or build-dependencies
        if not re.search(r"(^|\.)dependencies(\.|$)", section):
            continue
        found = re.search(r'\bpath\s*=\s*"([^"]+)"', line)
        if found:
            dep = (ROOT / crate / found.group(1)).resolve().relative_to(ROOT).as_posix()
            if dep not in seen:
                seen.add(dep)
                path_deps(dep, seen)
    return seen


bad = []
for name, crate in BUILDS.items():
    text = (ROOT / ".forgejo/workflows" / name).read_text()
    listed = set(re.findall(r"(?m)^\s*- ['\"]?([^'\"\s]+?)/\*\*['\"]?\s*$", text))
    for dep in sorted(path_deps(crate, {crate}) - EXEMPT - listed):
        bad.append(f"{name}: builds {dep}, but its paths do not list '{dep}/**'")
print("\n".join(bad) or f"client build paths: {len(BUILDS)} workflows name every crate they build")
sys.exit(bool(bad))

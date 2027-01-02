#!/usr/bin/env python3
"""Do the "USE-flag feature builds" have to run for this change? Prints true or false.

They compile every feature alone. They used to run only when gentoo/, the root Cargo files or ci.yml changed; the NAS change of
2027-01-02 (landing run 76859) touched none of these, called a function that exists only with the feature nas-zfs, and broke
the build of 16 single features on main (run 77155). Now: also when a changed Rust file has feature-dependent code, or when
the Cargo.toml of any crate changed. Anything unclear is "true".

usage: needs-feature-builds.py BASE [HEAD] | --self-test
"""
import re
import subprocess
import sys

# built by their own workflows, without the features of horcrux-api
CLIENT = ("horcrux-desktop/", "horcrux-mobile-android/", "horcrux-ios/", "horcrux-ui/", "crates/horcrux-console-")
CFG = re.compile(r'\bcfg(_attr)?!?\s*\([^\n]*\bfeature\s*=|^\s*(not|any|all)\([^\n]*\bfeature\s*=|^\s*feature\s*=\s*"', re.M)


def needed(files, read):
    """files: changed paths; read(path) -> the texts before and after (either may be missing)."""
    for path in files:
        if path.startswith(CLIENT):
            continue
        if path.endswith("/Cargo.toml"):
            return True
        if path.endswith(".rs") and "/tests/" not in path and any(CFG.search(t) for t in read(path)):
            return True
    return False


def self_test():
    gated = '/// x\n#[cfg(feature = "nas-zfs")]\nasync fn f() {}\n'
    cases = [
        (["crates/horcrux-nas/src/nas/storage/snapshots.rs"], [gated], True),
        (["crates/horcrux-nas/src/a.rs"], ["fn a() {}", '#[cfg(any(\n    feature = "smb",\n    test))]\nfn a() {}'], True),
        (["crates/horcrux-nas/src/a.rs"], ['if cfg!(feature = "smb") {}'], True),
        (["crates/horcrux-nas/src/a.rs"], ["#[cfg(test)]\nmod t {}\n// the feature = x"], False),
        (["crates/horcrux-vm/Cargo.toml"], [""], True),
        (["horcrux-ui/src/x.rs", "docs/a.md", "ci/x.py"], [gated], False),
        (["horcrux-api/tests/x.rs"], [gated], False),
        ([], [], False),
    ]
    bad = [c for c in cases if needed(c[0], lambda _p, c=c: c[1]) is not c[2]]
    print(f"needs-feature-builds: {len(cases) - len(bad)}/{len(cases)} cases ok", *bad, sep="\n")
    return 1 if bad else 0


def main():
    if sys.argv[1:] == ["--self-test"]:
        return self_test()
    base, head = sys.argv[1], (sys.argv[2:] or ["HEAD"])[0]

    def git(*args):
        return subprocess.run(["git", *args], capture_output=True, text=True, errors="replace")

    diff = git("diff", "--name-only", "--no-renames", base, head)
    if diff.returncode:
        print("true")
        return 0
    texts = lambda path: [r.stdout for r in (git("show", f"{rev}:{path}") for rev in (base, head)) if r.returncode == 0]
    print("true" if needed(diff.stdout.splitlines(), texts) else "false")
    return 0


sys.exit(main())

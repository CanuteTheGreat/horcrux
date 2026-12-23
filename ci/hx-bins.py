#!/usr/bin/env python3
"""Build the test binaries once, run them in other jobs (2026-12-22, CI speed).

The Test job used to compile everything and then run ~25 end-to-end steps one after the other (77-91 min).
Now two build jobs compile the binaries once, upload them as an artifact, and the shard jobs run the same
steps from those binaries. This helper has three modes:

  hx-bins.py collect OUTDIR LABEL CARGO_JSON...   copy every test executable named in the `cargo test --no-run
                                                  --message-format=json` output into OUTDIR and record it in
                                                  OUTDIR/manifest.json (label, target name, kind, package dir)
  hx-bins.py restore OUTDIR                       copy the built (non-test) binaries back to the absolute paths
                                                  the tests were compiled to find (CARGO_BIN_EXE_*)
  hx-bins.py path OUTDIR LABEL NAME               print the absolute path of one recorded executable
  hx-bins.py run OUTDIR LABEL [--name N]... [-- libtest args]
                                                  run recorded test executables the way `cargo test` does: one
                                                  after the other, cwd = the package directory, CARGO_MANIFEST_DIR
                                                  and CARGO_PKG_NAME set; every one runs even after a failure
                                                  and the exit status is 1 if any failed

Nothing here selects or skips tests: `run` without --name runs every executable recorded under the label, which is
exactly the set `cargo test --workspace ...` ran (doc tests excepted: they need rustdoc and run in the build jobs).
"""
import json
import os
import shutil
import subprocess
import sys


def load(outdir):
    p = os.path.join(outdir, "manifest.json")
    return json.load(open(p)) if os.path.exists(p) else []


def pkg_name(pid):
    """cargo package ids: `path+file:///dir/name#name@1.0` (>= 1.77) or `name 1.0 (path+file:///dir)` (older)"""
    if "#" in pid:
        base, frag = pid.split("#", 1)
        return frag.split("@")[0] if "@" in frag else base.rstrip("/").rsplit("/", 1)[-1]
    return pid.split(" ")[0]


def keep_bin(outdir, exe):
    """Remember a built (non-test) binary: tests find it through env!("CARGO_BIN_EXE_<name>"), an absolute path
    inside the build container's checkout. `restore` puts it back at exactly that path in the shard job."""
    p = os.path.join(outdir, "bins.json")
    bins = json.load(open(p)) if os.path.exists(p) else []
    if any(b["orig"] == exe for b in bins):
        return
    name = f"bin-{len(bins):03d}-{os.path.basename(exe)}"
    os.makedirs(outdir, exist_ok=True)
    shutil.copy2(exe, os.path.join(outdir, name))
    bins.append({"file": name, "orig": exe})
    json.dump(bins, open(p, "w"), indent=1)


def restore(outdir):
    p = os.path.join(outdir, "bins.json")
    bins = json.load(open(p)) if os.path.exists(p) else []
    for b in bins:
        os.makedirs(os.path.dirname(b["orig"]), exist_ok=True)
        shutil.copy2(os.path.join(outdir, b["file"]), b["orig"])
        os.chmod(b["orig"], 0o755)
    print(f"hx-bins: restored {len(bins)} built binaries to their original paths from {outdir}")


def collect(outdir, label, files):
    os.makedirs(outdir, exist_ok=True)
    man = load(outdir)
    have = {(m["label"], m["exe"]) for m in man}
    root = os.getcwd()
    n = 0
    for f in files:
        for line in open(f, errors="replace"):
            try:
                m = json.loads(line)
            except ValueError:
                continue
            exe = m.get("executable")
            if m.get("reason") != "compiler-artifact" or not exe:
                continue
            if not m.get("profile", {}).get("test"):
                keep_bin(outdir, exe)  # CARGO_BIN_EXE_* is an absolute path baked in at compile time
                continue
            base = os.path.basename(exe)
            if (label, base) in have:
                continue
            shutil.copy2(exe, os.path.join(outdir, base))
            have.add((label, base))
            man.append({
                "label": label,
                "name": m["target"]["name"],
                "kind": m["target"]["kind"],
                "exe": base,
                "cwd": os.path.relpath(os.path.dirname(m["manifest_path"]), root),
                "package": pkg_name(m["package_id"]),
            })
            n += 1
    json.dump(man, open(os.path.join(outdir, "manifest.json"), "w"), indent=1)
    print(f"hx-bins: {n} test executables recorded under label '{label}' in {outdir} (total {len(man)})")
    if n == 0:
        sys.exit("hx-bins: no test executable in the cargo output; refusing to publish an empty set")


def pick(outdir, label, name):
    norm = lambda n: n.replace("-", "_")  # cargo reports a lib target as horcrux-vm or horcrux_vm
    hits = [m for m in load(outdir) if m["label"] == label and (name is None or norm(m["name"]) == norm(name))]
    if name is not None and len(hits) != 1:
        sys.exit(f"hx-bins: expected exactly one '{name}' under label '{label}', found {len(hits)}")
    return hits


def path_cmd(outdir, label, name):
    m = pick(outdir, label, name)[0]
    print(os.path.abspath(os.path.join(outdir, m["exe"])))


def run_cmd(outdir, label, names, extra):
    sel = pick(outdir, label, None)
    if names:
        want = {n.replace("-", "_") for n in names}
        sel = [m for m in sel if m["name"].replace("-", "_") in want]
        missing = want - {m["name"].replace("-", "_") for m in sel}
        if missing:
            sys.exit(f"hx-bins: not recorded under '{label}': {sorted(missing)}")
    if not sel:
        sys.exit(f"hx-bins: nothing recorded under label '{label}'")
    failed = []
    for m in sel:
        exe = os.path.abspath(os.path.join(outdir, m["exe"]))
        cwd = os.path.abspath(m["cwd"])
        env = dict(os.environ, CARGO_MANIFEST_DIR=cwd, CARGO_PKG_NAME=m["package"])
        print(f"::group::     Running {m['name']} ({m['package']}, {m['kind']})", flush=True)
        rc = subprocess.call([exe] + extra, cwd=cwd, env=env)
        print("::endgroup::", flush=True)
        if rc != 0:
            print(f"hx-bins: {m['name']} ({m['package']}) FAILED with exit status {rc}", flush=True)
            failed.append(m["name"])
    print(f"hx-bins: ran {len(sel)} test executables under '{label}', {len(failed)} failed" + (f": {failed}" if failed else ""))
    sys.exit(1 if failed else 0)


def main():
    a = sys.argv[1:]
    if len(a) >= 4 and a[0] == "collect":
        collect(a[1], a[2], a[3:])
    elif len(a) == 2 and a[0] == "restore":
        restore(a[1])
    elif len(a) == 4 and a[0] == "path":
        path_cmd(a[1], a[2], a[3])
    elif len(a) >= 3 and a[0] == "run":
        rest = a[3:]
        extra = []
        if "--" in rest:
            k = rest.index("--")
            rest, extra = rest[:k], rest[k + 1:]
        names = [rest[i + 1] for i in range(len(rest)) if rest[i] == "--name"]
        run_cmd(a[1], a[2], names, extra)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()

"""Prepared starting points for the VM tests: install once, every job starts from an overlay (PM 2026-12-31: "build a reusable image").

The slow steps of a test (install the published image, first boot, tree sync, restore-dev, the normal update) do not depend on the code under
test, only on the image and the package index. They are done ONCE per key and saved as a qcow2 BASE; a job takes a copy-on-write overlay on top
(vmtest/node.py `_overlay`: a base is never written).

Stages, each its own image, keyed by everything it depends on:
    A  the published image installed + first boot finished        key: image identity (sha or the URL's ETag) + recipe
    B  A + guests with data seeded                                key: A + the seed recipe
    C  B + the bridge + restore-dev                               key: B + package index of the day
    D  C + the normal update                                      key: C
(this slice implements the store, the key rule and stage A; B to D use the same `ensure`, see tools/vmtest/README.md)

Where they live (copied from ci/windows-test-image-cached.sh): a Docker volume ON THE RUNNER HOST, `hxc-vmt-img`, reached with
`docker run -v hxc-vmt-img:/c`. The job container is deleted with the job; the volume is not. `VMT_IMG_DIR=/some/dir` uses a plain directory
instead (tests, or a host that mounts the volume). No docker and no directory: nothing is stored and every call just builds (fails open).

Rules
  * lock per key: of two jobs that miss the same key one builds, the other waits and then takes the result (a heartbeat file; no heartbeat for
    10 min = the builder is dead, the lock is taken over)
  * atomic: the file is written as `<key>.qcow2.part.<pid>` and renamed, the `<key>.meta` is renamed after it; a reader needs both
  * one lineage (the same recipe + edition) keeps ONE key: a new key of a lineage deletes the older ones. Total cap `VMT_IMG_MAX_GB` (default 16),
    entries unused for `VMT_IMG_MAX_DAYS` (default 4) go, and nothing is stored when it would leave less than `VMT_IMG_MIN_FREE_GB` (default 40)
    free on the volume's disk (02 and 06 are at 83-88 %): the job then runs from its own copy, as before.
  * the DAILY run (`VMT_IMG_FRESH=1`, set by the workflows on `schedule`) ignores a stored image, walks the whole road from the published image
    and WRITES the result: the road itself stays tested, and the images are never older than a day.
  * a neighbour or the hub: `VMT_IMG_PEERS` = space separated base URLs; a miss tries `<url>/<key>.qcow2` (+ `.key`) before building. Unset on
    purpose until a host serves them (see the README).

CLI:  python3 -m vmtest.imgstore ensure --stage A --lineage NAME --id-url URL [--id-sha SHA] [--recipe FILE,FILE] --out DIR [--files qcow2,key] -- CMD...
      CMD is run (once, only on a miss) with @DISK@ and @KEY@ replaced by the paths it must write inside DIR. Prints `IMGSTORE ...` lines.
      python3 -m vmtest.imgstore prune | list
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request

VOLUME = os.environ.get("VMT_IMG_VOLUME", "hxc-vmt-img")
HELPER_IMAGE = os.environ.get("VMT_IMG_HELPER", "debian:bookworm")      # the image the windows cache uses too: already on every runner
STALE_LOCK_S = 600
HEARTBEAT_S = 60


def say(msg):
    print(f"[imgstore] {msg}", flush=True)


def key_of(stage, inputs):
    """`A-<24 hex>`: the stage and a hash of everything the image depends on (a sorted JSON of `inputs`). Same inputs, same key, on every host."""
    h = hashlib.sha256(json.dumps(inputs, sort_keys=True).encode()).hexdigest()[:24]
    return f"{stage}-{h}"


def file_hash(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def _regions(src, names):
    """the text between `# >>> recipe: NAME` and `# <<< recipe: NAME` lines, for every NAME asked for (a scenario marks the steps that BUILD a stage)"""
    out = []
    for nm in names:
        body, inside = [], False
        for line in src.splitlines():
            t = line.strip()
            if t == f"# >>> recipe: {nm}":
                inside = True
            elif t == f"# <<< recipe: {nm}":
                inside = False
            elif inside:
                body.append(line)
        if not body:
            raise SystemExit(f"recipe: no region `{nm}` (# >>> recipe: {nm} ... # <<< recipe: {nm}) in the file")
        out.append("\n".join(body))
    return out


def recipe_hash(spec):
    """`file` = the whole file; `file::func+func` = only the source of those functions (the part of a scenario that BUILDS the base: an edit of the test
    steps does not make the base stale, an edit of the install recipe does); `file::@name+name` = only the marked regions of the file
    (`# >>> recipe: name` ... `# <<< recipe: name`): the steps of one stage of a chain (vmtest/imgchain.py). `a.py::f,g` is not a thing: give the
    files as separate recipe entries."""
    if "::" not in spec:
        return file_hash(spec)
    path, funcs = spec.split("::", 1)
    src = open(path).read()
    if funcs.startswith("@"):
        return hashlib.sha256("\n".join(_regions(src, funcs[1:].split("+"))).encode()).hexdigest()
    import ast
    want, parts = set(funcs.split("+")), []
    for node in ast.walk(ast.parse(src)):
        if isinstance(node, (ast.FunctionDef, ast.ClassDef)) and node.name in want:
            parts.append(ast.get_source_segment(src, node))
            want.discard(node.name)
    if want:
        raise SystemExit(f"recipe: {path} has no function {sorted(want)}")
    return hashlib.sha256("\n".join(parts).encode()).hexdigest()


def tree_hash(path):
    """a hash of every file below `path` (names and bytes, sorted): an input that is a directory of the repo (an ebuild and its files)"""
    h = hashlib.sha256()
    if os.path.isfile(path):
        return file_hash(path)
    for root, dirs, files in os.walk(path):
        dirs.sort()
        for f in sorted(files):
            fp = os.path.join(root, f)
            h.update(os.path.relpath(fp, path).encode())
            h.update(file_hash(fp).encode())
    return h.hexdigest()


def day_stamp(now=None, shift_h=3):
    """the day a package index belongs to: the UTC date, turning at 03:00 UTC, BEFORE the daily run (19:30 PST = 03:30 UTC) writes its images: a run after it
    finds the images of that run, a run before it the ones of the day before"""
    return time.strftime("%Y-%m-%d", time.gmtime((time.time() if now is None else now) - shift_h * 3600))


def key_for(stage, lineage, inputs):
    """the key `ensure` will use (a parent stage's key is an input of the next one, so it has to be known before anything is built)"""
    return key_of(stage, dict(inputs, lineage=lineage, stage=stage))


def url_identity(url, sha=""):
    """What identifies the published image: its pinned sha256, else the validators of the URL (ETag / Last-Modified / Content-Length of the final
    redirect target). None when the server gives nothing: the image is then not cached (a stale base is worse than a slow job)."""
    if sha:
        return "sha256:" + sha
    try:
        out = subprocess.run(["curl", "-sIL", "--max-time", "60", "--retry", "2", url], capture_output=True, text=True, timeout=180).stdout
    except Exception:
        return None
    blocks = [b for b in out.replace("\r", "").split("\n\n") if b.strip()]
    if not blocks:
        return None
    hdr = {}
    for line in blocks[-1].splitlines()[1:]:
        if ":" in line:
            k, v = line.split(":", 1)
            hdr[k.strip().lower()] = v.strip()
    parts = [hdr.get(k, "") for k in ("etag", "last-modified", "content-length")]
    if not any(parts[:2]):
        return None
    return "url:" + url + "|" + "|".join(parts)


def set_mode(path, name):
    """the private key of a stored base must be 0600: ssh ignores a key that others can read, and every machine started from a stored base then
    'was not reachable' (2026-12-31: run 73159, 4 cases x 108 min). A copy out of the store gets the default umask (0644) unless it is set here."""
    os.chmod(path, 0o600 if name == "key" else 0o644)


class Store:
    """One directory of images (`<key>.qcow2`, `<key>.<extra>`, `<key>.meta`, `locks/<key>.d`), reached either directly or through a docker volume.
    Every operation is a small `sh` script run with $C = the directory, so both backends behave the same."""

    def __init__(self, directory=None, volume=None):
        self.dir, self.volume = directory, volume

    # ---- the one primitive -------------------------------------------------------------------------
    def sh(self, script, *args, stdin=None, stdout=None, check=True):
        if self.dir:
            os.makedirs(self.dir, exist_ok=True)
            cmd = ["sh", "-c", script, "sh", *args]
            env = dict(os.environ, C=self.dir)
        else:
            # --log-driver none: docker would write every byte a container prints into its json log as well (a 23 GB image became a 94 GB log, 2026-12-29)
            cmd = ["docker", "run", "--rm", "--log-driver", "none"] + (["-i"] if stdin is not None else []) + \
                  ["-e", "C=/c", "-v", f"{self.volume}:/c", HELPER_IMAGE, "sh", "-c", script, "sh", *args]
            env = None
        p = subprocess.run(cmd, stdin=stdin, stdout=stdout if stdout is not None else subprocess.PIPE, stderr=subprocess.PIPE, env=env)
        if check and p.returncode != 0:
            raise RuntimeError(f"store command failed ({p.returncode}): {p.stderr.decode(errors='replace')[-300:]}")
        return p

    def usable(self):
        try:
            return self.sh("test -d $C || mkdir -p $C; mkdir -p $C/locks; echo ok", check=False).stdout.strip() == b"ok"
        except Exception:
            return False

    # ---- reading ------------------------------------------------------------------------------------
    def has(self, key):
        return self.sh('test -s "$C/$1.qcow2" && test -s "$C/$1.meta"', key, check=False).returncode == 0

    def meta(self, key):
        p = self.sh('cat "$C/$1.meta"', key, check=False)
        try:
            return json.loads(p.stdout)
        except Exception:
            return {}

    def get(self, key, out_dir, names=("qcow2",)):
        """copy the stored files into out_dir as `<key>.<name>`; returns {name: path}. Marks the entry as used (the age rule counts from the last use)."""
        os.makedirs(out_dir, exist_ok=True)
        got = {}
        for nm in names:
            dst = os.path.join(out_dir, f"{key}.{nm}")
            with open(dst + ".part", "wb") as f:
                p = self.sh('cat "$C/$1.$2"', key, nm, stdout=f, check=False)
            if p.returncode != 0:
                os.unlink(dst + ".part")
                if nm == "qcow2":
                    raise RuntimeError(f"{key}.{nm} is not in the store")
                continue
            os.rename(dst + ".part", dst)
            set_mode(dst, nm)
            got[nm] = dst
        self.sh('touch "$C/$1.qcow2" "$C/$1.meta"', key, check=False)
        return got

    def entries(self):
        """[{key, size, mtime, lineage}] of every complete entry"""
        p = self.sh('cd "$C" 2>/dev/null && for m in *.meta; do [ -s "$m" ] || continue; k=${m%.meta}; [ -s "$k.qcow2" ] || continue; '
                    'echo "$k $(du -ck "$k".* 2>/dev/null | tail -1 | cut -f1) $(stat -c %Y "$k.qcow2") $(tr -d "\\n" < "$m" | sed "s/ //g")"; done; true', check=False)
        out = []
        for line in p.stdout.decode(errors="replace").splitlines():
            try:
                k, size, mt, meta = line.split(" ", 3)
                out.append({"key": k, "size": int(size or 0) * 1024, "mtime": int(mt), "lineage": json.loads(meta).get("lineage", "")})
            except Exception:
                continue
        return out

    def free_bytes(self):
        p = self.sh('df -Pk "$C" | tail -1 | tr -s " " | cut -d" " -f4', check=False)
        try:
            return int(p.stdout.strip()) * 1024
        except Exception:
            return 0

    # ---- writing ------------------------------------------------------------------------------------
    def put(self, key, files, meta):
        """files: {name: local path}; 'qcow2' is required. The `.meta` goes in last: a reader that sees it has every file."""
        tag = f"{os.getpid()}.{int(time.time())}"
        for nm, path in files.items():
            with open(path, "rb") as f:
                self.sh('cat > "$C/$1.$2.part.$3" && mv "$C/$1.$2.part.$3" "$C/$1.$2"', key, nm, tag, stdin=f)
        body = json.dumps(dict(meta, key=key, created=int(time.time()), files=sorted(files)), sort_keys=True)
        self.sh('printf "%s" "$4" > "$C/$1.meta.part.$3" && mv "$C/$1.meta.part.$3" "$C/$1.meta"', key, "meta", tag, body)

    def delete(self, key):
        self.sh('rm -f "$C/$1".qcow2 "$C/$1".key "$C/$1".meta "$C/$1".qcow2.part.*', key, check=False)

    def prune(self, keep=(), max_gb=None, max_days=None, lineage=None, newest_key=None):
        """older keys of the lineage go; entries unused for max_days go; then oldest first until the total is under max_gb. `keep` is never removed."""
        max_gb = float(os.environ.get("VMT_IMG_MAX_GB", "16")) if max_gb is None else max_gb
        max_days = float(os.environ.get("VMT_IMG_MAX_DAYS", "4")) if max_days is None else max_days
        self.sh('find "$C" -maxdepth 1 -name "*.part.*" -mmin +1440 -delete; find "$C/locks" -maxdepth 1 -mindepth 1 -type d -mmin +1440 -exec rm -rf {} +', check=False)
        ents = sorted(self.entries(), key=lambda e: e["mtime"])
        now, gone = time.time(), []
        for e in list(ents):
            if e["key"] in keep:
                continue
            if (lineage and e["lineage"] == lineage and e["key"] != newest_key) or now - e["mtime"] > max_days * 86400:
                self.delete(e["key"]); ents.remove(e); gone.append(e["key"])
        while ents and sum(e["size"] for e in ents) > max_gb * 2**30:
            victim = next((e for e in ents if e["key"] not in keep), None)
            if not victim:
                break
            self.delete(victim["key"]); ents.remove(victim); gone.append(victim["key"])
        if gone:
            say("removed " + " ".join(gone))
        return gone

    # ---- the lock per key --------------------------------------------------------------------------
    def lock(self, key, wait_s=9000):
        return _Lock(self, key, wait_s)


class _Lock:
    def __init__(self, store, key, wait_s):
        self.s, self.key, self.wait_s, self.stop = store, key, wait_s, threading.Event()

    def __enter__(self):
        end = time.time() + self.wait_s
        me = f"{os.environ.get('GITHUB_RUN_ID', '0')}.{os.getpid()}"
        first = True
        while True:
            # mkdir is atomic. A heartbeat older than STALE_LOCK_S is a dead builder: take over (rm + mkdir; of two takers only one mkdir wins)
            p = self.s.sh('mkdir -p "$C/locks"; d="$C/locks/$1.d"; if mkdir "$d" 2>/dev/null; then echo "$2" > "$d/owner"; touch "$d/hb"; echo got; '
                          'elif [ -n "$(find "$d/hb" -mmin +$3 2>/dev/null)" ] || [ ! -e "$d/hb" -a -n "$(find "$d" -maxdepth 0 -mmin +$3)" ]; then rm -rf "$d"; echo stale; else echo busy; fi',
                          self.key, me, str(STALE_LOCK_S // 60), check=False)
            r = p.stdout.decode().strip()
            if r == "got":
                break
            if time.time() > end:
                raise TimeoutError(f"the lock of {self.key} is held by another job for more than {self.wait_s} s")
            if first:
                say(f"{self.key}: another job is building it, waiting")
                first = False
            time.sleep(0 if r == "stale" else float(os.environ.get("VMT_IMG_POLL_S", "20")))
        threading.Thread(target=self._beat, daemon=True).start()
        return self

    def _beat(self):
        while not self.stop.wait(HEARTBEAT_S):
            try:
                self.s.sh('touch "$C/locks/$1.d/hb"', self.key, check=False)
            except Exception:
                pass

    def __exit__(self, *a):
        self.stop.set()
        self.s.sh('rm -rf "$C/locks/$1.d"', self.key, check=False)


def default_store():
    d = os.environ.get("VMT_IMG_DIR")
    if d:
        return Store(directory=d)
    if shutil.which("docker") and subprocess.run(["docker", "info"], capture_output=True).returncode == 0:
        s = Store(volume=VOLUME)
        return s if s.usable() else None
    return None


def peer_fetch(key, out_dir, names):
    """try the neighbours / the hub (VMT_IMG_PEERS) before building; verifies the `.sha256` next to the file when it has one"""
    for base in os.environ.get("VMT_IMG_PEERS", "").split():
        try:
            got = {}
            for nm in names:
                dst = os.path.join(out_dir, f"{key}.{nm}")
                with urllib.request.urlopen(f"{base.rstrip('/')}/{key}.{nm}", timeout=60) as r, open(dst, "wb") as f:
                    shutil.copyfileobj(r, f, 1 << 20)
                set_mode(dst, nm)
                got[nm] = dst
            try:
                with urllib.request.urlopen(f"{base.rstrip('/')}/{key}.qcow2.sha256", timeout=30) as r:
                    want = r.read().decode().split()[0]
                if want != file_hash(got["qcow2"]):
                    raise RuntimeError("sha256 differs")
            except urllib.error.HTTPError:
                pass
            return got
        except Exception as e:
            say(f"{base}: no usable copy of {key} ({e})")
    return None


def ensure(stage, lineage, inputs, build, out_dir, names=("qcow2", "key"), fresh=None, store="default"):
    """-> ({name: path in out_dir}, how) with how in hit | peer | built | built-fresh | built-unstored.
    build(paths) must write every file in `paths` ({name: path}); it runs only when the image is not in the store (or on the daily run)."""
    fresh = bool(os.environ.get("VMT_IMG_FRESH")) if fresh is None else fresh
    st = default_store() if store == "default" else store
    key = key_for(stage, lineage, inputs)
    os.makedirs(out_dir, exist_ok=True)
    paths = {nm: os.path.join(out_dir, f"{key}.{nm}") for nm in names}
    t0 = time.time()

    def done(how, p=None):
        say(f"IMGSTORE stage={stage} lineage={lineage} key={key} result={how} seconds={time.time() - t0:.0f}")
        return (p or paths), how
    if st is None:
        say("no image store here (no docker, no VMT_IMG_DIR): building without saving")
        build(paths)
        return done("built-unstored")
    if not fresh:
        if st.has(key):
            return done("hit", st.get(key, out_dir, names))
        got = peer_fetch(key, out_dir, names)
        if got:
            return done("peer", got)
    else:
        say(f"{key}: the daily run walks the whole road from the image and writes the result")
    with st.lock(key):
        if not fresh and st.has(key):            # the other job finished while we waited
            return done("hit", st.get(key, out_dir, names))
        build(paths)
        miss = [nm for nm, p in paths.items() if not (os.path.exists(p) and os.path.getsize(p))]
        if miss:
            raise RuntimeError(f"the build did not write: {miss}")
        size = sum(os.path.getsize(p) for p in paths.values())
        keep = {key}
        st.prune(keep=keep, lineage=lineage, newest_key=key)        # room first: older keys of the lineage, old entries, the cap
        min_free = float(os.environ.get("VMT_IMG_MIN_FREE_GB", "40")) * 2**30
        if st.free_bytes() - size < min_free and st.free_bytes() != 0:
            say(f"not stored: {size >> 20} MB would leave {(st.free_bytes() - size) >> 30} GB free (< {min_free / 2**30:.0f} GB); this job runs from its own copy")
            return done("built-unstored")
        st.put(key, paths, {"lineage": lineage, "stage": stage, "inputs": inputs, "size": size})
        st.prune(keep=keep, lineage=lineage, newest_key=key)
        return done("built-fresh" if fresh else "built")


def export(a, paths):
    print("IMGSTORE_PATHS " + json.dumps(paths))
    if a.env_prefix and os.environ.get("GITHUB_ENV"):
        with open(os.environ["GITHUB_ENV"], "a") as f:
            f.write(f"{a.env_prefix}_DISK={paths['qcow2']}\n")
            if "key" in paths:
                f.write(f"{a.env_prefix}_KEY={paths['key']}\n")
    return 0


def main(argv=None):
    ap = argparse.ArgumentParser(prog="vmtest.imgstore")
    sub = ap.add_subparsers(dest="cmd", required=True)
    e = sub.add_parser("ensure")
    e.add_argument("--stage", required=True)
    e.add_argument("--lineage", required=True)
    e.add_argument("--id-url", default="")
    e.add_argument("--id-sha", default="")
    e.add_argument("--recipe", default="", help="comma separated files (or file::func+func) whose content is part of the key (the answer file recipe, the first-boot wait)")
    e.add_argument("--env-prefix", default="", help="append PREFIX_DISK and PREFIX_KEY (the paths of the base) to $GITHUB_ENV for the next steps")
    e.add_argument("--input", action="append", default=[], help="k=v more key inputs (stage C/D: the package index of the day)")
    e.add_argument("--out", required=True)
    e.add_argument("--files", default="qcow2,key")
    e.add_argument("cmd", nargs=argparse.REMAINDER)
    sub.add_parser("prune")
    sub.add_parser("list")
    a = ap.parse_args(argv)
    if a.cmd in ("prune", "list"):
        st = default_store()
        if st is None:
            say("no store here")
            return 0
        if a.cmd == "prune":
            st.prune()
        for x in sorted(st.entries(), key=lambda x: x["mtime"]):
            print(f"{x['key']} {x['size'] >> 20} MB {x['lineage']} {time.strftime('%F %T', time.gmtime(x['mtime']))}")
        print(f"free {st.free_bytes() >> 30} GB")
        return 0
    cmd = a.cmd[1:] if a.cmd and a.cmd[0] == "--" else a.cmd
    if not cmd:
        ap.error("give the build command after --")
    ident = url_identity(a.id_url, a.id_sha) if (a.id_url or a.id_sha) else "none"
    names = tuple(a.files.split(","))
    inputs = {"image": ident, "recipe": {f: recipe_hash(f) for f in a.recipe.split(",") if f}}
    inputs.update(dict(x.split("=", 1) for x in a.input))

    def build(paths):
        c = [x.replace("@DISK@", paths["qcow2"]).replace("@KEY@", paths.get("key", "")) for x in cmd]
        say("building: " + " ".join(c)[:300])
        subprocess.run(c, check=True)
    if ident is None:
        say("the image has no sha and the server gives no ETag/Last-Modified: not cached, building")
        os.makedirs(a.out, exist_ok=True)
        key = key_of(a.stage, {"uncached": time.time()})
        paths = {nm: os.path.join(a.out, f"{key}.{nm}") for nm in names}
        build(paths)
        return export(a, paths)
    paths, how = ensure(a.stage, a.lineage, inputs, build, a.out, names)
    return export(a, paths)


if __name__ == "__main__":
    sys.exit(main())

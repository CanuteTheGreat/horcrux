"""Vendored from rustinion 4a5c4278, scripts/ci/agent-memory-budget/openwrt_files.py.
Use content-addressed Forgejo copies and explicit upstream URLs. Verify before renaming.
"""
import tempfile
import hashlib
import os
import sys
import time
import urllib.request


STORE = "https://git.canutethegreat.com/api/packages/CanuteTheGreat/generic/ci-verified-inputs"
PINS = {
    "tmux": (
        "https://github.com/tmux/tmux/releases/download/3.8/tmux-3.8.tar.gz",
        "e79c699c7e949dccd0a4a125e17b8d1261e311b16979dbc8eb34542f3966d82e", 895926),
    "rustup-x86_64": (
        "https://static.rust-lang.org/rustup/archive/1.28.2/x86_64-unknown-linux-gnu/rustup-init",
        "20a06e644b0d9bd2fbdbfd52d42540bdde820ea7df86e92e533c073da0cdd43c", 20889000),
    "rustup-aarch64": (
        "https://static.rust-lang.org/rustup/archive/1.28.2/aarch64-unknown-linux-gnu/rustup-init",
        "e3853c5a252fca15252d07cb23a1bdd9377a8c6f3efa01531109281ae47f841c", 19321944),
    "tinycore": (
        "https://mirrors.dotsrc.org/tinycorelinux/17.x/x86/release/TinyCore-17.1.iso",
        "877f65d7e4fd2629ff06ebdd24dc982b50141fe3f8c8b0e7f01e089cec365357", 27262976),
    "android": (
        "https://dl.google.com/android/repository/commandlinetools-linux-11076708_latest.zip",
        "2d2d50857e4eb553af5a6dc3ad507a17adf43d115264b1afc116f95c92e5e258", 153607504),
    "zabbly": (
        "https://pkgs.zabbly.com/key.asc",
        "f1adb44fdf82083f983a392b5b406d34e473dce3d66a51de3118cdc1f51d3f87", 2460),
    "helm-amd64": (
        "https://get.helm.sh/helm-v4.3.1-linux-amd64.tar.gz",
        "0403a88ae20913d11b10a2467b50087721fea7581736da6b9d3992f5357fe54b", 20368240),
    "helm-arm64": (
        "https://get.helm.sh/helm-v4.3.1-linux-arm64.tar.gz",
        "8cf8f66ecbc252ac8f7f06cca68aba88508ddfde3a6a34feb1678ad1694b4f88", 17917453),
    "trunk": (
        "https://github.com/trunk-rs/trunk/releases/download/v0.21.14/trunk-x86_64-unknown-linux-gnu.tar.gz",
        "f2b4680cd239693a646a2795e4633c625328d7b2a044fbe749fa3a2fe9e7036b", 8134619),
}
TRIES = 3
EXIT_BAD_FILE = 3


def die(msg):
    print(msg, file=sys.stderr, flush=True)
    raise SystemExit(EXIT_BAD_FILE)


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for blk in iter(lambda: f.read(1 << 20), b""):
            h.update(blk)
    return h.hexdigest()


def problem(path, pin):
    """None when the file at path is exactly the pinned one, else a one-line reason."""
    if not os.path.exists(path):
        return "file is missing"
    size = os.path.getsize(path)
    got = sha256_file(path)
    if got == pin["sha256"] and size == pin["size"]:
        return None
    kind = "cut short" if size < pin["size"] else "not the pinned file"
    return f"sha256 {got} ({size} bytes) != pinned {pin['sha256']} ({pin['size']} bytes): {kind}"


def _download(url, dest):
    tmp = dest + ".part"
    # download-allow: ensure checks both SHA256 and byte count before publishing
    with urllib.request.urlopen(url, timeout=300) as resp, open(tmp, "wb") as out:
        while True:
            blk = resp.read(1 << 20)
            if not blk:
                break
            out.write(blk)
    os.replace(tmp, dest)


def ensure(pin, workdir, upstream, log=print):
    """-> path of the verified file in workdir (cached copy kept when it verifies). Exits 3 when no source gives the right bytes."""
    os.makedirs(workdir, exist_ok=True)
    dest = os.path.join(workdir, pin["file"])
    if os.path.exists(dest):
        why = problem(dest, pin)
        if why is None:
            log(f"{pin['file']}: cached copy verified ({pin['sha256'][:12]})")
            return dest
        log(f"{pin['file']}: cached copy rejected ({why}); fetching again")
        os.unlink(dest)
    pause = float(os.environ.get("FETCH_RETRY_PAUSE", "5"))
    sources = [("our package store", f"{STORE}/{pin['version']}/{pin['file']}"),
               ("upstream", upstream)]
    last = {}
    for label, url in sources:
        for n in range(1, TRIES + 1):
            try:
                _download(url, dest)
            except Exception as e:  # network fault, 404, cut connection (IncompleteRead)
                last[label] = f"download failed: {type(e).__name__}: {str(e)[:120]}"
                log(f"{pin['file']}: {label} try {n}/{TRIES}: {last[label]}")
            else:
                why = problem(dest, pin)
                if why is None:
                    log(f"{pin['file']}: from {label}, sha256 verified ({pin['sha256'][:12]})")
                    return dest
                last[label] = why
                log(f"{pin['file']}: {label} try {n}/{TRIES}: REJECTED, {why}")
                os.unlink(dest)
            if n < TRIES:
                time.sleep(pause * n)
    bad = [f"{k}: {v}" for k, v in last.items()]
    kind = "REJECTED" if any("sha256" in v for v in last.values()) else "UNAVAILABLE"
    die(f"CI FILE {kind}: {pin['file']} ({pin['version']}) could not be fetched with the pinned sha256 {pin['sha256']} "
        f"after {TRIES} tries from each source. " + " | ".join(bad) + ".")



if __name__ == "__main__":
    key, dest = sys.argv[1:]
    if key not in PINS:
        die(f"Unpinned CI input: {key}")
    url, sha, size = PINS[key]
    pin = {"file": key, "version": sha, "sha256": sha, "size": size}
    if problem(dest, pin) is not None:
        with tempfile.TemporaryDirectory(dir=os.path.dirname(os.path.abspath(dest))) as work:
            os.replace(ensure(pin, work, url), dest)

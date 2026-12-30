#!/usr/bin/env python3
"""make-bundles.py OUT_DIR: the update bundles of the nested net VM test, signed with throw-away keys made here (never the release key).
Writes trust.asc (the public key the host is pinned to in the test) and: good.hxub, wrongkey.hxub (signed by another key), tampered.hxub (a file byte
changed after signing), replay.hxub (older `created` than good), nosig.hxub (no signature), newer.hxub (good, newer than all), a.sha256 (hash of pkgs/a.gpkg.tar as the signed manifest states it).
Wire format: tools in crates/horcrux-netvm/src/bundle.rs (HXUB1, u32be manifest length, manifest, u16be signature length, signature, raw files)."""
import hashlib, json, os, struct, subprocess, sys, tempfile, time
out = os.path.abspath(sys.argv[1]); os.makedirs(out, exist_ok=True)
def key(home, uid):
    os.makedirs(home, mode=0o700, exist_ok=True)
    env = dict(os.environ, GNUPGHOME=home)
    subprocess.run(["gpg", "--batch", "--passphrase", "", "--quick-gen-key", uid, "ed25519", "sign", "never"], env=env, check=True, capture_output=True)
    return env
def sign(env, data):
    return subprocess.run(["gpg", "--batch", "--detach-sign"], input=data, env=env, check=True, capture_output=True).stdout
def pub(env):
    return subprocess.run(["gpg", "--batch", "--export", "--armor"], env=env, check=True, capture_output=True).stdout
def bundle(env, created, files, flip=False, nosig=False):
    entries = [{"name": n, "size": len(b), "sha256": hashlib.sha256(b).hexdigest()} for n, b in files]
    man = json.dumps({"version": 1, "channel": "binpkg", "created": created, "files": entries}, separators=(",", ":")).encode()
    sig = b"" if nosig else sign(env, man)
    bodies = [bytearray(b) for _, b in files]
    if flip: bodies[0][len(bodies[0]) // 2] ^= 0xFF
    return b"HXUB1\n" + struct.pack(">I", len(man)) + man + struct.pack(">H", len(sig)) + sig + b"".join(bytes(b) for b in bodies)
with tempfile.TemporaryDirectory() as t:
    a = key(os.path.join(t, "a"), "test release key <t@example.invalid>")
    b = key(os.path.join(t, "b"), "other key <o@example.invalid>")
    pkg = (b"gpkg-bytes-" + os.urandom(2048).hex().encode() + b"\n") * 4
    files = [("pkgs/a.gpkg.tar", pkg), ("Packages", b"CPV: app-misc/a-1\nSIZE: %d\n" % len(pkg))]
    now = int(time.time())
    open(os.path.join(out, "trust.asc"), "wb").write(pub(a))
    open(os.path.join(out, "good.hxub"), "wb").write(bundle(a, now, files))
    open(os.path.join(out, "wrongkey.hxub"), "wb").write(bundle(b, now + 5, files))
    open(os.path.join(out, "tampered.hxub"), "wb").write(bundle(a, now + 10, files, flip=True))
    open(os.path.join(out, "replay.hxub"), "wb").write(bundle(a, now - 1000, files))
    open(os.path.join(out, "nosig.hxub"), "wb").write(bundle(a, now + 15, files, nosig=True))   # no signature at all
    open(os.path.join(out, "newer.hxub"), "wb").write(bundle(a, now + 20, files))              # a good, NEWER bundle: accepted after all the refusals
    open(os.path.join(out, "a.sha256"), "w").write(hashlib.sha256(pkg).hexdigest() + "\n")
# The lab's update feed is https. The certificate is made here, the net VM image gets the certificate (public) as its only trusted root, the
# key stays with the L0 server (l1-run.py). curl in the net VM VERIFIES it: the feed is not trusted blindly even in the lab.
subprocess.run(["openssl", "req", "-x509", "-newkey", "ed25519", "-nodes", "-keyout", os.path.join(out, "lab-feed-key.pem"), "-out", os.path.join(out, "lab-feed-cert.pem"),
                "-days", "2", "-subj", "/CN=lab-feed", "-addext", "subjectAltName=IP:10.0.2.2"], check=True, capture_output=True)
print("bundles ->", out)

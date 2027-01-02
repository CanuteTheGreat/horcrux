#!/usr/bin/env python3
"""Refuse to publish a release whose signatures are not all good (ROADMAP row 8, docs/RELEASE-KEY.md).

    verify-release-signatures.py --tag vX.Y.Z [--repo DIR] [--pubkey FILE | --pubkey-ref REF]
                                 [--commit SHA] [--artifacts DIR_OR_FILE ...] [--no-tag | --tag-only]

Checks, all against ONE published key (default: keys/release-signing.asc of --repo; --pubkey-ref REF reads the same
path from a git ref, e.g. origin/main, so a tag cannot vouch for its own key):
  * the tag is an ANNOTATED tag object named exactly TAG (a signed tag cannot be re-used under another name), whose
    OpenPGP signature is valid, made by the published key (primary fingerprint, a signing subkey is fine);
  * every ISO (.iso), tarball (.tar.gz .tgz .tar.xz .tar.zst .tar.bz2 .zip), SBOM (.cdx.json .spdx.json) and checksum file (.sha256 .sha256sum
    SHA256SUMS ...) among the artifacts has a detached signature NAME.asc made by the same key, and a checksum file
    whose target file is present really matches it;
  * a missing, bad, foreign, expired or revoked signature, an expired or revoked key, or no artifact at all is a failure.
Exit 0 only when everything is good; every problem is printed as "FAIL: ..." and the exit status is 1 (2 = usage).
It only reads: a throw-away GNUPGHOME (removed by its exact name) holds the public key, nothing is uploaded or signed.
"""
import argparse, hashlib, os, re, shutil, subprocess, sys, tempfile

ART_RE = re.compile(r"(\.iso|\.cdx\.json|\.spdx\.json|\.tar\.(gz|xz|zst|bz2)|\.tgz|\.zip|\.sha256(sum)?|\.sha512(sum)?|(^|/)SHA(256|512)SUMS)$")
BAD = ("BADSIG", "EXPSIG", "EXPKEYSIG", "REVKEYSIG", "ERRSIG", "NO_PUBKEY", "NODATA", "KEYEXPIRED", "KEYREVOKED")


def run(cmd, env=None, inp=None):
    return subprocess.run(cmd, env=env, input=inp, stdout=subprocess.PIPE, stderr=subprocess.PIPE)


class Keyring:
    def __init__(self, pub_bytes):
        self.home = tempfile.mkdtemp(prefix="relverify.")
        os.chmod(self.home, 0o700)
        self.env = dict(os.environ, GNUPGHOME=self.home, LC_ALL="C")
        self.errors = []
        r = run(["gpg", "--batch", "--quiet", "--import"], self.env, pub_bytes)
        if r.returncode != 0:
            self.errors.append("cannot import the published key: " + r.stderr.decode(errors="replace").strip())
        out = run(["gpg", "--batch", "--with-colons", "--list-keys"], self.env).stdout.decode().splitlines()
        pubs = [l.split(":") for l in out if l.startswith("pub:")]
        fprs = [l.split(":")[9] for i, l in enumerate(out) if l.startswith("fpr:") and i and out[i - 1].startswith("pub:")]
        if len(pubs) != 1 or len(fprs) != 1:
            self.errors.append("the published key file must hold exactly one primary key, found %d" % len(pubs))
            self.fpr = ""
            return
        self.fpr = fprs[0]
        validity = pubs[0][1]
        if validity == "r":
            self.errors.append("the published key %s is REVOKED" % self.fpr)
        elif validity == "e":
            self.errors.append("the published key %s is EXPIRED" % self.fpr)

    def close(self):
        run(["gpgconf", "--homedir", self.home, "--kill", "all"])
        shutil.rmtree(self.home, ignore_errors=True)

    def check(self, sig_path, data_path, what):
        """Return None when SIG is a good signature of DATA by the published key, else the reason."""
        r = run(["gpg", "--batch", "--status-fd", "1", "--verify", sig_path, data_path], self.env)
        st = r.stdout.decode(errors="replace").splitlines()
        tokens = [l.split()[1] for l in st if l.startswith("[GNUPG:] ") and len(l.split()) > 1]
        for t in BAD:
            if t in tokens:
                return "%s: signature status %s" % (what, t)
        valid = [l.split() for l in st if l.startswith("[GNUPG:] VALIDSIG ")]
        if r.returncode != 0 or "GOODSIG" not in tokens or len(valid) != 1:
            return "%s: no good signature (%s)" % (what, r.stderr.decode(errors="replace").strip().splitlines()[-1:] or "gpg failed")
        if valid[0][-1] != self.fpr:
            return "%s: signed by %s, not by the published key %s" % (what, valid[0][-1], self.fpr)
        return None


def verify_tag(ring, repo, tag, commit):
    def git(*a):
        return run(["git", "-C", repo] + list(a))
    ref = "refs/tags/" + tag
    if git("rev-parse", "-q", "--verify", ref).returncode != 0:
        git("fetch", "-q", "--no-tags", "origin", "%s:%s" % (ref, ref))   # a shallow checkout may not have it
    if git("rev-parse", "-q", "--verify", ref).returncode != 0:
        return ["tag %s does not exist in %s" % (tag, repo)]
    if git("cat-file", "-t", ref).stdout.strip() != b"tag":
        return ["tag %s is a lightweight tag (not annotated, so it cannot be signed)" % tag]
    obj = git("cat-file", "tag", ref).stdout
    m = re.search(rb"^-----BEGIN PGP SIGNATURE-----$", obj, re.M)
    if not m:
        return ["tag %s is not signed" % tag]
    payload, sig = obj[:m.start()], obj[m.start():]
    named = re.search(rb"^tag (.*)$", payload, re.M)
    if not named or named.group(1).decode() != tag:
        return ["tag object says it is %r, not %r (a signed tag must not be renamed)" % (named and named.group(1).decode(), tag)]
    if commit:
        tgt = git("rev-parse", ref + "^{commit}").stdout.decode().strip()
        if tgt != commit:
            return ["tag %s points at %s, not at the commit being released (%s)" % (tag, tgt, commit)]
    d = tempfile.mkdtemp(prefix="reltag.")
    try:
        open(d + "/payload", "wb").write(payload)
        open(d + "/sig.asc", "wb").write(sig)
        why = ring.check(d + "/sig.asc", d + "/payload", "tag " + tag)
    finally:
        shutil.rmtree(d, ignore_errors=True)
    return [why] if why else []


def sha(path, algo):
    h = hashlib.new(algo)
    with open(path, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def verify_artifacts(ring, paths):
    files = []
    for p in paths:
        if os.path.isdir(p):
            for n in sorted(os.listdir(p)):
                fp = os.path.join(p, n)
                if os.path.isfile(fp) and ART_RE.search(n):
                    files.append(fp)
        elif os.path.isfile(p):
            files.append(p)
        else:
            return ["artifact %s does not exist" % p]
    if not files:
        return ["no ISO, tarball, SBOM or checksum file to verify: a release with nothing in it is not published"]
    errs = []
    for f in files:
        sig = f + ".asc"
        if not os.path.isfile(sig) or os.path.getsize(sig) == 0:
            errs.append("%s has no detached signature (%s)" % (os.path.basename(f), os.path.basename(sig)))
            continue
        why = ring.check(sig, f, os.path.basename(f))
        if why:
            errs.append(why)
            continue
        if re.search(r"\.sha(256|512)(sum)?$|SHA(256|512)SUMS$", f):   # the signed checksum must also match its file
            algo = "sha512" if "512" in os.path.basename(f) else "sha256"
            for line in open(f, errors="replace"):
                mm = re.match(r"^([0-9a-fA-F]{%d})\s+\*?(\S+)$" % (128 if algo == "sha512" else 64), line.strip())
                target = mm and os.path.join(os.path.dirname(f), os.path.basename(mm.group(2)))
                if mm and os.path.isfile(target) and sha(target, algo) != mm.group(1).lower():
                    errs.append("%s: %s does not match %s" % (os.path.basename(f), os.path.basename(target), algo))
        print("GOOD %s" % os.path.basename(f))
    return errs


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--tag", help="the release tag (vX.Y.Z)")
    ap.add_argument("--no-tag", action="store_true", help="check artifacts only")
    ap.add_argument("--tag-only", action="store_true", help="check the tag only (the artifacts do not exist yet)")
    ap.add_argument("--repo", default=os.getcwd())
    ap.add_argument("--pubkey")
    ap.add_argument("--pubkey-ref", help="read keys/release-signing.asc from this git ref instead of the work tree")
    ap.add_argument("--commit", help="the tag must point at this commit")
    ap.add_argument("--artifacts", nargs="*", default=[])
    a = ap.parse_args()
    if not a.tag and not a.no_tag:
        ap.error("give --tag (or --no-tag for artifacts only)")
    if a.pubkey_ref:
        r = run(["git", "-C", a.repo, "show", "%s:keys/release-signing.asc" % a.pubkey_ref])
        if r.returncode != 0:
            print("FAIL: cannot read keys/release-signing.asc from %s" % a.pubkey_ref)
            return 1
        pub = r.stdout
    else:
        try:
            pub = open(a.pubkey or os.path.join(a.repo, "keys", "release-signing.asc"), "rb").read()
        except OSError as e:
            print("FAIL: cannot read the published key: %s" % e)
            return 1
    ring = Keyring(pub)
    try:
        errs = list(ring.errors)
        if not errs:
            print("published key: %s" % ring.fpr)
            if a.tag and not a.no_tag:
                e = verify_tag(ring, a.repo, a.tag, a.commit)
                errs += e
                if not e:
                    print("GOOD tag %s" % a.tag)
            if a.artifacts or not a.tag_only:
                errs += verify_artifacts(ring, a.artifacts)
    finally:
        ring.close()
    for e in errs:
        print("FAIL: " + e)
    if not errs:
        print("release signatures OK")
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main())

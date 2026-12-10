#!/usr/bin/env python3
"""Tests for hx-packs.py: sparse image files in a tmpdir, no root, no loop devices.  Run: python3 -m unittest -v test_hx_packs"""
import contextlib, hashlib, importlib.util, io, json, os, shutil, subprocess, tempfile, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("hx_packs", os.path.join(HERE, "hx-packs.py"))
hx = importlib.util.module_from_spec(spec)
spec.loader.exec_module(hx)

MIB = 1 << 20


def slurp(path, n=-1, mode="rb"):
    with open(path, mode) as f:
        return f.read(n)


def sh(*cmd):
    return subprocess.run(cmd, check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True).stdout


def make_payload(root, n=3, break_pkg=None):
    off = os.path.join(root, "offline")
    os.makedirs(os.path.join(off, "binpkgs", "app-misc"))
    lines = ["ACCEPT_KEYWORDS: amd64", "PACKAGES: %d" % n, ""]
    for i in range(n):
        data = os.urandom(50000 + i)
        rel = "app-misc/pkg%d-1.gpkg.tar" % i
        with open(os.path.join(off, "binpkgs", rel), "wb") as f:
            f.write(data)
        lines += ["CPV: app-misc/pkg%d-1" % i, "PATH: " + rel, "SIZE: %d" % len(data), ""]
    with open(os.path.join(off, "binpkgs", "Packages"), "w") as f:
        f.write("\n".join(lines))
    with open(os.path.join(off, "gentoo.tar.xz"), "wb") as f:
        f.write(os.urandom(100000))
    with open(os.path.join(off, "manifest.json"), "w") as f:
        json.dump({"edition": "xfce"}, f)
    if break_pkg == "missing":
        os.remove(os.path.join(off, "binpkgs", "app-misc", "pkg1-1.gpkg.tar"))
    elif break_pkg == "size":
        with open(os.path.join(off, "binpkgs", "app-misc", "pkg1-1.gpkg.tar"), "ab") as f:
            f.write(b"x")
    return root


def make_image(path, total_mib=300, iso_mib=20, extra=None, mbr=False):
    """Hybrid-ISO-like stick: p1 'ISO9660' random filler, p2 'Appended2' ESP filler, then free space; the file is grown after
    partitioning so the backup GPT sits mid-disk, as after a dd of an ISO onto a bigger stick."""
    small = iso_mib + 8 + (12 if extra else 0)
    with open(path, "wb") as f:
        f.truncate(small * MIB)
    if mbr:
        subprocess.run(["sfdisk", "-q", path], input="label: dos\n,10M,L\n", text=True, check=True)
    else:
        sh("sgdisk", "-n", "1:2048:%d" % (iso_mib * 2048 - 1), "-t", "1:0700", "-c", "1:ISO9660",
           "-n", "2:%d:%d" % (iso_mib * 2048, iso_mib * 2048 + 8 * 2048 - 1 - 2048), "-t", "2:EF00", "-c", "2:Appended2", path)
        for name, args in (extra or []):
            sh("sgdisk", *args, path)
        with open(path, "r+b") as f:
            f.seek(0)
            f.write(os.urandom(440))                 # boot code in the MBR
            f.seek(2048 * 512)
            f.write(os.urandom((small - 1) * MIB))   # ISO + ESP region (stops short of the backup GPT)
    with open(path, "r+b") as f:
        f.truncate(total_mib * MIB)
    return path


def run_main(*argv):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = hx.main(list(argv))
    return rc, out.getvalue(), err.getvalue()


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="hxp-test-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.payload = make_payload(os.path.join(self.tmp, "payload"))
        self.bundle = os.path.join(self.tmp, "bundle")
        self.disk = os.path.join(self.tmp, "stick.img")

    def bundle_ok(self, payload=None):
        rc, out, err = run_main("make-bundle", "--payload", payload or self.payload, "--out", self.bundle,
                                "--iso-build-id", "test-1")
        self.assertEqual(rc, 0, err)

    def parts(self):
        return json.loads(sh("sfdisk", "--json", self.disk))["partitiontable"]["partitions"]

    def region_sha(self, nsectors):
        with open(self.disk, "rb") as f:
            return hashlib.sha256(f.read(nsectors * 512)).hexdigest()


class BundleTests(Base):
    def test_assembly(self):
        self.bundle_ok()
        for p in ("profile.toml", "PACKS.json", "PACKS.sha256", "offline/binpkgs/Packages", "offline/gentoo.tar.xz",
                  "offline/manifest.json", "offline/binpkgs/app-misc/pkg0-1.gpkg.tar"):
            self.assertTrue(os.path.exists(os.path.join(self.bundle, p)), p)
        prof = slurp(os.path.join(self.bundle, "profile.toml"), -1, "r")
        self.assertIn('dir = "bundle:offline"', prof)
        self.assertIn('layers = "auto"', prof)
        meta = json.loads(slurp(os.path.join(self.bundle, "PACKS.json")))
        self.assertEqual(meta["iso_build_id"], "test-1")
        self.assertTrue(all({"path", "size", "sha256"} <= set(f) for f in meta["files"]))
        # sha256sum -c compatible, covers everything but itself
        r = subprocess.run(["sha256sum", "-c", "--quiet", "PACKS.sha256"], cwd=self.bundle)
        self.assertEqual(r.returncode, 0)
        listed = hx.parse_sums(slurp(os.path.join(self.bundle, "PACKS.sha256"), -1, "r"))
        self.assertEqual(sorted(listed), hx.list_files(self.bundle))

    def test_atoms_and_custom_profile(self):
        atoms = os.path.join(self.tmp, "atoms.json")
        with open(atoms, "w") as f:
            json.dump({"nuc": ["app-misc/tmux"]}, f)
        prof = os.path.join(self.tmp, "p.toml")
        with open(prof, "w") as f:
            f.write('schema = 1\n[offline]\ndir = "bundle:offline"\n# mine\n')
        rc, _, err = run_main("make-bundle", "--payload", self.payload, "--out", self.bundle, "--profile", prof, "--atoms", atoms)
        self.assertEqual(rc, 0, err)
        self.assertIn("# mine", slurp(os.path.join(self.bundle, "profile.toml"), -1, "r"))
        self.assertEqual(json.loads(slurp(os.path.join(self.bundle, "PACKS.json")))["atoms"], {"nuc": ["app-misc/tmux"]})

    def test_missing_gpkg_refused(self):
        make_payload(os.path.join(self.tmp, "bad"), break_pkg="missing")
        rc, _, err = run_main("make-bundle", "--payload", os.path.join(self.tmp, "bad"), "--out", self.bundle)
        self.assertEqual(rc, 3)
        self.assertIn("REFUSED:", err)
        self.assertIn("pkg1-1.gpkg.tar", err)

    def test_size_mismatch_refused(self):
        make_payload(os.path.join(self.tmp, "bad"), break_pkg="size")
        rc, _, err = run_main("make-bundle", "--payload", os.path.join(self.tmp, "bad"), "--out", self.bundle)
        self.assertEqual(rc, 3)
        self.assertIn("Packages says", err)

    def test_no_packages_index_refused(self):
        os.remove(os.path.join(self.payload, "offline", "binpkgs", "Packages"))
        rc, _, err = run_main("make-bundle", "--payload", self.payload, "--out", self.bundle)
        self.assertEqual(rc, 3)
        self.assertIn("REFUSED:", err)

    def test_parse_packages_skips_header(self):
        e = hx.parse_packages("ACCEPT_KEYWORDS: x\nPACKAGES: 1\n\nCPV: a/b-1\nPATH: a/b-1.gpkg.tar\nSIZE: 5\n")
        self.assertEqual(len(e), 1)
        self.assertEqual(e[0]["SIZE"], "5")


class DiskTests(Base):
    def setUp(self):
        super().setUp()
        make_image(self.disk)
        self.bundle_ok()
        self.iso_sectors = 40 * 2048 // 2 * 2    # generous: everything before the first free MiB
        self.pre = {p["node"]: p for p in self.parts()}

    def add(self, *extra):
        return run_main("add", "--disk", self.disk, "--bundle", self.bundle, "--size-margin", "16", *extra)

    def partition_bytes(self, p):
        with open(self.disk, "rb") as f:
            f.seek(p["start"] * 512)
            return hashlib.sha256(f.read(p["size"] * 512)).hexdigest()

    def test_add_verify_and_iso_untouched(self):
        before = {n: self.partition_bytes(p) for n, p in self.pre.items()}
        lba0 = self.region_sha(1)
        rc, out, err = self.add()
        self.assertEqual(rc, 0, out + err)
        self.assertIn("VERIFY-OK 8 files", out)
        self.assertEqual(lba0, self.region_sha(1))
        post = {p["node"]: p for p in self.parts()}
        self.assertEqual(len(post), 3)
        for n, h in before.items():
            self.assertEqual(self.partition_bytes(post[n]), h, n)
            self.assertEqual(post[n]["start"], self.pre[n]["start"])
            self.assertEqual(post[n]["size"], self.pre[n]["size"])
        new = [p for p in post.values() if p["node"] not in self.pre][0]
        self.assertEqual(new["name"], "HORCRUX-PROFILE")
        self.assertEqual(new["start"] % 2048, 0)
        sh("sgdisk", "-v", self.disk)      # exits non-zero if the (relocated) backup GPT is not consistent
        # the label is found by plain blkid probing of the partition range
        label = sh("blkid", "-p", "-o", "value", "-s", "LABEL", "-O", str(new["start"] * 512), "-S", str(new["size"] * 512),
                   self.disk).strip()
        self.assertEqual(label, "HORCRUX-PROFILE")

    def test_iso_fingerprint_recorded_and_checked(self):
        pt = self.pre
        size = max(p["start"] + p["size"] for p in pt.values()) * 512
        fp = hx.iso_fingerprint(self.disk, size)
        rc, out, err = self.add("--iso-size", str(size), "--iso-sha256", fp)
        self.assertEqual(rc, 0, out + err)
        rc, out, _ = run_main("verify", "--disk", self.disk, "--iso-size", str(size), "--iso-sha256", "0" * 64)
        self.assertEqual(rc, 1)
        self.assertIn("VERIFY-FAIL ISO region", out)

    def test_dry_run_writes_nothing(self):
        h = hashlib.sha256(slurp(self.disk)).hexdigest()
        rc, out, _ = self.add("--dry-run")
        self.assertEqual(rc, 0)
        self.assertIn("dry-run", out)
        self.assertEqual(h, hashlib.sha256(slurp(self.disk)).hexdigest())

    def test_verify_fails_after_flipped_byte(self):
        rc, out, err = self.add()
        self.assertEqual(rc, 0, out + err)
        new = [p for p in self.parts() if p["name"] == "HORCRUX-PROFILE"][0]
        target = slurp(os.path.join(self.bundle, "offline", "gentoo.tar.xz"), 4096)
        with open(self.disk, "rb") as f:
            blob = f.read()
        base = new["start"] * 512
        idx = blob.index(target, base, base + new["size"] * 512)
        with open(self.disk, "r+b") as f:
            f.seek(idx + 10)
            b = f.read(1)
            f.seek(idx + 10)
            f.write(bytes([b[0] ^ 0xFF]))
        rc, out, _ = run_main("verify", "--disk", self.disk)
        self.assertEqual(rc, 1)
        self.assertIn("VERIFY-FAIL", out)
        self.assertIn("gentoo.tar.xz", out)

    def test_second_add_replaces_in_place(self):
        self.assertEqual(self.add()[0], 0)
        first = [p for p in self.parts() if p["name"] == "HORCRUX-PROFILE"][0]
        self.assertEqual(self.add()[0], 0)
        parts = self.parts()
        self.assertEqual(len(parts), 3)
        second = [p for p in parts if p["name"] == "HORCRUX-PROFILE"][0]
        self.assertEqual((first["node"].split(".")[-1][-1], first["start"]), (second["node"][-1], second["start"]))
        rc, out, _ = run_main("verify", "--disk", self.disk)
        self.assertEqual(rc, 0, out)

    def test_fill_takes_remaining_space(self):
        rc, out, err = self.add("--fill")
        self.assertEqual(rc, 0, out + err)
        new = [p for p in self.parts() if p["name"] == "HORCRUX-PROFILE"][0]
        self.assertGreater(new["size"] * 512, 200 * MIB)
        self.assertIn("VERIFY-OK", out)

    def test_refuse_no_space(self):
        rc, _, err = run_main("add", "--disk", self.disk, "--bundle", self.bundle, "--size-margin", "5000")
        self.assertEqual(rc, 3)
        self.assertIn("REFUSED: not enough space", err)
        self.assertEqual(len(self.parts()), 2)

    def test_refuse_mbr(self):
        mbr = os.path.join(self.tmp, "mbr.img")
        make_image(mbr, mbr=True)
        rc, _, err = run_main("add", "--disk", mbr, "--bundle", self.bundle)
        self.assertEqual(rc, 3)
        self.assertIn("REFUSED: ", err)
        self.assertIn("not a GPT", err)

    def test_refuse_foreign_label(self):
        img = os.path.join(self.tmp, "foreign.img")
        make_image(img, extra=[("x", ["-n", "3:%d:+8M" % (28 * 2048), "-c", "3:data"])])
        start = [p for p in json.loads(sh("sfdisk", "--json", img))["partitiontable"]["partitions"] if p["name"] == "data"][0]["start"]
        sh("mke2fs", "-q", "-F", "-t", "ext4", "-L", "MYDATA", "-E", "offset=%d" % (start * 512), img, "4096k")
        before = hashlib.sha256(slurp(img)).hexdigest()
        rc, _, err = run_main("add", "--disk", img, "--bundle", self.bundle)
        self.assertEqual(rc, 3)
        self.assertIn("REFUSED: ", err)
        self.assertIn("MYDATA", err)
        self.assertEqual(before, hashlib.sha256(slurp(img)).hexdigest())

    def test_refuse_no_iso_partition(self):
        img = os.path.join(self.tmp, "noiso.img")
        with open(img, "wb") as f:
            f.truncate(100 * MIB)
        sh("sgdisk", "-n", "1:2048:+8M", "-c", "1:EFIBOOT", img)
        rc, _, err = run_main("add", "--disk", img, "--bundle", self.bundle)
        self.assertEqual(rc, 3)
        self.assertIn("no ISO partition", err)

    def test_refuse_bad_bundle(self):
        with open(os.path.join(self.bundle, "offline", "gentoo.tar.xz"), "ab") as f:
            f.write(b"tamper")
        os.chmod(os.path.join(self.bundle, "offline", "gentoo.tar.xz"), 0o644)
        rc, _, err = self.add()
        self.assertEqual(rc, 3)
        self.assertIn("bundle failed validation", err)

    def test_refuse_device_paths(self):
        for p in ("/dev/sda", "/dev/null", "/dev/disk/by-uuid/x", "/nonexistent.img"):
            rc, _, err = run_main("add", "--disk", p, "--bundle", self.bundle)
            self.assertEqual(rc, 3, p)
            self.assertIn("REFUSED:", err)

    def test_refuse_by_id_not_removable(self):
        # a by-id style link to a non-removable disk must be refused (needs root for the real check, so stub the sysfs reads)
        link = "/dev/disk/by-id"
        if not os.path.isdir(link):
            self.skipTest("no /dev/disk/by-id")
        names = [n for n in os.listdir(link)]
        if not names:
            self.skipTest("no by-id links")
        old_euid, old_sys = hx.os.geteuid, hx.sysfs
        try:
            hx.os.geteuid = lambda: 0
            hx.sysfs = lambda name, attr: "0" if attr == "removable" else None
            for n in names:
                real = os.path.basename(os.path.realpath(os.path.join(link, n)))
                if not hx.re.fullmatch(r"sd[a-z]{1,2}", real):
                    continue
                with self.assertRaises(hx.Refused):
                    hx.resolve_target(os.path.join(link, n))
                return
            self.skipTest("no sdX by-id link")
        finally:
            hx.os.geteuid, hx.sysfs = old_euid, old_sys

    def test_remove(self):
        self.assertEqual(self.add()[0], 0)
        new = [p for p in self.parts() if p["name"] == "HORCRUX-PROFILE"][0]
        pre_hash = {n: self.partition_bytes(p) for n, p in self.pre.items()}
        rc, out, err = run_main("remove", "--disk", self.disk)
        self.assertEqual(rc, 0, out + err)
        post = {p["node"]: p for p in self.parts()}
        self.assertEqual(set(post), set(self.pre))
        for n, h in pre_hash.items():
            self.assertEqual(self.partition_bytes(post[n]), h)
        with open(self.disk, "rb") as f:
            f.seek(new["start"] * 512)
            self.assertEqual(f.read(MIB), b"\0" * MIB)
        rc, out, _ = run_main("verify", "--disk", self.disk)
        self.assertEqual(rc, 1)
        self.assertIn("VERIFY-FAIL", out)

    def test_remove_refuses_when_not_ours(self):
        rc, _, err = run_main("remove", "--disk", self.disk)
        self.assertEqual(rc, 3)
        self.assertIn("REFUSED:", err)

    def test_plan_add_unit(self):
        tab = hx.read_table(hx.Target(self.disk, False, self.disk))
        plan = hx.plan_add(tab, os.path.getsize(self.disk), 10 * MIB, 16, False)
        self.assertEqual(plan["start"] % 2048, 0)
        self.assertEqual(plan["size"] * 512, 26 * MIB)
        self.assertGreater(plan["start"], max(p.end for p in tab.parts) + 33)


if __name__ == "__main__":
    unittest.main()

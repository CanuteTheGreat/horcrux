#!/usr/bin/env python3
"""hx-packs: put an offline-packs bundle on an existing Horcrux install stick (or a whole-disk image file).

  hx-packs.py make-bundle --payload DIR --out BUNDLEDIR [--profile profile.toml] [--iso-build-id ID] [--atoms atoms.json]
  hx-packs.py add    --disk TARGET --bundle BUNDLEDIR [--size-margin MiB | --fill] [--dry-run] [--iso-size N --iso-sha256 H]
  hx-packs.py verify --disk TARGET [--iso-size N --iso-sha256 H]
  hx-packs.py remove --disk TARGET
  hx-packs.py iso-hash FILE            (fingerprint of an ISO/stick image that survives the GPT edit, see below)

TARGET is a whole-disk image file or a /dev/disk/by-id/ link to a whole removable USB disk (same guard as
tools/answer-stick/write-stick.sh).  The only things ever changed on the target: the GPT (new HORCRUX-PROFILE entry; backup header
moved to the disk end) and the bytes of the HORCRUX-PROFILE partition.  Every other partition and LBA 0 are hashed before and
after; any difference is a hard failure.  The primary GPT (LBA 1..33) necessarily changes, so the ISO fingerprint masks it.
Exit codes: 0 ok, 1 failure/VERIFY-FAIL, 3 REFUSED.
"""
import argparse, datetime, hashlib, json, os, re, shutil, subprocess, sys, tempfile

VERSION = "1"
LABEL = "HORCRUX-PROFILE"
ALLOWED_LABELS = ("HORCRUX_LIVE", "HORCRUX-ANSWERS", "HORCRUX-PROFILE", "EFIBOOT", "ISO9660")
HYBRID_NAMES = ("ISO9660", "Appended2", "Gap1")      # GPT names xorriso gives the hybrid-ISO partitions
MAX_BYTES = 128 * 1000 * 1000 * 1000
MIB = 1 << 20
ALIGN = 2048                                          # sectors of 512 B = 1 MiB (scaled by sector size below)
GPT_RESERVE = 34                                      # sectors: backup GPT at the disk end; also kept free after the last partition
LINUX_FS = "8300"
CHUNK = 4 * MIB


class Refused(Exception):
    pass


class Failed(Exception):
    pass


def run(cmd, check=True, **kw):
    r = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, **kw)
    if check and r.returncode != 0:
        raise Failed("%s failed (rc=%d): %s" % (cmd[0], r.returncode, (r.stderr or r.stdout).strip()[:500]))
    return r


# ----------------------------------------------------------------------------- hashing

def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for b in iter(lambda: f.read(CHUNK), b""):
            h.update(b)
    return h.hexdigest()


def sha256_ranges(path, ranges):
    """sha256 over the concatenation of (offset, length) byte ranges of path."""
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for off, length in ranges:
            f.seek(off)
            while length > 0:
                b = f.read(min(CHUNK, length))
                if not b:
                    raise Failed("short read at %d of %s" % (off, path))
                h.update(b)
                length -= len(b)
    return h.hexdigest()


def iso_fingerprint(path, size, ss=512):
    """sha256 of the first `size` bytes with LBA 1..33 (the primary GPT, rewritten by any partition add) masked out."""
    return sha256_ranges(path, [(0, ss), (34 * ss, max(0, size - 34 * ss))])


# ----------------------------------------------------------------------------- Packages index / bundle

def parse_packages(text):
    """Entries of a Gentoo binpkg Packages index (the header block, which has no CPV, is skipped)."""
    out = []
    for block in re.split(r"\n\s*\n", text):
        d = {}
        for line in block.splitlines():
            if ": " in line:
                k, v = line.split(": ", 1)
                d[k.strip()] = v.strip()
        if "CPV" in d:
            out.append(d)
    return out


def index_problems(text, base, lookup):
    """Every PATH of the Packages index text must exist with SIZE bytes; lookup(relpath) -> size or None."""
    problems = []
    for e in parse_packages(text):
        rel = e.get("PATH") or (e["CPV"] + ".tbz2")
        size = lookup(os.path.join(base, rel))
        if size is None:
            problems.append("%s listed in Packages but missing" % rel)
        elif "SIZE" in e and str(size) != e["SIZE"]:
            problems.append("%s has %d bytes, Packages says %s" % (rel, size, e["SIZE"]))
    return problems


def package_problems(root):
    """Problems of an offline dir on disk (root/binpkgs/Packages and the files it lists)."""
    idx = os.path.join(root, "binpkgs", "Packages")
    if not os.path.isfile(idx):
        return ["binpkgs/Packages is missing"]
    with open(idx, errors="replace") as f:
        text = f.read()

    def lookup(rel):
        p = os.path.join(root, rel)
        return os.path.getsize(p) if os.path.isfile(p) else None
    return index_problems(text, "binpkgs", lookup)


def validate_payload(payload):
    off = os.path.join(payload, "offline")
    src = off if os.path.isdir(off) else payload
    problems = package_problems(src)
    warns = [("offline/%s missing (the installer needs it for a fully offline install)" % n)
             for n in ("gentoo.tar.xz", "manifest.json") if not os.path.isfile(os.path.join(src, n))]
    mf = os.path.join(src, "manifest.json")
    if os.path.isfile(mf):
        try:
            with open(mf) as f:
                json.load(f)
        except ValueError as e:
            problems.append("manifest.json is not valid JSON: %s" % e)
    return src, problems, warns


def link_or_copy(src, dst):
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    try:
        os.link(src, dst)
    except OSError:
        shutil.copy2(src, dst)


def copy_tree(src, dst):
    for d, _dirs, files in os.walk(src):
        for n in files:
            s = os.path.join(d, n)
            if os.path.islink(s):
                raise Refused("symlink in payload: %s" % s)
            link_or_copy(s, os.path.join(dst, os.path.relpath(s, src)))


DEFAULT_PROFILE = ('schema = 1\n\n[machine]\nhostname = "horcrux"\nedition = "xfce"\n\n[hardware]\nlayers = "auto"\n\n'
                   '[offline]\ndir = "bundle:offline"\n')


def list_files(root, skip=("PACKS.sha256",)):
    out = []
    for d, _dirs, files in os.walk(root):
        for n in files:
            rel = os.path.relpath(os.path.join(d, n), root)
            if rel not in skip:
                if "\n" in rel:
                    raise Refused("file name with a newline: %r" % rel)
                out.append(rel)
    return sorted(out)


def make_bundle(payload, out, profile=None, iso_build_id=None, atoms=None):
    src, problems, warns = validate_payload(payload)
    if problems:
        raise Refused("payload failed validation: " + "; ".join(problems[:10]))
    if os.path.exists(out) and os.listdir(out):
        raise Refused("%s exists and is not empty" % out)
    os.makedirs(out, exist_ok=True)
    for n in ("binpkgs", "gentoo.tar.xz", "manifest.json"):
        s = os.path.join(src, n)
        if os.path.isdir(s):
            copy_tree(s, os.path.join(out, "offline", n))
        elif os.path.isfile(s):
            link_or_copy(s, os.path.join(out, "offline", n))
    if profile:
        shutil.copyfile(profile, os.path.join(out, "profile.toml"))
    else:
        with open(os.path.join(out, "profile.toml"), "w") as f:
            f.write(DEFAULT_PROFILE)
    with open(os.path.join(out, "profile.toml")) as f:
        if "bundle:offline" not in f.read():
            warns.append("profile.toml has no [offline] dir = \"bundle:offline\": the installer will not use the packs")
    meta = {"tool": "hx-packs", "version": VERSION,
            "created": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "iso_build_id": iso_build_id, "files": []}
    if atoms:
        with open(atoms) as f:
            meta["atoms"] = json.load(f)
    for rel in list_files(out, skip=("PACKS.sha256", "PACKS.json")):
        p = os.path.join(out, rel)
        meta["files"].append({"path": rel, "size": os.path.getsize(p), "sha256": sha256_file(p)})
    with open(os.path.join(out, "PACKS.json"), "w") as f:
        json.dump(meta, f, indent=1, sort_keys=True)
        f.write("\n")
    with open(os.path.join(out, "PACKS.sha256"), "w") as f:
        for rel in list_files(out):
            f.write("%s  %s\n" % (sha256_file(os.path.join(out, rel)), rel))
    return meta, warns


def bundle_bytes(bundle):
    """Upper estimate of the ext4 space the bundle needs (4 KiB blocks, directories, 5 % + 32 MiB metadata/journal)."""
    total = 0
    for d, dirs, files in os.walk(bundle):
        total += 4096 * (1 + len(dirs))
        for n in files:
            total += -(-os.path.getsize(os.path.join(d, n)) // 4096) * 4096
    return total + total // 20 + 32 * MIB


def check_bundle(bundle):
    """Re-validate an assembled bundle directory (PACKS.sha256 + Packages); returns problems."""
    problems = []
    sums = os.path.join(bundle, "PACKS.sha256")
    if not os.path.isfile(sums):
        return ["PACKS.sha256 missing: not a hx-packs bundle"]
    with open(sums) as f:
        listed = parse_sums(f.read())
    for rel in list_files(bundle):
        if rel not in listed:
            problems.append("%s not in PACKS.sha256" % rel)
    for rel, want in listed.items():
        p = os.path.join(bundle, rel)
        if not os.path.isfile(p):
            problems.append("%s listed but missing" % rel)
        elif sha256_file(p) != want:
            problems.append("%s checksum mismatch" % rel)
    if not os.path.isfile(os.path.join(bundle, "profile.toml")):
        problems.append("profile.toml missing")
    return problems + package_problems(os.path.join(bundle, "offline"))


def parse_sums(text):
    out = {}
    for line in text.splitlines():
        m = re.match(r"^([0-9a-f]{64}) [ *](.+)$", line)
        if m:
            out[m.group(2)] = m.group(1)
    return out


# ----------------------------------------------------------------------------- target / guard

class Target:
    def __init__(self, path, is_dev, real):
        self.path, self.is_dev, self.real = path, is_dev, real

    def size(self):
        fd = os.open(self.real, os.O_RDONLY)
        try:
            return os.lseek(fd, 0, os.SEEK_END)
        finally:
            os.close(fd)


def sysfs(name, attr):
    try:
        with open("/sys/class/block/%s/%s" % (name, attr)) as f:
            return f.read().strip()
    except OSError:
        return None


def resolve_target(path):
    """Path rules only (no content check): image file, or /dev/disk/by-id/ whole removable USB disk <= 128 GB."""
    if path.startswith("/dev/"):
        if not path.startswith("/dev/disk/by-id/"):
            raise Refused("%s is not a /dev/disk/by-id/ path" % path)
        if not os.path.islink(path):
            raise Refused("%s does not exist" % path)
        if os.geteuid() != 0:
            raise Refused("a device target needs root")
        real = os.path.realpath(path)
        name = os.path.basename(real)
        if not re.fullmatch(r"sd[a-z]{1,2}", name):
            raise Refused("%s is not a whole SCSI/USB disk (sdX)" % real)
        if sysfs(name, "partition") is not None:
            raise Refused("%s is a partition" % real)
        if sysfs(name, "removable") != "1":
            raise Refused("%s is not removable (RM=0)" % real)
        tran = run(["lsblk", "-dno", "TRAN", real], check=False).stdout.strip()
        if tran != "usb":
            raise Refused("%s is not on the USB transport" % real)
        t = Target(path, True, real)
        size = t.size()
        if not 0 < size <= MAX_BYTES:
            raise Refused("%s size %d is not within 1..128 GB" % (real, size))
        with open("/proc/mounts") as f:
            if any(l.split()[0].startswith(real) for l in f):
                raise Refused("%s has mounted partitions: unmount them first" % real)
        return t
    if not os.path.isfile(path):
        raise Refused("%s is not a regular file or a /dev/disk/by-id/ link" % path)
    return Target(path, False, path)


def dev_arg(t, off=None):
    """e2fsprogs/blkid device argument for the byte offset `off` of the target."""
    return t.real if off is None else "%s?offset=%d" % (t.real, off)


class Part:
    def __init__(self, num, start, size, ptype, name, uuid):
        self.num, self.start, self.size, self.ptype, self.name, self.uuid = num, start, size, ptype, name, uuid
        self.label = self.fstype = ""

    @property
    def end(self):          # exclusive, sectors
        return self.start + self.size

    def key(self):
        return (self.num, self.start, self.size, self.ptype, self.name, self.uuid)


class Table:
    def __init__(self, label, ss, parts):
        self.label, self.ss, self.parts = label, ss, parts


def read_table(t):
    r = run(["sfdisk", "--json", t.real], check=False)
    if r.returncode != 0 or not r.stdout.strip():
        return Table(None, 512, [])
    pt = json.loads(r.stdout)["partitiontable"]
    ss = int(pt.get("sectorsize", 512))
    parts = []
    for p in pt.get("partitions", []):
        parts.append(Part(int(re.search(r"(\d+)$", p["node"]).group(1)), int(p["start"]), int(p["size"]),
                          p.get("type", ""), p.get("name", ""), p.get("uuid", "")))
    return Table(pt.get("label"), ss, parts)


def probe(t, p, ss):
    r = run(["blkid", "-p", "-O", str(p.start * ss), "-S", str(p.size * ss), "-o", "export", t.real], check=False)
    kv = dict(l.split("=", 1) for l in r.stdout.splitlines() if "=" in l)
    p.fstype, p.label = kv.get("TYPE", ""), kv.get("LABEL", "")


def partition_is_ours(p):
    return p.label == LABEL or p.name == LABEL


def check_layout(t, tab):
    """Refuse anything that is not a GPT carrying only our partitions (and at least one ISO partition)."""
    if tab.label != "gpt":
        raise Refused("%s has %s, not a GPT: this is not a Horcrux install stick" % (t.path, tab.label or "no partition table"))
    for p in tab.parts:
        probe(t, p, tab.ss)
        ok = p.name in HYBRID_NAMES or p.label in ALLOWED_LABELS or p.name in ALLOWED_LABELS
        if p.label and p.label not in ALLOWED_LABELS and p.name not in HYBRID_NAMES:
            ok = False
        if not ok:
            raise Refused("partition %d (name '%s') holds %s labelled '%s': not one of ours (%s)"
                          % (p.num, p.name, p.fstype or "unknown data", p.label, " ".join(ALLOWED_LABELS)))
    if not any(p.name == "ISO9660" or p.fstype == "iso9660" or p.label == "HORCRUX_LIVE" for p in tab.parts):
        raise Refused("no ISO partition on %s: write the Horcrux ISO to the stick first" % t.path)
    if sum(1 for p in tab.parts if partition_is_ours(p)) > 1:
        raise Refused("more than one %s partition" % LABEL)
    if t.is_dev:
        r = run(["blkid", "-p", "-o", "export", t.real], check=False).stdout
        kv = dict(l.split("=", 1) for l in r.splitlines() if "=" in l)
        if kv.get("TYPE") not in (None, "iso9660"):
            raise Refused("%s holds a whole-disk %s file system" % (t.real, kv.get("TYPE")))


# ----------------------------------------------------------------------------- planning

def align_up(n, a):
    return -(-n // a) * a


def plan_add(tab, disk_bytes, need_bytes, margin_mib, fill):
    """Decide the new partition: returns dict(num, start, size, replace) in sectors; raises Refused when it does not fit."""
    ss = tab.ss
    al = MIB // ss
    total = disk_bytes // ss
    limit = ((total - GPT_RESERVE + 1) // al) * al            # exclusive end, aligned down, backup GPT stays free
    ours = [p for p in tab.parts if partition_is_ours(p)]
    others = [p for p in tab.parts if not partition_is_ours(p)]
    want = align_up(need_bytes + margin_mib * MIB, MIB) // ss
    if ours:
        old = ours[0]
        last = all(old.start > p.start for p in others) and old.end >= max([p.end for p in others] + [0])
        start = old.start
        if last:
            size = (limit - start) if fill else want
            if size > limit - start:
                raise Refused("not enough space: the bundle needs %d MiB, the disk has %d MiB from the old %s partition"
                              % (want * ss // MIB, (limit - start) * ss // MIB, LABEL))
        else:
            gap_end = min([p.start for p in others if p.start > old.start] + [limit])
            if want > gap_end - start:
                raise Refused("not enough space: %s is not the last partition and its slot is %d MiB, the bundle needs %d MiB"
                              % (LABEL, (gap_end - start) * ss // MIB, want * ss // MIB))
            size = gap_end - start if fill else want
        return {"num": old.num, "start": start, "size": size, "replace": old.num}
    # the stale backup GPT of the ISO image lives right after its last partition: keep 34 sectors clear, then align
    start = align_up(max(p.end for p in others) + GPT_RESERVE, al)
    free = limit - start
    if free < want:
        raise Refused("not enough space: the bundle needs %d MiB, %d MiB are free after the last partition"
                      % (want * ss // MIB, max(0, free) * ss // MIB))
    num = next(n for n in range(1, 129) if n not in {p.num for p in tab.parts})
    return {"num": num, "start": start, "size": free if fill else want, "replace": None}


def snapshot(t, tab):
    """sha256 of every partition that is not ours, plus LBA 0."""
    ss = tab.ss
    snap = {"lba0": sha256_ranges(t.real, [(0, ss)])}
    for p in tab.parts:
        if not partition_is_ours(p):
            snap[p.num] = (p.key(), sha256_ranges(t.real, [(p.start * ss, p.size * ss)]))
    return snap


def compare_snapshots(before, after):
    bad = []
    for k, v in before.items():
        if after.get(k) != v:
            bad.append("LBA 0" if k == "lba0" else "partition %d" % k)
    return bad


# ----------------------------------------------------------------------------- write

def dd_to(src, t, offset, length):
    cmd = ["dd", "if=" + src, "of=" + t.real, "bs=1M", "oflag=seek_bytes", "seek=%d" % offset, "conv=notrunc,fsync",
           "status=none", "count=%d" % (length // MIB), "iflag=fullblock"]
    if t.is_dev:
        cmd[cmd.index("oflag=seek_bytes")] = "oflag=seek_bytes,direct"
    run(cmd)


def readback_sha(t, offset, length):
    cmd = ["dd", "if=" + t.real, "bs=1M", "iflag=skip_bytes,count_bytes,fullblock" + (",direct" if t.is_dev else ""),
           "skip=%d" % offset, "count=%d" % length, "status=none"]
    h = hashlib.sha256()
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE)
    for b in iter(lambda: p.stdout.read(CHUNK), b""):
        h.update(b)
    if p.wait() != 0:
        raise Failed("dd read-back failed")
    return h.hexdigest()


MKE2FS = ["mke2fs", "-q", "-F", "-t", "ext4", "-m", "0", "-L", LABEL]


def build_fs_image(bundle, size_bytes, tmpdir):
    img = os.path.join(tmpdir, "profile.ext4")
    with open(img, "wb") as f:
        f.truncate(size_bytes)
    run(MKE2FS + ["-d", bundle, img])
    return img


def mke2fs_in_place(bundle, t, offset, size_bytes):
    run(MKE2FS + ["-d", bundle, "-E", "offset=%d,lazy_itable_init=1,nodiscard" % offset, t.real, "%dk" % (size_bytes // 1024)])


def settle(t):
    if t.is_dev:
        run(["partprobe", t.real], check=False)
        run(["udevadm", "settle"], check=False)


def do_add(args, out=print):
    t = resolve_target(args.disk)
    bundle = args.bundle
    problems = check_bundle(bundle)
    if problems:
        raise Refused("bundle failed validation: " + "; ".join(problems[:10]))
    tab = read_table(t)
    check_layout(t, tab)
    ss = tab.ss
    plan = plan_add(tab, t.size(), bundle_bytes(bundle), args.size_margin, args.fill)
    off, size = plan["start"] * ss, plan["size"] * ss
    out("plan: partition %d %s at %d MiB, %d MiB%s" % (plan["num"], LABEL, off // MIB, size // MIB,
                                                    " (replaces the existing one)" if plan["replace"] else ""))
    if args.dry_run:
        out("dry-run: nothing written")
        return 0
    with tempfile.TemporaryDirectory(prefix="hx-packs-", dir=args.tmpdir) as tmp:
        img = None if args.fill else build_fs_image(bundle, size, tmp)
        before = snapshot(t, tab)
        lba0 = open(t.real, "rb").read(ss)
        run(["sgdisk", "-e", t.real])
        cmd = ["sgdisk"] + (["-d", str(plan["replace"])] if plan["replace"] else []) + [
            "-n", "%d:%d:%d" % (plan["num"], plan["start"], plan["start"] + plan["size"] - 1),
            "-t", "%d:%s" % (plan["num"], LINUX_FS), "-c", "%d:%s" % (plan["num"], LABEL), t.real]
        run(cmd)
        with open(t.real, "r+b") as f:                       # sgdisk may rewrite a hybrid MBR: LBA 0 must stay byte-identical
            if f.read(ss) != lba0:
                f.seek(0)
                f.write(lba0)
                f.flush()
                os.fsync(f.fileno())
                out("note: LBA 0 was rewritten by sgdisk and has been restored")
        settle(t)
        if args.fill:
            mke2fs_in_place(bundle, t, off, size)
        else:
            dd_to(img, t, off, size)
            got, want = readback_sha(t, off, size), sha256_file(img)
            if got != want:
                raise Failed("read-back sha256 of the new partition differs (%s != %s)" % (got, want))
    tab2 = read_table(t)
    bad = compare_snapshots(before, snapshot(t, tab2))
    if bad:
        raise Failed("EXISTING DATA CHANGED: " + ", ".join(bad))
    out("existing partitions and LBA 0 unchanged (sha256 before/after identical)")
    return do_verify(argparse.Namespace(disk=args.disk, iso_size=args.iso_size, iso_sha256=args.iso_sha256), out)


# ----------------------------------------------------------------------------- verify / remove

def find_profile(t, tab):
    for p in tab.parts:
        probe(t, p, tab.ss)
    ours = [p for p in tab.parts if p.label == LABEL and p.name == LABEL]
    if len(ours) != 1:
        raise Failed("%s partition %s" % (LABEL, "not found" if not ours else "is ambiguous"))
    return ours[0]


class Ext4Reader:
    """Reads a (not mounted) ext4 file system at a byte offset with debugfs."""

    def __init__(self, t, off):
        self.dev = dev_arg(t, off)

    def ls(self, path):
        r = run(["debugfs", "-R", "ls -p %s" % path, self.dev], check=False)
        if r.returncode != 0:
            raise Failed("debugfs ls %s failed" % path)
        out = []
        for line in r.stdout.splitlines():
            f = line.split("/")
            if len(f) >= 7 and f[5] not in (".", ".."):
                out.append((f[5], f[2]))
        return out

    def files(self, path="/"):
        for name, mode in self.ls(path):
            sub = path.rstrip("/") + "/" + name
            if path == "/" and name == "lost+found":
                continue
            if mode.startswith("04"):
                yield from self.files(sub)
            elif mode.startswith("10"):
                yield sub[1:]
            else:
                raise Failed("unexpected file type %s for %s" % (mode, sub))

    def stream(self, rel):
        p = subprocess.Popen(["debugfs", "-R", "cat /%s" % rel, self.dev], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        for b in iter(lambda: p.stdout.read(CHUNK), b""):
            yield b
        if p.wait() != 0:
            raise Failed("debugfs cat %s failed" % rel)

    def read(self, rel):
        return b"".join(self.stream(rel))


def verify_fs(t, off):
    """Returns (nfiles, nbytes) or raises Failed."""
    r = run(["e2fsck", "-fn", dev_arg(t, off)], check=False)
    if r.returncode != 0:
        raise Failed("e2fsck -fn reports problems (rc=%d)" % r.returncode)
    rd = Ext4Reader(t, off)
    present = set(rd.files())
    if "PACKS.sha256" not in present:
        raise Failed("PACKS.sha256 missing in the profile volume")
    listed = parse_sums(rd.read("PACKS.sha256").decode(errors="replace"))
    for rel in sorted(present - set(listed) - {"PACKS.sha256"}):
        raise Failed("%s is on the volume but not in PACKS.sha256" % rel)
    sizes, total = {}, 0
    for rel, want in sorted(listed.items()):
        if rel not in present:
            raise Failed("%s listed in PACKS.sha256 but missing" % rel)
        h, n = hashlib.sha256(), 0
        for b in rd.stream(rel):
            h.update(b)
            n += len(b)
        if h.hexdigest() != want:
            raise Failed("%s: checksum mismatch" % rel)
        sizes[rel], total = n, total + n
    if "profile.toml" not in listed:
        raise Failed("profile.toml missing")
    if "offline/binpkgs/Packages" not in sizes:
        raise Failed("offline/binpkgs/Packages missing")
    text = rd.read("offline/binpkgs/Packages").decode(errors="replace")
    probs = index_problems(text, "offline/binpkgs", sizes.get)
    if probs:
        raise Failed("Packages index: " + "; ".join(probs[:5]))
    return len(listed), total


def do_verify(args, out=print):
    try:
        t = resolve_target(args.disk)
        tab = read_table(t)
        if tab.label != "gpt":
            raise Failed("no GPT")
        p = find_profile(t, tab)
        n, total = verify_fs(t, p.start * tab.ss)
        if args.iso_sha256:
            if not args.iso_size:
                raise Failed("--iso-sha256 needs --iso-size")
            got = iso_fingerprint(t.real, args.iso_size, tab.ss)
            if got != args.iso_sha256:
                raise Failed("ISO region differs from the recorded fingerprint (%s)" % got)
    except (Failed, OSError) as e:
        out("VERIFY-FAIL %s" % e)
        return 1
    out("VERIFY-OK %d files %d bytes" % (n, total))
    return 0


def do_remove(args, out=print):
    t = resolve_target(args.disk)
    tab = read_table(t)
    if tab.label != "gpt":
        raise Refused("%s has no GPT" % t.path)
    for p in tab.parts:
        probe(t, p, tab.ss)
    ours = [p for p in tab.parts if p.name == LABEL and p.label == LABEL]
    if len(ours) != 1:
        raise Refused("no single partition with GPT name and file-system label %s: not ours, nothing removed" % LABEL)
    p = ours[0]
    others = [q for q in tab.parts if q is not p]
    for q in others:
        if q.name not in HYBRID_NAMES and q.label not in ALLOWED_LABELS and q.name not in ALLOWED_LABELS:
            raise Refused("partition %d is not one of ours" % q.num)
    before = snapshot(t, tab)
    with open(t.real, "r+b") as f:
        f.seek(p.start * tab.ss)
        f.write(b"\0" * MIB)
        f.flush()
        os.fsync(f.fileno())
    run(["sgdisk", "-d", str(p.num), t.real])
    settle(t)
    bad = compare_snapshots(before, snapshot(t, read_table(t)))
    if bad:
        raise Failed("EXISTING DATA CHANGED: " + ", ".join(bad))
    out("removed partition %d %s (first MiB zeroed); other partitions unchanged" % (p.num, LABEL))
    return 0


# ----------------------------------------------------------------------------- CLI

def main(argv=None):
    ap = argparse.ArgumentParser(prog="hx-packs", description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("make-bundle")
    s.add_argument("--payload", required=True)
    s.add_argument("--out", required=True)
    s.add_argument("--profile")
    s.add_argument("--iso-build-id")
    s.add_argument("--atoms")
    s = sub.add_parser("add")
    s.add_argument("--disk", required=True)
    s.add_argument("--bundle", required=True)
    s.add_argument("--size-margin", type=int, default=256, metavar="MiB")
    s.add_argument("--fill", action="store_true", help="take all remaining space (file system written in place by mke2fs)")
    s.add_argument("--dry-run", action="store_true")
    s.add_argument("--tmpdir", help="where the temporary ext4 image is built (default: system temp)")
    s.add_argument("--iso-size", type=int)
    s.add_argument("--iso-sha256")
    s = sub.add_parser("verify")
    s.add_argument("--disk", required=True)
    s.add_argument("--iso-size", type=int)
    s.add_argument("--iso-sha256")
    s = sub.add_parser("remove")
    s.add_argument("--disk", required=True)
    s = sub.add_parser("iso-hash")
    s.add_argument("file")
    a = ap.parse_args(argv)
    try:
        if a.cmd == "make-bundle":
            meta, warns = make_bundle(a.payload, a.out, a.profile, a.iso_build_id, a.atoms)
            for w in warns:
                print("WARNING:", w, file=sys.stderr)
            print("bundle %s: %d files, %d bytes" % (a.out, len(meta["files"]), sum(f["size"] for f in meta["files"])))
            return 0
        if a.cmd == "add":
            return do_add(a)
        if a.cmd == "verify":
            return do_verify(a)
        if a.cmd == "remove":
            return do_remove(a)
        if a.cmd == "iso-hash":
            size = os.path.getsize(a.file)
            print("--iso-size %d --iso-sha256 %s" % (size, iso_fingerprint(a.file, size)))
            return 0
    except Refused as e:
        print("REFUSED: %s" % e, file=sys.stderr)
        return 3
    except Failed as e:
        print("FAILED: %s" % e, file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())

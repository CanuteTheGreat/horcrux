"""Starting the installer again continues where the last run stopped, where that is safe.

A download that could not go on (cancelled, a mirror that is damaged everywhere, a real error) ends the install AFTER the disk was partitioned and the
system was copied: 10 to 20 minutes of work that do not depend on the network. The installer keeps a small journal on the new root file system
(/var/lib/live-installer/resume.json, written after every finished stage once the copy is complete). The next run of the installer (graphical, text or
unattended: all three go through Installer.go) looks at it before it touches the disk and, when ALL of this holds, mounts the disk instead of erasing it:

  * plain ext4 / xfs root: no encryption, no ZFS (their pools and keys are rebuilt from scratch: the journal is not used there)
  * the first sector still carries the "installation not finished" notice (incomplete.py): this installer made the disk, nobody finished or used it
  * the journal's fingerprint equals the one of THIS run: same answers (passwords left out), same disks, same file system, same image build
  * `liveinst.resume=no` is not on the kernel command line

Stages the journal lists as finished are not run again; the disk, extract and every stage before the failed one stay as they are. Anything else: the
install starts from scratch and erases the disk, as it always did, and the log says why it did not resume.
"""
import hashlib
import json
import os
import time

JOURNAL_REL = "var/lib/live-installer/resume.json"
SCRATCH = "/run/live-installer-resume"
SECRET_WORDS = ("pass", "secret", "token", "hash", "key", "psk", "mok")


def fingerprint(c, image_build=""):
    """a hash of what decides the result of the install (no secrets: a password change between the runs does not matter to the disk's content, and a
    weak hash of a password must not be kept on the disk)"""
    def keep(k, v):
        if str(k).startswith("_") or any(w in str(k).lower() for w in SECRET_WORDS):
            return False
        try:
            json.dumps(v)
            return True
        except (TypeError, ValueError):
            return False
    d = {k: v for k, v in sorted(c.items()) if keep(k, v)}
    return hashlib.sha256(json.dumps({"c": d, "image": image_build}, sort_keys=True, default=str).encode()).hexdigest()


def eligible(inst):
    """the install kinds that can continue: plain ext4 / xfs root"""
    c = inst.c
    return c.get("fs") in ("ext4", "xfs") and not inst.luks() and not inst.zfs() and bool(c.get("disks"))


def refused(inst, why):
    inst.log(f"resume: the install starts from scratch ({why})")
    return None


def image_build(inst):
    try:
        from . import pkgupdate
        return pkgupdate.image_info()[1]
    except Exception:       # noqa
        return ""


def read_cmdline():
    try:
        return open("/proc/cmdline").read()
    except OSError:
        return ""


def find(inst, sh=None):
    """the journal of an earlier run of THIS install (dict) or None. Mounts the root partition read-only for a moment."""
    from . import incomplete
    if "liveinst.resume=no" in read_cmdline().split() or os.environ.get("LIVEINST_RESUME") == "no":
        return None
    if not eligible(inst):
        return None
    disks = inst.c["disks"]
    if not all(incomplete.is_interrupted(d) for d in disks):
        return None          # a disk that is not ours (or a finished system): never continue on it
    dev = inst.layout(disks[0])[4]
    run = sh or (lambda cmd: inst.run(cmd, check=False))
    os.makedirs(SCRATCH, exist_ok=True)
    if run(["mount", "-o", "ro", dev, SCRATCH]) != 0:
        return refused(inst, f"{dev} cannot be mounted")
    try:
        try:
            rec = json.load(open(os.path.join(SCRATCH, JOURNAL_REL)))
        except (OSError, ValueError):
            return refused(inst, "no journal of an earlier run on the disk")
    finally:
        run(["umount", SCRATCH])
    if rec.get("fingerprint") != fingerprint(inst.c, image_build(inst)):
        return refused(inst, "the answers, the disks or the image differ from the earlier run")
    if "extract" not in rec.get("done", []):
        return refused(inst, "the earlier run did not finish copying the system")
    return rec


def save(inst, done):
    """atomic: the journal is whole or absent"""
    p = os.path.join(inst.target, JOURNAL_REL)
    try:
        os.makedirs(os.path.dirname(p), exist_ok=True)
        tmp = p + ".new"
        with open(tmp, "w") as f:
            json.dump({"fingerprint": fingerprint(inst.c, image_build(inst)), "done": list(done), "time": time.strftime("%FT%TZ", time.gmtime()),
                       "disks": inst.c["disks"]}, f)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, p)
    except OSError as e:
        inst.log(f"warning: resume journal not written: {e}")

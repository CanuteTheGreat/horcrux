"""Machine profiles in the live installer: ONE stock ISO, any machine.

A machine profile is a small declarative TOML file (schema in /usr/lib/live-installer/horcrux_profile.py) kept in the owner's
private config repository, optionally with bundle files next to it (repository snapshot or deploy key, Wi-Fi secrets, firmware
tarball). The installer finds it, fills its own configuration from it (host name, disk layout and encryption, administrator,
locale/time zone, edition), installs the base system from the ISO as always, and then runs horcrux-profile INSIDE the new system:
detected hardware layers + the profile's packages, all from binary packages. Later edits of the profile apply on the installed
system with `horcrux-profile apply` (generations, rollback), so a reinstall and an edited profile converge to the same result.

Where a profile comes from (first match):
  1. kernel argument <proj>.profile=<https URL | path>   (a profile.toml, a bundle directory or a bundle .tar/.tar.gz/.tgz),
     optional <proj>.profile_token=<token> sent as "Authorization: Bearer <token>" (a QR code can carry the URL)
  2. a volume labelled <PROJ>-PROFILE holding profile.toml (+ bundle files) or bundle.tar(.gz)
  3. the answer file: [profile] source = "<URL | path>"
Secrets never come from the profile: the disk passphrase and login passwords are typed (or come from the answer file used by
automated tests); a profile may carry password HASHES only, and secretcheck still refuses reuse of the disk passphrase.
"""
import json
import os
import re
import shutil
import tarfile
import time
import urllib.request

BUNDLE = "/run/live-installer-profile"
ENGINE = "/usr/lib/live-installer/horcrux_profile.py"
DESKTOP_EDITIONS = ("gnome-light", "gnome", "xfce", "kde")


def _engine():
    import importlib.util
    here = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "horcrux_profile.py")
    spec = importlib.util.spec_from_file_location("horcrux_profile", here if os.path.exists(here) else ENGINE)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _unpack(src, dest):
    """src = profile.toml | bundle dir | bundle tarball -> dest dir holding profile.toml (bundle members cannot escape dest)"""
    if os.path.isdir(dest):
        shutil.rmtree(dest)
    os.makedirs(dest, mode=0o700)
    if os.path.isdir(src):
        shutil.copytree(src, dest, dirs_exist_ok=True, symlinks=False)
    elif src.endswith(".toml"):
        shutil.copy(src, os.path.join(dest, "profile.toml"))
    else:
        with tarfile.open(src) as t:
            for m in t.getmembers():
                n = os.path.normpath(m.name)
                if n.startswith(("/", "..")) or not (m.isfile() or m.isdir()):
                    continue
                t.extract(m, dest, filter="data") if hasattr(tarfile, "data_filter") else t.extract(m, dest)
        # a tarball with one top directory: use it as the bundle root
        top = [x for x in os.listdir(dest)]
        if not os.path.exists(os.path.join(dest, "profile.toml")) and len(top) == 1 and os.path.isdir(os.path.join(dest, top[0])):
            inner = os.path.join(dest, top[0])
            for x in os.listdir(inner):
                shutil.move(os.path.join(inner, x), os.path.join(dest, x))
            os.rmdir(inner)
    for dp, dn, fn in os.walk(dest):
        os.chmod(dp, 0o700)
        for f in fn:
            os.chmod(os.path.join(dp, f), 0o600)
    if not os.path.exists(os.path.join(dest, "profile.toml")):
        raise ValueError("the profile bundle has no profile.toml")
    return dest


def _download(src, tmp, token, timeout, log=print):
    """src (https) -> tmp, complete or not at all: tries again with growing pauses for as long as the network is away (DownloadError when the
    server says no for good: wrong address or token), a file shorter than the server announced is a failed try, not a profile"""
    import urllib.error
    from . import dlwait
    E = dlwait.engine()

    def attempt(_m):
        req = urllib.request.Request(src, headers={"User-Agent": "live-installer/1"})
        if token:
            req.add_header("Authorization", "Bearer " + token)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r, open(tmp, "wb") as o:
                want = r.headers.get("Content-Length")
                shutil.copyfileobj(r, o)
            got = os.path.getsize(tmp)
            if want and want.isdigit() and got != int(want):
                return False, f"truncated download: got {got} of {want} bytes from {src}"
            return True, ""
        except urllib.error.HTTPError as e:
            if e.code in (400, 401, 403, 404, 410):
                raise E.DownloadError("machine profile", src, f"the server answered HTTP {e.code} {e.reason}",
                                      "check the address and the token of the profile (profile.source / profile_token), then start the installer again")
            return False, f"HTTP Error {e.code}: {e.reason} ({src})"
        except Exception as e:      # noqa - URLError, timeout, reset, TLS: the network's business
            return False, f"{type(e).__name__}: {e} ({src})"
    E.retry_download("machine profile bundle", attempt, (), True, log, address=src, unknown="network",
                     cleanup=lambda: os.path.exists(tmp) and os.remove(tmp))


def fetch(src, dest=None, token=None, timeout=60):
    dest = dest or BUNDLE
    if src.startswith("http://"):
        raise ValueError("machine profiles are fetched over https only")
    if src.startswith("https://"):
        name = "bundle.tar.gz" if not src.split("?")[0].endswith(".toml") else "profile.toml"
        tmp = os.path.join("/run", "live-installer-profile-" + name)
        _download(src, tmp, token, timeout, log=lambda s: print(s, flush=True))
        try:
            return _unpack(tmp, dest)
        finally:
            os.remove(tmp)
    if not os.path.exists(src):
        raise ValueError(f"machine profile {src} not found")
    return _unpack(src, dest)


def find(proj, cmdline, answers=None, wait=6, blkid=None, mount=None):
    """bundle dir (copied to /run) or None. Never raises for 'no profile'; a profile that is given but broken raises ValueError."""
    m = re.search(rf"(?:^|\s){proj}\.profile=(\S+)", cmdline)
    tok = re.search(rf"(?:^|\s){proj}\.profile_token=(\S+)", cmdline)
    if m:
        return fetch(m.group(1), token=tok.group(1) if tok else None)
    if answers and answers.get("profile", {}).get("source"):
        return fetch(answers["profile"]["source"], token=answers["profile"].get("token"))
    from . import system as S
    label = f"{proj.upper()}-PROFILE"
    for _ in range(max(1, wait)):
        rc, dev = (blkid or (lambda: S.sh(["blkid", "-L", label])))()
        if rc == 0 and dev.strip():
            mnt = "/run/profile-media"
            os.makedirs(mnt, exist_ok=True)
            if os.path.ismount(mnt) or (mount or (lambda d: S.sh(["mount", "-o", "ro", d, mnt])[0]))(dev.strip()) == 0:
                for name in ("profile.toml", "bundle.tar.gz", "bundle.tgz", "bundle.tar"):
                    p = os.path.join(mnt, name)
                    if os.path.exists(p):
                        return fetch(mnt if name == "profile.toml" else p)
        time.sleep(1)
    return None


def load(bundle):
    E = _engine()
    mp = E.load(os.path.join(bundle, "profile.toml"))
    errs = E.problems(mp, bundle)
    if errs:
        raise ValueError("machine profile: " + "; ".join(errs))
    return mp


def iso_edition(root="/"):
    """the edition family this ISO installs, from the live system's os-release VARIANT_ID: server | gnome | xfce | kde"""
    try:
        for l in open(os.path.join(root, "usr/lib/os-release")):
            if l.startswith("VARIANT_ID="):
                v = l.split("=", 1)[1].strip().strip('"').lower()
                return "gnome" if v.startswith("gnome") else v
    except OSError:
        pass
    return "server"


def family(edition):
    return "gnome" if edition in ("gnome", "gnome-light") else edition


def edition_problem(want, iso):
    """the stock ISO of an edition installs that edition family; inside the GNOME family the profile picks light or full (the full
    GNOME packages come from the binhost). A server ISO never becomes a desktop or the other way round."""
    if family(want) == family(iso):
        return None
    hint = {"gnome": "GNOME", "xfce": "XFCE", "kde": "KDE", "server": "server"}.get(family(want), want)
    return f"the profile wants the {want} edition: boot the {hint} installer ISO (this one installs {iso})"


def to_config(mp, c, bundle, iso=None):
    """fill the installer config from the profile (pure apart from reading the ISO edition); returns a list of problems"""
    errs = []
    m = mp.get("machine", {})
    edition = m.get("edition", "server")
    ep = edition_problem(edition, iso or iso_edition())
    if ep:
        errs.append(ep)
    c["hostname"] = m["hostname"]
    for k_in, k_out in (("locale", "locale"), ("keymap", "keymap"), ("timezone", "timezone")):
        if m.get(k_in):
            c[k_out] = m[k_in]
    c["install_type"] = "desktop" if edition in DESKTOP_EDITIONS else "server"
    if m.get("hostid"):
        from . import zfsroot
        hp = zfsroot.hostid_problem(m["hostid"])
        if hp:
            errs.append(f"machine.{hp}")
        else:
            c["hostid"] = str(m["hostid"])      # keep an existing ZFS pool's hostid (e.g. imported `bulk`); written before the pool is created
    boot = mp.get("boot", {})
    if boot.get("kernel_cmdline"):
        kc = str(boot["kernel_cmdline"])
        if "\n" in kc:
            errs.append("boot.kernel_cmdline must be a single line")
        else:
            c["kernel_cmdline"] = kc             # extra kernel args -> be.conf CMDLINE / GRUB_CMDLINE_LINUX (e.g. intel_iommu=on iommu=pt)
    d = mp.get("disk", {})
    if d.get("disks"):
        c["disks"] = list(d["disks"])
    if d.get("filesystem"):
        c["fs"], c["fs_why"] = d["filesystem"], "machine profile"
    if d.get("raid"):
        c["zfs_raid"] = d["raid"]
    if "swap" in d:
        c["swap"] = str(d["swap"]).lower()
    if "encryption" in d:
        c["zfs_encrypt"] = d["encryption"] is True
    if d.get("test_machine_no_encryption"):
        c["test_machine_no_encryption"] = True
    users = mp.get("users", [])
    admin = next((u for u in users if u.get("admin", True)), None)
    if admin:
        c["user_name"] = admin["name"]
        c["user_fullname"] = admin.get("fullname", admin["name"])
        if admin.get("password_hash"):
            c["user_hash"], c["user_password"] = admin["password_hash"], ""
        if admin.get("ssh_keys"):
            c["ssh_keys"] = list(dict.fromkeys(list(c.get("ssh_keys", [])) + list(admin["ssh_keys"])))
    if mp.get("unlock"):
        from . import sshunlock
        sshunlock.from_answers(c, {"unlock": mp["unlock"]})      # [unlock] ssh / ssh_keys / net_wait_s (opt-in remote unlock)
    hw = mp.get("hardware", {})
    if hw.get("t2_firmware"):
        c["t2_firmware"] = hw["t2_firmware"]
    if "t2" in hw:
        c["t2"] = str(hw["t2"])
    c["machine_profile"], c["machine_profile_dir"] = mp, bundle
    return errs


# ------------------------------------------------------------------------------------------------ install time
def layer_dir(project):
    return project.get("hwlayer_dir") or f"/usr/share/{project.get('name', 'horcrux')}/hwlayers"


def choose_layers(inst):
    """hardware layers for this install (detection + the profile's [hardware] layers + the T2 decision the installer already made)"""
    from . import hwlayers
    mp = inst.c.get("machine_profile") or {}
    allx = hwlayers.load_all(layer_dir(inst.p))
    force = ["apple-t2"] if inst.t2 else []
    spec = mp.get("hardware", {}).get("layers", "auto")
    sel = hwlayers.select(allx, spec, edition=mp.get("machine", {}).get("edition"), force=force)
    if not inst.t2:
        sel = [l for l in sel if l["id"] != "apple-t2"]       # the installer's T2 decision (answer file t2 = no) wins
    if inst.c.get("t2_kernel") == "skip":                    # TEST ONLY (QEMU): no T2 kernel, see system.config_from_answers
        sel = [{k: v for k, v in l.items() if k != "kernel"} if l["id"] == "apple-t2" else l for l in sel]
    if inst.c.get("hw_layers") == "none" and not mp:         # TEST ONLY: [global] hw_layers = "none" (no profile): no layer packages, no network
        sel = []
    return sel


def _wait_index(uri, wait_s, sleep=time.sleep, fetch=None, patient=False, log=print):
    """(Packages text or None, last error): the autoinstall starts as soon as DHCP is *started*, with a clock that is still wrong (TLS
    certificates not yet valid), so an unreachable binhost is retried for wait_s seconds before it counts as unreachable.
    patient: once wait_s is over and the machine HAS a default route (a network is configured, the line or the server is having a bad minute) it
    keeps trying with growing pauses, with no time limit (the wait is shown; cancel: touch /run/horcrux-download/cancel)."""
    from . import hwlayers, dlwait
    end, err, n, said = time.time() + wait_s, "", 0, False
    while True:
        try:
            return (fetch or hwlayers.binrepo_index)(uri), ""
        except Exception as e:
            err = f"{type(e).__name__}: {e}"[:120]
        if not said and time.time() < end:
            said = True
            log(f"DOWNLOAD-WAIT binhost package index: {err} [address: {uri}]; trying again every 5 s for {wait_s} s"
                + (", then with growing pauses and no time limit" if patient else ""))
        if time.time() >= end:
            if not (patient and dlwait.default_route()):
                return None, err
            n += 1
            E = dlwait.engine()
            pause = E.dl_backoff(n)
            log(f"DOWNLOAD-WAIT binhost package index: {err} [address: {uri}]; try again in {pause:.0f} s (no time limit while the network is away; "
                f"cancel: touch {dlwait.CONTROL}/cancel)")
            t_end = time.time() + pause
            while time.time() < t_end:
                if os.path.exists(os.path.join(dlwait.CONTROL, "cancel")):
                    return None, "cancelled by the person at the machine"
                time.sleep(1)
            continue
        sleep(5)


def kernel_preflight(inst, layers, has=None, wait_s=None, sleep=time.sleep, fetch=None):
    """Check required hardware kernel packages before touching the disk.

    An offline profile uses its staged binary package index. Other profiles
    wait for the layer's binhost, unless the ISO already boots the T2 kernel.
    """
    from . import hwlayers, t2, dlwait
    out = []
    config = getattr(inst, "c", {})
    profile = config.get("machine_profile") or {}
    offline = profile.get("offline", {}).get("dir")
    offline_index = None
    patient = wait_s is None and "binhost_wait_s" not in config      # the answer file / a test can still ask for a fixed wait
    if wait_s is None:
        wait_s = int(config.get("binhost_wait_s", 300))
    for lay in layers:
        k = lay.get("kernel", {})
        if not k.get("packages"):
            continue
        if lay["id"] == "apple-t2" and t2.image_has_t2_kernel("/"):
            continue
        if offline:
            if offline_index is None:
                try:
                    engine = _engine()
                    bundle = config["machine_profile_dir"]
                    payload = engine.offline_payload(engine.bundle_path(bundle, offline))
                    with open(os.path.join(payload["binpkgs"], "Packages"), encoding="utf-8") as index:
                        offline_index = index.read()
                except (KeyError, OSError, RuntimeError, ValueError) as exc:
                    return [f"offline kernel preflight: {exc}"]
            for atom in k["packages"]:
                if not hwlayers.index_has(offline_index, atom):
                    out.append(f"hardware layer {lay['id']}: {atom} is missing from the offline package index")
            continue
        b = k.get("binrepo", {})
        uri = b.get("uri", "")
        idx = None
        if has is None:
            idx, err = _wait_index(uri, wait_s, sleep, fetch, patient=patient, log=lambda s: (getattr(inst, "log", print)(s), dlwait.show(inst, 3, s)))
            if idx is None:
                out.append(f"hardware layer {lay['id']}: cannot reach {uri or 'its binhost'} ({err}; tried for at least {wait_s} s): is the network up and the clock set? "
                           f"Fix the network, then start the installer again; nothing was written to the disk")
                continue
        for a in k["packages"]:
            if not (has(uri, a) if has is not None else hwlayers.index_has(idx, a)):
                out.append(f"hardware layer {lay['id']}: {a} is not published on {uri or 'its binhost'} yet")
    return out


def _copy_engine(inst):
    T = inst.target
    os.makedirs(f"{T}/var/tmp/horcrux-profile", exist_ok=True)
    eng = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "horcrux_profile.py")
    shutil.copy(eng if os.path.exists(eng) else ENGINE, f"{T}/var/tmp/horcrux-profile/horcrux_profile.py")


def accounts(inst):
    """after the installer created the users (finish stage): the profile's group memberships and ssh keys"""
    if not inst.c.get("machine_profile"):
        return
    _copy_engine(inst)
    try:
        inst.run(["python3", "/var/tmp/horcrux-profile/horcrux_profile.py", "--profile", "/var/lib/horcrux/profile/bundle/profile.toml",
                  "apply", "--accounts-only"], chroot=True)
    finally:
        shutil.rmtree(f"{inst.target}/var/tmp/horcrux-profile", ignore_errors=True)


def stage(inst):
    """run horcrux-profile inside the installed system (network needed; the live system's resolv.conf is copied in)"""
    c = inst.c
    mp, bundle = c.get("machine_profile"), c.get("machine_profile_dir")
    layers = getattr(inst, "hw_layers", None)
    if layers is None:
        layers = choose_layers(inst)
    T = inst.target
    st = f"{T}/var/lib/horcrux/profile"
    os.makedirs(st, mode=0o700, exist_ok=True)
    if mp:
        dst = f"{st}/bundle"
        if os.path.isdir(dst):
            shutil.rmtree(dst)
        shutil.copytree(bundle, dst)
        for dp, dn, fn in os.walk(dst):
            os.chmod(dp, 0o700)
            for f in fn:
                os.chmod(os.path.join(dp, f), 0o600)
        prof = "/var/lib/horcrux/profile/bundle/profile.toml"
    else:
        # no machine profile: the hardware layers alone, through a generated minimal profile
        if not layers:
            return None
        txt = f'schema = 1\n[machine]\nhostname = "{c["hostname"]}"\nedition = "{"server" if c.get("install_type") != "desktop" else "gnome-light" if iso_edition() == "gnome" else iso_edition()}"\n'
        os.makedirs(f"{st}/bundle", mode=0o700, exist_ok=True)
        with open(f"{st}/bundle/profile.toml", "w") as f:
            f.write(txt)
        prof = "/var/lib/horcrux/profile/bundle/profile.toml"
    os.makedirs(f"{st}/layers", exist_ok=True)
    if c.get("t2_kernel") == "skip":          # TEST ONLY (QEMU): every later `horcrux-profile apply` keeps the stock kernel too
        with open(f"{st}/options.json", "w") as f:
            json.dump({"layer_kernels": False, "why": "answer file t2_kernel = skip (QEMU test: no T2 hardware)"}, f)
    src = layer_dir(inst.p)
    for lay in layers:
        shutil.copy(os.path.join(src, f"{lay['id']}.toml"), f"{st}/layers/{lay['id']}.toml")
    _copy_engine(inst)
    if os.path.exists("/etc/resolv.conf"):
        shutil.copy("/etc/resolv.conf", f"{T}/etc/resolv.conf")
    fw = getattr(inst, "apple_fw_tar", None)
    if fw:
        os.makedirs(f"{T}/var/cache/distfiles", exist_ok=True)
        shutil.copy(fw, f"{T}/var/cache/distfiles/apple-t2-firmware-local.tar")
    ids = ",".join(l["id"] for l in layers)
    t0 = time.time()
    cmd = ["python3", "/var/tmp/horcrux-profile/horcrux_profile.py", "--profile", prof, "--layer-dir", "/var/lib/horcrux/profile/layers"]
    if ids:
        cmd += ["--layers", ids]
    cmd += ["apply", "--install"]
    if not (mp or {}).get("offline") and not network_up(inst):
        # OFFLINE install without an offline payload: the hardware packages (microcode, firmware ...) can only come from the binhost. The install must
        # still succeed (an offline machine is a supported case): the bundle and layers stay stored, the first `horcrux-profile apply` once online adds them.
        shutil.rmtree(f"{T}/var/tmp/horcrux-profile", ignore_errors=True)
        inst.machine_skipped = ids or "none"
        inst.log(f"machine profile NOT applied (no network, no offline payload; layers: {ids or 'none'}): stored for the first update once online")
        return 0.0
    from . import dlwait, system as S
    dlwait.clear(inst)
    seen = []
    try:
        rc = inst.run(cmd, chroot=True, check=False, line_cb=dlwait.line_cb(inst, 88, seen))
    finally:
        shutil.rmtree(f"{T}/var/tmp/horcrux-profile", ignore_errors=True)
        drop_offline_payload(mp, st)
    if rc:
        msg = dlwait.failed_message(seen)
        # the engine's own words: what failed, at which address, why, what to do (not "command failed (1)")
        raise S.InstallError(msg or f"the machine profile could not be applied (exit status {rc}); the lines above say why")
    if os.path.exists(f"{st}/deferred.json"):
        # the image already had every package: the tree snapshot and the package update were left for the installed system (first-boot hook)
        inst.c["_profile_deferred"] = True
        inst.log("machine profile: applied without a download; the installed system does the network part at its first start")
    inst.log(f"machine profile applied in {time.time() - t0:.0f} s (layers: {ids or 'none'})")
    return time.time() - t0


def network_up(inst):
    """the binhost answers (the probe of the package update stage); tests and answer files can force it with inst.network_probe"""
    probe = getattr(inst, "network_probe", None)
    if probe is not None:
        return bool(probe())
    from . import pkgupdate
    return pkgupdate.binhost_reachable()[0]


def drop_offline_payload(mp, st):
    """the [offline] payload (binary packages + ::gentoo snapshot, often GBs) is install-time only: not kept in the stored bundle.
    Later `horcrux-profile apply` runs use the binhosts; the engine does not require the payload outside --install."""
    ref = (mp or {}).get("offline", {}).get("dir")
    if not (isinstance(ref, str) and ref.startswith("bundle:")):
        return
    rel = os.path.normpath(ref[len("bundle:"):])
    if rel in (".", "") or rel.startswith(("/", "..")):
        return
    shutil.rmtree(os.path.join(st, "bundle", rel), ignore_errors=True)

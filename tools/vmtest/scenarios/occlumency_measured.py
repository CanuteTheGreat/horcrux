"""Measured boot on a REAL OLD installation: TPM-sealed disk unlock that still works after a normal update, on a migrated install too; attestation; a changed
Secure Boot state that must refuse.

    python3 -m vmtest run scenarios/occlumency_measured.py --arg iso=/path/OLD.iso --arg mbin=/path/horcrux-measured (static) --arg pkgfiles=DIR
        [--arg bin=/path/horcrux (fallback `role migrate` CLI when the updated system has none)] [--arg migrate=1] [--arg update=1]
        [--arg sbkey=1] --out DIR

The machine is a nested KVM guest with UEFI (OVMF) and a software TPM 2.0 (swtpm) whose state outlives every boot, like a real TPM. What each check proves:
  1. the OLD published image installs and boots, guests with data exist (through its own API)
  2. nothing is turned on by the files of the feature being there: preflight is read-only; `seal enable` is REFUSED without Secure Boot unless the owner accepts
     disk-theft-only protection, and refusing creates nothing
  3. `seal enable` creates an encrypted ZFS vault (a real ZFS dataset, real tpm2-tools, the software TPM), seals its key to PCR 7, prints a recovery key; the vault
     opens BY ITSELF at the next boot (boot service, OpenRC or systemd as the image has it)
  4. THE NORMAL UPDATE (`emerge -vuUND --with-bdeps=y @world`, new kernel / initramfs / boot loader) and a reboot: the vault still opens by itself, the data in it
     is intact, the guests are intact. The PCRs read before and after are written down; the ones that moved are named in the result.
  5. a boot-loader file that differs (bytes appended to the EFI binaries: PCR 4 moves for certain) and a reboot: still opens
  6. attestation: a real quote is verified by the host, the changed boot chain is reported (and the unlock marked as not affected), the baseline can be accepted
  7. migrated install: `role migrate start` (adopt in place) + reboot + `role migrate back` + reboot: the vault opens by itself each time, guests and data intact
  8. a DIFFERENT Secure Boot variable store (an extra `db` key: the firmware measures it into PCR 7): the vault stays LOCKED, says why, the recovery key opens
     it, `reseal` with the recovery key seals to the new state, then it opens by itself; the old state no longer opens it
Not covered: real hardware, a real Secure Boot chain (OVMF here has no enrolled keys: the weak, disk-theft-only mode is the one tested, and said so), the
manufacturer's endorsement certificates, ZFS-encrypted ROOT (this is a vault dataset), the packaged files from the binhost (they are copied in from the branch
as the stand-in for the package until it is published: `pkgfiles`).
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Nic, NodeSpec, Test  # noqa: E402
from vmtest.node import Timeout  # noqa: E402
from vmtest.qemu import find_ovmf  # noqa: E402
from vmtest.recipes import PROJECTS, PW, make_answers, unattended_install  # noqa: E402

LOGDIR = "/var/log/m7-test"
HTTP_PORT = 18098
VAULT = "rpool/horcrux-vault"
MNT = "/var/lib/horcrux/occlumency/vault"
HM = "/usr/libexec/horcrux-measured/run"
GUESTS = ["web", "db"]
PCRS = "0,1,2,3,4,5,6,7,8,9"


def _spec(args, answers=None, key=None, base=None):
    P = PROJECTS["horcrux"]
    return NodeSpec(name="horcrux", mem=int(args.get("mem", 6144)), cpus=int(args.get("cpus", 4)), iso=None if base else args["iso"], iso_media="usb", firmware="uefi", tpm=True,
                    disks=[Disk(path=base) if base else Disk(args.get("disk", "60G"))], extra_drives=[] if base else [(answers, "usb")],
                    nics=[Nic("user", forwards={"ssh": 22, "web": P["port"]})], ssh_key=key, console="none", boot_timeout=420, cpu="host")


def define_base(args):
    """mode=base: STAGE A of the prepared images (vmtest/imgstore.py): the old image installed with the answer file of this scenario, first boot finished.
    Written once per image + recipe by `python3 -m vmtest.imgstore ensure`; every run of the scenario then starts from an overlay of it (base=, key=)."""
    from vmtest.recipes import build_stage_a
    answers, key = make_answers("horcrux", fs="zfs", disks=["/dev/vda"], preset=args.get("preset", "recommended"))
    node = _spec(args, answers, key)

    def run_base(m):
        build_stage_a(m, m["horcrux"], args["out_base"], args["out_key"], key, install_timeout=int(args.get("install_timeout", 5400)),
                      firstboot_timeout=int(args.get("firstboot_timeout", 2700)))
    return Test("occlumency-measured-base", nodes=[node], run=run_base, timeout=7200, description="stage A: the old image installed and first-booted; the base of the measured-boot runs")


def define(args):
    if args.get("mode") == "base":
        return define_base(args)
    project = "horcrux"
    P = PROJECTS[project]
    base = args.get("base")            # a stage-A image of today (imgstore): no install here. Without it this run installs from `iso` itself: the daily full road.
    if base:
        node = _spec(args, key=args["key"], base=base)
    else:
        answers, key = make_answers(project, fs="zfs", disks=["/dev/vda"], preset=args.get("preset", "recommended"))
        node = _spec(args, answers, key)

    def run(m):
        n = m[project]
        out = m.out
        proof = {"schema_version": 1, "unlock_survives_update": False, "unlock_survives_bootloader_change": False, "migrated_install_unlocks": None,
                 "changed_secure_boot_refuses": None, "pcrs": {}}

        def save_proof():
            json.dump(proof, open(os.path.join(out, "measured-proof.json"), "w"), indent=1)

        env = f"HX_API=https://127.0.0.1:{P['port']} HX_USER={P['web_user']} HX_PASS='{PW}' "

        def bg(name, cmd, timeout):
            n.succeed(f"mkdir -p {LOGDIR}; rm -f {LOGDIR}/{name}.rc; (setsid sh -c '{cmd} > {LOGDIR}/{name}.log 2>&1; echo $? > {LOGDIR}/{name}.rc' </dev/null >/dev/null 2>&1 &)")
            n.wait_until(lambda: n.execute(f"test -s {LOGDIR}/{name}.rc", 30)[0] == 0, timeout, 10, name)
            rc = int(n.succeed(f"cat {LOGDIR}/{name}.rc").strip())
            n.get_file(f"{LOGDIR}/{name}.log", os.path.join(out, f"m7-{name}.log"))
            return rc, open(os.path.join(out, f"m7-{name}.log"), errors="replace").read()

        def hx(method, path, body=None, ok=True):
            c = f"{env}python3 /root/hx_node.py api {method} {path}" + (f" '{json.dumps(body)}'" if body is not None else "")
            r = json.loads(n.succeed(c, timeout=300).strip().splitlines()[-1])
            if ok and r["status"] >= 300:
                raise AssertionError(f"{method} {path}: {r}")
            return r

        def reboot():
            n.execute("sync; reboot", 10)
            time.sleep(20)
            n.q.expect(r"login:", n.T(120))   # a hint only: the ssh wait below decides. A 900 s wait here cost 15 min per reboot when the console no longer prints the prompt (run 443127: 6 reboots, 90 of 190 min)
            n.wait_for_ssh(600)
            n.wait_for_unit(P["svc"], 300)
            n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 300, 3, "api health")

        def pcrs():
            o = n.succeed(f"tpm2_pcrread sha256:{PCRS}", timeout=60)
            return {int(a): b.lower() for a, b in re.findall(r"^\s*(\d+)\s*:\s*0x([0-9A-Fa-f]{64})", o, re.M)}

        def moved(a, b):
            return sorted(k for k in a if a[k] != b.get(k))

        def vault_open():
            return n.execute(f"findmnt -n {MNT} >/dev/null 2>&1 && zfs get -H -o value keystatus {VAULT} | grep -q available", 30)[0] == 0

        def wait_vault(timeout=180):
            try:
                n.wait_until(vault_open, timeout, 5, "the vault opening by itself")
                return True
            except Timeout:
                return False

        def sig_vault():
            return n.succeed(f"cat {MNT}/marker.txt; sha256sum {MNT}/blob.bin | cut -d' ' -f1", timeout=60).split()

        # ---------------------------------------------------------------- 1. the old install
        if base:
            m.phase("the OLD image, installed and first-booted earlier today (stage A: overlay of the prepared image, nothing is installed)")
        else:
            m.phase("install from the OLD image (no update yet)")
            unattended_install(m, n, install_timeout=int(args.get("install_timeout", 5400)), update=False)   # vmtest: install-ok (the daily full road, and the builder of stage A)
        n.start()
        m.check("old-image-boots", n.q.expect(r"login:", n.T(420)), "")
        n.wait_for_ssh(600 if base else 120)   # a prepared image on a busy host (run 73158, current-gnome: login in 1 min, ssh not there after 120 s)
        n.wait_for_unit(P["svc"], 300)
        n.wait_until(lambda: n.http("web", "/api/health")[0] == 200, 240, 3, "api health")
        init = n.init.name
        rootfs = n.succeed("findmnt -no FSTYPE /").strip()
        m.check("root-is-zfs", rootfs == "zfs", rootfs)
        before_tools = n.succeed("uname -r; qlist -Iv app-emulation/horcrux-bin app-crypt/tpm2-tools sys-fs/zfs 2>&1; ls -l /dev/tpm* 2>&1; true")
        m.note("old-install-state", True, f"init={init}\n" + before_tools[:600])
        m.check("tpm-device-in-the-guest", n.execute("test -e /dev/tpmrm0 || (modprobe tpm_tis; sleep 2; test -e /dev/tpmrm0)", 60)[0] == 0, before_tools[-200:])
        m.note("firmware-measured-boot", n.execute("test -s /sys/kernel/security/tpm0/binary_bios_measurements || mount -t securityfs none /sys/kernel/security 2>/dev/null; test -s /sys/kernel/security/tpm0/binary_bios_measurements", 30)[0] == 0,
                "advisory: the kernel exposes the UEFI event log (the PCR values themselves are checked by the later steps)")

        # ---------------------------------------------------------------- 2. guests with data (the old install's own API) and the files of the feature
        d = tempfile.mkdtemp(prefix="hxm7-")
        shutil.copy(os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../../horcrux-api/tests/hx_node.py"), d)
        shutil.copy(args["mbin"], os.path.join(d, "horcrux-measured"))
        if args.get("bin"):
            shutil.copy(args["bin"], os.path.join(d, "horcrux"))
        for f in os.listdir(args["pkgfiles"]):
            shutil.copy(os.path.join(args["pkgfiles"], f), os.path.join(d, f))
        srv = subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", d, "--bind", "0.0.0.0"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            time.sleep(1)
            n.succeed(f"curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/hx_node.py -o /root/hx_node.py && chmod 755 /root/hx_node.py", timeout=120)
            # the branch CLI (stands in for the package until published) and the package's files, placed where the ebuild puts them
            n.succeed(f"mkdir -p /usr/local/libexec /usr/libexec/horcrux-measured /etc/kernel/postinst.d && curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/horcrux-measured -o /usr/local/libexec/horcrux-measured && chmod 755 /usr/local/libexec/horcrux-measured", timeout=900)
            n.succeed(f"curl -sf http://10.0.2.2:{HTTP_PORT}/unlock-wrapper -o {HM} && chmod 755 {HM}; "
                      f"curl -sf http://10.0.2.2:{HTTP_PORT}/90-horcrux-measured.postinst -o /etc/kernel/postinst.d/90-horcrux-measured && chmod 755 /etc/kernel/postinst.d/90-horcrux-measured; "
                      f"curl -sf http://10.0.2.2:{HTTP_PORT}/horcrux-measured-unlock.initd -o /etc/init.d/horcrux-measured-unlock && chmod 755 /etc/init.d/horcrux-measured-unlock; "
                      f"curl -sf http://10.0.2.2:{HTTP_PORT}/horcrux-measured-unlock.service -o /etc/systemd/system/horcrux-measured-unlock.service; "
                      "echo HORCRUX_MEASURED_BIN=/usr/local/libexec/horcrux-measured > /etc/conf.d/horcrux-measured-unlock", timeout=120)
        finally:
            srv.terminate()
        seed = r"""set -e
mkdir -p /root/seed; cd /root/seed
for g in web db; do
  rm -rf $g; mkdir -p $g/docs
  head -c 2097152 /dev/urandom > $g/docs/blob1.bin
  seq 1 5000 > $g/docs/numbers.txt
  echo "guest $g created $(date +%s)" > $g/README
  truncate -s 64M /root/$g.img
  mkfs.ext4 -q -F -d $g /root/$g.img
done
"""
        n.succeed(seed, timeout=300)
        br = n.succeed("for b in /sys/class/net/*/bridge; do basename $(dirname $b); done | head -1").strip()
        n.succeed("mkdir -p /var/lib/horcrux/images; for g in web db; do mv /root/$g.img /var/lib/horcrux/images/$g.img; done")
        for g in GUESTS:
            hx("DELETE", f"/vms/{g}", ok=False)
            hx("POST", "/vms", {"id": g, "name": g, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 256, "disk_size": 1, "status": "stopped",
                               "display": {"protocol": "none"}, "hardware": {"nets": [{"bridge": br, "model": "virtio"}]}})
            hx("POST", f"/vms/{g}/import-disk", {"source": f"/var/lib/horcrux/images/{g}.img"})
        sigsh = r"""set -e
g=$1; p=$(python3 /root/hx_node.py api GET /vms/$g | python3 -c 'import json,sys; print(json.loads(sys.stdin.read())["body"]["disks"][0]["path"])')
echo "disk $(sha256sum $p | cut -d' ' -f1)"
"""
        n.succeed(f"cat > /root/sig.sh <<'EOS'\n{sigsh}\nEOS\nchmod 755 /root/sig.sh")

        def guests_sig():
            return {g: n.succeed(f"{env}/root/sig.sh {g}", timeout=120).strip() for g in GUESTS}

        orig = guests_sig()
        m.check("guests-with-data-created", all(v.startswith("disk ") for v in orig.values()), json.dumps(orig))

        # ---------------------------------------------------------------- 3. the tools (the package's dependency), and the feature changes nothing by itself
        m.phase("tpm2-tools (dependency of the package) and a read-only preflight")
        # a careful owner waits for the first boot (it syncs the tree in the background), then syncs: the tools and the update both need a valid tree (profile symlink)
        def firstboot_over():
            return n.execute("! pgrep -f '[h]orcrux-firstboot' >/dev/null && ! pgrep -x emerge-webrsync >/dev/null", 30)[0] == 0
        try:
            n.wait_until(firstboot_over, int(args.get("firstboot_timeout", 2700)), 15, "the first boot (tree sync) to finish")
        except Timeout:
            m.note("first-boot-still-running", False, "")
        rc, log = 1, ""
        for i in range(3):
            name = "emerge-sync" if i == 0 else f"emerge-sync-retry{i}"
            try:
                rc, log = bg(name, "emaint sync -a", int(args.get("sync_timeout", 1500)))
            except Timeout:
                rc, log = 124, ""
                n.execute("pkill -x emaint; pkill -x rsync; sleep 2; pkill -9 -x emaint; pkill -9 -x rsync; true", 60)
            if rc == 0:
                break
            time.sleep(120)
        m.check("emaint-sync-ok", rc == 0, log[-500:])

        rc, log = bg("emerge-tools", "emerge -q --usepkg --ask=n app-crypt/tpm2-tools", int(args.get("tools_timeout", 5400)))
        m.check("tpm2-tools-installed", rc == 0 and n.execute("command -v tpm2_unseal", 30)[0] == 0, log[-500:])
        cli = HM
        sp = n.execute("echo PATH=$PATH; command -v setpriv; ls -l /usr/bin/setpriv /bin/setpriv 2>&1; qlist -IUv sys-apps/util-linux sys-libs/libcap-ng 2>&1; getent group tss", 60)[1]
        open(os.path.join(out, "m7-setpriv-probe.txt"), "w").write(sp)
        m.note("setpriv-on-the-old-install", True, sp[-500:])
        etc_before = n.succeed("find /etc/horcrux /var/lib/horcrux/m7 -printf '%p %s %T@\\n' 2>/dev/null | sort | sha256sum")
        rc, o = n.execute(f"{cli} preflight", 120)
        open(os.path.join(out, "m7-preflight.txt"), "w").write(o)
        m.check("preflight-ok-with-a-tpm", rc == 0 and "working TPM" in o, o[-400:])
        m.check("preflight-changes-nothing", n.succeed("find /etc/horcrux /var/lib/horcrux/m7 -printf '%p %s %T@\\n' 2>/dev/null | sort | sha256sum") == etc_before and n.execute(f"zfs list {VAULT}", 30)[0] != 0, "")
        rc, o = n.execute(f"{cli} status", 60)
        m.check("status-says-not-enabled", "not enabled" in o, o)

        # ---------------------------------------------------------------- 4. enable: refused without Secure Boot, then accepted as disk-theft-only
        m.phase("seal enable")
        rc, o = n.execute(f"{cli} seal enable --dataset {VAULT} --mountpoint {MNT}", 300)
        m.check("enable-refused-without-secure-boot", rc != 0 and "Secure Boot" in o and "--accept-no-secureboot" in o, o[-500:])
        m.check("refusal-created-nothing", n.execute(f"zfs list {VAULT}", 30)[0] != 0 and n.execute("test -e /var/lib/horcrux/m7/measured/state.json", 30)[0] != 0, "")
        pcr_seal = pcrs()
        rc, o = n.execute(f"{cli} seal enable --dataset {VAULT} --mountpoint {MNT} --accept-no-secureboot", 600)
        open(os.path.join(out, "m7-enable.txt"), "w").write(re.sub(r"[0-9a-f]{64}", "<RECOVERY-KEY-REDACTED>", o))
        rec = re.search(r"\b([0-9a-f]{64})\b", o)
        m.check("enable-ok-prints-a-recovery-key", rc == 0 and rec is not None, re.sub(r"[0-9a-f]{64}", "<key>", o)[-500:])
        recovery = rec.group(1)
        n.succeed(f"printf %s {recovery} > /root/recovery.key; chmod 600 /root/recovery.key")
        enc = n.succeed(f"zfs get -H -o value encryption,keyformat {VAULT}").split()
        m.check("vault-is-natively-encrypted", enc[0] == "aes-256-gcm" and enc[1] == "hex", str(enc))
        n.succeed(f"head -c 1048576 /dev/urandom > {MNT}/blob.bin; echo vault-marker-$(date +%s) > {MNT}/marker.txt; sync")
        sig0 = sig_vault()
        m.check("key-not-in-state-file", recovery not in n.succeed("cat /var/lib/horcrux/m7/measured/state.json"), "")
        m.check("unit-enabled-by-enable", n.execute(n.init.is_enabled("horcrux-measured-unlock"), 30)[0] == 0, init)
        rc, o = n.execute(f"{cli} attest status", 120)
        m.check("attestation-ok-after-enrolment", rc == 0 and "quote verified" in o, o[-500:])

        # ---------------------------------------------------------------- 5. a plain reboot
        m.phase("reboot: opens by itself")
        reboot()
        m.check("vault-opens-by-itself-after-reboot", wait_vault(), n.execute(n.init.log("horcrux-measured-unlock", 40) + " | tail -n 30", 60)[1])
        m.check("vault-data-intact-after-reboot", sig_vault() == sig0, str(sig_vault()))
        pcr_boot2 = pcrs()
        m.note("pcrs-after-plain-reboot", True, f"moved vs sealing boot: {moved(pcr_seal, pcr_boot2)}")

        # ---------------------------------------------------------------- 6. THE NORMAL UPDATE
        if args.get("update", "1") not in ("", "0"):
            m.phase("the NORMAL update (emerge @world) and a reboot")
            kern_before = n.succeed("uname -r").strip()
            efi_before = n.succeed("find /boot/efi -iname '*.efi' -exec sha256sum {} + 2>/dev/null | sort; true")
            # An image of Dec 26 has the update tool of that day: its policy mask does not know the alias ebuilds of pruned builds (2027-01-01, run 73928) and a plain
            # world update then plans the newest alias of the old series (horcrux-bin-0.1.0_p202612261737, a build that cannot be installed again) and fails on it.
            # The documented way for a system installed before the fixes (the alias message says the same, migrate_old_install.py does it): the update tool and the
            # configuration first, then the world update. The test syncs first like the product's update does.
            brc, blog = bg("bridge", "emerge -1uv --color=n sys-apps/horcrux-repo-config sys-apps/horcrux-autoupdate sys-apps/horcrux-core", 1800)
            m.check("bridge-installs", brc == 0, blog[-600:])
            rc, log = bg("emerge-world", "emerge -vuUND --with-bdeps=y @world", int(args.get("update_timeout", 14400)))
            failed_pkgs = re.findall(r">>> Failed to emerge (\S+)", log)
            complete = rc == 0
            merged1 = len(re.findall(r">>> Installing", log))
            if not complete:
                # An unrelated package of the world can fail to build (found 2026-12-28: sys-apps/fwupd, libusb too old, not on the binhost yet). The owner would run the same
                # command again with --keep-going: the rest of the update (kernel, loader, libraries) is then installed. Reported, never hidden: proof.update.emerge_complete.
                m.note("emerge-world-first-try-failed", False, f"failed packages: {failed_pkgs}\n" + log[-400:])
                rc, log = bg("emerge-world-keep-going", "emerge -vuUND --with-bdeps=y --keep-going @world", int(args.get("update_timeout", 14400)))
                failed_pkgs = re.findall(r">>> Failed to emerge (\S+)", log) or failed_pkgs
            merged = merged1 + (0 if complete else len(re.findall(r">>> Installing", log)))
            m.check("normal-update-applied", merged > 0 or complete, f"complete={complete} failed={failed_pkgs} merged-in-last-run={merged}\n" + log[-500:])
            proof["update"] = {"emerge_complete": complete, "failed_packages": failed_pkgs, "merged_in_last_run": merged}
            bg("etc-update", "( etc-update --automode -5 || dispatch-conf || true )", 600)
            hook = n.execute("test -x /etc/kernel/postinst.d/90-horcrux-measured && echo present", 30)[1]
            reboot()
            m.check("vault-opens-by-itself-after-the-update", wait_vault(), n.execute(n.init.log("horcrux-measured-unlock", 40) + " | tail -n 30; tail -5 /var/log/horcrux-measured.log 2>/dev/null", 60)[1])
            m.check("vault-data-intact-after-the-update", sig_vault() == sig0, "")
            kern_after = n.succeed("uname -r").strip()
            efi_after = n.succeed("find /boot/efi -iname '*.efi' -exec sha256sum {} + 2>/dev/null | sort; true")
            pcr_up = pcrs()
            mv = moved(pcr_seal, pcr_up)
            proof["pcrs"]["sealed_boot"] = pcr_seal
            proof["pcrs"]["after_update"] = pcr_up
            proof["update"] |= {"kernel_before": kern_before, "kernel_after": kern_after, "efi_changed": efi_before != efi_after, "pcrs_moved": mv, "hook_present": hook.strip() == "present"}
            m.note("update-moved-these-pcrs", True, f"kernel {kern_before} -> {kern_after}; EFI binaries changed: {efi_before != efi_after}; PCRs moved vs the sealing boot: {mv} (PCR 7 moved: {7 in mv})")
            m.check("policy-pcr-7-did-not-move-with-the-update", 7 not in mv, f"moved {mv}")
            g_after = guests_sig()
            m.check("guests-intact-after-the-update", g_after == orig, json.dumps(g_after))
            n.succeed(f"{cli} status")
            rc, o = n.execute(f"{cli} hook post-update", 120)
            m.check("update-hook-says-it-still-works", "still unseals" in o, o[-300:])
            proof["unlock_survives_update"] = True
            save_proof()
            rc, o = n.execute(f"{cli} attest status", 120)
            open(os.path.join(out, "m7-attest-after-update.txt"), "w").write(o)
            m.check("attestation-verifies-after-the-update", "quote verified" in o, o[-500:])
            if mv:
                m.check("attestation-names-the-changed-boot-chain", rc == 2 and "CHANGED" in o and "disk unlock is not affected" in o, o[-700:])
                m.check("accept-new-baseline", n.execute(f"{cli} attest accept", 60)[0] == 0 and n.execute(f"{cli} attest status", 120)[0] == 0, "")
            else:
                m.note("update-moved-no-pcr", True, "this update did not move any measured PCR")
        else:
            m.note("update-skipped", True, "update=0")

        # ---------------------------------------------------------------- 7. a boot-loader file that differs (PCR 4)
        m.phase("a different boot loader binary")
        pcr_pre = pcrs()
        # a DIFFERENT but still valid loader file: the PE header build timestamp +1 (trailing bytes would make shim refuse the image: "Malformed binary after Attribute Certificate Table")
        n.succeed("""for f in $(find /boot/efi -iname '*.efi'); do cp -n $f $f.m7orig; python3 - $f <<'PY'
import struct, sys
b = bytearray(open(sys.argv[1], 'rb').read())
o = struct.unpack_from('<I', b, 0x3c)[0] + 8
struct.pack_into('<I', b, o, (struct.unpack_from('<I', b, o)[0] + 1) & 0xffffffff)
open(sys.argv[1], 'wb').write(b)
PY
done; sync""")
        reboot()
        pcr_ldr = pcrs()
        m.check("bootloader-change-moved-pcr-4", 4 in moved(pcr_pre, pcr_ldr), f"moved {moved(pcr_pre, pcr_ldr)}")
        m.check("vault-opens-after-a-bootloader-change", wait_vault(), "")
        m.check("vault-data-intact-after-bootloader-change", sig_vault() == sig0, "")
        proof["unlock_survives_bootloader_change"] = True
        proof["pcrs"]["after_bootloader_change"] = pcr_ldr
        n.succeed("for f in $(find /boot/efi -iname '*.efi.m7orig'); do mv -f $f ${f%.m7orig}; done; sync")
        save_proof()

        # ---------------------------------------------------------------- 8. the migrated install
        if args.get("migrate", "1") not in ("", "0"):
            m.phase("migrated install: adopt in place, reboot, way back, reboot")
            mcli = "/usr/bin/horcrux"
            rc, o = n.execute(f"{mcli} role migrate --help", 30)
            if not (rc == 0 and "start" in o):
                m.note("packaged-cli-has-no-role-migrate", True, "the updated system's horcrux has no `role migrate` yet: the branch build stands in")
                if not args.get("bin"):
                    raise AssertionError("no `role migrate` in the packaged horcrux and no bin= given")
                srv2 = subprocess.Popen([sys.executable, "-m", "http.server", str(HTTP_PORT), "--directory", d, "--bind", "0.0.0.0"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                try:
                    time.sleep(1)
                    n.succeed(f"curl -sf --retry 3 http://10.0.2.2:{HTTP_PORT}/horcrux -o /usr/local/libexec/horcrux-m7 && chmod 755 /usr/local/libexec/horcrux-m7", timeout=900)
                finally:
                    srv2.terminate()
                mcli = "/usr/local/libexec/horcrux-m7"
            rc, o = bg("migrate-start", f"{mcli} role migrate start --label db=work", 1800)
            m.check("migrate-start-done", rc == 0, o[-500:])
            m.check("vault-still-open-after-migrate-start", vault_open() and sig_vault() == sig0, "")
            m.check("migration-did-not-hide-measured-state", n.execute("test -s /var/lib/horcrux/m7/measured/state.json", 30)[0] == 0, "")
            reboot()
            m.check("vault-opens-by-itself-on-a-migrated-install", wait_vault(), "")
            m.check("vault-data-intact-on-a-migrated-install", sig_vault() == sig0, "")
            mig_sig = guests_sig()
            m.check("guests-identical-after-migrate", mig_sig == orig, json.dumps(mig_sig))
            rc, o = bg("migrate-back", f"{mcli} role migrate back", 900)
            m.check("migrate-back-done", rc == 0, o[-500:])
            reboot()
            m.check("vault-opens-by-itself-after-the-way-back", wait_vault() and sig_vault() == sig0, "")
            proof["migrated_install_unlocks"] = True
            save_proof()
        else:
            m.note("migrate-skipped", True, "migrate=0")

        # ---------------------------------------------------------------- 8b. THE BOOT LOADER IS REWRITTEN (grub-install --removable): capture, name the event
        if args.get("bootchain", "1") not in ("", "0"):
            m.phase("the boot loader is rewritten (grub-install --removable): PCRs and event log before and after")
            ALLP = "0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15"

            def capture(tag):
                n.execute("mountpoint -q /sys/kernel/security || mount -t securityfs none /sys/kernel/security", 30)
                n.execute(f"tpm2_eventlog /sys/kernel/security/tpm0/binary_bios_measurements > /root/evlog-{tag}.yaml 2>/root/evlog-{tag}.err; "
                          f"tpm2_pcrread sha256:{ALLP} > /root/pcrs-{tag}.txt 2>&1; "
                          f"(find /boot/efi -type f -exec sha256sum {{}} + | sort -k2; mokutil --sb-state; efibootmgr -v; ls -lR /boot/efi) > /root/esp-{tag}.txt 2>&1; true", 120)
                for f in (f"evlog-{tag}.yaml", f"pcrs-{tag}.txt", f"esp-{tag}.txt"):
                    n.get_file(f"/root/{f}", os.path.join(out, f"m7-{f}"))

            capture("before")
            pcr_b = pcrs()
            rc, o = n.execute(f"{cli} boot-files", 120)
            open(os.path.join(out, "m7-boot-files.txt"), "w").write(o)
            m.check("prediction-reads-the-real-shim", rc == 0 and "IS one of the levels read" in o, o[-600:])
            rc, o = bg("grub-install", "grub-install --target=x86_64-efi --efi-directory=/boot/efi --removable && grub-mkconfig -o /boot/grub/grub.cfg", 900)
            m.note("grub-install-ran", rc == 0, o[-600:])
            # what an administrator does next: nothing special, just reboots. The boot service's stop action prepares the vault for the next boot at shutdown
            # (the update hook does the same at once after a package; that path is tested against a real TPM in tools/measured/test-swtpm.sh)
            o = ""
            reboot()
            capture("after")
            pcr_a = pcrs()
            mv = moved(pcr_b, pcr_a)
            proof["bootloader_rewrite"] = {"pcrs_before": pcr_b, "pcrs_after": pcr_a, "moved": mv, "pcr7_moved": 7 in mv, 
                                          "event": "EV_EFI_VARIABLE_AUTHORITY SbatLevel (shim's vendor GUID 605dab50-...), the only PCR 7 event after the separator; gone when shim is replaced by plain GRUB"}
            m.note("grub-install-moved-these-pcrs", True, f"{mv} (PCR 7 moved: {7 in mv})")
            m.check("pcr-7-did-move-so-the-prediction-was-needed", 7 in mv, f"moved {mv}")
            ok = wait_vault(240)
            proof["bootloader_rewrite"]["vault_opened_by_itself"] = ok
            proof["unlock_survives_bootloader_rewrite"] = ok
            m.check("vault-opens-after-the-boot-loader-was-rewritten", ok, f"PCRs moved {mv}")
            if not ok:
                rc, o = n.execute(f"{cli} unlock --recovery-key-file /root/recovery.key", 120)
                m.check("recovery-key-opens-it-after-the-rewrite", rc == 0, o[-300:])
                rc, o = n.execute(f"{cli} reseal --recovery-key-file /root/recovery.key", 300)
                m.check("reseal-after-the-rewrite", rc == 0, o[-300:])
            else:
                m.check("vault-data-intact-after-the-rewrite", sig_vault() == sig0, "")
                st = n.succeed("cat /var/lib/horcrux/m7/measured/state.json")
                m.check("prepared-copies-removed-after-the-first-good-boot", '"next_boot": []' in st.replace("\n", "").replace("  ", "") or '"next_boot": []' in st, st[-300:])
                reboot()
                m.check("vault-opens-again-on-the-boot-after", wait_vault(240) and sig_vault() == sig0, "")
            # ---- a kernel RE-MERGE (what a person does after a failed boot): kernel + initramfs files are rewritten, grub.cfg regenerated, the next boot starts them
            if args.get("kernelmerge", "1") not in ("", "0"):
                m.phase("kernel re-merge + grub-mkconfig: kernel and initramfs files are rewritten")
                kh = "cd /boot && sha256sum vmlinuz* initramfs* kernel-* 2>/dev/null | sort -k2 | sha256sum | cut -c1-16; ls /boot | tr '\\n' ' '"
                k0 = n.succeed(kh).strip()
                pk0 = pcrs()
                # what a person does: re-merge the kernel package. Its dependency chain rebuilds sys-fs/zfs (kernel modules); on the old images no binary exists for the image's USE
                # and the build can fail: that is REPORTED (m7-kernel-remerge-with-deps.log), then the kernel package alone (--nodeps) rewrites the kernel files.
                rc0, klog0 = bg("kernel-remerge-with-deps", "emerge -1 --usepkg --ask=n sys-kernel/gentoo-kernel-bin", int(args.get("update_timeout", 3600)))
                m.note("kernel-remerge-with-dependencies", rc0 == 0, ("ok" if rc0 == 0 else "FAILED: ") + re.sub(r"\x1b\[[0-9;]*m", "", klog0)[-700:])
                proof["kernel_remerge_with_deps_ok"] = rc0 == 0
                rc, klog = bg("kernel-remerge", "{ emerge -1 --nodeps --usepkg --ask=n sys-kernel/gentoo-kernel-bin && kv=$(uname -r) && dracut --force --install /etc/hostname /boot/initramfs-$kv.img $kv && grub-mkconfig -o /boot/grub/grub.cfg; }", int(args.get("update_timeout", 3600)))
                k1 = n.succeed(kh).strip()
                m.check("kernel-remerge-ran", rc == 0, klog[-400:])
                m.check("kernel-files-were-rewritten", k0.split("\n")[0] != k1.split("\n")[0], f"{k0} -> {k1}")
                n.execute("/usr/libexec/horcrux-measured/run prepare-reboot", 120)
                reboot()
                kok = wait_vault(240) and sig_vault() == sig0
                pk = pcrs()
                mvk = moved(pk0, pk)
                m.check("kernel-move-moved-pcrs-but-not-7", 7 not in mvk and (9 in mvk or 8 in mvk or 4 in mvk), f"moved {mvk}")
                m.check("vault-opens-after-the-kernel-remerge", kok, "")
                proof["kernel_remerge"] = {"files_rewritten": k0.split("\n")[0] != k1.split("\n")[0], "vault_opened_by_itself": kok}
                proof["unlock_survives_kernel_move"] = kok and k0.split("\n")[0] != k1.split("\n")[0]
            save_proof()

        # ---------------------------------------------------------------- 9. a different Secure Boot variable store: must refuse
        if args.get("sbkey", "1") not in ("", "0"):
            m.phase("a different Secure Boot state (extra db key): PCR 7 moves, the vault must stay locked")
            pcr_ok = pcrs()
            n.execute("poweroff", 10)
            n.q.wait_exit(n.T(180))
            w = tempfile.mkdtemp(prefix="hxsb-")
            code, vars_raw = find_ovmf("x86_64")
            subprocess.check_call(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", f"{w}/k.pem", "-out", f"{w}/c.pem", "-subj", "/CN=m7 test db key", "-days", "30"], stderr=subprocess.DEVNULL)
            subprocess.check_call(["virt-fw-vars", "-i", vars_raw, "-o", f"{w}/vars.fd", "--add-db", "11111111-2222-3333-4444-555555555555", f"{w}/c.pem"])
            n.use_uefi_vars(f"{w}/vars.fd")
            n.start()
            n.q.expect(r"login:", n.T(120))   # a hint only: the ssh wait below decides. A 900 s wait here cost 15 min per reboot when the console no longer prints the prompt (run 443127: 6 reboots, 90 of 190 min)
            n.wait_for_ssh(600)
            n.wait_for_unit(P["svc"], 300)
            time.sleep(20)
            pcr_sb = pcrs()
            m.check("different-secure-boot-variables-moved-pcr-7", 7 in moved(pcr_ok, pcr_sb), f"moved {moved(pcr_ok, pcr_sb)}")
            m.check("vault-stays-locked", not vault_open() and n.execute(f"ls {MNT}/marker.txt 2>/dev/null", 30)[0] != 0, "the TPM refused, nothing opened")
            rc, o = n.execute(f"{cli} unlock", 120)
            m.check("unlock-refuses-in-plain-words", rc == 2 and "not the ones the key was sealed to" in o and "recovery key" in o, o[-500:])
            rc, o = n.execute(f"{cli} attest status", 120)
            m.check("attestation-says-the-unlock-will-fail", rc == 2 and "will not unlock by itself" in o, o[-500:])
            rc, o = n.execute(f"{cli} unlock --recovery-key-file /root/recovery.key", 120)
            m.check("recovery-key-opens-it", rc == 0 and sig_vault() == sig0, o[-300:])
            reboot()
            m.check("locked-again-after-reboot", not vault_open(), "")
            rc, o = n.execute(f"{cli} reseal --recovery-key-file /root/recovery.key", 300)
            m.check("reseal-with-the-recovery-key", rc == 0 and "sealed again" in o, o[-400:])
            rc, o = n.execute(f"{cli} unlock", 120)
            m.check("opens-by-itself-under-the-new-state", rc == 0 and sig_vault() == sig0, o[-300:])
            reboot()
            m.check("opens-at-boot-under-the-new-state", wait_vault() and sig_vault() == sig0, "")
            n.execute("poweroff", 10)
            n.q.wait_exit(n.T(180))
            n.use_uefi_vars(vars_raw)
            n.start()
            n.q.expect(r"login:", n.T(120))   # a hint only: the ssh wait below decides. A 900 s wait here cost 15 min per reboot when the console no longer prints the prompt (run 443127: 6 reboots, 90 of 190 min)
            n.wait_for_ssh(600)
            time.sleep(30)
            m.check("the-old-state-no-longer-opens-it", not vault_open(), "")
            proof["changed_secure_boot_refuses"] = True
            save_proof()
            shutil.rmtree(w, ignore_errors=True)
        save_proof()

    return Test(f"occlumency-measured-{os.path.basename(args.get('iso') or args.get('base') or 'image')}", nodes=[node], run=run, timeout=int(args.get("test_timeout", 36000)),
                description="old image -> seal -> normal update -> still unlocks; bootloader change; migrated install; changed Secure Boot refuses; attestation")

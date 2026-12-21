"""installer-qa2: round 2 of the tired-sysadmin QA (2026-12-18). One gate per finding; each fails on the round-1 code.

H-07 caps-lock / non-ASCII password hint, H-21 the install medium left in boots the installed disk, H-30/H-31/H-32 an interrupted install is
marked on the disk, says so at the next boot and is reported by the installer."""
import inspect
import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer"))
from liveinst import incomplete as INC  # noqa: E402
from liveinst import stages as ST  # noqa: E402
from liveinst import system as S  # noqa: E402

LI = os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer", "liveinst")


class Fake(S.Installer):
    def __init__(self, disks, efi=False):
        self.target = tempfile.mkdtemp()
        os.makedirs(self.target + "/boot")
        self.c = {"disks": disks}
        self.p = {"title": "Horcrux"}
        self.efi = efi
        self.logs, self.ran = [], []

    def log(self, m):
        self.logs.append(m)

    def run(self, cmd, check=True, **kw):
        self.ran.append(cmd)
        return 0


def fake_disk(first=b"\0" * 512):
    f = tempfile.NamedTemporaryFile(delete=False)
    f.write(first.ljust(512, b"\0") + b"\0" * 4096)
    f.close()
    return f.name


class PasswordHint(unittest.TestCase):          # H-07
    def test_all_caps_asks_about_caps_lock(self):
        self.assertIn("Caps Lock", S.password_hint("CORRECTHORSE12"))

    def test_non_ascii_is_flagged(self):
        self.assertIn("ASCII", S.password_hint("Pässwörd-9!xyzQ"))

    def test_normal_password_has_no_hint(self):
        self.assertEqual(S.password_hint("Kx9!mQv2-tle-77Zp"), "")
        self.assertEqual(S.password_hint(""), "")
        self.assertEqual(S.password_hint("1234-5678-9012"), "")      # no letters at all: nothing to say about case

    def test_the_admin_screen_shows_it(self):
        src = open(os.path.join(LI, "stages.py")).read()
        self.assertEqual(src.count("S.password_hint"), 2)            # user+password form and the root-password form


class StubBootSector(unittest.TestCase):         # H-30 / H-31 / H-32
    def test_stub_is_a_boot_sector_code_area(self):
        s = INC.stub()
        self.assertEqual(len(s), 440)
        self.assertEqual(s[0], 0xFA)                                  # cli: real-mode code, not text
        self.assertIn(INC.TOKEN, s)
        self.assertIn(b"NOT finished", s)
        self.assertIn(b"install medium", s)                          # says what to do
        self.assertEqual(s[0x32:0x34], b"\r\n")                       # the message starts exactly where `mov si,0x7c32` points
        self.assertIn(bytes([0xBE, 0x32, 0x7C]), s)
        self.assertIn(bytes([0xCD, 0x10]), s)                         # screen
        self.assertIn(bytes([0xCD, 0x14]), s)                         # serial

    def test_mark_detect_clear_uefi(self):
        d = fake_disk()
        inst = Fake([d], efi=True)
        self.assertFalse(INC.is_interrupted(d))
        INC.mark(inst)
        self.assertTrue(INC.is_interrupted(d))
        INC.clear(inst)
        self.assertFalse(INC.is_interrupted(d))
        os.unlink(d)

    def test_bios_grub_install_overwrites_then_park_puts_it_back_and_clear_restores_grub(self):
        d = fake_disk()
        inst = Fake([d])
        INC.mark(inst)
        grub = b"\xeb\x63GRUB-BOOT-IMG".ljust(440, b"\0")
        INC._write_code(d, grub)                                      # what grub-install does
        self.assertFalse(INC.is_interrupted(d))
        INC.PARK = tempfile.mkdtemp() + "/park-%s"
        INC.park(inst)
        self.assertTrue(INC.is_interrupted(d))                        # until the last step the disk still says "not finished"
        INC.clear(inst)
        self.assertEqual(INC.read_code(d), grub)                      # and the finished disk boots with GRUB's own code
        os.unlink(d)

    def test_release_removes_the_notice_so_grub_install_can_write_its_code(self):
        d = fake_disk()
        inst = Fake([d])
        INC.mark(inst)
        INC.release(inst)
        self.assertEqual(INC.read_code(d), b"\0" * 440)
        os.unlink(d)

    def test_partition_table_bytes_are_never_touched(self):
        d = fake_disk()
        with open(d, "r+b") as f:
            f.seek(446)
            f.write(b"\xAA" * 66)
        INC.mark(Fake([d]))
        with open(d, "rb") as f:
            f.seek(446)
            self.assertEqual(f.read(66), b"\xAA" * 66)
        os.unlink(d)

    def test_disk_note_tells_the_fix(self):
        d = fake_disk()
        INC.mark(Fake([d]))
        n = INC.disk_note({"path": d})
        self.assertIn("NOT finished", n)
        self.assertIn("install again", n)
        os.unlink(d)
        self.assertEqual(INC.disk_note({"path": "/nonexistent"}), "")

    def test_esp_notice_builds_a_standalone_grub_with_the_notice(self):
        inst = Fake([], efi=True)
        INC.esp_notice(inst, inst.target)
        cmd = [c for c in inst.ran if isinstance(c, list) and c[0] == "grub-mkstandalone"][0]
        from liveinst import arch as ARCH
        # the removable boot file depends on the CPU the tests run on (CI has arm64 runners)
        self.assertIn("EFI/BOOT/" + ARCH.boot()["efi_file"], " ".join(cmd))
        cfg = INC.esp_notice_cfg("Horcrux")
        self.assertIn("NOT finished", cfg)
        self.assertIn("serial", cfg)


class WiredIntoTheInstall(unittest.TestCase):
    def test_marked_right_after_partitioning_before_any_mkfs(self):
        src = inspect.getsource(S.Installer.stage_disk)
        self.assertLess(src.index("self.partition()"), src.index("incomplete.mark"))
        self.assertLess(src.index("incomplete.mark"), src.index("self.mkfs()"))

    def test_bios_notice_is_restored_after_grub_install_and_cleared_last(self):
        b = inspect.getsource(S.Installer.bootloader)
        self.assertLess(b.index("incomplete.release"), b.index('"--target=i386-pc"'))      # grub-install keeps existing boot code (measured)
        self.assertLess(b.index('"--target=i386-pc"'), b.index("incomplete.park"))
        f = inspect.getsource(S.Installer.finish)
        self.assertLess(f.index("write_done_marker"), f.index("umount"))
        self.assertLess(f.index("luksroot.finish_stage"), f.index("incomplete.clear"))
        self.assertLess(f.index("incomplete.clear"), f.index("install finished"))

    def test_done_marker_is_written_into_boot(self):
        inst = Fake([])
        INC.write_done_marker(inst)
        self.assertTrue(os.path.exists(inst.target + "/boot/.horcrux-installed"))

    def test_list_disks_reports_the_flag(self):
        src = inspect.getsource(S.list_disks)
        self.assertIn("incomplete.is_interrupted", src)

    def test_disk_screen_says_what_to_do(self):
        a = open(os.path.join(LI, "app.py")).read()
        self.assertIn("was NOT finished", a)
        t = open(os.path.join(LI, "tui.py")).read()
        self.assertIn('d.get("interrupted")', t)


class ConsolePortFindings(unittest.TestCase):       # Patronus P-01/P-02/P-05/P-12/P-13/P-18/P-27/P-28 (shared consolemenu.py)
    def pr(self, roles, ports, opts=()):
        from liveinst import consolemenu as C
        return C.port_problems(roles, list(opts), ports)

    def test_wan_without_a_lease_names_the_cable_and_the_fix(self):          # P-01, P-02, P-27
        out = self.pr(("enp0s3", "enp0s4"), [{"name": "enp0s3", "link": True, "ip": "169.254.231.195/16"},
                                               {"name": "enp0s4", "link": True, "ip": "192.168.1.1/24"}])
        self.assertEqual(len(out), 1)
        self.assertIn("WAN port enp0s3 has no address", out[0])
        self.assertIn("option 1", out[0])

    def test_wan_without_cable_is_not_nagged_about_a_lease(self):
        self.assertEqual(self.pr(("a", "b"), [{"name": "a", "link": False, "ip": ""}, {"name": "b", "link": True, "ip": "192.168.1.1/24"}]), [])

    def test_a_port_with_a_cable_and_no_role_is_reported(self):              # P-12, P-13, P-28
        out = self.pr(("a", "b"), [{"name": "a", "link": True, "ip": "10.0.0.5/24"}, {"name": "b", "link": True, "ip": "192.168.1.1/24"},
                                    {"name": "enp1s0", "link": True, "ip": "10.77.0.15/24"}])
        self.assertEqual(len(out), 1)
        self.assertIn("enp1s0", out[0])
        self.assertIn("no role", out[0])

    def test_an_optional_port_has_a_role(self):
        self.assertEqual(self.pr(("a", "b"), [{"name": "a", "link": True, "ip": "10.0.0.5/24"}, {"name": "b", "link": True, "ip": "192.168.1.1/24"},
                                              {"name": "c", "link": True, "ip": "172.16.0.1/24"}], opts=["c"]), [])

    def test_lan_overlapping_wan_is_reported_at_boot(self):                  # P-18
        out = self.pr(("w", "l"), [{"name": "w", "link": True, "ip": "10.0.2.15/24"}, {"name": "l", "link": True, "ip": "10.0.2.1/24"}])
        self.assertEqual(len(out), 1)
        self.assertIn("overlaps the WAN", out[0])

    def test_subnet_clash_helper(self):                                      # P-05: option 2 on the wrong port
        from liveinst import consolemenu as C
        self.assertEqual(C.subnet_clash("192.168.1.1/24", [("enp0s4", "192.168.1.1/24")]), ("enp0s4", "192.168.1.1/24"))
        self.assertIsNone(C.subnet_clash("192.168.2.1/24", [("enp0s4", "192.168.1.1/24")]))
        self.assertIsNone(C.subnet_clash("garbage", [("x", "10.0.0.1/8")]))

    def test_wired_into_the_header_and_option_2(self):
        src = open(os.path.join(LI, "consolemenu.py")).read()
        self.assertIn("port_problems(self.roles()", src)
        self.assertIn("subnet_clash(addr, others)", src)
        self.assertIn("[{role}]", src)                                       # the role is printed next to each port of the option-1/2 list


class SmallDiskIsNamed(unittest.TestCase):         # P-10
    def test_a_disk_under_2gb_is_reported_not_dropped_silently(self):
        import json
        from unittest.mock import patch
        out = json.dumps({"blockdevices": [
            {"name": "vda", "path": "/dev/vda", "size": 20 * 10**9, "type": "disk", "rm": 0, "rota": 0},
            {"name": "vdb", "path": "/dev/vdb", "size": 10**9, "type": "disk", "rm": 0, "rota": 0}]})
        with patch.object(S, "sh", lambda *a, **k: (0, out)), patch.object(S, "live_disk_name", lambda: ""):
            disks = S.list_disks()
        self.assertEqual([d["path"] for d in disks], ["/dev/vda"])
        self.assertIn("/dev/vdb", S.too_small_note())
        self.assertIn("smaller than 2 GB", S.too_small_note())


class FirstLoginUserService(unittest.TestCase):    # H-25
    STACK = "session\toptional\tpam_lastlog.so never showfailed\n-session\toptional\tpam_openrc.so\nsession\toptional\tpam_mail.so\n"

    def test_pam_openrc_is_commented_out_and_nothing_else_changes(self):
        from liveinst import initsys
        out = initsys.pam_openrc_off(self.STACK)
        active = [l for l in out.splitlines() if l.strip() and not l.lstrip().startswith("#")]
        self.assertFalse(any("pam_openrc" in l for l in active))
        self.assertIn("pam_lastlog.so", out)
        self.assertIn("pam_mail.so", out)
        self.assertEqual(initsys.pam_openrc_off(out), out)           # idempotent
        self.assertTrue(out.endswith("\n"))

    def test_server_openrc_install_applies_it_desktop_does_not(self):
        src = inspect.getsource(S.Installer.cfg_hardening)
        self.assertIn("pam_openrc_off", src)
        self.assertIn('!= "desktop"', src)
        self.assertIn('== "openrc"', src)


class EixWithoutTree(unittest.TestCase):          # H-41
    def inst(self, tree, output=("",), rc=0):
        i = Fake([])
        os.makedirs(i.target + "/usr/bin")
        open(i.target + "/usr/bin/eix-update", "w").close()
        os.makedirs(i.target + "/etc/portage/repos.conf")
        open(i.target + "/etc/portage/repos.conf/a.conf", "w").write("[DEFAULT]\nmain-repo = gentoo\n[gentoo]\nlocation = /var/db/repos/gentoo\n[horcrux]\nlocation = /var/db/repos/horcrux\n")
        open(i.target + "/etc/portage/repos.conf/b.conf", "w").write("[hx-local]\nlocation = /etc/portage/hx-local-repo\n")
        if tree:
            os.makedirs(i.target + "/var/db/repos/gentoo/profiles")
            open(i.target + "/var/db/repos/gentoo/profiles/categories", "w").close()

        def run(cmd, check=True, line_cb=None, **kw):
            i.ran.append(cmd)
            for l in output:
                (line_cb or i.log)(l)
            return rc
        i.run = run
        return i

    def test_no_tree_builds_an_empty_index_without_sourcing_overlays(self):
        i = self.inst(False)
        i.eix_update()
        self.assertEqual(i.ran, [["eix-update", "-q", "-x", "horcrux", "-x", "hx-local"]])      # a valid empty cache, so eix never says "forget to eix-update"
        self.assertNotIn("-X", i.ran[0])          # eix-update has no -X: "unknown option", exit 1, no cache (nightly 54360)
        self.assertTrue(any("empty for now" in l for l in i.logs))
        self.assertFalse(any("inherit" in l for l in i.logs))

    def test_tree_present_runs_eix_and_hides_its_raw_failures(self):
        i = self.inst(True, ("ebuild failed with status 1", "python-single-r1.eclass could not be found by inherit()"), rc=0)
        i.eix_update()
        self.assertEqual(len(i.ran), 1)
        self.assertFalse(any("inherit" in l for l in i.logs))             # raw spew never reaches the install screen
        self.assertTrue(any(l.startswith("warning: the package search index") for l in i.logs))

    def test_clean_run_logs_nothing(self):
        i = self.inst(True)
        i.eix_update()
        self.assertEqual(i.logs, [])

    def test_eix_update_is_only_called_through_the_guard(self):
        src = inspect.getsource(S)
        self.assertEqual(src.count('"eix-update", "-q"'), 1)      # the only call site; -X is appended only for the empty-tree case
        self.assertIn("self.eix_update()", inspect.getsource(S.Installer.stage_machine))


class IsoMenuBootsTheInstalledDisk(unittest.TestCase):    # H-21
    def cfg(self, arch="x86_64"):
        return subprocess.run(["bash", os.path.join(HERE, "..", "boot", "gen-grub-cfg.sh"), "VOL", "Horcrux", "horcrux", arch],
                              capture_output=True, text=True, check=True).stdout

    def test_installed_entry_comes_first_so_it_is_the_default(self):
        c = self.cfg()
        self.assertIn("/.horcrux-installed", c)
        self.assertIn("set default=0", c)
        self.assertLess(c.index("Boot the INSTALLED system"), c.index("Graphical install"))
        self.assertLess(c.index("search --no-floppy --file --set=hxinst"), c.index("Boot the INSTALLED system"))
        self.assertIn("remove the install medium", c)

    def test_entry_is_hidden_unless_an_installed_system_was_found(self):
        c = self.cfg()
        self.assertIn('if [ -n "$hxdisk" ]; then', c)

    def test_the_medium_grub_has_the_modules_to_find_it(self):
        # the EFI GRUB of the ISO only has what is embedded: reading the installed /boot (ext4) and the regexp that picks the disk out of $hxinst
        with open(os.path.join(HERE, "..", "assemble-iso.sh")) as f:
            mods = [l for l in f if l.startswith("MODS=")][0].split()
        self.assertIn("ext2", mods)
        self.assertIn("regexp", mods)
        self.assertIn("insmod ext2", self.cfg())      # BIOS GRUB loads fs drivers on demand only when the files exist: be explicit

    def test_chainloads_the_right_file_per_boot_method_and_arch(self):
        self.assertIn("chainloader /EFI/BOOT/BOOTX64.EFI", self.cfg())
        self.assertIn("chainloader /EFI/BOOT/BOOTAA64.EFI", self.cfg("aarch64"))
        self.assertIn("chainloader +1", self.cfg())


if __name__ == "__main__":
    unittest.main()

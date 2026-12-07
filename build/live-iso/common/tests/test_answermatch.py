"""One answers volume for several machines (multi-machine unattended-install stick): pick THIS machine's entry by DMI + NIC addresses,
refuse every other machine before anything is written (and power it off), consume the used entry after a successful install so the
stick neither re-installs the machine nor keeps its disk passphrase, and point the firmware at the installed disk."""
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
COMMON = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(COMMON, "overlay", "usr", "lib", "live-installer"))
from liveinst import answermatch as AM  # noqa: E402
from liveinst import system as S  # noqa: E402

SURFACE = {"dmi": {"sys_vendor": "Microsoft Corporation", "product_name": "Surface with Windows 8 Pro"}, "macs": ["28:18:78:00:00:01"]}
LAPTOP = {"dmi": {"sys_vendor": "LENOVO", "product_name": "21KH", "product_serial": "SER123"}, "macs": ["84:ba:59:00:00:02"]}


def write(p, text, mode=0o600):
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "w") as f:
        f.write(text)
    os.chmod(p, mode)


def entry(vol, name, rule, extra=""):
    lines = ["[match]"]
    if rule.get("macs"):
        lines.append("macs = [" + ", ".join(f'"{m}"' for m in rule["macs"]) + "]")
    if rule.get("dmi"):
        lines.append("dmi = { " + ", ".join(f'{k} = "{v}"' for k, v in rule["dmi"].items()) + " }")
    lines += ["[media]", "consume = true", "[global]", f'hostname = "{name}"', 'ssh_keys = ["ssh-ed25519 AAAA k"]', extra]
    write(os.path.join(vol, "machines", name, "answer.toml"), "\n".join(lines) + "\n")
    write(os.path.join(vol, "machines", name, "profile", "profile.toml"), f'schema = 1\n[machine]\nhostname = "{name}"\n')


class Match(unittest.TestCase):
    def test_dmi_is_case_and_space_insensitive_and_every_key_must_hold(self):
        ident = {"dmi": {"sys_vendor": "LENOVO", "product_name": " 21KH ", "product_serial": "SER123"}, "macs": ["84:ba:59:00:00:02"]}
        self.assertTrue(AM.match({"dmi": {"sys_vendor": "lenovo", "product_name": "21kh"}}, ident)[0])
        ok, why = AM.match({"dmi": {"product_name": "21KH", "product_serial": "OTHER"}}, ident)
        self.assertFalse(ok)
        self.assertIn("product_serial", why[0])

    def test_one_listed_mac_is_enough_but_none_refuses(self):
        ident = {"dmi": {"product_name": "21KH"}, "macs": ["84:ba:59:00:00:02", "5c:b4:7e:00:00:03"]}
        self.assertTrue(AM.match({"dmi": {"product_name": "21KH"}, "macs": ["AA:BB:CC:DD:EE:FF", "5C:B4:7E:00:00:03"]}, ident)[0])
        self.assertFalse(AM.match({"dmi": {"product_name": "21KH"}, "macs": ["aa:bb:cc:dd:ee:ff"]}, ident)[0])

    def test_same_model_other_unit_is_refused(self):
        """two machines of one model: the NIC address (or serial) tells them apart"""
        other = {"dmi": dict(LAPTOP["dmi"], product_serial="SER999"), "macs": ["84:ba:59:99:99:99"]}
        self.assertFalse(AM.match(LAPTOP, other)[0])
        self.assertFalse(AM.match({"dmi": {"product_name": "21KH"}, "macs": LAPTOP["macs"]}, other)[0])

    def test_bad_rules_never_match(self):
        ident = {"dmi": {"product_name": "x"}, "macs": []}
        for rule in ({}, {"dmi": {}}, {"dmi": {"nonsense": "x"}}, {"macs": ["not-a-mac"]}, {"serial": "x"}, {"dmi": {"product_name": " "}}):
            self.assertFalse(AM.match(rule, ident)[0], rule)
            self.assertTrue(AM.rule_problems(rule), rule)

    def test_identity_reads_dmi_and_nic_addresses(self):
        root = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, root, True)
        dmi, net = os.path.join(root, "dmi"), os.path.join(root, "net")
        write(os.path.join(dmi, "product_name"), "Surface with Windows 8 Pro\n", 0o644)
        write(os.path.join(dmi, "sys_vendor"), "Microsoft Corporation\n", 0o644)
        write(os.path.join(net, "wlan0", "address"), "28:18:78:00:00:01\n", 0o644)
        write(os.path.join(net, "lo", "address"), "00:00:00:00:00:00\n", 0o644)
        write(os.path.join(net, "enp0", "address"), "7C:C2:C6:00:00:04\n", 0o644)
        ident = AM.identity(dmi, net)
        self.assertEqual(ident["dmi"]["product_name"], "Surface with Windows 8 Pro")
        self.assertEqual(ident["macs"], ["28:18:78:00:00:01", "7c:c2:c6:00:00:04"])
        self.assertTrue(AM.match(SURFACE, ident)[0])


class Select(unittest.TestCase):
    def setUp(self):
        self.vol = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.vol, True)
        entry(self.vol, "tablet", SURFACE)
        entry(self.vol, "laptop", LAPTOP)

    def test_picks_the_matching_entry(self):
        sel = AM.select(self.vol, LAPTOP, log=lambda s: None)
        self.assertEqual(sel.name, "laptop")
        self.assertTrue(sel.answer.endswith("machines/laptop/answer.toml"))
        self.assertTrue(sel.media()["consume"])

    def test_unknown_machine_is_refused(self):
        with self.assertRaises(AM.Refused) as cm:
            AM.select(self.vol, {"dmi": {"product_name": "Other PC"}, "macs": ["11:22:33:44:55:66"]}, log=lambda s: None)
        self.assertIn("no machine entry matches", str(cm.exception))

    def test_entry_without_match_refuses_the_whole_medium(self):
        write(os.path.join(self.vol, "machines", "loose", "answer.toml"), '[global]\nhostname = "x"\n')
        with self.assertRaises(AM.Refused):
            AM.select(self.vol, LAPTOP, log=lambda s: None)

    def test_two_matching_entries_refuse(self):
        entry(self.vol, "laptop2", {"dmi": {"product_name": "21KH"}})
        with self.assertRaises(AM.Refused) as cm:
            AM.select(self.vol, LAPTOP, log=lambda s: None)
        self.assertIn("more than one", str(cm.exception))

    def test_single_answer_file_with_match(self):
        vol = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, vol, True)
        write(os.path.join(vol, "answer.toml"), '[match]\ndmi = { product_name = "21KH" }\n[global]\nhostname = "x"\n')
        self.assertIsNotNone(AM.select(vol, LAPTOP, log=lambda s: None))
        with self.assertRaises(AM.Refused):
            AM.select(vol, SURFACE, log=lambda s: None)

    def test_legacy_volume_unchanged(self):
        vol = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, vol, True)
        write(os.path.join(vol, "answer.toml"), '[global]\nhostname = "x"\n')
        sel = AM.select(vol, SURFACE, log=lambda s: None)
        self.assertEqual(sel.rel, "")
        self.assertEqual(sel.media(), {})
        self.assertIsNone(AM.select(tempfile.mkdtemp(), SURFACE, log=lambda s: None))

    def test_check_answers_for_kernel_arg_files(self):
        AM.check_answers({"global": {}}, SURFACE)
        AM.check_answers({"match": SURFACE}, SURFACE)
        with self.assertRaises(AM.Refused):
            AM.check_answers({"match": LAPTOP}, SURFACE)


class Consume(unittest.TestCase):
    def setUp(self):
        self.vol = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.vol, True)
        entry(self.vol, "laptop", LAPTOP, extra='[disk]\nluks_passphrase = "secret-passphrase-123"')
        entry(self.vol, "tablet", SURFACE)
        self.mnt = os.path.join(self.vol, "..", os.path.basename(self.vol) + "-mnt")
        self.addCleanup(shutil.rmtree, self.mnt, True)

    def fake_sh(self, calls):
        def sh(argv, *a, **k):
            calls.append(list(argv))
            if argv[0] == "mount":
                os.rmdir(argv[-1]) if os.path.isdir(argv[-1]) else None
                os.symlink(self.vol, argv[-1])        # the "mount" shows the volume read-write
            if argv[0] == "umount":
                os.unlink(argv[-1])
            return 0, ""
        return sh

    def test_consume_deletes_secrets_writes_marker_and_blocks_a_second_install(self):
        sel = AM.select(self.vol, LAPTOP, log=lambda s: None)
        st = {"device": "/dev/sdb4", "rel": sel.rel, "media": sel.media(), "match": sel.answers["match"]}
        calls, out = [], []
        self.assertTrue(AM.consume(self.fake_sh(calls), "laptop", log=out.append, mnt=self.mnt, when="2026-12-07T00:00:00Z", state=st))
        self.assertIn(["mount", "-o", "rw", "/dev/sdb4", self.mnt], calls)
        self.assertEqual(calls[-1][0], "umount")
        d = os.path.join(self.vol, "machines", "laptop")
        self.assertFalse(os.path.exists(os.path.join(d, "answer.toml")))
        self.assertFalse(os.path.exists(os.path.join(d, "profile")))
        marker = open(os.path.join(d, AM.MARKER)).read()
        self.assertNotIn("secret-passphrase", marker)
        self.assertIn('product_name = "21KH"', marker)
        self.assertTrue(os.path.exists(os.path.join(self.vol, "machines", "tablet", "answer.toml")), "other entries stay")
        with self.assertRaises(AM.AlreadyInstalled):
            AM.select(self.vol, LAPTOP, log=lambda s: None)
        self.assertEqual(AM.select(self.vol, SURFACE, log=lambda s: None).name, "tablet")
        self.assertTrue(any("AUTOINSTALL-CONSUMED" in l for l in out))

    def test_consume_writes_the_boot_cfg_that_chainloads_the_installed_esp(self):
        sel = AM.select(self.vol, LAPTOP, log=lambda s: None)
        st = {"device": "/dev/sdb4", "rel": sel.rel, "media": sel.media(), "match": sel.answers["match"]}
        self.assertTrue(AM.consume(self.fake_sh([]), "laptop", log=lambda s: None, mnt=self.mnt, state=st, esp_uuid="7192-A091"))
        cfg = open(os.path.join(self.vol, "machines", "laptop", AM.BOOT_CFG)).read()
        self.assertIn("search --no-floppy --fs-uuid --set=hx_esp 7192-A091", cfg)
        self.assertIn('chainloader "($hx_esp)/EFI/BOOT/BOOTX64.EFI"', cfg)
        self.assertLess(cfg.index('configfile "($hx_esp)/EFI/BOOT/grub.cfg"'), cfg.index("chainloader"), "the installed GRUB config first")
        self.assertNotIn("secret-passphrase", cfg)

    def test_consume_without_or_with_a_bad_esp_uuid_writes_no_boot_cfg(self):
        for u in (None, "7192 A091; boot"):
            v = tempfile.mkdtemp()
            self.addCleanup(shutil.rmtree, v, True)
            entry(v, "laptop", LAPTOP)
            self.vol = v
            st = {"device": "/dev/sdb4", "rel": "machines/laptop", "media": {"consume": True}, "match": LAPTOP}
            self.assertTrue(AM.consume(self.fake_sh([]), "laptop", log=lambda s: None, mnt=self.mnt + "x", state=st, esp_uuid=u))
            self.assertFalse(os.path.exists(os.path.join(v, "machines", "laptop", AM.BOOT_CFG)))
            self.assertTrue(os.path.exists(os.path.join(v, "machines", "laptop", AM.MARKER)))

    def test_esp_uuid_reads_the_installed_esp(self):
        def sh(argv, *a, **k):
            if argv[0] == "blkid":
                return 0, "7192-A091\n"
            return 0, ""
        with mock.patch.object(AM, "esp_of", lambda disks, sh: ("/dev/nvme0n1", 1, "/dev/nvme0n1p1")):
            self.assertEqual(AM.esp_uuid(["/dev/nvme0n1"], sh), "7192-A091")
        with mock.patch.object(AM, "esp_of", lambda disks, sh: None):
            self.assertIsNone(AM.esp_uuid(["/dev/nvme0n1"], sh))

    def test_no_consume_without_the_media_flag(self):
        st = {"device": "/dev/sdb4", "rel": "machines/laptop", "media": {}, "match": {}}
        self.assertFalse(AM.consume(lambda *a, **k: (0, ""), "laptop", log=lambda s: None, mnt=self.mnt, state=st))
        self.assertTrue(os.path.exists(os.path.join(self.vol, "machines", "laptop", "answer.toml")))

    def test_consume_never_raises(self):
        st = {"device": "/dev/sdb4", "rel": "machines/laptop", "media": {"consume": True}, "match": {}}
        out = []
        self.assertFalse(AM.consume(lambda *a, **k: (32, ""), "laptop", log=out.append, mnt=self.mnt, state=st))
        self.assertIn("failed", out[0])


class FindAnswerFile(unittest.TestCase):
    """system.find_answer_file on a multi-machine volume: the matching entry's answer + profile end up where the installer expects them"""
    def run_find(self, vol, ident):
        root = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, root, True)
        mnt, copy_to, sel_file = os.path.join(root, "answers-media"), os.path.join(root, "answers.toml"), os.path.join(root, "sel.json")
        calls = []

        def fake_sh(argv, *a, **k):
            calls.append(list(argv))
            if argv[0] == "blkid":
                return 0, "/dev/sdb4\n"
            if argv[0] == "mount":
                shutil.copytree(vol, mnt, dirs_exist_ok=True)
            if argv[0] == "umount":
                shutil.rmtree(mnt)
                os.makedirs(mnt)
            return 0, ""
        real_select = AM.select
        with mock.patch.object(S, "sh", fake_sh), mock.patch.object(S, "ANSWERS_MNT", mnt), mock.patch.object(S, "ANSWERS_COPY", copy_to), \
                mock.patch.object(S.os.path, "ismount", lambda p: False), mock.patch.object(AM, "SELECTED", sel_file), \
                mock.patch.object(AM, "select", lambda m, ident_=None, log=print: real_select(m, ident, log=lambda s: None)), \
                mock.patch.object(AM, "remember", lambda dev, sel, path=sel_file: real_remember(dev, sel, path)):
            got = S.find_answer_file("horcrux", "root=live:UUID=x")
        return got, mnt, copy_to, sel_file, calls

    def test_entry_and_profile_staged(self):
        vol = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, vol, True)
        entry(vol, "tablet", SURFACE)
        entry(vol, "laptop", LAPTOP)
        got, mnt, copy_to, sel_file, calls = self.run_find(vol, LAPTOP)
        self.assertEqual(got, copy_to)
        self.assertIn('hostname = "laptop"', open(copy_to).read())
        self.assertEqual(oct(os.stat(copy_to).st_mode & 0o777), "0o600")
        self.assertIn('hostname = "laptop"', open(os.path.join(mnt, "profile", "profile.toml")).read())
        self.assertEqual(AM.selected(sel_file)["rel"], "machines/laptop")

    def test_wrong_machine_raises_after_unmounting(self):
        vol = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, vol, True)
        entry(vol, "laptop", LAPTOP)
        with self.assertRaises(AM.Refused):
            self.run_find(vol, SURFACE)


real_remember = AM.remember


class BootNext(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.root, True)
        self.dmi, self.efi = os.path.join(self.root, "dmi"), os.path.join(self.root, "efi")
        os.makedirs(self.efi)
        write(os.path.join(self.dmi, "sys_vendor"), "LENOVO\n", 0o644)

    def test_creates_entry_and_sets_bootnext(self):
        calls = []

        def sh(argv, *a, **k):
            calls.append(list(argv))
            if argv[0] == "efibootmgr" and "-c" in argv:
                return 0, "BootCurrent: 0015\nBootOrder: 0003,0000\nBoot0000* Windows Boot Manager\nBoot0003* Horcrux\tHD(1,GPT,...)\n"
            return 0, ""
        with mock.patch.object(AM, "esp_of", lambda disks, sh: ("/dev/nvme0n1", 1)):
            self.assertTrue(AM.boot_disk_next(sh, ["/dev/nvme0n1"], "Horcrux", log=lambda s: None, dmi=self.dmi, efi=self.efi))
        self.assertEqual(calls[0][:3], ["efibootmgr", "-c", "-d"])
        self.assertIn("\\EFI\\BOOT\\BOOTX64.EFI", calls[0])
        self.assertEqual(calls[1], ["efibootmgr", "-n", "0003"])

    def test_apple_firmware_and_bios_are_left_alone(self):
        write(os.path.join(self.dmi, "sys_vendor"), "Apple Inc.\n", 0o644)
        sh = mock.Mock(side_effect=AssertionError("no efibootmgr on a Mac"))
        self.assertFalse(AM.boot_disk_next(sh, ["/dev/nvme0n1"], "Horcrux", log=lambda s: None, dmi=self.dmi, efi=self.efi))
        self.assertFalse(AM.boot_disk_next(sh, ["/dev/nvme0n1"], "Horcrux", log=lambda s: None, dmi=self.dmi, efi=os.path.join(self.root, "none")))


class InitScript(unittest.TestCase):
    def setUp(self):
        self.s = open(os.path.join(COMMON, "overlay/etc/init.d/live-installer")).read()

    def test_refusal_powers_off_before_restart_and_fallback(self):
        i = self.s.index("grep -q '^AUTOINSTALL-REFUSED'")
        blk = self.s[i:].split("\n\t\tfi\n", 1)[0]
        self.assertIn("echo o > /proc/sysrq-trigger", blk)
        self.assertLess(i, self.s.index('if [ "$after" = reboot ]; then\n\t\t\t# NOT /sbin/reboot'))
        self.assertLess(i, self.s.index("INSTALLER-FALLBACK-INTERACTIVE"))

    def test_shell_syntax(self):
        r = subprocess.run(["sh", "-n", os.path.join(COMMON, "overlay/etc/init.d/live-installer")], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)


class GrubModules(unittest.TestCase):
    def test_smbios_in_signed_and_unsigned_grub(self):
        s = open(os.path.join(COMMON, "boot", "secureboot-sign.sh")).read()
        self.assertIn("smbios", s.split('SB_GRUB_MODS="')[1].split('"')[0].split())
        a = open(os.path.join(COMMON, "assemble-iso.sh")).read()
        self.assertIn("smbios", a.split('MODS="chain ')[1].split('"')[0].split())


if __name__ == "__main__":
    unittest.main()
"""One answers volume for several machines (multi-machine unattended-install stick): pick THIS machine's entry by DMI + NIC addresses,
refuse every other machine before anything is written (and power it off), consume the used entry after a successful install so the
stick neither re-installs the machine nor keeps its disk passphrase, and point the firmware at the installed disk."""
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
COMMON = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(COMMON, "overlay", "usr", "lib", "live-installer"))
from liveinst import answermatch as AM  # noqa: E402
from liveinst import system as S  # noqa: E402

SURFACE = {"dmi": {"sys_vendor": "Microsoft Corporation", "product_name": "Surface with Windows 8 Pro"}, "macs": ["28:18:78:00:00:01"]}
LAPTOP = {"dmi": {"sys_vendor": "LENOVO", "product_name": "21KH", "product_serial": "SER123"}, "macs": ["84:ba:59:00:00:02"]}


def write(p, text, mode=0o600):
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "w") as f:
        f.write(text)
    os.chmod(p, mode)


def entry(vol, name, rule, extra=""):
    lines = ["[match]"]
    if rule.get("macs"):
        lines.append("macs = [" + ", ".join(f'"{m}"' for m in rule["macs"]) + "]")
    if rule.get("dmi"):
        lines.append("dmi = { " + ", ".join(f'{k} = "{v}"' for k, v in rule["dmi"].items()) + " }")
    lines += ["[media]", "consume = true", "[global]", f'hostname = "{name}"', 'ssh_keys = ["ssh-ed25519 AAAA k"]', extra]
    write(os.path.join(vol, "machines", name, "answer.toml"), "\n".join(lines) + "\n")
    write(os.path.join(vol, "machines", name, "profile", "profile.toml"), f'schema = 1\n[machine]\nhostname = "{name}"\n')


class Match(unittest.TestCase):
    def test_dmi_is_case_and_space_insensitive_and_every_key_must_hold(self):
        ident = {"dmi": {"sys_vendor": "LENOVO", "product_name": " 21KH ", "product_serial": "SER123"}, "macs": ["84:ba:59:00:00:02"]}
        self.assertTrue(AM.match({"dmi": {"sys_vendor": "lenovo", "product_name": "21kh"}}, ident)[0])
        ok, why = AM.match({"dmi": {"product_name": "21KH", "product_serial": "OTHER"}}, ident)
        self.assertFalse(ok)
        self.assertIn("product_serial", why[0])

    def test_one_listed_mac_is_enough_but_none_refuses(self):
        ident = {"dmi": {"product_name": "21KH"}, "macs": ["84:ba:59:00:00:02", "5c:b4:7e:00:00:03"]}
        self.assertTrue(AM.match({"dmi": {"product_name": "21KH"}, "macs": ["AA:BB:CC:DD:EE:FF", "5C:B4:7E:00:00:03"]}, ident)[0])
        self.assertFalse(AM.match({"dmi": {"product_name": "21KH"}, "macs": ["aa:bb:cc:dd:ee:ff"]}, ident)[0])

    def test_same_model_other_unit_is_refused(self):
        """two machines of one model: the NIC address (or serial) tells them apart"""
        other = {"dmi": dict(LAPTOP["dmi"], product_serial="SER999"), "macs": ["84:ba:59:99:99:99"]}
        self.assertFalse(AM.match(LAPTOP, other)[0])
        self.assertFalse(AM.match({"dmi": {"product_name": "21KH"}, "macs": LAPTOP["macs"]}, other)[0])

    def test_bad_rules_never_match(self):
        ident = {"dmi": {"product_name": "x"}, "macs": []}
        for rule in ({}, {"dmi": {}}, {"dmi": {"nonsense": "x"}}, {"macs": ["not-a-mac"]}, {"serial": "x"}, {"dmi": {"product_name": " "}}):
            self.assertFalse(AM.match(rule, ident)[0], rule)
            self.assertTrue(AM.rule_problems(rule), rule)

    def test_identity_reads_dmi_and_nic_addresses(self):
        root = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, root, True)
        dmi, net = os.path.join(root, "dmi"), os.path.join(root, "net")
        write(os.path.join(dmi, "product_name"), "Surface with Windows 8 Pro\n", 0o644)
        write(os.path.join(dmi, "sys_vendor"), "Microsoft Corporation\n", 0o644)
        write(os.path.join(net, "wlan0", "address"), "28:18:78:00:00:01\n", 0o644)
        write(os.path.join(net, "lo", "address"), "00:00:00:00:00:00\n", 0o644)
        write(os.path.join(net, "enp0", "address"), "7C:C2:C6:00:00:04\n", 0o644)
        ident = AM.identity(dmi, net)
        self.assertEqual(ident["dmi"]["product_name"], "Surface with Windows 8 Pro")
        self.assertEqual(ident["macs"], ["28:18:78:00:00:01", "7c:c2:c6:00:00:04"])
        self.assertTrue(AM.match(SURFACE, ident)[0])


class Select(unittest.TestCase):
    def setUp(self):
        self.vol = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.vol, True)
        entry(self.vol, "tablet", SURFACE)
        entry(self.vol, "laptop", LAPTOP)

    def test_picks_the_matching_entry(self):
        sel = AM.select(self.vol, LAPTOP, log=lambda s: None)
        self.assertEqual(sel.name, "laptop")
        self.assertTrue(sel.answer.endswith("machines/laptop/answer.toml"))
        self.assertTrue(sel.media()["consume"])

    def test_unknown_machine_is_refused(self):
        with self.assertRaises(AM.Refused) as cm:
            AM.select(self.vol, {"dmi": {"product_name": "Other PC"}, "macs": ["11:22:33:44:55:66"]}, log=lambda s: None)
        self.assertIn("no machine entry matches", str(cm.exception))

    def test_entry_without_match_refuses_the_whole_medium(self):
        write(os.path.join(self.vol, "machines", "loose", "answer.toml"), '[global]\nhostname = "x"\n')
        with self.assertRaises(AM.Refused):
            AM.select(self.vol, LAPTOP, log=lambda s: None)

    def test_two_matching_entries_refuse(self):
        entry(self.vol, "laptop2", {"dmi": {"product_name": "21KH"}})
        with self.assertRaises(AM.Refused) as cm:
            AM.select(self.vol, LAPTOP, log=lambda s: None)
        self.assertIn("more than one", str(cm.exception))

    def test_single_answer_file_with_match(self):
        vol = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, vol, True)
        write(os.path.join(vol, "answer.toml"), '[match]\ndmi = { product_name = "21KH" }\n[global]\nhostname = "x"\n')
        self.assertIsNotNone(AM.select(vol, LAPTOP, log=lambda s: None))
        with self.assertRaises(AM.Refused):
            AM.select(vol, SURFACE, log=lambda s: None)

    def test_legacy_volume_unchanged(self):
        vol = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, vol, True)
        write(os.path.join(vol, "answer.toml"), '[global]\nhostname = "x"\n')
        sel = AM.select(vol, SURFACE, log=lambda s: None)
        self.assertEqual(sel.rel, "")
        self.assertEqual(sel.media(), {})
        self.assertIsNone(AM.select(tempfile.mkdtemp(), SURFACE, log=lambda s: None))

    def test_check_answers_for_kernel_arg_files(self):
        AM.check_answers({"global": {}}, SURFACE)
        AM.check_answers({"match": SURFACE}, SURFACE)
        with self.assertRaises(AM.Refused):
            AM.check_answers({"match": LAPTOP}, SURFACE)


class Consume(unittest.TestCase):
    def setUp(self):
        self.vol = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.vol, True)
        entry(self.vol, "laptop", LAPTOP, extra='[disk]\nluks_passphrase = "secret-passphrase-123"')
        entry(self.vol, "tablet", SURFACE)
        self.mnt = os.path.join(self.vol, "..", os.path.basename(self.vol) + "-mnt")
        self.addCleanup(shutil.rmtree, self.mnt, True)

    def fake_sh(self, calls):
        def sh(argv, *a, **k):
            calls.append(list(argv))
            if argv[0] == "mount":
                os.rmdir(argv[-1]) if os.path.isdir(argv[-1]) else None
                os.symlink(self.vol, argv[-1])        # the "mount" shows the volume read-write
            if argv[0] == "umount":
                os.unlink(argv[-1])
            return 0, ""
        return sh

    def test_consume_deletes_secrets_writes_marker_and_blocks_a_second_install(self):
        sel = AM.select(self.vol, LAPTOP, log=lambda s: None)
        st = {"device": "/dev/sdb4", "rel": sel.rel, "media": sel.media(), "match": sel.answers["match"]}
        calls, out = [], []
        self.assertTrue(AM.consume(self.fake_sh(calls), "laptop", log=out.append, mnt=self.mnt, when="2026-12-07T00:00:00Z", state=st))
        self.assertIn(["mount", "-o", "rw", "/dev/sdb4", self.mnt], calls)
        self.assertEqual(calls[-1][0], "umount")
        d = os.path.join(self.vol, "machines", "laptop")
        self.assertFalse(os.path.exists(os.path.join(d, "answer.toml")))
        self.assertFalse(os.path.exists(os.path.join(d, "profile")))
        marker = open(os.path.join(d, AM.MARKER)).read()
        self.assertNotIn("secret-passphrase", marker)
        self.assertIn('product_name = "21KH"', marker)
        self.assertTrue(os.path.exists(os.path.join(self.vol, "machines", "tablet", "answer.toml")), "other entries stay")
        with self.assertRaises(AM.AlreadyInstalled):
            AM.select(self.vol, LAPTOP, log=lambda s: None)
        self.assertEqual(AM.select(self.vol, SURFACE, log=lambda s: None).name, "tablet")
        self.assertTrue(any("AUTOINSTALL-CONSUMED" in l for l in out))

    def test_consume_writes_the_boot_cfg_that_chainloads_the_installed_esp(self):
        sel = AM.select(self.vol, LAPTOP, log=lambda s: None)
        st = {"device": "/dev/sdb4", "rel": sel.rel, "media": sel.media(), "match": sel.answers["match"]}
        self.assertTrue(AM.consume(self.fake_sh([]), "laptop", log=lambda s: None, mnt=self.mnt, state=st, esp_uuid="7192-A091"))
        cfg = open(os.path.join(self.vol, "machines", "laptop", AM.BOOT_CFG)).read()
        self.assertIn("search --no-floppy --fs-uuid --set=hx_esp 7192-A091", cfg)
        self.assertIn('chainloader "($hx_esp)/EFI/BOOT/BOOTX64.EFI"', cfg)
        self.assertLess(cfg.index('configfile "($hx_esp)/EFI/BOOT/grub.cfg"'), cfg.index("chainloader"), "the installed GRUB config first")
        self.assertNotIn("secret-passphrase", cfg)

    def test_consume_without_or_with_a_bad_esp_uuid_writes_no_boot_cfg(self):
        for u in (None, "7192 A091; boot"):
            v = tempfile.mkdtemp()
            self.addCleanup(shutil.rmtree, v, True)
            entry(v, "laptop", LAPTOP)
            self.vol = v
            st = {"device": "/dev/sdb4", "rel": "machines/laptop", "media": {"consume": True}, "match": LAPTOP}
            self.assertTrue(AM.consume(self.fake_sh([]), "laptop", log=lambda s: None, mnt=self.mnt + "x", state=st, esp_uuid=u))
            self.assertFalse(os.path.exists(os.path.join(v, "machines", "laptop", AM.BOOT_CFG)))
            self.assertTrue(os.path.exists(os.path.join(v, "machines", "laptop", AM.MARKER)))

    def test_esp_uuid_reads_the_installed_esp(self):
        def sh(argv, *a, **k):
            if argv[0] == "blkid":
                return 0, "7192-A091\n"
            return 0, ""
        with mock.patch.object(AM, "esp_of", lambda disks, sh: ("/dev/nvme0n1", 1, "/dev/nvme0n1p1")):
            self.assertEqual(AM.esp_uuid(["/dev/nvme0n1"], sh), "7192-A091")
        with mock.patch.object(AM, "esp_of", lambda disks, sh: None):
            self.assertIsNone(AM.esp_uuid(["/dev/nvme0n1"], sh))

    def test_no_consume_without_the_media_flag(self):
        st = {"device": "/dev/sdb4", "rel": "machines/laptop", "media": {}, "match": {}}
        self.assertFalse(AM.consume(lambda *a, **k: (0, ""), "laptop", log=lambda s: None, mnt=self.mnt, state=st))
        self.assertTrue(os.path.exists(os.path.join(self.vol, "machines", "laptop", "answer.toml")))

    def test_consume_never_raises(self):
        st = {"device": "/dev/sdb4", "rel": "machines/laptop", "media": {"consume": True}, "match": {}}
        out = []
        self.assertFalse(AM.consume(lambda *a, **k: (32, ""), "laptop", log=out.append, mnt=self.mnt, state=st))
        self.assertIn("failed", out[0])


class FindAnswerFile(unittest.TestCase):
    """system.find_answer_file on a multi-machine volume: the matching entry's answer + profile end up where the installer expects them"""
    def run_find(self, vol, ident):
        root = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, root, True)
        mnt, copy_to, sel_file = os.path.join(root, "answers-media"), os.path.join(root, "answers.toml"), os.path.join(root, "sel.json")
        calls = []

        def fake_sh(argv, *a, **k):
            calls.append(list(argv))
            if argv[0] == "blkid":
                return 0, "/dev/sdb4\n"
            if argv[0] == "mount":
                shutil.copytree(vol, mnt, dirs_exist_ok=True)
            if argv[0] == "umount":
                shutil.rmtree(mnt)
                os.makedirs(mnt)
            return 0, ""
        real_select = AM.select
        with mock.patch.object(S, "sh", fake_sh), mock.patch.object(S, "ANSWERS_MNT", mnt), mock.patch.object(S, "ANSWERS_COPY", copy_to), \
                mock.patch.object(S.os.path, "ismount", lambda p: False), mock.patch.object(AM, "SELECTED", sel_file), \
                mock.patch.object(AM, "select", lambda m, ident_=None, log=print: real_select(m, ident, log=lambda s: None)), \
                mock.patch.object(AM, "remember", lambda dev, sel, path=sel_file: real_remember(dev, sel, path)):
            got = S.find_answer_file("horcrux", "root=live:UUID=x")
        return got, mnt, copy_to, sel_file, calls

    def test_entry_and_profile_staged(self):
        vol = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, vol, True)
        entry(vol, "tablet", SURFACE)
        entry(vol, "laptop", LAPTOP)
        got, mnt, copy_to, sel_file, calls = self.run_find(vol, LAPTOP)
        self.assertEqual(got, copy_to)
        self.assertIn('hostname = "laptop"', open(copy_to).read())
        self.assertEqual(oct(os.stat(copy_to).st_mode & 0o777), "0o600")
        self.assertIn('hostname = "laptop"', open(os.path.join(mnt, "profile", "profile.toml")).read())
        self.assertEqual(AM.selected(sel_file)["rel"], "machines/laptop")

    def test_wrong_machine_raises_after_unmounting(self):
        vol = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, vol, True)
        entry(vol, "laptop", LAPTOP)
        with self.assertRaises(AM.Refused):
            self.run_find(vol, SURFACE)


real_remember = AM.remember


class BootNext(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.root, True)
        self.dmi, self.efi = os.path.join(self.root, "dmi"), os.path.join(self.root, "efi")
        os.makedirs(self.efi)
        write(os.path.join(self.dmi, "sys_vendor"), "LENOVO\n", 0o644)

    def test_creates_entry_and_sets_bootnext(self):
        calls = []

        def sh(argv, *a, **k):
            calls.append(list(argv))
            if argv[0] == "efibootmgr" and "-c" in argv:
                return 0, "BootCurrent: 0015\nBootOrder: 0003,0000\nBoot0000* Windows Boot Manager\nBoot0003* Horcrux\tHD(1,GPT,...)\n"
            return 0, ""
        with mock.patch.object(AM, "esp_of", lambda disks, sh: ("/dev/nvme0n1", 1)):
            self.assertTrue(AM.boot_disk_next(sh, ["/dev/nvme0n1"], "Horcrux", log=lambda s: None, dmi=self.dmi, efi=self.efi))
        self.assertEqual(calls[0][:3], ["efibootmgr", "-c", "-d"])
        self.assertIn("\\EFI\\BOOT\\BOOTX64.EFI", calls[0])
        self.assertEqual(calls[1], ["efibootmgr", "-n", "0003"])

    def test_apple_firmware_and_bios_are_left_alone(self):
        write(os.path.join(self.dmi, "sys_vendor"), "Apple Inc.\n", 0o644)
        sh = mock.Mock(side_effect=AssertionError("no efibootmgr on a Mac"))
        self.assertFalse(AM.boot_disk_next(sh, ["/dev/nvme0n1"], "Horcrux", log=lambda s: None, dmi=self.dmi, efi=self.efi))
        self.assertFalse(AM.boot_disk_next(sh, ["/dev/nvme0n1"], "Horcrux", log=lambda s: None, dmi=self.dmi, efi=os.path.join(self.root, "none")))


class InitScript(unittest.TestCase):
    def setUp(self):
        self.s = open(os.path.join(COMMON, "overlay/etc/init.d/live-installer")).read()

    def test_refusal_powers_off_before_restart_and_fallback(self):
        i = self.s.index("grep -q '^AUTOINSTALL-REFUSED'")
        blk = self.s[i:].split("\n\t\tfi\n", 1)[0]
        self.assertIn("echo o > /proc/sysrq-trigger", blk)
        self.assertLess(i, self.s.index('if [ "$after" = reboot ]; then\n\t\t\t# NOT /sbin/reboot'))
        self.assertLess(i, self.s.index("INSTALLER-FALLBACK-INTERACTIVE"))

    def test_shell_syntax(self):
        r = subprocess.run(["sh", "-n", os.path.join(COMMON, "overlay/etc/init.d/live-installer")], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)


class GrubModules(unittest.TestCase):
    def test_smbios_in_signed_and_unsigned_grub(self):
        s = open(os.path.join(COMMON, "boot", "secureboot-sign.sh")).read()
        self.assertIn("smbios", s.split('SB_GRUB_MODS="')[1].split('"')[0].split())
        a = open(os.path.join(COMMON, "assemble-iso.sh")).read()
        self.assertIn("smbios", a.split('MODS="chain ')[1].split('"')[0].split())


if __name__ == "__main__":
    unittest.main()

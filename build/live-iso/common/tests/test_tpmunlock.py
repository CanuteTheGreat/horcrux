import os, sys, unittest
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer"))
from liveinst import tpmunlock, zfsroot, system, hwprofile  # noqa: E402

PROFILE = {"name": "patronus", "filesystems": ["zfs", "xfs", "ext4"], "encryption": "tpm-or-none", "default_hostname": "p.lan", "services": []}


SB_OK = {"efi": True, "enabled": True, "user_mode": True, "measured": True, "ok": True, "why": ""}
SB_OFF = {"efi": True, "enabled": False, "user_mode": False, "measured": False, "ok": False, "why": "Secure Boot is OFF in the firmware"}


class TpmPolicy(unittest.TestCase):
    def test_key_is_64_hex(self):
        k = tpmunlock.new_key()
        self.assertEqual(len(k), 64)
        int(k, 16)
        self.assertNotEqual(k, tpmunlock.new_key())

    def test_working_tpm_encrypts(self):
        enc, why = tpmunlock.decide(PROFILE, (True, "ok"), SB_OK)
        self.assertTrue(enc)
        self.assertIn("without a passphrase", why)
        self.assertTrue(why.startswith("encrypted"))
        self.assertNotIn("disk-theft", why)

    def test_secure_boot_off_refuses_to_seal(self):
        """owner rule 'no insecure auto-unlock': with Secure Boot off PCR 7 is constant, any live USB would get the key"""
        enc, why = tpmunlock.decide(PROFILE, (True, "ok"), SB_OFF)
        self.assertFalse(enc)
        self.assertTrue(why.startswith("NOT encrypted"))
        self.assertIn("Secure Boot is OFF", why)
        self.assertIn("tpm-no-secureboot", why)           # says how to accept the weaker guarantee

    def test_each_secure_boot_failure_refuses(self):
        for why_ in ("setup mode (no platform key enrolled)", "PCR 7 is not measured", "BIOS/legacy mode"):
            enc, why = tpmunlock.decide(PROFILE, (True, "ok"), dict(SB_OFF, why=why_))
            self.assertFalse(enc, why_)
            self.assertIn(why_, why)

    def test_explicit_opt_in_encrypts_but_never_calls_it_secure(self):
        enc, why, weak, reason = tpmunlock.evaluate(PROFILE, (True, "ok"), SB_OFF, True)
        self.assertTrue(enc and weak)
        self.assertTrue(why.startswith("encrypted (disk-theft protection ONLY"))
        self.assertIn("any operating system", why)
        self.assertEqual(reason, "Secure Boot is OFF in the firmware")
        enc, why, weak, _ = tpmunlock.evaluate(PROFILE, (True, "ok"), SB_OK, True)     # Secure Boot fine: the opt-in changes nothing
        self.assertTrue(enc and not weak)
        self.assertFalse(tpmunlock.evaluate(PROFILE, (False, "no TPM"), SB_OK, True)[0])  # the opt-in never makes a missing TPM encrypt

    def test_secureboot_state_reads_efivars(self):
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            def put(name, val):
                with open(f"{d}/{name}-{tpmunlock.EFI_GLOBAL}", "wb") as f:
                    f.write(b"\x06\x00\x00\x00" + bytes([val]))
            put("SecureBoot", 1); put("SetupMode", 0)
            old, oldz = tpmunlock.EFIVARS, tpmunlock._pcr_is_zero
            tpmunlock.EFIVARS = d
            try:
                tpmunlock._pcr_is_zero = lambda n: False
                self.assertTrue(tpmunlock.secureboot_state()["ok"])
                tpmunlock._pcr_is_zero = lambda n: True              # firmware never extended PCR 7
                st = tpmunlock.secureboot_state(); self.assertFalse(st["ok"]); self.assertIn("not measured", st["why"])
                tpmunlock._pcr_is_zero = lambda n: False
                put("SecureBoot", 0)
                st = tpmunlock.secureboot_state(); self.assertFalse(st["ok"]); self.assertIn("OFF", st["why"])
                put("SecureBoot", 1); put("SetupMode", 1)
                st = tpmunlock.secureboot_state(); self.assertFalse(st["ok"]); self.assertIn("setup mode", st["why"])
            finally:
                tpmunlock.EFIVARS, tpmunlock._pcr_is_zero = old, oldz
            tpmunlock.EFIVARS = d + "/missing"
            try:
                st = tpmunlock.secureboot_state(); self.assertFalse(st["ok"]); self.assertIn("BIOS", st["why"])
            finally:
                tpmunlock.EFIVARS = old

    def test_pcr_spec(self):
        self.assertEqual(tpmunlock.pcr_spec({}), "sha256:7")
        self.assertEqual(tpmunlock.pcr_spec({"tpm_pcrs": "11, 7"}), "sha256:7,11")
        for bad in ("11", "7,4", "7,0", "7,x", "7,99"):
            with self.assertRaises(ValueError, msg=bad):
                tpmunlock.pcr_spec({"tpm_pcrs": bad})
        cmds = tpmunlock.seal_cmds("/w", "/w/k", "sha256:7,11")
        self.assertTrue(any("--policy-pcr -l sha256:7,11" in " ".join(c) for c in cmds))

    def test_no_tpm_no_encryption(self):
        enc, why = tpmunlock.decide(PROFILE, (False, "no TPM 2.0 device"))
        self.assertFalse(enc)
        self.assertIn("NOT encrypted", why)
        self.assertIn("no TPM", why)

    def test_other_profiles_untouched(self):
        self.assertFalse(tpmunlock.decide({"filesystems": ["zfs"]}, (True, "x"), SB_OK)[0])

    def test_policy_on_config(self):
        c = {"fs": "zfs", "zfs_encrypt": True, "zfs_passphrase": "x"}
        system.apply_encryption_policy(PROFILE, c, (True, "tpm"), SB_OK)
        self.assertTrue(c["zfs_encrypt"]); self.assertEqual(c["zfs_keymode"], "tpm"); self.assertEqual(c["zfs_passphrase"], ""); self.assertFalse(c["tpm_weak"])
        c = {"fs": "zfs"}
        system.apply_encryption_policy(PROFILE, c, (True, "tpm"), SB_OFF)         # Secure Boot off: refused
        self.assertFalse(c["zfs_encrypt"]); self.assertIn("NOT encrypted", c["enc_why"])
        c = {"fs": "zfs", "enc_request": "tpm-no-secureboot"}                       # answer file accepts the weaker guarantee
        system.apply_encryption_policy(PROFILE, c, (True, "tpm"), SB_OFF)
        self.assertTrue(c["zfs_encrypt"] and c["tpm_weak"]); self.assertIn("disk-theft", c["enc_why"]); self.assertIn("OFF", c["tpm_weak_reason"])
        c = {"fs": "zfs"}
        system.apply_encryption_policy(PROFILE, c, (False, "none here"))
        self.assertFalse(c["zfs_encrypt"]); self.assertEqual(c["zfs_keymode"], "tpm")
        c = {"fs": "xfs"}                      # the XFS fallback is never an encrypted-with-prompt volume
        system.apply_encryption_policy(PROFILE, c, (True, "tpm"), SB_OK)
        self.assertFalse(c["zfs_encrypt"])
        c = {"fs": "zfs", "enc_request": "none"}
        system.apply_encryption_policy(PROFILE, c, (True, "tpm"), SB_OK)
        self.assertFalse(c["zfs_encrypt"])

    def test_never_a_prompt_profile_fs_list(self):
        self.assertNotIn("xfs-luks", PROFILE["filesystems"])

    def test_pool_args_hex_key(self):
        a = zfsroot.pool_args(True, ["/dev/vda4"], False, "/mnt/t", "hex")
        self.assertIn("keyformat=hex", a)
        self.assertFalse([x for x in a if x.startswith("pbkdf2iters")])
        a = zfsroot.pool_args(True, ["/dev/vda4"], False, "/mnt/t")
        self.assertIn("keyformat=passphrase", a); self.assertIn("pbkdf2iters=1000000", a)

    def test_seal_commands_use_pcr7_policy(self):
        cmds = tpmunlock.seal_cmds("/w", "/w/k")
        flat = [" ".join(c) for c in cmds]
        self.assertTrue(any("tpm2_createpolicy --policy-pcr -l sha256:7" in f for f in flat))
        self.assertTrue(any(c[0] == "tpm2_create" and "fixedtpm|fixedparent|noda" in c for c in cmds))
        u = tpmunlock.unseal_cmds("/w", "/e")[-1]
        self.assertIn("pcr:sha256:7", u)

    def test_initramfs_problems(self):
        self.assertTrue(tpmunlock.initramfs_problems("nothing"))
        ok = "tpm2_unseal tpm2_load tpm2_createprimary etc/tpm-unlock/key.priv etc/tpm-unlock/key.pub libtss2-tcti-device tpm-zfskey"
        self.assertEqual(tpmunlock.initramfs_problems(ok), [])

    def test_plain_fstab_mounts_boot_and_esp(self):
        txt = system.plain_fstab_text("xfs", "R", "B", "E", True)
        self.assertIn("UUID=R\t/\txfs", txt)
        self.assertIn("UUID=B\t/boot\text4", txt)
        self.assertIn("UUID=E\t/boot/efi\tvfat", txt)
        self.assertNotIn("swap", txt)
        self.assertNotIn("/boot/efi", system.plain_fstab_text("ext4", "R", "B", "", False))

    def test_default_fs_per_machine(self):
        f = PROFILE["filesystems"]
        self.assertEqual(hwprofile.choose_fs(f, 16384, None, True)[0], "zfs")
        self.assertEqual(hwprofile.choose_fs(f, 4096, None, True)[0], "xfs")
        self.assertEqual(hwprofile.choose_fs(f, 16384, None, False)[0], "xfs")
        for ram in (1024, 4096, 8192, 65536):
            for ok in (True, False):
                self.assertNotEqual(hwprofile.choose_fs(f, ram, None, ok)[0], "ext4")


if __name__ == "__main__":
    unittest.main()

"""Opt-in remote (ssh) unlock of an encrypted install (owner rule 2026-12-01: no automatic unlock; the passphrase is still typed, just over ssh).

The default is OFF; keys are mandatory and checked; nothing derived from the passphrase is stored; the initramfs sshd is key-only with a forced command."""
import importlib.machinery
import importlib.util
import os
import re
import subprocess
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
COMMON = os.path.join(HERE, "..")
sys.path.insert(0, os.path.join(COMMON, "overlay", "usr", "lib", "live-installer"))
from liveinst import sshunlock as SU  # noqa: E402

MOD = os.path.join(COMMON, "overlay", "usr", "lib", "dracut", "modules.d", "93horcrux-sshunlock")
PKG = os.path.join(COMMON, "..", "..", "..", "gentoo", "sys-kernel", "horcrux-unlock", "files", "sshunlock")
HAVE_PKG = os.path.isdir(PKG)   # the sys-kernel/horcrux-unlock ebuild lives in Horcrux only; the vendored copy (Patronus) has no such tree
CLI = os.path.join(COMMON, "overlay", "usr", "bin", "horcrux-unlock")
KEY = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOKfbDGNjC1Hk8jXG4PbvXEi+3sSdqkX4NQw8zWJKh0t test@example"
ZFS_ENC = {"fs": "zfs", "zfs_encrypt": True, "ssh_keys": [KEY]}


def cfg(**kw):
    c = {"fs": "zfs", "zfs_encrypt": True, "ssh_keys": [KEY], "unlock_ssh": True, "unlock_ssh_keys": [], "unlock_net_wait": 30}
    c.update(kw)
    return c


class Answers(unittest.TestCase):
    def test_default_is_off(self):
        c = {}
        SU.from_answers(c, {})
        self.assertFalse(c["unlock_ssh"])
        self.assertEqual(SU.validate(c), [])           # nothing to say when it is off, even on an unencrypted install
        self.assertEqual(SU.kernel_args(c), "")

    def test_parse(self):
        c = {}
        SU.from_answers(c, {"unlock": {"ssh": True, "ssh_keys": [KEY], "net_wait_s": 45}})
        self.assertTrue(c["unlock_ssh"])
        self.assertEqual(c["unlock_ssh_keys"], [KEY])
        self.assertEqual(c["unlock_net_wait"], 45)
        self.assertEqual(SU.kernel_args(c), "rd.hx.netwait=45")

    def test_default_net_wait_adds_no_kernel_arg(self):
        self.assertEqual(SU.kernel_args(cfg()), "")

    def test_keys_default_to_the_install_keys(self):
        self.assertEqual(SU.effective_keys(cfg()), [KEY])
        other = KEY.replace("test@example", "other")
        self.assertEqual(SU.effective_keys(cfg(unlock_ssh_keys=[other])), [other])


class Validate(unittest.TestCase):
    def test_ok_zfs_and_luks(self):
        self.assertEqual(SU.validate(cfg()), [])
        self.assertEqual(SU.validate(cfg(fs="xfs-luks", zfs_encrypt=False)), [])

    def test_needs_encryption(self):
        self.assertTrue(any("encrypted" in e for e in SU.validate(cfg(fs="zfs", zfs_encrypt=False))))
        self.assertTrue(any("encrypted" in e for e in SU.validate(cfg(fs="xfs", zfs_encrypt=False))))

    def test_needs_a_key(self):
        self.assertTrue(any("public key" in e for e in SU.validate(cfg(ssh_keys=[], unlock_ssh_keys=[]))))

    def test_rejects_options_and_garbage(self):
        for bad in ('command="x" ' + KEY, "not a key", "ssh-ed25519", "ssh-ed25519 !!!"):
            self.assertTrue(SU.validate(cfg(unlock_ssh_keys=[bad])), bad)

    def test_net_wait_range(self):
        for n in (4, 301, "x"):
            self.assertTrue(SU.validate(cfg(unlock_net_wait=n)), n)
        for n in (5, 30, 300):
            self.assertEqual(SU.validate(cfg(unlock_net_wait=n)), [])


class ModuleFiles(unittest.TestCase):
    def read(self, n):
        return open(os.path.join(MOD, n)).read()

    def test_files_are_executable_and_valid_shell(self):
        for n in ("module-setup.sh", "hx-net-start.sh", "hx-net-up.sh", "hx-net-stop.sh", "hx-ssh-unlock.sh"):
            p = os.path.join(MOD, n)
            self.assertTrue(os.access(p, os.X_OK), n)
            self.assertEqual(subprocess.run(["bash", "-n", p]).returncode, 0, n)

    @unittest.skipUnless(HAVE_PKG, "sys-kernel/horcrux-unlock is not in this checkout (vendored common/)")
    def test_package_copy_is_identical(self):
        for n in os.listdir(MOD):
            self.assertEqual(open(os.path.join(MOD, n)).read(), open(os.path.join(PKG, n)).read(), n + " differs between the live overlay and sys-kernel/horcrux-unlock")

    def test_sshd_is_key_only_with_a_forced_command(self):
        up = self.read("hx-net-up.sh")
        self.assertRegex(up, r"dropbear .*-s\b")                # no password logins
        self.assertIn("-j -k", up)                              # no forwarding
        setup = self.read("module-setup.sh")
        self.assertIn('command="/sbin/hx-ssh-unlock"', setup)
        self.assertNotIn("no-user-rc", setup)                   # dropbear rejects unknown options and then ignores the whole authorized_keys line
        self.assertIn("no-port-forwarding", setup)

    def test_inert_unless_added_and_requires_keys(self):
        setup = self.read("module-setup.sh")
        self.assertIn("check() { return 255; }", setup)        # only built in when a dracut conf adds it
        self.assertIn("authorized_keys", setup)
        self.assertIn("return 1", setup)                        # no keys / no host key: not built in (never a keyless sshd)

    def test_network_never_blocks_the_console(self):
        st = self.read("hx-net-start.sh")
        self.assertIn("&", st)                                  # background
        self.assertIn("pre-trigger", self.read("module-setup.sh"))
        self.assertIn("cleanup 05", self.read("module-setup.sh"))   # sshd + DHCP stopped before switch_root

    def test_passphrase_is_never_written_anywhere(self):
        s = self.read("hx-ssh-unlock.sh")
        self.assertNotRegex(s, r">\s*\S*\$pp\b|\$pp\s*>")        # only piped to the unlock command
        self.assertNotIn("tee", s)
        self.assertNotIn("/run/hx/key", s)                      # the swap/zfs key file is made by the existing hx-try, not here

    def test_all_three_prompts_are_handled(self):
        s = self.read("hx-ssh-unlock.sh")
        for pat in ("hx-unlock", "cryptroot-ask", "zfs load-key"):
            self.assertIn(pat, s)
        self.assertIn("wrong passphrase", s)

    def test_nic_drivers(self):
        s = self.read("module-setup.sh")
        for drv in ("e1000e", "r8152", "ax88179_178a", "cdc_ncm", "cdc_ether", "usbnet", "xhci_pci"):
            self.assertIn(drv, s)


class Cli(unittest.TestCase):
    def setUp(self):
        loader = importlib.machinery.SourceFileLoader("horcrux_unlock_cli", CLI)
        spec = importlib.util.spec_from_loader("horcrux_unlock_cli", loader)
        self.m = importlib.util.module_from_spec(spec)
        loader.exec_module(self.m)

    def test_key_regex_matches_the_installer(self):
        for k in (KEY, "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQ==", "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTY"):
            self.assertTrue(self.m.KEY_RE.match(k), k)
            self.assertTrue(SU.KEY_RE.match(k), k)
        self.assertFalse(self.m.KEY_RE.match('command="x" ' + KEY))

    def test_conf_text_matches_the_installer(self):
        self.assertEqual(self.m.CONF_TEXT, SU.CONF_TEXT)
        self.assertEqual((self.m.CONF, self.m.KEYS, self.m.HOSTKEY), (SU.CONF, SU.KEYS, SU.HOSTKEY))

    def test_netwait_arg_is_replaced_not_stacked(self):
        self.assertEqual(self.m.NETWAIT_RE.sub("", "console=tty0 rd.hx.netwait=45 resume=UUID=x").strip(), "console=tty0 resume=UUID=x")

    def test_enable_needs_root_and_keys(self):
        r = subprocess.run([sys.executable, CLI, "ssh-enable", "--key", "nope"], capture_output=True, text=True)
        self.assertNotEqual(r.returncode, 0)


class PackageWiring(unittest.TestCase):
    def test_dropbear_is_in_the_image(self):
        self.assertIn("net-misc/dropbear", open(os.path.join(COMMON, "packages.txt")).read().split())

    @unittest.skipUnless(HAVE_PKG, "sys-kernel/horcrux-unlock is not in this checkout (vendored common/)")
    def test_ebuild_installs_the_module(self):
        pk = os.path.join(PKG, "..", "..")
        ebs = [f for f in os.listdir(pk) if f.endswith(".ebuild")]
        self.assertTrue(ebs)
        txt = open(os.path.join(pk, sorted(ebs)[-1])).read()
        self.assertIn("93horcrux-sshunlock", txt)
        self.assertIn("net-misc/dropbear", txt)


class NicRotation(unittest.TestCase):
    """hx-net-up.sh run for real against a fake /sys/class/net and stub ip/dhcpcd/dropbear: a NIC with a link that never gets a lease (a virtual NIC, a
    dock port with no cable behind it) must not starve the NIC that does (QEMU replay of a Surface install: eth0 sorted first, the USB NIC was never tried)"""

    def run_up(self, lease_on, nics=("eth0", "eth1")):
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            sysnet, run, bindir = (os.path.join(d, x) for x in ("sys", "run", "bin"))
            for x in (run, bindir):
                os.makedirs(x)
            for n in nics:
                os.makedirs(os.path.join(sysnet, n))
                open(os.path.join(sysnet, n, "type"), "w").write("1\n")
                open(os.path.join(sysnet, n, "carrier"), "w").write("1\n")
            open(os.path.join(d, "lib.sh"), "w").write("getarg() { echo; }\n")
            calls = os.path.join(d, "calls")
            stubs = {
                "ip": 'if [ "$1" = link ]; then exit 0; fi\nfor a; do last=$a; done\n[ -e "%s/lease.$last" ] && echo "2: $last    inet 10.0.2.15/24 scope global $last"\nexit 0\n' % d,
                "dhcpcd": 'echo "dhcpcd $*" >> %s\nfor a; do last=$a; done\ncase "$1" in -x) exit 0;; esac\n[ "$last" = "%s" ] && touch "%s/lease.$last"\nexit 0\n' % (calls, lease_on, d),
                "dropbear": 'echo "dropbear $*" >> %s\nexit 0\n' % calls,
            }
            for n, body in stubs.items():
                p = os.path.join(bindir, n)
                open(p, "w").write("#!/bin/sh\n" + body)
                os.chmod(p, 0o755)
            env = dict(os.environ, PATH=bindir + ":" + os.environ["PATH"], HX_SYSNET=sysnet, HX_RUN=run,
                       HX_DRACUT_LIB=os.path.join(d, "lib.sh"), HX_NET_RETRY_S="0")
            r = subprocess.run(["sh", os.path.join(MOD, "hx-net-up.sh")], env=env, capture_output=True, text=True, timeout=30)
            iface_file = os.path.join(run, "net.iface")
            return r, (open(calls).read() if os.path.exists(calls) else ""), (open(iface_file).read().strip() if os.path.exists(iface_file) else "")

    def test_second_nic_gets_the_lease_when_the_first_never_does(self):
        r, calls, iface = self.run_up(lease_on="eth1")
        self.assertEqual(iface, "eth1", r.stdout + r.stderr)
        self.assertIn("dhcpcd -4 -L -w -t 30 -C resolv.conf eth0", calls)       # tried first, got nothing
        self.assertIn("dhcpcd -x eth0", calls)                                  # and released
        self.assertIn("dropbear -F -E -s -j -k", calls)                         # sshd started once a NIC has the lease

    def test_first_nic_with_a_lease_is_used_without_touching_the_others(self):
        r, calls, iface = self.run_up(lease_on="eth0")
        self.assertEqual(iface, "eth0", r.stdout + r.stderr)
        self.assertNotIn("eth1", calls)


if __name__ == "__main__":
    unittest.main()

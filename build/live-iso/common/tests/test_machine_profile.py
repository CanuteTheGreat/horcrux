"""Machine profiles + hardware layers + Apple firmware capture: one stock installer ISO for every machine (pure logic, no disks, no network)."""
import importlib.util
import io
import json
import os
import sys
import tarfile
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
LI = os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer")
sys.path.insert(0, LI)
from liveinst import applefw as AF  # noqa: E402
from liveinst import hwlayers as HL  # noqa: E402
from liveinst import machineprofile as MP  # noqa: E402
from liveinst import t2 as T2  # noqa: E402

_spec = importlib.util.spec_from_file_location("horcrux_profile", os.path.join(LI, "horcrux_profile.py"))
E = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(E)

REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
PROJECT_LAYERS = os.path.join(HERE, "..", "..", "project", "overlay", "usr", "share", "horcrux", "hwlayers")
PKG = os.path.join(REPO, "gentoo", "sys-apps", "horcrux-profile", "files")
needs_layers = unittest.skipUnless(os.path.isdir(PROJECT_LAYERS), "this tree ships no hardware layers (project/overlay/usr/share/horcrux/hwlayers)")


def tree(root, files):
    for rel, data in files.items():
        p = os.path.join(root, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "wb") as f:
            f.write(data if isinstance(data, bytes) else data.encode())


GOOD = {
    "schema": 1,
    "machine": {"hostname": "box1", "edition": "gnome", "timezone": "America/Los_Angeles", "locale": "en_US.UTF-8"},
    "disk": {"disks": ["first"], "filesystem": "zfs", "encryption": True, "swap": "auto"},
    "users": [{"name": "alice", "fullname": "Alice", "admin": True, "groups": ["docker", "portage"], "ssh_keys": ["ssh-ed25519 AAAAC3Nza test"]},
              {"name": "bob", "admin": False, "groups": ["audio"]}],
    "software": {"packages": ["www-client/firefox-bin", "app-misc/tmux"], "sets": ["@horcrux"]},
    "portage": {"use": {"app-misc/tmux": "-vim-syntax"}, "accept_keywords": {"app-misc/tmux": "~amd64"}},
    "repos": [{"name": "private", "snapshot": "bundle:repos/private", "priority": 60, "source_ok": True}],
    "binrepos": [{"name": "extra", "uri": "https://example.invalid/bin", "priority": 5}],
    "wifi": [{"ssid": "Home Net", "psk_file": "bundle:secrets/wifi"}],
    "files": [{"path": "/etc/motd.d/box", "content": "hello\n"}],
    "services": {"enable": ["sshd"]},
}

T2_LAYER = {"id": "apple-t2", "packages": ["sys-apps/tiny-dfr"], "desktop_packages": ["sys-apps/horcrux-t2-audio"], "match": {"pci": ["106b:1801"]},
            "firmware_package": {"atom": "sys-firmware/apple-t2-firmware-local", "distfile": "fw.tar"},
            "kernel": {"packages": ["sys-kernel/gentoo-kernel"], "binrepo": {"name": "t2", "uri": "https://example.invalid/t2", "priority": 9000}},
            "portage": {"accept_keywords": {"sys-apps/tiny-dfr": "~amd64"}}}


class Schema(unittest.TestCase):
    def test_autounmask_hints_name_every_entry_at_once(self):
        au = """
The following keyword changes are necessary to proceed:
 (see "package.accept_keywords" in the portage(5) man page for more details)
# required by app-misc/foo (argument)
=dev-util/android-studio-2026.2.2.10 ~amd64
=app-misc/alienfx-2.4.3::canutethegreat-overlay ~amd64

The following USE changes are necessary to proceed:
 (see "package.use" in the portage(5) man page for more details)
# required by x
>=media-libs/libvpx-1.15:0/11 postproc
>=media-libs/libvpx-1.15 -foo

The following license changes are necessary to proceed:
 (see "package.license" in the portage(5) man page for more details)
=www-client/x-1 EULA

Use --autounmask-write to write changes to config files
"""
        h = E.autounmask_hints(au)
        self.assertEqual(h["accept_keywords"], {"dev-util/android-studio": "~amd64", "app-misc/alienfx": "~amd64"})
        self.assertEqual(h["use"], {"media-libs/libvpx": "postproc -foo"})
        self.assertEqual(h["license"], {"www-client/x": "EULA"})
        mp = dict(GOOD, portage=h)
        self.assertEqual(E.problems(mp), [])          # the hint is valid profile syntax
        self.assertIn('[portage.accept_keywords]', E.format_hints(h))

    def test_portage_mask_table_and_unknown_tables(self):
        mp = dict(GOOD, portage={"mask": {">=media-video/vlc-4.0": ""}})
        self.assertEqual(E.problems(mp), [])
        self.assertIn(">=media-video/vlc-4.0\n", E.portage_files(mp)["/etc/portage/package.mask/horcrux-profile"])
        self.assertTrue(E.problems(dict(GOOD, portage={"usee": {"a/b": "x"}})))     # a typo is an error, never silently dropped

    def test_good_profile_valid_with_bundle(self):
        with tempfile.TemporaryDirectory() as b:
            tree(b, {"repos/private/profiles/repo_name": "private\n", "secrets/wifi": "correct horse battery\n"})
            self.assertEqual(E.problems(GOOD, b), [])

    def test_missing_bundle_file_reported(self):
        with tempfile.TemporaryDirectory() as b:
            errs = E.problems(GOOD, b)
            self.assertTrue(any("bundle:secrets/wifi" in e for e in errs), errs)

    def test_plaintext_password_refused_and_not_echoed(self):
        bad = dict(GOOD, users=[{"name": "alice", "password": "hunter2hunter2"}])
        errs = E.problems(bad)
        self.assertTrue(any("plain-text" in e for e in errs))
        self.assertFalse(any("hunter2" in e for e in errs))

    def test_bad_values(self):
        bad = {"schema": 2, "machine": {"hostname": "-x", "edition": "cinnamon"}, "users": [{"name": "root"}],
               "software": {"packages": ["not an atom"]}, "binrepos": [{"name": "x", "uri": "http://plain"}],
               "files": [{"path": "/boot/x", "content": "", "source": "bundle:y"}], "wifi": [{"ssid": "n", "psk": "short"}]}
        errs = " | ".join(E.problems(bad))
        for frag in ("schema", "hostname", "edition", "root", "not a package atom", "https://", "refusing path", "exactly one", "psk"):
            self.assertIn(frag, errs)

    def test_hostname_may_be_an_fqdn(self):
        # the installer accepts FQDNs; the generated hardware-layer profile carries the install's hostname as is
        for h in ("box1", "zfs-enc.test.lan", "a.b"):
            self.assertEqual(E.problems(dict(GOOD, machine={"hostname": h, "edition": "server"}, software={})), [], h)
        for h in ("", "-x", "a..b", "a.-b", "b-.c", "a_b", "x" * 64, "a." + "x" * 64):
            self.assertTrue(any("hostname" in e for e in E.problems(dict(GOOD, machine={"hostname": h, "edition": "server"}, software={}))), h)

    def test_portage_wildcards_allowed_only_in_portage_tables(self):
        mp = dict(GOOD, portage={"accept_keywords": {"*/*::private": "~amd64"}, "license": {"*/*": "*"}})
        self.assertEqual([e for e in E.problems(mp) if "bundle:" not in e], [])
        bad = dict(GOOD, software={"packages": ["*/*"]})
        self.assertTrue(any("not a package atom" in e for e in E.problems(bad)))

    def test_bundle_reference_cannot_escape(self):
        with self.assertRaises(ValueError):
            E.bundle_path("/b", "bundle:../../etc/shadow")
        self.assertEqual(E.bundle_path("/b", "bundle:repos/x"), "/b/repos/x")
        self.assertIsNone(E.bundle_path("/b", "/etc/x"))

    def test_hostid_and_kernel_cmdline_validated(self):
        ok = dict(GOOD, machine=dict(GOOD["machine"], hostid="59c06e2f"), boot={"kernel_cmdline": "intel_iommu=on iommu=pt"})
        self.assertEqual([e for e in E.problems(ok) if "bundle:" not in e], [])
        bad = dict(GOOD, machine=dict(GOOD["machine"], hostid="xyz"), boot={"kernel_cmdline": "a\nb"})
        errs = " | ".join(E.problems(bad))
        self.assertIn("hostid", errs)
        self.assertIn("kernel_cmdline", errs)


class DesiredState(unittest.TestCase):
    def test_atoms_edition_layers_profile_order(self):
        with tempfile.TemporaryDirectory() as dd:
            a = E.desired_atoms(GOOD, [T2_LAYER], distdir=dd)
            self.assertEqual(a[:2], ["gnome-base/gnome", "gnome-extra/horcrux-gnome-extras"])     # full GNOME from the gnome-light ISO
            self.assertIn("sys-kernel/gentoo-kernel", a)
            self.assertIn("sys-apps/horcrux-t2-audio", a)
            srv = dict(GOOD, machine={"hostname": "s", "edition": "server"})
            self.assertNotIn("sys-apps/horcrux-t2-audio", E.desired_atoms(srv, [T2_LAYER], distdir=dd))
            self.assertNotIn("sys-firmware/apple-t2-firmware-local", a)                          # no firmware captured
            open(os.path.join(dd, "fw.tar"), "w").close()
            self.assertIn("sys-firmware/apple-t2-firmware-local", E.desired_atoms(GOOD, [T2_LAYER], distdir=dd))
            self.assertEqual(a[-3:], ["@horcrux", "www-client/firefox-bin", "app-misc/tmux"])

    def test_server_edition_adds_nothing(self):
        mp = dict(GOOD, machine={"hostname": "s", "edition": "server"}, software={})
        self.assertEqual(E.desired_atoms(mp, []), [])

    def test_portage_files(self):
        f = E.portage_files(GOOD, [T2_LAYER])
        self.assertIn("app-misc/tmux -vim-syntax", f["/etc/portage/package.use/horcrux-profile"])
        kw = f["/etc/portage/package.accept_keywords/horcrux-profile"]
        self.assertIn("sys-apps/tiny-dfr ~amd64", kw)
        self.assertIn("app-misc/tmux ~amd64", kw)
        bins = f["/etc/portage/binrepos.conf/horcrux-profile.conf"]
        self.assertIn("[t2]", bins)
        self.assertIn("priority = 9000", bins)
        repos = f["/etc/portage/repos.conf/horcrux-profile.conf"]
        self.assertIn("[private]", repos)
        self.assertIn("auto-sync = no", repos)

    def test_admins_get_wheel_and_portage(self):
        g = E.user_groups(GOOD)
        self.assertEqual(g["alice"][:2], ["wheel", "portage"])
        self.assertEqual(g["alice"].count("portage"), 1)
        self.assertEqual(g["bob"], ["audio"])

    def test_source_build_guard(self):
        out = ("[binary   R    ] www-client/firefox-bin-160.0.1::gentoo  USE=\"\"\n"
               "[ebuild  N     ] app-misc/tmux-3.6::gentoo  USE=\"\"\n"
               "[ebuild  N     ] sys-apps/tiny-dfr-0.3.8-r1::horcrux  USE=\"\"\n"
               "[ebuild  N     ] app-misc/owner-tools-1::private  \n"
               "[ebuild  N     ] acct-user/nm-openvpn-0-r2::gentoo  \n")
        b = E.source_builds(out)
        self.assertEqual(len(b), 4)
        self.assertEqual(E.forbidden_source_builds(b, GOOD), ["app-misc/tmux-3.6::gentoo"])
        self.assertEqual(E.forbidden_source_builds(b, dict(GOOD, software={"allow_source": ["app-misc/tmux"]})), [])

    def test_plan_lists_changes_and_removals(self):
        state = {"world": {"app-misc/tmux"}, "files": {}, "groups": {"alice": {"wheel"}},
                 "prev": {"packages": ["app-misc/old"], "files": ["/etc/old"]}}
        txt = "\n".join(E.plan(GOOD, [], state))
        self.assertIn("+ package www-client/firefox-bin", txt)
        self.assertNotIn("+ package app-misc/tmux", txt)
        self.assertIn("- package app-misc/old", txt)
        self.assertIn("- file /etc/old", txt)
        self.assertIn("user alice: add groups portage,docker", txt)

    def test_wifi_files(self):
        wpa, nm = E.wifi_files({"ssid": "Home Net"}, "secretpass")
        self.assertIn('ssid="Home Net"', wpa)
        self.assertIn('psk="secretpass"', wpa)
        self.assertIn("key-mgmt=wpa-psk", nm)
        self.assertIn("key_mgmt=NONE", E.wifi_files({"ssid": "Open"}, "")[0])
        self.assertFalse(hasattr(E, "iwd_name"))

    def test_dry_apply_runs_binary_only_emerge(self):
        cmds = []

        class Fake(E.Sys):
            def run(self, cmd, check=True, capture=False, env=None):
                cmds.append(cmd)
                return "[binary   N    ] app-misc/tmux-3.6::gentoo\n" if capture else 1

        with tempfile.TemporaryDirectory() as b:
            tree(b, {"repos/private/profiles/repo_name": "private\n", "secrets/wifi": "correct horse battery\n"})
            rec = E.apply(GOOD, [], Fake(b, log=lambda *_: None, dry=True), install=True, sync=False)
        em = [c for c in cmds if c[:1] == ["emerge"] and "--pretend" not in c]
        self.assertTrue(em and "--getbinpkg" in em[0] and "--select" in em[0])
        self.assertIn("@horcrux", rec["packages"])

    def test_preinstall_goes_first(self):
        cmds = []

        class Fake(E.Sys):
            def run(self, cmd, check=True, capture=False, env=None):
                cmds.append(cmd)
                return "[binary   N    ] app-misc/tmux-3.6::gentoo\n" if capture else 1

        mp = dict(GOOD, software={"preinstall": ["app-misc/box-config"], "packages": ["app-misc/tmux"]})
        self.assertEqual(E.problems(mp), [])
        self.assertIn("app-misc/box-config", E.desired_atoms(mp, []))
        with tempfile.TemporaryDirectory() as b:
            tree(b, {"repos/private/profiles/repo_name": "private\n", "secrets/wifi": "correct horse battery\n"})
            E.apply(mp, [], Fake(b, log=lambda *_: None, dry=True), install=True, sync=False)
        em = [c for c in cmds if c[:1] == ["emerge"] and "--pretend" not in c and "--deselect" not in c]
        self.assertEqual(em[0][-1:], ["app-misc/box-config"])      # alone, before the rest
        self.assertIn("app-misc/tmux", em[1])

    def test_ignored_binpkg_warning_is_not_a_failure(self):
        ok = ("!!! The following binary packages have been ignored due to changed dependencies:\n\n"
              "     dev-libs/glib-2.86.1::gentoo\n\n"
              "NOTE: The --binpkg-changed-deps=n option will prevent emerge\n"
              "      from ignoring these binary packages if possible.\n"
              "[binary   N    ] app-misc/tmux-3.6::gentoo\n")
        self.assertFalse(E.resolve_failed(ok))
        bad = ok + "\n!!! Multiple package instances within a single package slot have been pulled\n" \
                   "!!! into the dependency graph, resulting in a slot conflict:\n\nsys-apps/dbus:0\n"
        self.assertTrue(E.resolve_failed(bad))
        why = E.resolve_failure(bad)
        self.assertIn("slot conflict", why)
        self.assertIn("sys-apps/dbus:0", why)                   # the free-form reason survives
        self.assertNotIn("[binary", why)


class Layers(unittest.TestCase):
    def facts(self, pci=(), vendor="", product="", cpu=""):
        return {"pci": set(pci), "sys_vendor": vendor, "product_name": product, "cpu_vendor": cpu}

    @needs_layers
    def test_shipped_layers_parse_and_match(self):
        layers = HL.load_all(PROJECT_LAYERS)
        ids = {l["id"] for l in layers}
        self.assertTrue({"apple-t2", "microsoft-surface", "intel-cpu"} <= ids)
        mac = HL.detect(layers, self.facts(pci={"106b:1801", "8086:a3b1"}, vendor="Apple Inc.", product="MacBookPro16,2", cpu="GenuineIntel"))
        self.assertEqual([l["id"] for l in mac], ["apple-t2", "intel-cpu"])
        surf = HL.detect(layers, self.facts(vendor="Microsoft Corporation", product="Surface Pro 7", cpu="GenuineIntel"))
        self.assertIn("microsoft-surface", [l["id"] for l in surf])
        amd = HL.detect(layers, self.facts(pci={"1022:1480"}, cpu="AuthenticAMD"))
        self.assertEqual(amd, [])
        # no apple blob and no owner material in any public layer
        for l in layers:
            txt = repr(l).lower()
            self.assertNotIn("bundle:", txt)

    def test_facts_from_fake_sysfs(self):
        with tempfile.TemporaryDirectory() as d:
            tree(d, {"pci/0000:00:01.0/vendor": "0x106b\n", "pci/0000:00:01.0/device": "0x1801\n",
                     "dmi/sys_vendor": "Apple Inc.\n", "dmi/product_name": "MacBookPro16,2\n", "cpuinfo": "vendor_id\t: GenuineIntel\n"})
            f = HL.facts(os.path.join(d, "pci"), os.path.join(d, "dmi"), os.path.join(d, "cpuinfo"))
        self.assertIn("106b:1801", f["pci"])
        self.assertEqual(f["cpu_vendor"], "GenuineIntel")

    def test_select_spec(self):
        layers = [T2_LAYER, {"id": "x", "match": {"cpu_vendor": ["GenuineIntel"]}}]
        self.assertEqual(HL.select(layers, "none"), [])
        self.assertEqual([l["id"] for l in HL.select(layers, ["x"])], ["x"])
        with self.assertRaises(ValueError):
            HL.select(layers, ["nope"])
        self.assertEqual([l["id"] for l in HL.select(layers, "auto", self.facts(), force=["apple-t2"])], ["apple-t2"])

    def test_binrepo_has(self):
        idx = "PACKAGES: 2\n\nCPV: sys-kernel/gentoo-kernel-7.2.15\nSIZE: 1\n\nCPV: sys-fs/zfs-kmod-2.3.9\n"
        self.assertTrue(HL.binrepo_has("https://x", "sys-kernel/gentoo-kernel", fetch=lambda u: idx))
        self.assertFalse(HL.binrepo_has("https://x", "sys-kernel/gentoo-kernel-bin", fetch=lambda u: idx))

    def test_binhost_github_fallback(self):
        """every binrepo on the main binhost address gets a GitHub fallback (priority one lower, tag <arch>-<init>); other uris and an opt-out get none"""
        conf = "/etc/portage/binrepos.conf/horcrux-profile.conf"
        g = {"machine": {"edition": "gnome"}}
        txt = E.portage_files(g, init="openrc")[conf]
        self.assertIn("[ctg-binhost-gnome-github]", txt)
        self.assertIn("sync-uri = https://github.com/CanuteTheGreat/ctg-binhost-mirror/releases/download/amd64-gnome", txt)
        self.assertIn("priority = 7999", txt)
        t2 = E.mirror_binrepo({"name": "ctg-binhost-t2", "uri": "https://binhost.errant.solutions/amd64/t2", "priority": 9000})
        self.assertEqual((t2["name"], t2["priority"], t2["uri"].rsplit("/", 1)[1]), ("ctg-binhost-t2-github", 8999, "amd64-t2"))
        self.assertIsNone(E.mirror_binrepo({"name": "x", "uri": "file:///mirror", "priority": 1}))
        self.assertIsNone(E.mirror_binrepo({"name": "x", "uri": "https://binhost.errant.solutions/../evil", "priority": 1}))
        off = dict(g, software={"binhost_fallback": False})
        self.assertNotIn("-github", E.portage_files(off, init="openrc")[conf])

    def test_edition_binrepo_gnome_openrc_only(self):
        """a GNOME edition on OpenRC gets the desktop-apps binhost lane; server and systemd do not; a profile can opt out"""
        conf = "/etc/portage/binrepos.conf/horcrux-profile.conf"
        g = {"machine": {"edition": "gnome"}}
        self.assertIn("/amd64/gnome", E.portage_files(g, init="openrc")[conf])
        self.assertIn("/amd64/gnome", E.portage_files({"machine": {"edition": "gnome-light"}}, init="openrc")[conf])
        self.assertNotIn(conf, E.portage_files(g, init="systemd"))
        self.assertNotIn(conf, E.portage_files({"machine": {"edition": "server"}}, init="openrc"))
        self.assertNotIn(conf, E.portage_files(dict(g, software={"edition_binrepos": False}), init="openrc"))
        own = dict(g, binrepos=[{"name": "ctg-binhost-gnome", "uri": "file:///mirror", "priority": 1}])
        self.assertEqual(E.portage_files(own, init="openrc")[conf].count("[ctg-binhost-gnome]"), 1)

    def test_kernel_layer_module_package_is_not_excluded_from_its_lane(self):
        """the image's make.conf keeps sys-fs/zfs out of every binhost; the kernel layer's own zfs (built against exactly its kernel) must still be installable
        with --usepkgonly (live-iso machine-profile 2026-12-24: 'All binary packages that could satisfy sys-fs/zfs have been masked', empty reason)"""
        opts = ("--getbinpkg --usepkg --usepkg-exclude=x11-wm/mutter --usepkg-exclude=sys-fs/zfs --usepkg-exclude=sys-fs/zfs-kmod "
                "--usepkg-exclude=x11-drivers/nvidia-drivers --binpkg-respect-use=y --jobs=2")
        got = E.opts_without_usepkg_exclude(opts, ["sys-fs/zfs"])
        self.assertNotIn("--usepkg-exclude=sys-fs/zfs ", got + " ")
        for keep in ("--usepkg-exclude=x11-wm/mutter", "--usepkg-exclude=sys-fs/zfs-kmod", "--usepkg-exclude=x11-drivers/nvidia-drivers", "--binpkg-respect-use=y", "--jobs=2"):
            self.assertIn(keep, got)
        self.assertEqual(E.opts_without_usepkg_exclude(opts, []), opts)
        # one option holding a list, and a versioned/slotted atom in the layer's list
        got = E.opts_without_usepkg_exclude("--usepkg-exclude='sys-fs/zfs x11-wm/mutter' --usepkg", ["=sys-fs/zfs-2.4.4", "sys-fs/zfs:0"])
        self.assertEqual(got.split()[0], "'--usepkg-exclude=x11-wm/mutter'" if "'" in got else "--usepkg-exclude=x11-wm/mutter")
        self.assertNotIn("sys-fs/zfs", got)
        self.assertEqual(E.opts_without_usepkg_exclude("--usepkg-exclude=sys-fs/zfs --usepkg", ["sys-fs/zfs"]), "--usepkg")

    def test_package_copies_identical(self):
        """the installer's engine and layers are byte-identical to what sys-apps/horcrux-profile installs (Horcrux tree only)"""
        if not os.path.isdir(PKG):
            self.skipTest("no gentoo/sys-apps/horcrux-profile in this tree")
        self.assertEqual(open(os.path.join(LI, "horcrux_profile.py"), "rb").read(), open(os.path.join(PKG, "horcrux_profile.py"), "rb").read())
        for n in os.listdir(os.path.join(PKG, "hwlayers")):
            self.assertEqual(open(os.path.join(PKG, "hwlayers", n), "rb").read(), open(os.path.join(PROJECT_LAYERS, n), "rb").read(), n)


class InstallerSide(unittest.TestCase):
    def test_bundle_tarball_unpack_is_confined(self):
        with tempfile.TemporaryDirectory() as d:
            tb = os.path.join(d, "b.tar.gz")
            with tarfile.open(tb, "w:gz") as t:
                for name, data in (("box/profile.toml", b"schema = 1\n"), ("box/secrets/w", b"x"), ("../evil", b"x")):
                    ti = tarfile.TarInfo(name)
                    ti.size = len(data)
                    t.addfile(ti, io.BytesIO(data))
            out = MP._unpack(tb, os.path.join(d, "out"))
            self.assertTrue(os.path.exists(os.path.join(out, "profile.toml")))
            self.assertTrue(os.path.exists(os.path.join(out, "secrets/w")))
            self.assertFalse(os.path.exists(os.path.join(d, "evil")))
            self.assertEqual(os.stat(os.path.join(out, "secrets/w")).st_mode & 0o777, 0o600)

    def test_find_kernel_arg_and_http_refused(self):
        with tempfile.TemporaryDirectory() as d:
            tree(d, {"p/profile.toml": "schema = 1\n"})
            orig = MP.BUNDLE
            MP.BUNDLE = os.path.join(d, "run-bundle")
            try:
                out = MP.find("horcrux", f"quiet horcrux.profile={d}/p", blkid=lambda: (1, ""), wait=1)
                self.assertTrue(out and os.path.exists(os.path.join(out, "profile.toml")))
            finally:
                MP.BUNDLE = orig
            with self.assertRaises(ValueError):
                MP.fetch("http://example.invalid/p.toml")
            self.assertIsNone(MP.find("horcrux", "quiet", blkid=lambda: (1, ""), wait=1))

    def test_to_config(self):
        c = {"ssh_keys": [], "disks": [], "fs": "xfs"}
        errs = MP.to_config(GOOD, c, "/b", iso="gnome")
        self.assertEqual(errs, [])
        self.assertEqual((c["hostname"], c["install_type"], c["fs"], c["zfs_encrypt"], c["timezone"]), ("box1", "desktop", "zfs", True, "America/Los_Angeles"))
        self.assertEqual(c["user_name"], "alice")
        self.assertNotIn("user_hash", c)                          # no hash in the profile: the installer asks (secrets never from the profile)
        self.assertIn("ssh-ed25519 AAAAC3Nza test", c["ssh_keys"])
        self.assertTrue(MP.to_config(GOOD, {}, "/b", iso="server"))        # a GNOME machine needs the GNOME ISO

    def test_to_config_hostid_and_kernel_cmdline(self):
        mp = dict(GOOD, machine=dict(GOOD["machine"], hostid="59c06e2f"), boot={"kernel_cmdline": "intel_iommu=on iommu=pt"})
        c = {"ssh_keys": [], "disks": [], "fs": "xfs"}
        errs = MP.to_config(mp, c, "/b", iso="gnome")
        self.assertEqual(errs, [])
        self.assertEqual(c["hostid"], "59c06e2f")
        self.assertEqual(c["kernel_cmdline"], "intel_iommu=on iommu=pt")

    def test_to_config_rejects_bad_hostid(self):
        mp = dict(GOOD, machine=dict(GOOD["machine"], hostid="nothex"))
        errs = MP.to_config(mp, {"ssh_keys": [], "disks": [], "fs": "xfs"}, "/b", iso="gnome")
        self.assertTrue(any("hostid" in e for e in errs), errs)

    @needs_layers
    def test_installer_stage_writes_bundle_layers_engine_call(self):
        """MP.stage/MP.accounts end to end with a fake installer (no chroot): bundle copied 0600, layer copies, the engine call"""
        with tempfile.TemporaryDirectory() as d:
            b = os.path.join(d, "b")
            tree(b, {"profile.toml": "schema = 1\n[machine]\nhostname = \"h\"\n", "secrets/w": "x"})
            runs = []

            class I:
                target = os.path.join(d, "t")
                t2 = True
                p = {"name": "horcrux", "hwlayer_dir": PROJECT_LAYERS}
                c = {"machine_profile": MP.load(b), "machine_profile_dir": b, "hostname": "h", "t2_kernel": "skip"}
                apple_fw_tar = None
                network_probe = staticmethod(lambda: True)      # online: the engine runs (the offline skip has its own test below)
                hw_layers = [l for l in HL.load_all(PROJECT_LAYERS) if l["id"] == "apple-t2"]     # pinned: autodetection reads the runner's own CPU (intel-cpu)

                def log(self, line):
                    pass

                def run(self, cmd, check=True, chroot=False, **k):
                    runs.append((cmd, chroot))
                    return 0
            os.makedirs(os.path.join(I.target, "etc"))
            # detection must not read the machine running the test: an Intel CI host added the intel-cpu layer
            fixed = {"pci": set(), "sys_vendor": "", "product_name": "", "cpu_vendor": "AuthenticAMD"}
            with mock.patch.object(HL, "facts", return_value=fixed):
                MP.stage(I())
                MP.accounts(I())
            st = os.path.join(I.target, "var/lib/horcrux/profile")
            self.assertEqual(os.stat(os.path.join(st, "bundle/secrets/w")).st_mode & 0o777, 0o600)
            self.assertTrue(os.path.exists(os.path.join(st, "layers/apple-t2.toml")))
            self.assertEqual(json.load(open(os.path.join(st, "options.json")))["layer_kernels"], False)     # t2_kernel = skip persists
            self.assertEqual(runs[0][0][-3:], ["apple-t2", "apply", "--install"])
            self.assertTrue(runs[0][1] and runs[1][1])
            self.assertEqual(runs[1][0][-2:], ["apply", "--accounts-only"])
            self.assertFalse(os.path.exists(os.path.join(I.target, "var/tmp/horcrux-profile")))     # engine copy removed again

    @needs_layers
    def test_offline_without_payload_skips_the_engine_but_keeps_the_install(self):
        """no network and no [offline] payload: the engine is not run (it would fail the whole install), bundle + layers stay stored for the first online apply"""
        with tempfile.TemporaryDirectory() as d:
            b = os.path.join(d, "b")
            tree(b, {"profile.toml": "schema = 1\n[machine]\nhostname = \"h\"\n"})
            runs, logs = [], []

            class I:
                target = os.path.join(d, "t")
                p = {"name": "horcrux", "hwlayer_dir": PROJECT_LAYERS}
                c = {"machine_profile": MP.load(b), "machine_profile_dir": b, "hostname": "h"}
                apple_fw_tar = None
                network_probe = staticmethod(lambda: False)
                hw_layers = [l for l in HL.load_all(PROJECT_LAYERS) if l["id"] == "apple-t2"]

                def log(self, line):
                    logs.append(line)

                def run(self, cmd, check=True, chroot=False, **k):
                    runs.append(cmd)
                    return 0
            os.makedirs(os.path.join(I.target, "etc"))
            inst = I()
            self.assertEqual(MP.stage(inst), 0.0)
            self.assertEqual(runs, [])
            self.assertEqual(inst.machine_skipped, "apple-t2")
            self.assertTrue(os.path.exists(os.path.join(I.target, "var/lib/horcrux/profile/layers/apple-t2.toml")))
            self.assertTrue(any("NOT applied" in l for l in logs))

    def test_edition_families(self):
        self.assertIsNone(MP.edition_problem("gnome", "gnome"))
        self.assertIsNone(MP.edition_problem("gnome-light", "gnome"))
        self.assertIsNotNone(MP.edition_problem("server", "gnome"))
        self.assertIsNotNone(MP.edition_problem("xfce", "server"))

    def test_kernel_preflight(self):
        class I:
            pass
        bad = MP.kernel_preflight(I(), [T2_LAYER], has=lambda uri, a: False)
        self.assertTrue(bad and "not published" in bad[0])
        self.assertEqual(MP.kernel_preflight(I(), [T2_LAYER], has=lambda uri, a: True), [])


def macos_firmware_tree(root):
    """a synthetic macOS /usr/share/firmware tree in Apple's layout (made-up bytes, no Apple data)"""
    w = "wifi/C-4364__s-B2/"
    tree(root, {
        w + "ekans.trx": b"\x01firmware-ekans",
        w + "hanauma.trx": b"\x01firmware-ekans",           # identical blob: becomes a hard link
        w + "ekans.clmb": b"clm-ekans",
        w + "P-ekans_M-HRPN_V-m__m-5.1.txt": "boardrev=0x1\nmacaddr=00:90:4c:0d:f4:3e \n",
        w + "P-ekans_M-HRPN_V-m__m-6.1.txt": "boardrev=0x3\n",
        w + "P-ekans_M-HRPN_V-u__m-7.5.txt": "boardrev=0x2\n",
        "wifi/C-4355__s-C1/notes.md": "ignored",
        "wifi/C-9999__s-A0/kahana.trx": b"other chip, not imported",
    })


class AppleFirmware(unittest.TestCase):
    def test_convert_tree_names(self):
        with tempfile.TemporaryDirectory() as d:
            macos_firmware_tree(d)
            names = sorted(n for n, _ in AF.convert_tree(d))
        self.assertIn("brcmfmac4364b2-pcie.apple,ekans.bin", names)
        self.assertIn("brcmfmac4364b2-pcie.apple,hanauma.bin", names)
        self.assertIn("brcmfmac4364b2-pcie.apple,ekans.clm_blob", names)
        self.assertIn("brcmfmac4364b2-pcie.apple,ekans-HRPN-m-5.1.txt", names)
        self.assertIn("brcmfmac4364b2-pcie.apple,ekans-HRPN-m-6.1.txt", names)
        self.assertIn("brcmfmac4364b2-pcie.apple,ekans-HRPN-u.txt", names)        # one module version only: collapsed like t2linux does
        self.assertFalse(any("9999" in n for n in names))

    def test_capture_from_raw_tarball_on_esp_then_import_keeps_links(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "fw")
            macos_firmware_tree(src)
            esp = os.path.join(d, "esp")
            os.makedirs(esp)
            with tarfile.open(os.path.join(esp, "firmware-raw.tar.gz"), "w:gz") as t:     # what t2linux's method 1 leaves on the EFI partition
                t.add(src, arcname=".")

            class I:
                c = {"t2_firmware": "auto"}
                applefw_out = os.path.join(d, "out.tar")
                logs = []

                def log(self, l):
                    self.logs.append(l)

            inst = I()
            out = T2.capture_firmware(inst, sources=T2.mac_firmware_sources(esp_mounts=[esp]))
            self.assertEqual(out, inst.apple_fw_tar)
            with tarfile.open(out) as t:
                links = [m.name for m in t.getmembers() if m.islnk()]
            self.assertEqual(links, ["brcmfmac4364b2-pcie.apple,hanauma.bin"])
            # the package-side import (and horcrux-t2-firmware) must keep hard-linked names
            got = T2.import_firmware(out, os.path.join(d, "target"), "tar")
            self.assertIn("brcmfmac4364b2-pcie.apple,hanauma.bin", got)
            self.assertEqual(open(os.path.join(d, "target/lib/firmware/brcm/brcmfmac4364b2-pcie.apple,hanauma.bin"), "rb").read(), b"\x01firmware-ekans")

    def test_capture_none(self):
        class I:
            c = {"t2_firmware": "none"}
        self.assertIsNone(T2.capture_firmware(I(), sources=[]))


class KernelLayerTransaction(unittest.TestCase):
    """the T2 kernel layer's emerge: dracut's zfs module is omitted only while the kernel postinst runs, the lane's zfs-kmod is merged again,
    and the new kernel gets its initramfs afterwards (the stock kernel's version equals the lane's, so Portage rebuilds nothing by itself)"""

    @needs_layers
    def test_layer_declares_the_module_reinstall_and_the_lane_use(self):
        lay = E.load(os.path.join(PROJECT_LAYERS, "apple-t2.toml"))
        self.assertEqual(lay["kernel"]["reinstall"], ["sys-fs/zfs"])
        self.assertEqual(lay["portage"]["use"], {"sys-kernel/gentoo-kernel": "-debug"})   # the USE the lane amd64/t2 is built with
        self.assertIn("amd64/t2", lay["kernel"]["binrepo"]["uri"])

    def test_transaction(self):
        with tempfile.TemporaryDirectory() as d:
            mods = os.path.join(d, "modules")
            os.makedirs(os.path.join(mods, "6.18.64-p1-gentoo-dist-bin", "kernel"))
            conf = os.path.join(d, "dracut.conf")
            seen, cmds = [], []

            class SY(E.Sys):
                def run(self, cmd, check=True, capture=False, env=None):
                    cmds.append(list(cmd))
                    seen.append(os.path.exists(conf) and open(conf).read())
                    if cmd[:2] == ["emerge", "--update"] or "sys-kernel/gentoo-kernel" in cmd:
                        os.makedirs(os.path.join(mods, "6.18.64-p1-gentoo-dist-t2", "kernel"))
                    return "x86_64-pc-linux-gnu" if cmd[:2] == ["portageq", "envvar"] else 0

            old = E.DRACUT_KERNEL_TXN
            E.DRACUT_KERNEL_TXN = conf
            try:
                E.kernel_transaction(SY(log=lambda *a: None), ["emerge", "sys-kernel/gentoo-kernel", "sys-fs/zfs-kmod"], ["sys-fs/zfs-kmod"], mods=mods)
            finally:
                E.DRACUT_KERNEL_TXN = old
            self.assertFalse(os.path.exists(conf), "the temporary dracut config must be gone afterwards")
            self.assertIn('omit_dracutmodules+=" zfs "', seen[0])                      # during the kernel transaction
            self.assertEqual(cmds[1][:5], ["emerge", "--oneshot", "--usepkgonly", "--getbinpkg", "--binpkg-respect-user-patches=n"])
            self.assertIn("sys-fs/zfs-kmod", cmds[1])                                  # binary-only reinstall of the module package
            self.assertIn('omit_dracutmodules+=" zfs "', seen[1])
            dr = [c for c in cmds if c and c[0] == "dracut"]
            self.assertEqual(len(dr), 1)                                              # only the NEW kernel, with zfs (config removed by then)
            self.assertIn("6.18.64-p1-gentoo-dist-t2", dr[0])
            self.assertFalse(seen[-1])


class KernelLayerModulePackage(unittest.TestCase):
    """live-iso gnome-light-openrc 2026-12-05: the stock lane published the same sys-fs/zfs-2.4.4-1 as the T2 lane, Portage ignored `priority` and merged the
    stock one (zfs.ko under the stock kernel only): the T2 kernel's initramfs had no zfs.ko"""
    REPOS = [{"name": "ctg-binhost-t2", "uri": "https://x.invalid/amd64/t2", "priority": 9000}]

    def test_only_the_layers_binhost_is_visible_while_the_module_package_is_merged(self):
        with tempfile.TemporaryDirectory() as d:
            bd = os.path.join(d, "binrepos.conf")
            os.makedirs(bd)
            for fn in ("gentoo.conf", "horcrux-profile.conf"):
                open(os.path.join(bd, fn), "w").write(fn)
            sy = E.Sys(log=lambda *a: None)
            with E.only_binrepos(sy, self.REPOS, d=bd):
                self.assertEqual(os.listdir(bd), ["horcrux-profile-kernel-only.conf"])
                txt = open(os.path.join(bd, "horcrux-profile-kernel-only.conf")).read()
                self.assertIn("[ctg-binhost-t2]", txt)
                self.assertIn("sync-uri = https://x.invalid/amd64/t2", txt)
                self.assertNotIn("gentoo", txt.replace("# horcrux-profile", ""))
            self.assertEqual(sorted(os.listdir(bd)), ["gentoo.conf", "horcrux-profile.conf"])
            self.assertEqual(open(os.path.join(bd, "gentoo.conf")).read(), "gentoo.conf")
            self.assertFalse(os.path.exists(bd + ".horcrux-keep"))

    def test_binrepos_come_back_when_the_emerge_fails(self):
        with tempfile.TemporaryDirectory() as d:
            bd = os.path.join(d, "binrepos.conf")
            os.makedirs(bd)
            open(os.path.join(bd, "gentoo.conf"), "w").write("x")
            with self.assertRaises(RuntimeError):
                with E.only_binrepos(E.Sys(log=lambda *a: None), self.REPOS, d=bd):
                    raise RuntimeError("emerge failed")
            self.assertEqual(os.listdir(bd), ["gentoo.conf"])

    def test_no_layer_binrepo_leaves_the_config_alone(self):
        with tempfile.TemporaryDirectory() as d:
            bd = os.path.join(d, "binrepos.conf")
            os.makedirs(bd)
            open(os.path.join(bd, "gentoo.conf"), "w").write("x")
            with E.only_binrepos(E.Sys(log=lambda *a: None), [], d=bd):
                self.assertEqual(os.listdir(bd), ["gentoo.conf"])

    def test_module_missing_names_the_kernel_without_zfs_ko(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "6.18.65-gentoo-dist-bin", "extra"))
            open(os.path.join(d, "6.18.65-gentoo-dist-bin", "extra", "zfs.ko.xz"), "w").close()
            os.makedirs(os.path.join(d, "6.18.65-gentoo-dist-t2", "kernel"))
            open(os.path.join(d, "6.18.65-gentoo-dist-t2", "kernel", "nzfs.ko"), "w").close()      # not zfs.ko
            self.assertEqual(E.module_missing(d, ["6.18.65-gentoo-dist-bin", "6.18.65-gentoo-dist-t2"]), ["6.18.65-gentoo-dist-t2"])

    def test_a_zfs_reinstall_that_leaves_the_new_kernel_without_zfs_ko_fails(self):
        with tempfile.TemporaryDirectory() as d:
            mods = os.path.join(d, "modules")
            conf = os.path.join(d, "dracut.conf")
            cmds = []

            class SY(E.Sys):
                def run(self, cmd, check=True, capture=False, env=None):
                    cmds.append(list(cmd))
                    if cmd[:2] == ["emerge", "sys-kernel/gentoo-kernel"]:
                        os.makedirs(os.path.join(mods, "6.18.65-gentoo-dist-t2", "kernel"))
                    return "x86_64-pc-linux-gnu" if cmd[:2] == ["portageq", "envvar"] else 0

            os.makedirs(mods)
            old = E.DRACUT_KERNEL_TXN
            E.DRACUT_KERNEL_TXN = conf
            try:
                with self.assertRaises(RuntimeError) as cm:
                    E.kernel_transaction(SY(log=lambda *a: None), ["emerge", "sys-kernel/gentoo-kernel"], ["sys-fs/zfs"], mods=mods)
            finally:
                E.DRACUT_KERNEL_TXN = old
            self.assertIn("6.18.65-gentoo-dist-t2", str(cm.exception))
            self.assertFalse([c for c in cmds if c and c[0] == "dracut"])


class KernelTransactionLater(unittest.TestCase):
    def test_second_apply_without_new_kernel_does_not_remerge_the_module(self):
        with tempfile.TemporaryDirectory() as d:
            mods = os.path.join(d, "modules")
            os.makedirs(os.path.join(mods, "6.18.64-p1-gentoo-dist-t2", "kernel"))
            cmds = []

            class SY(E.Sys):
                def run(self, cmd, check=True, capture=False, env=None):
                    cmds.append(list(cmd))
                    return "x86_64-pc-linux-gnu" if cmd[:2] == ["portageq", "envvar"] else 0

            conf = os.path.join(d, "dracut.conf")
            old = E.DRACUT_KERNEL_TXN
            E.DRACUT_KERNEL_TXN = conf
            try:
                E.kernel_transaction(SY(log=lambda *a: None), ["emerge", "sys-kernel/gentoo-kernel"], ["sys-fs/zfs-kmod"], mods=mods)
            finally:
                E.DRACUT_KERNEL_TXN = old
            self.assertEqual(cmds, [["emerge", "sys-kernel/gentoo-kernel"], ["portageq", "envvar", "CHOST"]])


class KernelPreflightWaits(unittest.TestCase):
    """the answer-file install starts when DHCP is only *started* and the clock is wrong: the binhost index is retried, and "unreachable" is
    not reported as "not published yet" (QEMU run 2026-11-21: the T2 install was refused 1 s after boot with the lane published)"""
    LAY = [{"id": "apple-t2", "kernel": {"packages": ["sys-kernel/gentoo-kernel", "sys-fs/zfs-kmod"], "binrepo": {"uri": "https://x.invalid/amd64/t2"}}}]

    class Inst:
        c = {}

    def setUp(self):
        self._img = T2.image_has_t2_kernel
        T2.image_has_t2_kernel = lambda root="/": False

    def tearDown(self):
        T2.image_has_t2_kernel = self._img

    def test_retries_until_the_network_is_up(self):
        calls = []

        def fetch(uri):
            calls.append(uri)
            if len(calls) < 3:
                raise OSError("Network is unreachable")
            return "CPV: sys-kernel/gentoo-kernel-6.18.64_p1\nCPV: sys-fs/zfs-kmod-2.3.9\n"
        self.assertEqual(MP.kernel_preflight(self.Inst(), self.LAY, wait_s=60, sleep=lambda s: None, fetch=fetch), [])
        self.assertEqual(len(calls), 3)

    def test_offline_kernel_preflight_uses_only_local_index(self):
        def network_must_not_be_used(uri):
            self.fail(f"offline kernel check tried {uri}")

        with tempfile.TemporaryDirectory() as bundle:
            inst = self.Inst()
            inst.c = {
                "machine_profile": {"offline": {"dir": "bundle:offline"}},
                "machine_profile_dir": bundle,
            }
            pkgdir = os.path.join(bundle, "offline", "binpkgs")
            os.makedirs(pkgdir)
            with open(os.path.join(pkgdir, "Packages"), "w") as index:
                index.write("CPV: sys-kernel/gentoo-kernel-6.18.64_p1\n")
            bad = MP.kernel_preflight(inst, self.LAY, fetch=network_must_not_be_used)
            self.assertEqual(len(bad), 1)
            self.assertIn("sys-fs/zfs-kmod is missing from the offline package index", bad[0])
            with open(os.path.join(pkgdir, "Packages"), "a") as index:
                index.write("CPV: sys-fs/zfs-kmod-2.3.9\n")
            self.assertEqual(MP.kernel_preflight(inst, self.LAY, fetch=network_must_not_be_used), [])

    def test_unreachable_is_not_unpublished(self):
        def fetch(uri):
            raise OSError("certificate is not yet valid")
        r = MP.kernel_preflight(self.Inst(), self.LAY, wait_s=0, sleep=lambda s: None, fetch=fetch)
        self.assertEqual(len(r), 1)
        self.assertIn("cannot reach", r[0])
        self.assertIn("certificate is not yet valid", r[0])

    def test_reachable_but_missing_is_unpublished(self):
        r = MP.kernel_preflight(self.Inst(), self.LAY, wait_s=0, sleep=lambda s: None, fetch=lambda uri: "CPV: sys-kernel/gentoo-kernel-6.18.64_p1\n")
        self.assertEqual(len(r), 1)
        self.assertIn("sys-fs/zfs-kmod is not published", r[0])


class BinrepoIndexAgent(unittest.TestCase):
    def test_index_fetch_sends_its_own_user_agent(self):
        # the CDN in front of the binhost answers the default Python-urllib agent with 403
        seen = []

        class Resp(io.BytesIO):
            def __enter__(self):
                return self

            def __exit__(self, *a):
                return False

        def fake(req, timeout=None):
            seen.append(req)
            return Resp(b"CPV: sys-kernel/x-1\n")

        with mock.patch("urllib.request.urlopen", fake):
            text = HL.binrepo_index("https://binhost.invalid/amd64/t2/")
        self.assertIn("CPV: sys-kernel/x-1", text)
        self.assertEqual(seen[0].full_url, "https://binhost.invalid/amd64/t2/Packages")
        self.assertTrue(seen[0].get_header("User-agent", "").startswith("horcrux-installer/"))


if __name__ == "__main__":
    unittest.main()

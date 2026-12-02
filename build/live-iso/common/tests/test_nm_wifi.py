"""Desktop editions: NetworkManager's Wi-Fi backend is wpa_supplicant, never iwd (2026-12-01: iwd's roam abort ended in a full disconnect on real APs, a
GNOME "Activation of network connection failed" popup every 30-60 minutes). net-misc/horcrux-nm-wifi owns the config, the dependency and the USE flags; the
installer writes the same backend and never enables iwd on a NetworkManager system. Static checks on the repo tree (OpenRC and systemd alike: the same
files serve both inits; the init-specific part is only initsys's iwd -> iwd.service disable)."""
import glob
import os
import re
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
G = os.path.join(REPO, "gentoo")
PKG = os.path.join(G, "net-misc", "horcrux-nm-wifi")
LIVE = os.path.join(REPO, "build", "live-iso")
LI = os.path.join(LIVE, "common", "overlay", "usr", "lib", "live-installer", "liveinst")
HAVE = os.path.isdir(PKG)


def read(*p):
    return open(os.path.join(*p)).read()


def newest(pattern):
    files = sorted(glob.glob(os.path.join(G, pattern)), key=lambda p: int((re.search(r"-r(\d+)\.ebuild$", p) or [0, 0])[1]))
    return files[-1]


def rdepend(path):
    return re.search(r'^RDEPEND="(.*?)"', open(path).read(), re.S | re.M).group(1).split()


@unittest.skipUnless(HAVE, "needs the Horcrux repo tree")
class NmWifi(unittest.TestCase):
    def test_package_ships_backend_and_powersave(self):
        conf = read(PKG, "files", "20-horcrux-wifi.conf")
        self.assertRegex(conf, r"(?m)^\[device\]\nwifi\.backend=wpa_supplicant$")
        self.assertRegex(conf, r"(?m)^wifi\.powersave=2$")
        self.assertNotRegex(conf, r"(?m)^wifi\.backend=iwd")
        eb = read(PKG, "horcrux-nm-wifi-1.ebuild")
        self.assertIn("20-horcrux-wifi.conf", eb)
        self.assertEqual(sorted(rdepend(os.path.join(PKG, "horcrux-nm-wifi-1.ebuild"))), ["net-misc/networkmanager", "net-wireless/wpa_supplicant"])
        self.assertIn("net-wireless/wpa_supplicant dbus", eb)     # fi.w1.wpa_supplicant1 D-Bus activation file
        self.assertRegex(eb, r"net-misc/networkmanager wifi wpa_supplicant")

    def test_desktop_metas_pull_it_server_core_does_not(self):
        for pat in ("gnome-extra/horcrux-gnome-defaults/*.ebuild", "app-misc/horcrux-xfce-defaults/*.ebuild"):
            self.assertIn("net-misc/horcrux-nm-wifi", rdepend(newest(pat)), pat)
        self.assertNotIn("horcrux-nm-wifi", read(newest("sys-apps/horcrux-core/*.ebuild")))

    def test_installer_writes_wpa_supplicant_and_does_not_enable_iwd_on_networkmanager(self):
        d = read(LI, "desktop.py")
        self.assertIn('wifi.backend=wpa_supplicant', d)
        self.assertNotIn("wifi.backend=iwd", d)
        self.assertIn("carry_wifi_to_wpa_supplicant(", d)
        self.assertRegex(d, r'REPLACED = \["dhcpcd", "iwd"\]')          # iwd is disabled on the installed desktop (both inits: initsys maps iwd -> iwd.service)
        self.assertEqual(re.search(r'"iwd": \(([^)]*)\)', read(LI, "initsys.py")).group(1), '"iwd.service",')
        s = read(LI, "system.py")
        self.assertIn('if wifi and initsys.installed(self, "NetworkManager"):', s)
        self.assertNotIn('not initsys.installed(self, "iwd")', s)
        self.assertNotIn('initsys.enable(self, "iwd"', s)
        self.assertNotIn("iwctl", s)

    def test_images_do_not_install_or_enable_iwd_by_default(self):
        rs = read(LIVE, "common", "setup-rootfs.sh")
        code = "\n".join(l.split("#")[0] for l in rs.splitlines() if not l.lstrip().startswith("#"))
        self.assertNotRegex(code, r"\biwd\b")                          # neither the OpenRC default runlevel nor the systemd enable line, nor /etc/iwd
        self.assertIn("/etc/wpa_supplicant/wpa_supplicant.conf", rs)
        self.assertNotIn("denyinterfaces wlan", code)                   # dhcpcd starts wpa_supplicant on the Wi-Fi interface
        pk = [l.strip() for l in read(LIVE, "common", "packages.txt").splitlines() if l.strip() and not l.startswith("#")]
        self.assertIn("net-wireless/wpa_supplicant", pk)
        self.assertNotIn("net-wireless/iwd", pk)

    def test_variant_use_flags_do_not_mask_wpa_supplicant(self):
        for v in ("gnome-light", "xfce"):
            for f in glob.glob(os.path.join(LIVE, "project", "variants", v, "portage", "package.use", "*")):
                for line in read(f).splitlines():
                    if line.startswith("net-misc/networkmanager"):
                        self.assertNotIn("-wpa_supplicant", line.split(), f)
                        self.assertIn("wpa_supplicant", line.split(), f)
                        self.assertNotIn("iwd", line.split(), f)

    def test_no_default_iwd_enable_on_desktop_services(self):
        for v in ("gnome-light", "xfce"):
            sv = read(LIVE, "project", "variants", v, "overlay", "usr", "share", "horcrux", "desktop", "services.list")
            self.assertNotRegex(sv, r"(?m)^iwd\b")
            self.assertRegex(sv, r"(?m)^NetworkManager default")


if __name__ == "__main__":
    unittest.main()

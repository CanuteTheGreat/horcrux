"""The install type follows the ISO edition; the time zone default is detected; no false statements on the first screens.
(Owner photo 2026-12-07: a desktop ISO said 'Server (default)' / 'Workstation (coming soon)' and defaulted the time zone to UTC.)
Pure logic: no GTK, no disks.  Run: python3 -m unittest discover -s build/live-iso/common/tests"""
import json
import os
import re
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer"))
from liveinst import stages as ST  # noqa: E402
from liveinst import system as S  # noqa: E402
from liveinst import tzdetect as TZ  # noqa: E402

PROFILE = {"name": "horcrux", "title": "Horcrux", "filesystems": ["zfs", "xfs", "ext4"], "swap_mb": 0, "network_mode": "management",
           "services": ["horcrux-api", "dhcpcd", "iwd", "incus", "chronyd", "sshd"], "services_optional": ["incus"], "web_scheme": "https",
           "web_port": 443, "default_hostname": "h.localdomain", "web_auth": "pam"}


def iso_root(edition):
    d = tempfile.mkdtemp(prefix="iso-")
    os.makedirs(os.path.join(d, "usr/lib"))
    open(os.path.join(d, "usr/lib/os-release"), "w").write(f'VARIANT_ID="{edition}"\n')
    if edition != "server":
        os.makedirs(os.path.join(d, "usr/share/horcrux/desktop"))
        open(os.path.join(d, "usr/share/horcrux/desktop/installed"), "w").write("")
    return d


class OnIso(unittest.TestCase):
    """patch the module's image root like the real ISO's /"""

    def use(self, edition):
        old = ST.ISO_ROOT
        ST.ISO_ROOT = iso_root(edition)
        self.addCleanup(setattr, ST, "ISO_ROOT", old)
        return ST.ISO_ROOT

    def ctx(self, tz="UTC", ui="tui"):
        c = S.default_config(PROFILE)
        c["timezone"] = tz
        ctx = ST.Ctx(PROFILE, c, efi=True, ram_mb=8192)
        ctx.ui = ui
        return ctx


class InstallType(OnIso):
    def test_desktop_iso_installs_the_desktop(self):
        for ed, name in (("xfce", "XFCE"), ("kde", "KDE"), ("gnome", "GNOME"), ("gnome-light", "GNOME")):
            self.use(ed)
            v, label, hint = ST.iso_install_type()
            self.assertEqual(v, "desktop", ed)
            self.assertIn(name, label)
            self.assertIn(name, hint)

    def test_server_iso_installs_the_server(self):
        self.use("server")
        v, label, hint = ST.iso_install_type()
        self.assertEqual(v, "server")
        self.assertIn("Server", label)

    def test_first_screen_has_exactly_the_iso_edition_and_never_coming_soon(self):
        for ed in ("xfce", "kde", "gnome", "gnome-light", "server"):
            self.use(ed)
            ctx = self.ctx()
            f = ST.STAGES[0].fields(ctx)
            it = next(x for x in f if x.key == "install_type")
            self.assertEqual(len(it.options), 1, "only what this ISO really installs is offered")
            self.assertEqual(it.value, "desktop" if ed != "server" else "server")
            self.assertEqual(ctx.c["install_type"], it.value)
            blob = " ".join([x.label + " " + x.hint + " " + " ".join(t for _v, t in x.options) for x in f] + [ST.STAGES[0].intro_text(ctx)]).lower()
            for bad in ("coming soon", "not available yet", "workstation"):
                self.assertNotIn(bad, blob, ed)

    def test_commit_keeps_the_edition_even_if_the_form_said_otherwise(self):
        self.use("xfce")
        ctx = self.ctx()
        ST.STAGES[0].commit(ctx, {"install_type": "server", "locale": "en_US.UTF-8", "keymap": "us", "timezone": "Europe/Berlin"})
        self.assertEqual(ctx.c["install_type"], "desktop")

    def test_no_stale_coming_soon_text_anywhere_in_the_installer(self):
        root = os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer")
        bad = re.compile(r"coming soon|not available yet|reserved for a future", re.I)
        for dp, _d, fs in os.walk(root):
            for fn in fs:
                if fn.endswith(".py"):
                    for n, line in enumerate(open(os.path.join(dp, fn)), 1):
                        self.assertIsNone(bad.search(line), f"{fn}:{n}: {line.strip()}")

    def test_desktop_never_lists_the_server_network_daemons_as_always_on(self):
        self.use("xfce")
        ctx = self.ctx()
        ctx.c["install_type"] = "desktop"
        st = ST.BY_ID["services"]
        req = next(x for x in st.fields(ctx) if x.key == "req").value
        self.assertNotIn("dhcpcd", req)
        self.assertNotIn("iwd", req)
        self.assertNotIn("dhcpcd", " ".join(st.plan(ctx)))
        ctx.c["install_type"] = "server"
        self.assertIn("dhcpcd", next(x for x in st.fields(ctx) if x.key == "req").value)

    def test_desktop_root_screen_does_not_claim_a_required_admin_account_here(self):
        self.use("xfce")
        ctx = self.ctx()
        txt = ST.BY_ID["rootpass"].intro_text(ctx)
        self.assertNotIn("REQUIRED", txt)
        self.assertIn("Desktop user", txt)
        plan = " ".join(ST.BY_ID["rootpass"].plan(ctx))
        self.assertIn("root locked", plan)
        self.assertNotIn("Set the root password", plan)

    def test_gui_hints_do_not_name_keys_the_gui_lacks(self):
        self.use("server")
        ctx = self.ctx(ui="gui")
        txt = " ".join(x.hint for x in ST.BY_ID["services"].fields(ctx))
        self.assertNotIn("Space", txt)
        self.assertNotIn("Left/Right", txt)
        self.assertIn("Space", " ".join(x.hint for x in ST.BY_ID["services"].fields(self.ctx())))

    def test_answer_file_value_is_checked_against_the_iso(self):
        self.use("server")
        import liveinst.desktop as D
        c = S.default_config(PROFILE)
        c.update(install_type="desktop", fs="xfs", disks=["/dev/vda"], user_name="ron", user_password="x" * 14)
        old = D.available
        D.available = lambda root="/": False
        try:
            errs = S.validate_config(PROFILE, c)
        finally:
            D.available = old
        msg = " ".join(errs)
        self.assertIn("Desktop (GNOME, KDE or XFCE) ISO", msg)
        self.assertNotIn("not available yet", msg)


class TimeZone(OnIso):
    def zi(self, *names):
        d = tempfile.mkdtemp(prefix="zi-")
        for n in names:
            os.makedirs(os.path.dirname(os.path.join(d, n)), exist_ok=True)
            open(os.path.join(d, n), "w").write("x")
        old = TZ.ZONEINFO
        TZ.ZONEINFO = d
        self.addCleanup(setattr, TZ, "ZONEINFO", old)

    def test_live_zone_is_used_unless_it_is_utc(self):
        self.zi("Europe/Berlin")
        r = tempfile.mkdtemp()
        os.makedirs(os.path.join(r, "etc"))
        open(os.path.join(r, "etc/timezone"), "w").write("Europe/Berlin\n")
        self.assertEqual(TZ.live_zone(r), "Europe/Berlin")
        open(os.path.join(r, "etc/timezone"), "w").write("Etc/UTC\n")
        self.assertIsNone(TZ.live_zone(r))

    def test_names_are_validated(self):
        self.zi("America/Los_Angeles")
        self.assertTrue(TZ.valid("America/Los_Angeles"))
        for bad in ("../../etc/passwd", "UTC", "Etc/UTC", "America/Nowhere", "", None, "America/Los_Angeles; rm -rf /"):
            self.assertFalse(TZ.valid(bad), bad)

    def test_geoip_answer_is_parsed_validated_and_can_be_switched_off(self):
        self.zi("America/Los_Angeles", "Europe/Paris")
        os.environ["LIVEINST_GEOIP"] = "1"
        self.addCleanup(os.environ.pop, "LIVEINST_GEOIP", None)
        self.assertEqual(TZ.geo_zone(lambda u: json.dumps({"success": True, "timezone": {"id": "America/Los_Angeles"}}).encode()), "America/Los_Angeles")
        self.assertEqual(TZ.geo_zone(lambda u: json.dumps({"timezone": "Europe/Paris"}).encode()), "Europe/Paris")
        self.assertIsNone(TZ.geo_zone(lambda u: json.dumps({"timezone": "Mars/Base"}).encode()))
        self.assertIsNone(TZ.geo_zone(lambda u: b"<html>"))
        os.environ["LIVEINST_GEOIP"] = "0"
        self.assertIsNone(TZ.geo_zone(lambda u: json.dumps({"timezone": "Europe/Paris"}).encode()))

    def test_desktop_without_a_detected_zone_asks_instead_of_defaulting_to_utc(self):
        self.zi("Europe/Berlin")
        os.environ["LIVEINST_GEOIP"] = "0"
        self.addCleanup(os.environ.pop, "LIVEINST_GEOIP", None)
        empty = tempfile.mkdtemp()
        c = S.default_config(PROFILE)
        TZ.apply_default(c, True, root=empty, run=lambda cmd: "")
        self.assertEqual(c["timezone"], "")
        self.assertEqual(c["tz_source"], "unresolved")
        c = S.default_config(PROFILE)
        TZ.apply_default(c, False, root=empty, run=lambda cmd: "")
        self.assertEqual(c["timezone"], "UTC")

    def test_first_screen_refuses_to_continue_without_a_zone_and_keeps_it_editable(self):
        self.use("xfce")
        ctx = self.ctx(tz="")
        ctx.c["tz_source"] = "unresolved"
        st = ST.STAGES[0]
        tz = next(x for x in st.fields(ctx) if x.key == "timezone")
        self.assertEqual(tz.value, "")
        self.assertIn("Could not be detected", tz.hint)
        self.assertGreater(len(tz.options), 300, "the full zone list stays selectable")
        self.assertIsNotNone(st.validate(ctx, {"timezone": ""}))
        self.assertIsNone(st.validate(ctx, {"timezone": "Europe/Berlin"}))

    def test_detected_zone_is_preselected_and_says_where_it_came_from(self):
        self.use("xfce")
        ctx = self.ctx(tz="Europe/Berlin")
        ctx.c["tz_source"] = "this live system"
        tz = next(x for x in ST.STAGES[0].fields(ctx) if x.key == "timezone")
        self.assertEqual(tz.value, "Europe/Berlin")
        self.assertIn("Detected from this live system", tz.hint)
        self.assertNotIn("", [v for v, _t in tz.options])

    def test_config_without_a_zone_is_invalid(self):
        c = S.default_config(PROFILE)
        c.update(timezone="", fs="xfs", disks=["/dev/vda"], user_name="ron", user_password="x" * 14)
        self.assertIn("timezone is not set", S.validate_config(PROFILE, c))


class FinishScreen(unittest.TestCase):
    def test_login_lines_name_the_real_account(self):
        c = S.default_config(PROFILE)
        c.update(user_name="ron", root_password="", root_hash="")
        rows = dict(S.login_rows(c, PROFILE))
        self.assertTrue(rows["Login"].startswith("ron"))
        self.assertNotIn("admin", rows["Login"])
        self.assertIn("root is locked", rows["Console"])
        c["root_password"] = "x" * 14
        self.assertIn("root  /  the root password", dict(S.login_rows(c, PROFILE))["Console"])


if __name__ == "__main__":
    unittest.main()

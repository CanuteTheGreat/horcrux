"""GNOME on OpenRC: gsd-xsettings (the UI scale of X11 apps) is started by the session, not by an Xwayland-session.d hook.

owner-ws 2026-11-28: after a reboot Steam was tiny again. /etc/xdg/Xwayland-session.d scripts are run by gsd-xsettings itself
(gnome-settings-daemon launch_xwayland_services(), after it started), never by mutter, so the -r3 hook could never be the thing that starts
gsd-xsettings. -r4 starts it from the session (gnome-settings-daemon wants gsd-xsettings). Static checks of the repo tree; the behaviour
across fresh boots is proven by tests/gnome-x11-scale-boot-test.py on an installed GNOME VM. Skipped in the vendored copy in Patronus."""
import os
import re
import subprocess
import unittest
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = Path(HERE).parents[3]
GSO = REPO / "gentoo" / "gnome-base" / "gnome-session-openrc"


def _rev(p):
    m = re.search(r"-r(\d+)\.ebuild$", p.name)
    return int(m.group(1)) if m else 0


@unittest.skipUnless((REPO / "build" / "live-iso" / "common").is_dir() and GSO.is_dir(), "Horcrux repo tree only")
class XsettingsSessionStart(unittest.TestCase):
    def latest(self):
        e = sorted(GSO.glob("gnome-session-openrc-50.0*.ebuild"), key=_rev)
        self.assertTrue(e)
        return e[-1]

    def test_latest_revision_starts_gsd_xsettings_from_the_session(self):
        e = self.latest()
        self.assertGreaterEqual(_rev(e), 4, "the -r3 hook never started gsd-xsettings on a fresh boot")
        t = e.read_text()
        self.assertIn('"${FILESDIR}"/0004-xsettings-from-session-not-hook.patch', t)
        p = (GSO / "files" / "0004-xsettings-from-session-not-hook.patch").read_text()
        # the hook goes away (it ran inside gsd-xsettings and restarted it from there)
        self.assertIn("deleted file mode 100755", p.split("data/Xwayland-session.d/20-gnome-session-openrc-xsettings", 1)[1][:200])
        self.assertRegex(p, r"(?m)^-\s*install_dir: '/etc/xdg/Xwayland-session\.d',")
        self.assertRegex(p, r"(?m)^-cmd_xsettings_start\(\)")
        # the session starts it: gnome-settings-daemon (part of every GNOME session runlevel) wants it
        self.assertRegex(p, r"(?m)^\+\s*want gsd-xsettings$")
        # openrc-run keeps its own PATH/RC_* (with the leader's PATH the service ended "stopped" while the daemon ran)
        self.assertIn("PATH=*|RC_*", p)
        # no per-app scale variables, ever (fixed at app start, double-scale on top of Xft.dpi)
        for v in ("GDK_SCALE=", "QT_SCALE_FACTOR=", "STEAM_FORCE_DESKTOPUI_SCALING="):
            self.assertNotRegex(p, rf"(?m)^\+[^#\n]*\b{v}")
        # the ebuild refuses a tree that still installs the hook
        self.assertIn("Xwayland-session.d/20-gnome-session-openrc-xsettings ]] && die", t)

    def test_only_one_revision_in_the_tree(self):
        # a host that already has an -rN never picks up a different -rN: one revision, bumped, never edited in place
        self.assertEqual(len(list(GSO.glob("gnome-session-openrc-50.0*.ebuild"))), 1)

    def test_boot_gate_exists_and_parses(self):
        t = Path(HERE, "gnome-x11-scale-boot-test.py")
        self.assertTrue(t.is_file())
        src = t.read_text()
        for needle in ("--boots", "--expect", "gsd-xsettings-serves-session-display", "x11-scale-follows-monitor-scale", "eager"):
            self.assertIn(needle, src)
        r = subprocess.run(["python3", "-m", "py_compile", str(t)], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_scale_probe_applies_the_monitor_scale_temporarily(self):
        # method 2 (persistent) makes gnome-shell show "Keep changes?" and revert to the old scale after ~20 s: the lifecycle gate then
        # measured scale 1 at every step (runs 11555/11581, reproduced in QEMU: scale back to 1.0 between 14 and 28 s after the apply)
        src = Path(HERE, "gnome-session-lifecycle-test.py").read_text()
        self.assertIn('(serial, 1, lm_out, {})', src)
        self.assertNotIn('(serial, 2, lm_out, {})', src)
        self.assertNotIn("SCALE_PROBE.replace", Path(HERE, "gnome-x11-scale-boot-test.py").read_text())


if __name__ == "__main__":
    unittest.main()

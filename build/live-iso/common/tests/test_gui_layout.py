"""Screenshot-regression test of the graphical installer (owner photo 2026-12-07: Surface Pro, desktop ISO).

The photo showed: install type 'Server (default)' + 'Workstation (coming soon)' on a DESKTOP ISO, Time zone UTC, the window wider
than the screen (header buttons cut, no Next button, only Abort), low-contrast text. This runs the REAL gtk installer window
headless (Xvfb + GTK's own renderer, dry run, never a real display or disk) at 1366x768 and 1368x912 (HiDPI scale as chosen by the
installer, and a forced 1.5x worst case), walks every page and fails when:
  - the window is bigger than the screen, or Next/Back/Abort (Reboot/Shell on the last page) are not fully inside it,
  - the rendered Next button is not actually coloured in the screenshot,
  - any control lies outside the screen, is smaller than a touch target, or a page is wider than the pane,
  - the on-screen keyboard or the time zone picker pushes Next off the screen or the picker out of the window,
  - 'coming soon' / 'not available yet' / 'Workstation' appears on a shipped edition, the install type does not follow the ISO
    edition, or the time zone is a silent UTC on a desktop.
Needs python3-gi, gir1.2-gtk-4.0, xvfb (CI job installer-ui installs them and sets INSTALLER_UI_REQUIRED=1 so a missing dependency FAILS
there instead of skipping). Screenshots go to $INSTALLER_UI_SHOTS (default: a temp dir that is removed).
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))
PROBE = os.path.join(HERE, "gui_probe.py")
REQUIRED = os.environ.get("INSTALLER_UI_REQUIRED") == "1"
BAD_WORDS = ("coming soon", "not available yet", "workstation")


def _have_gtk():
    if not shutil.which("xvfb-run") or not shutil.which("Xvfb") or sys.version_info < (3, 11):
        return False
    r = subprocess.run([sys.executable, "-I", "-c", "import gi;gi.require_version('Gtk','4.0');from gi.repository import Gtk"],
                       capture_output=True)
    return r.returncode == 0


HAVE = _have_gtk()
# (screen, scale, edition, live system zone)
CASES = [
    ("1366x768", "auto", "xfce", ""),
    ("1368x912", "auto", "xfce", "Europe/Berlin"),
    ("1368x912", "1.5", "xfce", ""),             # worst case: the 1.5x UI on a 1368x912 panel, not capped
    ("1366x768", "1.5", "gnome", ""),
    ("1366x768", "auto", "server", ""),
]
_cache = {}


def run_case(case):
    size, scale, edition, tz = case
    keep = os.environ.get("INSTALLER_UI_SHOTS")
    out = os.path.join(keep or tempfile.mkdtemp(prefix="gui-probe-"), f"{size}-{scale}-{edition}")
    shutil.rmtree(out, ignore_errors=True)
    cmd = ["xvfb-run", "-a", "-s", f"-screen 0 {size}x24 -dpi 160", sys.executable, "-I", PROBE, out, size, scale, edition, tz]
    # no fixed time limit (a loaded runner is slow, not broken): gui_probe.py ends itself when no page settles for 60 s, the job has its own timeout
    r = subprocess.run(cmd, capture_output=True, text=True)
    try:
        with open(os.path.join(out, "probe.json")) as fh:
            rep = json.load(fh)
    except (OSError, ValueError):
        rep = {"error": "no probe.json: " + (r.stderr or "")[-600:]}
    if not keep:
        shutil.rmtree(os.path.dirname(out), ignore_errors=True)
    return rep


def reports():
    if not _cache:
        with ThreadPoolExecutor(max_workers=3) as ex:
            for case, rep in zip(CASES, ex.map(run_case, CASES)):
                _cache[case] = rep
    return _cache


@unittest.skipUnless(HAVE or REQUIRED, "python3-gi + GTK 4 + xvfb-run not installed")
class GuiLayout(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if REQUIRED and not HAVE:
            raise AssertionError("INSTALLER_UI_REQUIRED=1 but python3-gi / GTK 4 / xvfb-run / Python 3.11 are missing")
        cls.reps = reports()

    def each(self):
        for case, rep in self.reps.items():
            self.assertNotIn("error", rep, f"{case}: {rep.get('error')}")
            self.assertFalse(rep.get("errors"), f"{case}: {rep.get('errors')}")
        return list(self.reps.items())

    def test_every_page_fits_and_navigation_is_visible(self):
        for case, rep in self.each():
            W, H = rep["size"]
            self.assertGreaterEqual(len(rep["pages"]), 12)
            for p in rep["pages"] + rep["scenarios"]:
                name = p.get("scenario") or p["id"]
                self.assertNotIn("error", p, f"{case} {name}")
                self.assertTrue(p["fits_screen"], f"{case} {name}: window {p['win']} is bigger than the {W}x{H} screen")
                self.assertEqual(p["problems"], [], f"{case} {name}")
                for b in ("next_btn", "back_btn", "abort_btn", "reboot_btn", "shell_btn"):
                    if b in p:
                        self.assertTrue(p[b + "_inside"], f"{case} {name}: {b} not fully inside the {W}x{H} screen: {p[b]}")
                if p["id"] not in ("install", "finish") and not p.get("scenario"):
                    self.assertIn("next_btn", p, f"{case} {name}: no Next button")

    def test_next_button_is_rendered_in_the_screenshot(self):
        for case, rep in self.each():
            for p in rep["pages"]:
                if "next_pixel" in p:
                    r, g, b = p["next_pixel"]
                    self.assertGreater(max(r, g, b) - min(r, g, b), 60, f"{case} {p['id']}: Next is not drawn (pixel {p['next_pixel']})")

    def test_touch_targets_and_page_width(self):
        for case, rep in self.each():
            for p in rep["pages"] + rep["scenarios"]:
                name = p.get("scenario") or p["id"]
                self.assertEqual(p["small"], [], f"{case} {name}: controls too small for a finger")
                if not p.get("scenario"):
                    self.assertFalse(p["needs_hscroll"], f"{case} {name}: page needs {p['page_min_w']} px, the pane has {p['viewport_w']} ({p['wide']})")

    def test_a_really_small_button_still_fails(self):
        """negative control for the second-look logic in gui_probe.measure(): buttons that really are too small are still reported"""
        saved = os.environ.get("PROBE_FORCE_SMALL")
        os.environ["PROBE_FORCE_SMALL"] = "1"
        try:
            rep = run_case(("1366x768", "auto", "xfce", ""))
        finally:
            if saved is None:
                os.environ.pop("PROBE_FORCE_SMALL", None)
            else:
                os.environ["PROBE_FORCE_SMALL"] = saved
        self.assertNotIn("error", rep, rep.get("error"))
        small = [p for p in rep["pages"] if p["small"]]
        self.assertTrue(small, "tiny buttons were not reported as too small")
        self.assertTrue(all(p.get("remeasured", 0) >= 1 for p in small), "a bad report must be measured a second time before it counts")

    def test_no_coming_soon_and_install_type_follows_the_iso(self):
        for case, rep in self.each():
            edition = case[2]
            first = rep["pages"][0]
            low = " | ".join(first["texts"]).lower()
            for p in rep["pages"]:
                alltxt = " | ".join(p["texts"]).lower()
                for w in BAD_WORDS:
                    self.assertNotIn(w, alltxt, f"{case} {p['id']}: shipped edition shows {w!r}")
            if edition == "server":
                self.assertIn("server", low)
                self.assertNotIn("desktop (xfce) - this", low)
                self.assertNotIn("desktop (gnome) - this", low)
                self.assertNotIn("Desktop user", [p["id"] for p in rep["pages"]])
            else:
                name = "xfce" if edition == "xfce" else "gnome"
                self.assertIn(f"desktop ({name}) - this iso", low, f"{case}: install type must be the ISO's desktop edition")
                self.assertNotIn("server (default)", low)
                self.assertIn("gnome", [p["id"] for p in rep["pages"]], "the Desktop user page (stage id gnome) is missing")

    def test_time_zone_is_never_a_silent_utc_on_a_desktop(self):
        for case, rep in self.each():
            size, scale, edition, tz = case
            first = " | ".join(rep["pages"][0]["texts"])
            if edition == "server":
                self.assertIn("UTC", first)
            elif tz:
                self.assertIn(tz, first)
                self.assertIn("Detected from this live system", first)
            else:
                self.assertIn("Choose your time zone", first, f"{case}: an undetected zone must be asked for, not defaulted to UTC")

    def test_every_screen_has_title_and_no_empty_page(self):
        for case, rep in self.each():
            for p in rep["pages"]:
                self.assertTrue(p["texts"], f"{case} {p['id']}: nothing is shown")


if __name__ == "__main__":
    unittest.main()

"""horcrux-incus-init: initialises Incus once on first boot, on both init systems, and leaves an already set up Incus alone"""
import os
import subprocess
import tempfile
import unittest

SCRIPT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "files", "horcrux-incus-init")
FAKE_INCUS = """#!/bin/sh
case "$*" in
 "info") [ -e "$FAKE/up" ] ;;
 "storage list --format csv") [ -e "$FAKE/init" ] && echo default,dir ;;
 "admin init --minimal") touch "$FAKE/init"; echo ran >> "$FAKE/log" ;;
esac
"""


class IncusInit(unittest.TestCase):
    def setUp(self):
        self.t = tempfile.TemporaryDirectory()
        d = self.t.name
        os.makedirs(os.path.join(d, "bin"))
        os.makedirs(os.path.join(d, "f"))
        for name, body in (("incus", FAKE_INCUS), ("rc-update", "#!/bin/sh\necho incus\n"), ("rc-service", "#!/bin/sh\nexit 0\n"), ("systemctl", "#!/bin/sh\nexit 0\n")):
            p = os.path.join(d, "bin", name)
            with open(p, "w") as f:
                f.write(body)
            os.chmod(p, 0o755)
        open(os.path.join(d, "f", "up"), "w").close()
        self.marker = os.path.join(d, "marker")

    def tearDown(self):
        self.t.cleanup()

    def run_script(self, systemd, bin_dir=True):
        d = self.t.name
        sd = os.path.join(d, "sd")
        if systemd:
            os.makedirs(sd, exist_ok=True)
        env = {"PATH": "/usr/bin:/bin", "FAKE": os.path.join(d, "f"), "INCUS_INIT_MARKER": self.marker, "INCUS_INIT_STARTED": os.path.join(d, "started"), "INCUS_POLL": "0.1", "HX_SYSTEMD_RUN_DIR": sd if systemd else os.path.join(d, "nosd")}
        if bin_dir:
            env["HX_EXTRA_PATH"] = os.path.join(d, "bin")
        return subprocess.run(["sh", SCRIPT], env=env, capture_output=True, text=True, timeout=30)

    def runs(self):
        p = os.path.join(self.t.name, "f", "log")
        return len(open(p).read().split()) if os.path.exists(p) else 0

    def test_initialises_once_on_openrc_and_systemd(self):
        for systemd in (False, True):
            self.setUp() if systemd else None
            r = self.run_script(systemd)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertEqual(self.runs(), 1)
            self.assertTrue(os.path.exists(self.marker))
            self.run_script(systemd)
            self.assertEqual(self.runs(), 1, "second run must be a no-op")

    def test_already_initialised_is_left_alone(self):
        open(os.path.join(self.t.name, "f", "init"), "w").close()
        r = self.run_script(False)
        self.assertEqual(r.returncode, 0)
        self.assertEqual(self.runs(), 0)
        self.assertIn("left alone", open(self.marker).read())

    def test_without_incus_nothing_happens(self):
        r = self.run_script(False, bin_dir=False)
        self.assertEqual(r.returncode, 0)
        self.assertFalse(os.path.exists(self.marker))


if __name__ == "__main__":
    unittest.main()

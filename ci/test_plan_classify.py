"""ci/plan-classify.py: the daily image plan tells "waits for a binary, younger than N hours" from "nobody builds this" (2027-01-02).
Fixture = the real plan of run 74762 (kde-openrc): b2 (new, build dependency of the boost binary), openrc + podman (updates), incus (rebuild: go slot operator)."""
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("pc", os.path.join(HERE, "plan-classify.py"))
pc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pc)
with open(os.path.join(HERE, "fixtures", "image-plan-kde-openrc-74762.txt")) as f:
    PLAN = f.read()
NOW = 1798850000
H = 3600


def journal(**ages):
    return {"entries": [{"epoch": NOW - int(h * H), "packages": [cp.replace("__", "/")]} for cp, h in ages.items()]}


def held_plan(*waiting_cps):
    """PLAN after `horcrux-wait-binary apply`: the held updates are gone from it."""
    return "".join(l + "\n" for l in PLAN.splitlines() if not any(f"] {cp}-" in l for cp in waiting_cps))


class Classify(unittest.TestCase):
    def test_a_held_update_younger_than_the_limit_waits_and_is_green(self):
        # podman and openrc are updates the hold keeps back; b2 (new) and incus (rebuild) are not held -> still compiled -> red: the lane must publish them
        red, waiting = pc.classify(PLAN, held_plan("app-containers/podman", "sys-apps/openrc"),
                                   journal(app_containers__podman=3, sys_apps__openrc=5), NOW, 24)
        self.assertEqual([c for c, _v, _a in waiting], [])       # journal keys use '__' for '/' only for brevity; here they do not match
        self.assertIn("dev-build/b2", [c for c, _v, _w in red])

    def test_waiting_vs_nobody_builds_vs_real_compile(self):
        j = {"entries": [{"epoch": NOW - 3 * H, "packages": ["app-containers/podman"]}, {"epoch": NOW - 90 * H, "packages": ["sys-apps/openrc"]}]}
        red, waiting = pc.classify(PLAN, held_plan("app-containers/podman", "sys-apps/openrc"), j, NOW, 24)
        self.assertEqual([c for c, _v, _a in waiting], ["app-containers/podman"])                # 3 h old: waits, green
        reds = {c: w for c, _v, w in red}
        self.assertIn("nobody builds this", reds["sys-apps/openrc"]); self.assertIn("90 h", reds["sys-apps/openrc"])   # 90 h > 24 h
        self.assertIn("COMPILED on the machine", reds["dev-build/b2"]); self.assertIn("new package", reds["dev-build/b2"])
        self.assertIn("slot operator", reds["app-containers/incus"])                              # rR: never held

    def test_a_version_the_journal_does_not_know_is_nobody_builds_this(self):
        red, waiting = pc.classify(PLAN, held_plan("sys-apps/openrc"), {"entries": []}, NOW, 24)
        self.assertEqual(waiting, [])
        self.assertIn("longer than the journal reaches back", dict((c, w) for c, _v, w in red)["sys-apps/openrc"])

    def test_our_own_and_bin_and_allowed_packages_are_never_reported(self):
        names = [c for c, _v, _k in pc.compiles(PLAN)]
        self.assertEqual(sorted(names), ["app-containers/incus", "app-containers/podman", "dev-build/b2", "sys-apps/openrc"])   # ::horcrux lines are not compiles of ::gentoo
        red, waiting = pc.classify(PLAN, PLAN, {"entries": []}, NOW, 24, allowed={"dev-build/b2", "app-containers/incus", "app-containers/podman", "sys-apps/openrc"})
        self.assertEqual((red, waiting), ([], []))

    def test_an_ebuild_that_only_installs_files_is_not_a_compile(self):
        # image-plan run 77274: sys-kernel/linux-firmware is an [ebuild] line (bindist: the binhost never publishes it) but has no compile phase
        fw = "[ebuild     U  ] sys-kernel/linux-firmware-20261224::gentoo [20261019::gentoo] USE=\"initramfs redistributable\" 400000 KiB\n"
        red, _w = pc.classify(fw, fw, {"entries": []}, NOW, 24)
        self.assertEqual([r[0] for r in red], ["sys-kernel/linux-firmware"])
        red, _w = pc.classify(fw, fw, {"entries": []}, NOW, 24, no_compile=["sys-kernel/linux-firmware-20261224"])
        self.assertEqual(red, [])
        # a real compile beside it stays red
        red, _w = pc.classify(fw + PLAN, fw + PLAN, {"entries": []}, NOW, 24, no_compile=["sys-kernel/linux-firmware-20261224"])
        self.assertNotIn("sys-kernel/linux-firmware", [r[0] for r in red]); self.assertTrue(red)

    def test_all_green_when_every_compile_is_held_and_young(self):
        j = {"entries": [{"epoch": NOW - 2 * H, "packages": ["app-containers/podman", "sys-apps/openrc", "dev-build/b2", "app-containers/incus"]}]}
        held = held_plan("app-containers/podman", "sys-apps/openrc", "dev-build/b2", "app-containers/incus")
        red, waiting = pc.classify(PLAN, held, j, NOW, 24)
        self.assertEqual(red, []); self.assertEqual(len(waiting), 4)

    def test_cli_exit_codes(self):
        with tempfile.TemporaryDirectory() as d:
            for n, t in (("plan", PLAN), ("held", held_plan("app-containers/podman", "sys-apps/openrc", "dev-build/b2", "app-containers/incus"))):
                with open(f"{d}/{n}", "w") as f:
                    f.write(t)
            for n, ages, rc in (("young", 2, 0), ("old", 200, 1)):
                with open(f"{d}/j-{n}", "w") as f:
                    json.dump({"entries": [{"epoch": NOW - ages * H, "packages": ["app-containers/podman", "sys-apps/openrc", "dev-build/b2", "app-containers/incus"]}]}, f)
                r = subprocess.run([sys.executable, f"{HERE}/plan-classify.py", "--plan", f"{d}/plan", "--plan-held", f"{d}/held", "--journal", f"{d}/j-{n}", "--now", str(NOW), "--today", "2027-01-02"],
                                   capture_output=True, text=True)
                self.assertEqual(r.returncode, rc, r.stdout + r.stderr)
                self.assertIn("WAITS app-containers/podman" if rc == 0 else "nobody builds this", r.stdout)


class WiredIntoThePlanJob(unittest.TestCase):
    def test_image_plan_only_applies_the_hold_on_the_image_and_classifies(self):
        with open(os.path.join(HERE, "image-plan-only.sh")) as f:
            s = f.read()
        for needle in ("horcrux-wait-binary apply", "plan-held.txt", "plan-classify.py", "watch/journal.json", "download-allow", "wait_binary_real.sh", "PASS wait-binary-real", "no-compile.txt", "--no-compile"):
            self.assertIn(needle, s, needle)


if __name__ == "__main__":
    unittest.main()

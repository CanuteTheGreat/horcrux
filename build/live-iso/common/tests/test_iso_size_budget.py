"""The gnome-light ISO must not grow over GitHub's 2 GiB release-asset limit unnoticed (nightly 323124/323131, 2026-12-23: 2232571904 B, found after a 4-5 h build).
Checks: the size guard + its budget exist and run at the end of the variant layer, the estimate model reproduces the measured images, and the build-only prune
decides from run-time dependencies, slot-aware. Reads the repo tree; Patronus' vendored copy of common/ has none of it, so it skips there."""
import importlib.util
import os
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
VAR = os.path.abspath(os.path.join(HERE, "..", "..", "project", "variants", "gnome-light"))
HAVE = os.path.isfile(os.path.join(VAR, "Dockerfile"))


def load(name, fname):
    spec = importlib.util.spec_from_file_location(name, os.path.join(VAR, fname))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


def mkpkg(root, cat, pf, slot="0", rdepend="", pdepend=""):
    d = os.path.join(root, "var/db/pkg", cat, pf)
    os.makedirs(d)
    for k, v in (("SLOT", slot), ("RDEPEND", rdepend), ("PDEPEND", pdepend)):
        open(os.path.join(d, k), "w").write(v + "\n")


@unittest.skipUnless(HAVE, "needs the Horcrux repo tree")
class SizeBudget(unittest.TestCase):
    def test_budget_file_and_guard_are_wired_into_the_layer(self):
        guard = load("size_guard", "size-guard.py")
        kv = guard.budget(os.path.join(VAR, "size-budget"))
        self.assertLess(kv["ISO_BUDGET_MB"], 2147, "budget must sit below GitHub's 2 GiB asset limit")
        self.assertGreater(kv["ISO_BUDGET_MB"], 1500)
        df = open(os.path.join(VAR, "Dockerfile")).read()
        self.assertIn("size-guard.py /tmp/size-budget /", df)
        self.assertIn("COPY project/variants/gnome-light/size-guard.py project/variants/gnome-light/size-budget /tmp/", df)
        self.assertIn("prune-buildonly.py", df)
        # the guard is the LAST instruction: it measures the finished layer
        self.assertIn("size-guard.py", df.rstrip().splitlines()[-1])

    def test_estimate_reproduces_the_measured_images(self):
        guard = load("size_guard", "size-guard.py")
        kv = guard.budget(os.path.join(VAR, "size-budget"))
        for files, iso in ((7066678395, 2100111360), (6874466764, 2064308224)):   # gnome-light and kde of 2026-12-18 (xfce, a different mix, is 4 % off)
            self.assertAlmostEqual(guard.estimate_mb(files, kv), iso / 1e6, delta=iso / 1e6 * 0.02)

    def test_guard_fails_over_budget_and_passes_under(self):
        guard = load("size_guard", "size-guard.py")
        with tempfile.TemporaryDirectory() as t:
            open(os.path.join(t, "big"), "wb").write(b"x" * 3_000_000)
            b = os.path.join(t, "budget")
            for mb, want in ((0.1, 1), (10000, 0)):
                open(b, "w").write(f"ISO_BUDGET_MB={mb}\nRATIO=0.3\nOVERHEAD_MB=0\n")
                import sys
                old = sys.argv
                sys.argv = ["size-guard.py", b, t]
                try:
                    self.assertEqual(guard.main(), want)
                finally:
                    sys.argv = old

    def test_prune_removes_build_only_slots_and_keeps_what_runs(self):
        pb = load("prune_buildonly", "prune-buildonly.py")
        with tempfile.TemporaryDirectory() as t:
            mkpkg(t, "media-libs", "mesa-26.2.7", rdepend="llvm-core/llvm:22/22.1=[abi_x86_64(-)] dev-util/spirv-tools")
            mkpkg(t, "llvm-core", "llvm-22.1.8", slot="22/22.1", pdepend="llvm-core/llvm-common >=llvm-core/llvmgold-22")
            mkpkg(t, "llvm-core", "llvm-23.1.6", slot="23/23.1")
            mkpkg(t, "llvm-core", "llvmgold-23", rdepend="llvm-core/llvm:23[binutils-plugin] !llvm-core/llvm:0")
            mkpkg(t, "llvm-core", "llvm-common-23.1.6")
            mkpkg(t, "llvm-core", "clang-22.1.8", slot="22/22.1", rdepend="~llvm-core/llvm-22.1.8:22/22.1=")
            mkpkg(t, "dev-util", "mesa_clc-26.2.7", rdepend="llvm-core/clang:22/22.1= llvm-core/llvm:22/22.1=")
            mkpkg(t, "dev-build", "cmake-4.3.6", slot="0")
            mkpkg(t, "app-misc", "needs-cmake-1", rdepend="dev-build/cmake")
            mkpkg(t, "dev-util", "cargo-c-0.10", slot="0")
            pkgs = pb.installed(t)
            remove, why, keep = pb.plan(pkgs, {"llvm-core", "llvm-runtimes"}, {"dev-util/mesa_clc", "dev-util/cargo-c", "dev-build/cmake"},
                                        ["llvm-core/llvm:22", "llvm-core/llvm-common"], ["llvm-core/llvm:22"])
            self.assertEqual(remove, ["dev-util/cargo-c-0.10", "dev-util/mesa_clc-26.2.7", "llvm-core/clang-22.1.8", "llvm-core/llvm-23.1.6", "llvm-core/llvmgold-23"])
            self.assertEqual(why, {"dev-build/cmake-4.3.6": "app-misc/needs-cmake-1"})
            self.assertEqual(sorted(keep), ["llvm-core/llvm-22.1.8", "llvm-core/llvm-common-23.1.6"])


if __name__ == "__main__":
    unittest.main()

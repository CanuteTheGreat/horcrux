#!/usr/bin/env python3
"""The net VM image package carries the image's OWN kernel (vmlinuz in the signed manifest). Until 2026-12-30 it carried only the initramfs, so a host that installed the
package had no kernel to boot it with (found by the whole-path lane). Every place that lists the image's files must name the kernel:
the build (manifest), the workflow (builds it, hands it to the build), publish, the ebuild test, the refusals (a changed kernel is refused), the stale check (an image
without a kernel is rebuilt), the lab (fetches it, installs it, asserts the net VM was started with it). Run: python3 -I ci/test_netvm_image_kernel.py"""
import os
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def rd(p):
    return open(os.path.join(ROOT, p)).read()


class ImageKernel(unittest.TestCase):
    def test_build_puts_the_kernel_in_the_signed_manifest(self):
        s = rd("tools/netvm/patronus-image/build.sh")
        self.assertIn("HX_KERNEL", s)
        self.assertIn('ent("vmlinuz")', s)

    def test_workflow_builds_the_guest_kernel_and_passes_it(self):
        s = rd(".forgejo/workflows/occlumency-netvm-image.yml")
        self.assertIn("PROFILE=guest", s)
        self.assertIn("HX_KERNEL=/hx-bzImage", s)
        self.assertIn("docker cp /tmp/gk/bzImage", s)

    def test_publish_and_package_tests_name_it(self):
        self.assertIn("initrd.img vmlinuz manifest.json manifest.json.asc", rd("ci/publish-netvm-image.sh"))
        self.assertIn("vmlinuz", rd("ci/test-netvm-image-ebuild.sh"))
        self.assertIn("changed kernel", rd("ci/netvm-image-refusals.sh"))

    def test_a_kernel_less_published_image_is_stale(self):
        self.assertIn("vmlinuz", rd("ci/netvm-image-stale.py"))

    def test_lab_uses_and_checks_the_packages_kernel(self):
        self.assertIn("vmlinuz", rd("tools/netvm/fetch-packaged-image.sh"))
        self.assertIn("vmlinuz", rd("tools/netvm/ci-run.sh"))
        self.assertIn("vmlinuz", rd("tools/netvm/make-l1.sh"))
        self.assertIn("image-kernel", rd("tools/netvm/l1-init.sh"))
        self.assertIn("own-kernel", rd("tools/netvm/l1-run.py"))

    def test_workflow_step_names_are_valid_yaml(self):
        # an unquoted "word: more" in a step name makes the whole file unparseable and the run fails with no job at all
        import re
        for n, line in enumerate(open(os.path.join(ROOT, ".forgejo/workflows/occlumency-netvm-image.yml")), 1):
            m = re.match(r"\s*- name: (.*)$", line)
            if m and m.group(1)[:1] not in "\"'" and ": " in m.group(1):
                self.fail(f"line {n}: unquoted ': ' in a step name: {line.strip()}")

    def test_lab_console_carries_no_kernel_messages(self):
        # run 71015: "tsc: Refined TSC clocksource calibration" landed inside `OCC1|host-routes|0` and host-no-route failed with None
        run = open(os.path.join(ROOT, "tools/netvm/l1-run.py")).read()
        init = open(os.path.join(ROOT, "tools/netvm/l1-init.sh")).read()
        self.assertIn("loglevel=3", run)
        self.assertIn("echo 1 > /proc/sys/kernel/printk", init)
        self.assertLess(init.index("/proc/sys/kernel/printk"), init.index("say host-routes"))

    def test_the_host_prefers_the_images_kernel(self):
        s = rd("crates/horcrux-netvm/src/real.rs")
        self.assertIn('f.name == "vmlinuz"', s)

    def test_the_ebuild_installs_every_file_of_the_archive(self):
        s = rd("ci/netvm-image.ebuild.in")
        self.assertIn('doins "${S}"/img/*', s)


if __name__ == "__main__":
    unittest.main()

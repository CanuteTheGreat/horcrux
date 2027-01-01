#!/usr/bin/env python3
"""The three VM image pipelines (net VM, USB VM, audio VM) share their scripts and every one of them carries its OWN kernel in the signed manifest. Until 2026-12-30 the net
VM package carried only the initramfs, so a host that installed it had no kernel to boot it with (found by the whole-path lane). Every place that lists an image's files must
name the kernel: the build (manifest), the workflow (builds it, hands it to the build), publish, the ebuild test, the refusals (a changed kernel is refused), the stale check
(an image without a kernel is rebuilt), the lab (fetches it, installs it, asserts the VM was started with it). Also: the stale check itself, against a fake release and index.
Run: python3 -I ci/test_image_pipeline.py"""
import http.server
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import threading
import time
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WF = ".forgejo/workflows/occlumency-images.yml"


def rd(p):
    return open(os.path.join(ROOT, p)).read()


class ImageKernel(unittest.TestCase):
    def test_build_puts_the_kernel_in_the_signed_manifest(self):
        lib = rd("tools/image/lib.sh")
        self.assertIn("HX_KERNEL", lib)
        self.assertIn('ent("vmlinuz")', lib)
        # the three builds use the one library; none of them has its own copy of the assembly
        for b in ("tools/netvm/patronus-image/build.sh", "tools/svcvm/package-image/build.sh"):
            s = rd(b)
            self.assertIn("tools/image/lib.sh", s)
            self.assertIn("hx_pack", s)
            self.assertNotIn("cpio", s)
            self.assertNotIn("sha256", s)

    def test_every_vm_has_its_own_kernel_profile_and_no_network_device_in_the_service_vms(self):
        wf = rd(WF)
        self.assertIn("profile=guest", wf)
        self.assertIn("profile=$IMAGE", wf)
        self.assertIn("HX_KERNEL=/hx-bzImage", wf)
        self.assertIn("docker cp /tmp/gk/bzImage", wf)
        bk = rd("tools/kernel/build-kernel.sh")
        self.assertIn('[ "$PROFILE" = usbvm ] || [ "$PROFILE" = audiovm ]', bk)
        base = rd("tools/kernel/svcvm-base.config")
        for banned in ("NETDEVICES", "ETHERNET", "VIRTIO_NET", "INET", "NETFILTER", "E1000"):
            self.assertIsNone(re.search(rf"^CONFIG_\w*{banned}\w*=", base, re.M), banned)
        self.assertIn("CONFIG_VIRTIO_VSOCKETS=y", base)
        # what each VM needs and nothing else
        usb, snd = rd("tools/kernel/usbvm.config"), rd("tools/kernel/audiovm.config")
        self.assertIn("CONFIG_USB_XHCI_HCD=y", usb)
        self.assertNotIn("CONFIG_SND", usb)
        self.assertIn("CONFIG_SND_HDA_INTEL=y", snd)
        self.assertNotIn("CONFIG_USB", snd)

    def test_publish_and_package_tests_name_it(self):
        self.assertIn("initrd.img vmlinuz manifest.json manifest.json.asc", rd("ci/publish-image.sh"))
        self.assertIn("vmlinuz", rd("ci/test-image-ebuild.sh"))
        self.assertIn("changed kernel", rd("ci/image-refusals.sh"))

    def test_a_kernel_less_published_image_is_stale(self):
        self.assertIn("vmlinuz", rd("ci/image-stale.py"))

    def test_the_host_prefers_the_images_kernel(self):
        self.assertIn("image::KERNEL", rd("crates/horcrux-netvm/src/real.rs"))
        self.assertIn("image::KERNEL", rd("crates/horcrux-svcvm/src/real.rs"))
        self.assertIn("activate", rd("crates/horcrux-svcvm/src/real.rs"))

    def test_the_ebuild_installs_every_file_of_the_archive(self):
        self.assertIn('doins "${S}"/img/*', rd("ci/image.ebuild.in"))

    def test_the_old_net_vm_script_names_stay_working_for_the_binhost_lane(self):
        self.assertIn("bump-image.sh --image netvm", rd("ci/bump-netvm-image.sh"))

    def test_workflow_step_names_are_valid_yaml(self):
        # an unquoted "word: more" in a step or workflow name makes the whole file unparseable and the run fails with no job at all
        for n, line in enumerate(open(os.path.join(ROOT, WF)), 1):
            m = re.match(r"\s*(?:- )?name: (.*)$", line)
            if m and m.group(1)[:1] not in "\"'" and ": " in m.group(1):
                self.fail(f"line {n}: unquoted ': ' in a name: {line.strip()}")
        try:
            import yaml
        except ImportError:
            return
        d = yaml.safe_load(rd(WF))
        self.assertEqual(set(d["jobs"]), {"check", "cli", "image"})
        self.assertEqual(d["jobs"]["image"]["strategy"]["max-parallel"], 1)
        # never on every push: main only, and only for the inputs
        self.assertEqual(d[True]["push"]["branches"], ["main"])
        self.assertTrue(d[True]["push"]["paths"])

    def test_lab_console_carries_no_kernel_messages(self):
        # run 71015: "tsc: Refined TSC clocksource calibration" landed inside `OCC1|host-routes|0` and host-no-route failed with None
        run = rd("tools/netvm/l1-run.py")
        init = rd("tools/netvm/l1-init.sh")
        self.assertIn("loglevel=3", run)
        self.assertIn("echo 1 > /proc/sys/kernel/printk", init)
        self.assertLess(init.index("/proc/sys/kernel/printk"), init.index("say host-routes"))


def _ent(name, mode, body=b"", _n=[1]):
    _n[0] += 1
    nm = name.encode() + b"\0"
    o = b"070701" + b"".join(b"%08X" % v for v in (_n[0], mode, 0, 0, 1, 0, len(body), 0, 0, 0, 0, len(nm), 0)) + nm
    o += b"\0" * ((4 - len(o) % 4) % 4) + body
    return o + b"\0" * ((4 - len(o) % 4) % 4)


class Inventory(unittest.TestCase):
    """ci/image-inventory.py: what may be inside the USB VM and the audio VM image (a fabricated cpio: no build needed)."""

    def run_inv(self, role, files, links=(), flags=()):
        import gzip
        import tempfile
        d = tempfile.mkdtemp()
        open(d + "/vmlinuz", "wb").write(b"k")
        raw = b"".join(_ent(f[0], f[2] if len(f) > 2 else 0o100755, f[1]) for f in files) + b"".join(_ent(n, 0o120777, t.encode()) for n, t in links) + _ent("TRAILER!!!", 0)
        open(d + "/initrd.img", "wb").write(gzip.compress(raw))
        p = subprocess.run([sys.executable, "-I", os.path.join(ROOT, "ci/image-inventory.py"), role, d, *flags], capture_output=True, text=True)
        return p.returncode, p.stdout

    def test_busybox_binary_has_only_the_linked_applets(self):
        # a fake busybox: a script that answers --list (the real one is a static binary, run the same way)
        def bb(applets):
            return b"#!/bin/sh\nprintf '%s\\n' " + " ".join(applets).encode() + b"\n"
        links = [("bin/sh", "busybox"), ("bin/cat", "busybox")]
        agent = ("bin/hx-usb-agent", b"x")
        base = [("init", b"#!/bin/sh")]
        rc, out = self.run_inv("usbvm", base + [agent, ("bin/busybox", bb(["sh", "ash", "cat"]))], links, ["--busybox-exact"])
        self.assertEqual(rc, 0, out)
        # the full busybox of a stage3: getty and login are in the binary although nothing links them
        rc, out = self.run_inv("usbvm", base + [agent, ("bin/busybox", bb(["sh", "ash", "cat", "getty", "login", "wget"]))], links, ["--busybox-exact"])
        self.assertEqual(rc, 1)
        self.assertIn("3 applets that nothing links", out)
        self.assertIn("getty", out)
        # without the flag (the lab, older published packages) it is only counted
        rc, out = self.run_inv("usbvm", base + [agent, ("bin/busybox", bb(["sh", "ash", "cat", "getty"]))], links)
        self.assertEqual(rc, 0, out)
        self.assertIn("applets in the busybox binary: 4", out)
        # a linked applet the binary lacks, and a binary that cannot be run
        rc, out = self.run_inv("usbvm", base + [agent, ("bin/busybox", bb(["sh", "ash"]))], links, ["--busybox-exact"])
        self.assertEqual(rc, 1)
        self.assertIn("missing in the busybox binary: cat", out)
        rc, out = self.run_inv("usbvm", base + [agent, ("bin/busybox", b"b")], links, ["--busybox-exact"])
        self.assertEqual(rc, 1)
        self.assertIn("cannot be run", out)

    def test_rules(self):
        base = [("init", b"#!/bin/sh"), ("bin/busybox", b"b")]
        rc, out = self.run_inv("usbvm", base + [("bin/hx-usb-agent", b"x")], [("bin/sh", "busybox")])
        self.assertEqual(rc, 0, out)
        rc, out = self.run_inv("audiovm", base + [("bin/hx-usb-agent", b"x")])
        self.assertEqual(rc, 1)
        self.assertIn("do not belong to the audiovm image", out)
        rc, out = self.run_inv("usbvm", base + [("bin/hx-usb-agent", b"x"), ("sbin/getty", b"g"), ("bin/udhcpc", b"n"), ("bin/aplay", b"a"), ("lib/x.ko", b"m")])
        self.assertEqual(rc, 1)
        for w in ("getty", "udhcpc", "aplay", "x.ko"):
            self.assertIn(w, out)
        rc, out = self.run_inv("usbvm", base + [("bin/hx-usb-agent", b"x"), ("etc/passwd", b"root:x:0:0:root:/root:/bin/sh\n")])
        self.assertEqual(rc, 1)
        self.assertIn("has a shell", out)
        rc, out = self.run_inv("usbvm", base + [("etc/passwd", b"nobody:x:65534:65534:nobody:/:/bin/false\n")])
        self.assertEqual(rc, 1)
        self.assertIn("lacks its own agent", out)

    def test_data_files_are_judged_by_content_not_by_name(self):
        # etc/passwd (no shell) and etc/hx-image-version are data: the net VM image has both and must pass
        base = [("init", b"#!/bin/sh"), ("bin/busybox", b"b"), ("bin/hx-netvm-agent", b"x"), ("etc/passwd", b"nobody:x:65534:65534:nobody:/:/bin/false\n", 0o100644),
                ("etc/hx-image-version", b"1.2.3_p1\n", 0o100644)]
        rc, out = self.run_inv("netvm", base)
        self.assertEqual(rc, 0, out)


class Stale(unittest.TestCase):
    """ci/image-stale.py against a fake release, archive and binhost index."""

    def serve(self, files):
        class H(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                b = files.get(self.path)
                self.send_response(200 if b is not None else 404)
                self.end_headers()
                if b is not None:
                    self.wfile.write(b)

            def log_message(self, *a):
                pass

        srv = http.server.HTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        return f"http://127.0.0.1:{srv.server_port}"

    def run_stale(self, image, assets, manifest, index, extra=()):
        tar = io.BytesIO()
        with tarfile.open(fileobj=tar, mode="w") as t:
            if manifest is not None:
                b = json.dumps(manifest).encode()
                ti = tarfile.TarInfo("manifest.json")
                ti.size = len(b)
                t.addfile(ti, io.BytesIO(b))
        files = {"/idx": index.encode(), "/a.tar": tar.getvalue()}
        base = self.serve(files)
        rel = {"assets": [{"name": n, "browser_download_url": base + "/a.tar"} for n in assets]}
        files["/rel"] = json.dumps(rel).encode()
        p = subprocess.run([sys.executable, "-I", os.path.join(ROOT, "ci/image-stale.py"), image, "--index", base + "/idx", "--release", base + "/rel", *extra],
                           capture_output=True, text=True)
        return p.returncode, p.stdout + p.stderr

    def man(self, kind, files=("initrd.img", "vmlinuz"), pk=("sys-apps/busybox-1.37.0",), age=3600):
        return {"version": 1, "kind": kind, "created": int(time.time() - age), "packages": list(pk), "files": [{"name": n, "size": 1, "sha256": "0" * 64} for n in files]}

    def test_cases(self):
        idx = "CPV: sys-apps/busybox-1.37.0\n"
        name = "horcrux-usbvm-image-0.2.0_pre202612301200.tar"
        # nothing published yet
        rc, out = self.run_stale("usbvm", [], None, idx)
        self.assertEqual(rc, 0, out)
        self.assertIn("no usbvm image has been published", out)
        # the netvm image is not the usbvm image
        rc, out = self.run_stale("usbvm", ["horcrux-netvm-image-0.2.0_pre202612301200.tar"], self.man("netvm-image"), idx)
        self.assertEqual(rc, 0, out)
        # fresh
        rc, out = self.run_stale("usbvm", [name], self.man("usbvm-image"), idx)
        self.assertEqual(rc, 1, out)
        self.assertTrue(out.startswith("fresh"), out)
        # a package inside got newer
        rc, out = self.run_stale("usbvm", [name], self.man("usbvm-image"), idx + "CPV: sys-apps/busybox-1.37.1\n")
        self.assertEqual(rc, 0, out)
        self.assertIn("sys-apps/busybox 1.37.0 -> 1.37.1", out)
        # no kernel of its own
        rc, out = self.run_stale("usbvm", [name], self.man("usbvm-image", files=("initrd.img",)), idx)
        self.assertEqual(rc, 0, out)
        self.assertIn("vmlinuz", out)
        # the weekly rebuild
        rc, out = self.run_stale("usbvm", [name], self.man("usbvm-image", age=9 * 86400), idx, ("--max-age-days", "7"))
        self.assertEqual(rc, 0, out)
        self.assertIn("days old", out)
        rc, out = self.run_stale("usbvm", [name], self.man("usbvm-image", age=2 * 86400), idx, ("--max-age-days", "7"))
        self.assertEqual(rc, 1, out)
        # a network error is not "fresh"
        p = subprocess.run([sys.executable, "-I", os.path.join(ROOT, "ci/image-stale.py"), "audiovm", "--release", "http://127.0.0.1:1/x"], capture_output=True, text=True)
        self.assertEqual(p.returncode, 2)


if __name__ == "__main__":
    unittest.main()

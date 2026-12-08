"""Static checks of the netinstall boot stub sources (no build needed): the embedded script, the pin, the configs, the writer."""
import os
import re
import subprocess
import unittest

HERE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def rd(n):
    with open(os.path.join(HERE, n)) as f:
        return f.read()


class EmbeddedScript(unittest.TestCase):
    def setUp(self):
        self.s = rd("embed.ipxe")
        self.lines = [l.strip() for l in self.s.splitlines() if l.strip() and not l.strip().startswith("#")]

    def test_is_ipxe_script(self):
        self.assertTrue(self.s.startswith("#!ipxe\n"))

    def test_no_baked_in_address_or_name(self):
        body = "\n".join(self.lines)
        self.assertEqual(set(re.findall(r"\b\d{1,3}(?:\.\d{1,3}){3}\b", body)), {"0.0.0.0"}, "only the unset-address sentinel")
        self.assertNotRegex(body, r"https?://[a-z]", "the server comes from (proxy)DHCP, never a baked-in host name")
        self.assertNotRegex(body.lower(), r"token|passw|secret|key=")

    def test_asks_the_server_with_dmi_identity(self):
        m = re.search(r"chain --autofree (http://\$\{hxsrv\}:8080/ni/v1/boot\.ipxe\?\S+)", self.s)
        self.assertTrue(m)
        q = m.group(1).split("?", 1)[1]
        for k, v in (("mfr", "${manufacturer:uristring}"), ("product", "${product:uristring}"), ("serial", "${serial:uristring}"),
                     ("uuid", "${uuid}"), ("mac", "${mac}"), ("ip", "${ip}"), ("netmask", "${netmask}"), ("platform", "${platform}"),
                     ("arch", "${buildarch}")):
            self.assertIn(f"{k}={v}", q.split("&"))

    def test_proxydhcp_first(self):
        i = self.s.index("set hxsrv ${proxydhcp/next-server}")
        self.assertLess(i, self.s.index("set hxsrv ${proxydhcp/dhcp-server}"))
        self.assertLess(self.s.index("set hxsrv ${proxydhcp/dhcp-server}"), self.s.index("set hxsrv ${pxebs/next-server}"))
        self.assertLess(self.s.index("set hxsrv ${pxebs/next-server}"), self.s.index("isset ${next-server}"))
        self.assertIn("iseq ${next-server} 0.0.0.0 && goto noserver", self.s)
        self.assertIn("iseq ${next-server} ${dhcp-server} && goto noserver", self.s, "a router's own siaddr is not a netinstall server")

    def test_every_failure_exits_to_the_firmware(self):
        labels = {l[1:] for l in self.lines if l.startswith(":")}
        i = self.lines.index(next(l for l in self.lines if l.startswith("chain ")))
        self.assertEqual(self.lines[i + 1], "goto leave", "a server answer that just ends boots the next device at once")
        for lab in ("nonic", "nodhcp", "noserver", "noanswer", "leave"):
            self.assertIn(lab, labels)
        self.assertEqual(self.lines[-4:], ["sleep 5", ":leave", "isset ${hxnextdrive} && sanboot --no-describe --drive ${hxnextdrive} ||", "exit 1"],
                         "the script ends by booting the next device (BIOS stick) or returning to the firmware")
        for l in self.lines:
            for tgt in re.findall(r"goto (\w+)", l):
                self.assertIn(tgt, labels)
        self.assertNotRegex(self.s, r"\n\s*(shell|boot)\b", "the stub itself never boots anything but the server's script")
        self.assertEqual(len(re.findall(r"sanboot", "\n".join(self.lines))), 1, "the only sanboot: the next local BIOS disk")
        self.assertIn("Wi-Fi is not supported", self.s)
        self.assertIn("booting the next device in 5 s", self.s)


class Pin(unittest.TestCase):
    def test_pin_is_a_full_commit(self):
        pins = [l.strip() for l in rd("IPXE_COMMIT").splitlines() if l.strip() and not l.startswith("#")]
        self.assertEqual(len(pins), 1)
        self.assertRegex(pins[0], r"^[0-9a-f]{40}$")

    def test_configs(self):
        g = rd("config/general.h")
        for d in ("DOWNLOAD_PROTO_HTTP", "IMAGE_SCRIPT", "SHIM_CMD"):
            self.assertIn(f"#define {d}", g)
        b = rd("config/branding.h")
        self.assertIn('#define PRODUCT_SBAT_NAME "horcrux"', b)
        self.assertRegex(b, r"#define PRODUCT_SBAT_GENERATION [1-9]")


class Writer(unittest.TestCase):
    def test_syntax_and_labels(self):
        subprocess.run(["bash", "-n", os.path.join(HERE, "write-stub.sh")], check=True)
        s = rd("write-stub.sh")
        self.assertRegex(s, r'ALLOWED_LABELS="[^"]*\bHXNETSTUB\b')
        for need in ("is not removable", "is not on the USB transport", "is not a /dev/disk/by-id/ path", "is a partition",
                     "read-back sha256", "again, right before dd", "nothing written"):
            self.assertIn(need, s)

    def test_refuses_without_root_and_bad_args(self):
        if os.geteuid() == 0:
            self.skipTest("runs as root")
        r = subprocess.run(["bash", os.path.join(HERE, "write-stub.sh"), "write", "/dev/sda", "1", "x"], capture_output=True, text=True)
        self.assertEqual(r.returncode, 3)
        self.assertIn("REFUSED", r.stderr)


class Scripts(unittest.TestCase):
    def test_shell_syntax(self):
        for n in ("build-ipxe.sh", "mk-stub-image.sh", "ci-build.sh"):
            subprocess.run(["bash", "-n", os.path.join(HERE, n)], check=True)


if __name__ == "__main__":
    unittest.main()

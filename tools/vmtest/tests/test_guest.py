"""Pure-python checks (no QEMU): init renderers, serial framing, hub switching, scenario init-call gate."""
import os
import re
import socket
import struct
import sys
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, ".."))
from vmtest import guest  # noqa: E402
from vmtest.netsim import Hub  # noqa: E402


class Init(unittest.TestCase):
    def test_every_op_rendered_for_both(self):
        for name, i in guest.INITS.items():
            for op in ("is_active", "is_failed", "start", "stop", "restart", "enable", "disable"):
                c = getattr(i, op)("horcrux-api")
                self.assertIn("horcrux-api", c, (name, op))
            for op in ("boot_complete", "status_all", "diag"):
                self.assertTrue(getattr(i, op)())
        self.assertIn("systemctl", guest.INITS["systemd"].start("x"))
        self.assertIn("rc-service", guest.INITS["openrc"].start("x"))

    def test_quoting(self):
        self.assertIn("'a b; rm -rf /'", guest.INITS["openrc"].start("a b; rm -rf /"))
        self.assertIn("'a b; rm -rf /'", guest.INITS["systemd"].start("a b; rm -rf /"))

    def test_serial_frame_marker_not_in_echo(self):
        line, rid = guest.wrap_for_serial("echo hi")
        self.assertNotIn(f"@@E{rid}@@", line)      # the tty echo of the typed line must not look like the end marker
        self.assertNotIn(f"@@S{rid}@@", line)
        self.assertNotIn("\n", line)


class NicSlot(unittest.TestCase):
    def test_default_is_first_free_slot(self):
        from vmtest.node import nic_device_arg
        self.assertEqual(nic_device_arg("virtio-net-pci", 0, "52:54:00:01:00:00"), "virtio-net-pci,netdev=n0,mac=52:54:00:01:00:00")

    def test_pinned_slot_keeps_mac_and_netdev(self):
        from vmtest.node import nic_device_arg
        self.assertEqual(nic_device_arg("virtio-net-pci", 1, "52:54:00:01:00:01", 0x11),
                         "virtio-net-pci,netdev=n1,mac=52:54:00:01:00:01,bus=pcie.0,addr=0x11")


class SocketPath(unittest.TestCase):
    """A deep evidence dir must not push the QEMU unix sockets over sun_path (107 bytes)."""

    def test_deep_out_dir_gets_short_socket_paths(self):
        from vmtest.qemu import Qemu
        deep = "/workspace/CanuteTheGreat/patronus/iso-out-server-openrc-x86_64/evidence/installed-firstrun/fw"
        q = Qemu("fw-boot0", ["true"], deep)
        try:
            for p in (q.qmp_path, q.ser_path):
                self.assertLess(len(p), 108, p)
        finally:
            if q.sock_dir:
                import shutil
                shutil.rmtree(q.sock_dir, ignore_errors=True)

    def test_short_out_dir_is_unchanged(self):
        from vmtest.qemu import Qemu
        q = Qemu("n1", ["true"], "/tmp/o")
        self.assertEqual(q.ser_path, "/tmp/o/n1.serial")
        self.assertIsNone(q.sock_dir)


class HubTest(unittest.TestCase):
    def _port(self, hub):
        s = socket.create_connection(("127.0.0.1", hub.port))
        s.settimeout(0.5)
        return s

    def _frame(self, dst, src):
        return bytes.fromhex(dst.replace(":", "")) + bytes.fromhex(src.replace(":", "")) + b"\x08\x00" + b"x" * 50

    def _send(self, s, f):
        s.sendall(struct.pack(">I", len(f)) + f)

    def _recv(self, s):
        try:
            h = s.recv(4)
            return s.recv(struct.unpack(">I", h)[0]) if h else None
        except socket.timeout:
            return None

    def test_partition_and_heal(self):
        import tempfile
        h = Hub("t", tempfile.mkdtemp(), pcap=True)
        A, B = "52:54:00:01:00:00", "52:54:00:02:00:00"
        h.register(A, "a"); h.register(B, "b")
        a, b = self._port(h), self._port(h)
        time.sleep(0.3)                                          # let the hub accept both before the first frame
        self._send(a, self._frame("ff:ff:ff:ff:ff:ff", A)); time.sleep(0.2)
        self.assertIsNotNone(self._recv(b))                      # broadcast flooded
        self._send(b, self._frame(A, B)); time.sleep(0.2)
        self.assertIsNotNone(self._recv(a))                      # unicast learned
        h.partition(["a"], ["b"])
        self._send(a, self._frame(B, A)); time.sleep(0.2)
        self.assertIsNone(self._recv(b))
        self.assertGreaterEqual(h.stats["dropped"], 1)
        h.heal()
        self._send(a, self._frame(B, A)); time.sleep(0.2)
        self.assertIsNotNone(self._recv(b))
        h.close()

    def test_vlan_only_trunk(self):
        import tempfile
        h = Hub("v", tempfile.mkdtemp(), pcap=False, vlans=(42,))
        A, B = "52:54:00:01:00:00", "52:54:00:02:00:00"
        a, b = self._port(h), self._port(h)
        time.sleep(0.3)
        mac = lambda m: bytes.fromhex(m.replace(":", ""))   # noqa: E731
        tagged = lambda vid: mac("ff:ff:ff:ff:ff:ff") + mac(A) + b"\x81\x00" + struct.pack(">H", vid) + b"\x08\x00" + b"x" * 50  # noqa: E731
        self._send(a, self._frame("ff:ff:ff:ff:ff:ff", A)); time.sleep(0.2)
        self.assertIsNone(self._recv(b))                         # untagged: dropped
        self._send(a, tagged(7)); time.sleep(0.2)
        self.assertIsNone(self._recv(b))                         # another VLAN: dropped
        self._send(a, tagged(42)); time.sleep(0.2)
        self.assertIsNotNone(self._recv(b))                      # VLAN 42 passes
        lacp = mac("01:80:c2:00:00:02") + mac(A) + b"\x88\x09" + b"\x01" * 50
        self._send(a, lacp); time.sleep(0.2)
        self.assertIsNotNone(self._recv(b))                      # LACPDUs pass (a trunk port still speaks LACP)
        self.assertEqual(h.stats["vlan_dropped"], 2)
        h.close()


class NoInitCallsInScenarios(unittest.TestCase):
    """OWNER RULE: scenarios never name an init system; the guest layer does."""
    PAT = re.compile(r"\b(systemctl|rc-service|rc-update|journalctl|rc-status)\b")

    def test_scenarios_are_init_agnostic(self):
        d = os.path.join(HERE, "..", "scenarios")
        for f in sorted(os.listdir(d)):
            if not f.endswith(".py"):
                continue
            for n, line in enumerate(open(os.path.join(d, f)), 1):
                if line.lstrip().startswith("#") or "vmtest:init-ok" in line:
                    continue
                self.assertFalse(self.PAT.search(line), f"{f}:{n} names an init system: {line.strip()}")


class SocketPath(unittest.TestCase):
    """A deep evidence dir must not push the QEMU unix sockets over sun_path (107 bytes)."""

    def test_deep_out_dir_gets_short_socket_paths(self):
        from vmtest.qemu import Qemu
        deep = "/workspace/CanuteTheGreat/patronus/iso-out-server-openrc-x86_64/evidence/installed-firstrun/fw"
        q = Qemu("fw-boot0", ["true"], deep)
        try:
            for p in (q.qmp_path, q.ser_path):
                self.assertLess(len(p), 108, p)
        finally:
            if q.sock_dir:
                import shutil
                shutil.rmtree(q.sock_dir, ignore_errors=True)

    def test_short_out_dir_is_unchanged(self):
        from vmtest.qemu import Qemu
        q = Qemu("n1", ["true"], "/tmp/o")
        self.assertEqual(q.ser_path, "/tmp/o/n1.serial")
        self.assertIsNone(q.sock_dir)


if __name__ == "__main__":
    unittest.main()

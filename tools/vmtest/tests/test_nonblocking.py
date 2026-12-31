"""One reader that stops reading must never stop the harness (run 71550, bootoff: hung 3 h 20 min in a blocking send)."""
import os
import socket
import struct
import sys
import threading
import time
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import netsim, qemu  # noqa: E402


def frame(dst: bytes, src: bytes, n: int = 1400) -> bytes:
    return dst + src + b"\x08\x00" + b"x" * n


def framed(f: bytes) -> bytes:
    return struct.pack(">I", len(f)) + f


class HubNeverStops(unittest.TestCase):
    def test_a_qemu_that_does_not_read_does_not_stop_the_other_ports(self):
        hub = netsim.Hub("t", "/tmp", pcap=False)
        self.addCleanup(hub.close)
        a, c = socket.create_connection(("127.0.0.1", hub.port)), socket.create_connection(("127.0.0.1", hub.port))
        # b never reads and has the smallest receive buffer the kernel gives
        b = socket.socket()
        b.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 2048)
        b.connect(("127.0.0.1", hub.port))
        for s in (a, b, c):
            self.addCleanup(s.close)
        mac_a, mac_b, mac_c = b"\x02\0\0\0\0\x0a", b"\x02\0\0\0\0\x0b", b"\x02\0\0\0\0\x0c"
        bcast = b"\xff" * 6
        # every port speaks once so the hub knows it; b is then silent for good
        for s, m in ((b, mac_b), (c, mac_c), (a, mac_a)):
            s.sendall(framed(frame(bcast, m, 40)))
        time.sleep(0.3)
        c.settimeout(10)
        got = []

        def reader():
            try:
                buf = b""
                while not got:
                    buf += c.recv(65536)
                    while len(buf) >= 4 and len(buf) >= 4 + struct.unpack(">I", buf[:4])[0]:
                        n = struct.unpack(">I", buf[:4])[0]
                        fr, buf = buf[4:4 + n], buf[4 + n:]
                        if fr.endswith(b"MARKER"):
                            got.append(fr)
            except OSError:
                pass
        threading.Thread(target=reader, daemon=True).start()
        # a floods broadcasts: they go to b (full) and c. The old hub sat in b's sendall() on a's thread for good.
        def flood():
            try:
                for _ in range(30000):
                    a.sendall(framed(frame(bcast, mac_a)))
            except OSError:
                pass
        t = threading.Thread(target=flood, daemon=True)
        t.start()
        t.join(20)
        self.assertFalse(t.is_alive(), "the sender of the frames is stuck: one port that does not read stopped the hub")
        # the reading port's own queue is bounded too, so on a loaded host the flood may drop the marker for it as well (run 72487):
        # what must hold is that the hub still delivers once the flood is over, so the marker is sent again until it arrives
        end = time.time() + 10
        while not got and time.time() < end:
            a.sendall(framed(frame(bcast, mac_a, 0) + b"MARKER"))
            time.sleep(0.1)
        self.assertTrue(got, "the port that reads never saw the last frame")
        self.assertGreater(hub.stats["queue_dropped"], 0, "frames for the full port are dropped and counted")
        self.assertTrue(any("does not read" in e for e in hub.events), hub.events)


class SerialSendNeverStops(unittest.TestCase):
    def test_a_console_nobody_reads_does_not_block_the_typist(self):
        mine, theirs = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        self.addCleanup(mine.close)
        self.addCleanup(theirs.close)
        mine.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 4096)
        theirs.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
        q = object.__new__(qemu.Qemu)
        q.sock = mine
        old = qemu.SEND_WAIT
        qemu.SEND_WAIT = 1.0
        self.addCleanup(setattr, qemu, "SEND_WAIT", old)
        done = []
        t0 = time.time()
        th = threading.Thread(target=lambda: (q.send("y" * (4 << 20)), done.append(time.time() - t0)), daemon=True)
        th.start()
        th.join(15)
        self.assertTrue(done, "q.send() is stuck on a console that nobody reads")
        self.assertLess(done[0], 5)
        self.assertGreater(q.send_dropped, 0)
        # a reader that wakes up again gets what was typed afterwards
        theirs.setblocking(False)
        try:
            while theirs.recv(1 << 20):
                pass
        except BlockingIOError:
            pass
        q.send("echo hi\n")
        theirs.settimeout(2)
        self.assertIn(b"echo hi", theirs.recv(100))


if __name__ == "__main__":
    unittest.main()

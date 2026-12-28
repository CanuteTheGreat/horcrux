"""wait_progress: waits on serial progress, never on a fixed total time; re-drives a silent menu a bounded number of times."""
import os
import re
import sys
import threading
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest.recipes import wait_progress  # noqa: E402


class FakeQ:
    def __init__(self):
        self.buf, self.lock, self.cursor, self.up = b"", threading.Lock(), 0, True

    def alive(self):
        return self.up

    def expect(self, pat, timeout, consume=True):
        end = time.time() + timeout
        while True:
            with self.lock:
                m = re.search(pat.encode(), self.buf[self.cursor:])
            if m or time.time() >= end:
                return m
            time.sleep(0.05)


def test_slow_but_alive_boot_is_not_cut_off():
    q = FakeQ()

    def feed():
        for _ in range(6):                      # output every 0.4 s for 2.4 s, longer than the 1 s quiet window
            time.sleep(0.4)
            with q.lock:
                q.buf += b"tick\n"
        with q.lock:
            q.buf += b"Linux version 6"
    threading.Thread(target=feed, daemon=True).start()
    assert wait_progress(q, r"Linux version", 1.0)


def test_silence_without_redrive_gives_up():
    assert wait_progress(FakeQ(), r"Linux version", 0.5) is None


def test_redrive_wakes_a_silent_menu_and_is_bounded():
    q, n = FakeQ(), []

    def redrive():
        n.append(1)
        if len(n) == 2:
            with q.lock:
                q.buf += b"Booting"
    assert wait_progress(q, r"Booting", 0.3, redrive=redrive, tries=3)
    assert len(n) == 2
    n.clear()
    assert wait_progress(FakeQ(), r"Booting", 0.3, redrive=lambda: n.append(1), tries=3) is None and len(n) == 3

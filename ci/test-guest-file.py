#!/usr/bin/env python3
"""Tests of horcrux-api/tests/hx_guest_file.py with a stand-in guest agent whose close answers late (run 76258)."""
import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "horcrux-api", "tests"))
import hx_guest_file as g  # noqa: E402


class Clock:
    def __init__(self):
        self.t = 0.0

    def now(self):
        return self.t

    def sleep(self, s):
        self.t += s


class Agent:
    """A Windows-like agent: an open file cannot be opened again; a command that 'timed out' still runs, later."""

    def __init__(self, clock, late_close_calls=0, late_open_reply=False, open_error=None, write_fail_once=False):
        self.c, self.files, self.open, self.n, self.opens = clock, {}, {}, 0, 0
        self.queued = []  # (due call number, handle)
        self.late_close = late_close_calls
        self.late_open_reply = late_open_reply
        self.open_error = open_error
        self.write_fail_once = write_fail_once

    def __call__(self, cmd, args, timeout):
        self.n += 1
        self.c.t += 1
        for due, h in list(self.queued):
            if self.n >= due:
                self.queued.remove((due, h))
                self.open.pop(h, None)
        if cmd == "guest-file-open":
            if self.open_error:
                raise RuntimeError(f"guest-file-open: {self.open_error}")
            if args["path"] in self.open.values():
                raise RuntimeError("guest-file-open: The process cannot access the file because it is being used by another process.")
            self.opens += 1
            h = 1000 + self.opens
            self.open[h] = args["path"]
            self.files[args["path"]] = b""
            if self.late_open_reply:
                self.late_open_reply = False
                raise TimeoutError("timed out")
            return h
        if cmd == "guest-file-write":
            if self.write_fail_once:
                self.write_fail_once = False
                raise TimeoutError("timed out")
            import base64
            b = base64.b64decode(args["buf-b64"])
            self.files[self.open[args["handle"]]] += b
            return {"count": len(b)}
        if cmd == "guest-file-close":
            h = args["handle"]
            if h not in self.open and h not in [q[1] for q in self.queued]:
                raise RuntimeError("guest-file-close: Invalid handle: not found")
            if self.late_close > 0:
                self.late_close -= 1
                self.queued.append((self.n + 3, h))  # the agent runs it later
                raise TimeoutError("timed out")
            if h not in self.open:
                raise RuntimeError("guest-file-close: handle has not been found")
            del self.open[h]
            return {}
        raise AssertionError(cmd)


def run(agent, clock, chunks=(b"abc", b"def"), grace=300):
    g.put(agent, list(chunks), r"C:\x.bin", grace=grace, log=lambda *_: None, sleep=clock.sleep, now=clock.now)


class T(unittest.TestCase):
    def test_plain(self):
        c = Clock(); a = Agent(c); run(a, c)
        self.assertEqual(a.files[r"C:\x.bin"], b"abcdef"); self.assertEqual(a.open, {}); self.assertEqual(a.opens, 1)

    def test_close_answers_late_never_reopens_an_open_file(self):
        c = Clock(); a = Agent(c, late_close_calls=2); run(a, c)
        self.assertEqual(a.files[r"C:\x.bin"], b"abcdef")
        self.assertEqual(a.open, {}, "the handle must really be closed at the end")
        self.assertEqual(a.opens, 1, "a close that is only late must not start a second transfer")

    def test_open_reply_lost_waits_for_the_guest_to_let_go(self):
        c = Clock(); a = Agent(c, late_open_reply=True)
        # the lost open leaves a handle we never saw: the agent closes nothing by itself, so this must give up cleanly, not hang
        with self.assertRaises(RuntimeError):
            run(a, c, grace=60)

    def test_write_timeout_restarts_with_the_old_handle_closed_first(self):
        c = Clock(); a = Agent(c, write_fail_once=True); run(a, c)
        self.assertEqual(a.files[r"C:\x.bin"], b"abcdef"); self.assertEqual(a.open, {}); self.assertEqual(a.opens, 2)

    def test_real_error_fails_at_once(self):
        c = Clock(); a = Agent(c, open_error="Access is denied")
        with self.assertRaises(RuntimeError):
            run(a, c)
        self.assertLess(c.t, 5)

    def test_close_never_answers_fails_after_the_grace(self):
        c = Clock(); a = Agent(c, late_close_calls=10 ** 6)
        with self.assertRaises(TimeoutError):
            run(a, c, grace=30)

    def test_the_old_retry_fails_on_a_late_close(self):
        """The pre-fix behaviour (open the same path again right after a close timeout) hits the sharing violation."""
        c = Clock(); a = Agent(c, late_close_calls=1)
        h = a("guest-file-open", {"path": r"C:\x.bin", "mode": "wb"}, 60)
        with self.assertRaises(TimeoutError):
            a("guest-file-close", {"handle": h}, 60)
        with self.assertRaises(RuntimeError) as cm:
            a("guest-file-open", {"path": r"C:\x.bin", "mode": "wb"}, 60)
        self.assertIn("another process", str(cm.exception))


if __name__ == "__main__":
    unittest.main()

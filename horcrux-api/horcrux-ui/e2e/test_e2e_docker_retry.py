#!/usr/bin/env python3
"""Self-test of the two docker retries in the browser e2e scripts (no browser, no server, no docker): a registry that
answers 502 and a runc that loses its dbus connection are retried; a real error (unknown image, bad command) is not.
Runs in the UI E2E job next to test_e2e_runner.py."""
import os
import subprocess
import unittest
from unittest import mock

os.environ["E2E_TIME_SCALE"] = "1"

import container_terminal_ui_e2e as ct  # noqa: E402
import ui_e2e as ui  # noqa: E402


def cp(rc, err=""):
    return subprocess.CompletedProcess([], rc, "", err)


class DockerPullTest(unittest.TestCase):
    def test_502_then_ok(self):
        seq = [cp(1, "unexpected status from HEAD request: 502 Bad Gateway"), cp(0)]
        with mock.patch.object(ui, "docker", side_effect=seq) as d, mock.patch.object(ui.time, "sleep"):
            ui.docker_pull("busybox:latest")
        self.assertEqual(d.call_count, 2)

    def test_unknown_image_is_not_retried(self):
        with mock.patch.object(ui, "docker", return_value=cp(1, "pull access denied, repository does not exist")) as d, \
                mock.patch.object(ui.time, "sleep"):
            with self.assertRaises(AssertionError):
                ui.docker_pull("nope:latest")
        self.assertEqual(d.call_count, 1)

    def test_gives_up_after_the_tries(self):
        with mock.patch.object(ui, "docker", return_value=cp(1, "502 Bad Gateway")) as d, mock.patch.object(ui.time, "sleep"):
            with self.assertRaises(AssertionError):
                ui.docker_pull("busybox:latest", tries=3)
        self.assertEqual(d.call_count, 3)


class RunContainerTest(unittest.TestCase):
    DBUS = "runc create failed: unable to apply cgroup configuration: Message recipient disconnected from message bus"

    def test_dbus_blip_is_retried(self):
        calls = []

        def fake_sh(cmd, check=True):
            calls.append(cmd)
            if " run " in cmd and len([c for c in calls if " run " in c]) == 1:
                raise AssertionError(self.DBUS)
            return "id"
        with mock.patch.object(ct, "sh", side_effect=fake_sh), mock.patch.object(ct.time, "sleep"):
            ct.run_container()
        self.assertEqual(len([c for c in calls if " run " in c]), 2)

    def test_other_error_fails_at_once(self):
        calls = []

        def fake_sh(cmd, check=True):
            calls.append(cmd)
            raise AssertionError("docker: executable file not found")
        with mock.patch.object(ct, "sh", side_effect=fake_sh), mock.patch.object(ct.time, "sleep"):
            with self.assertRaises(AssertionError):
                ct.run_container()
        self.assertEqual(len(calls), 1)


if __name__ == "__main__":
    unittest.main()

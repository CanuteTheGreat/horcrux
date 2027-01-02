"""horcrux-firstboot is idempotent and resumable: a power cut at any point leaves nothing half-configured and the next boot completes it.

The real script runs against fake emerge / emaint / portageq / eix-update / ip commands. The power cut is a SIGKILL of the whole process
group while a step is running (the same thing the kernel sees: no trap, no cleanup)."""
import os
import signal
import subprocess
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
FILES = os.path.join(HERE, "..", "files")
SCRIPT = os.path.join(FILES, "horcrux-firstboot")
INCUS_INIT = os.path.join(FILES, "horcrux-incus-init")

CMDS = {
    "ip": 'case "$*" in *"-4 route show default"*) [ -e "$FAKE/net" ] && echo "default via 10.0.0.1 dev eth0";; esac; exit 0',
    "portageq": 'case "$1" in get_repos) echo gentoo;; esac; exit 0',
    "emerge-webrsync": 'echo x >> "$FAKE/webrsync"; [ -e "$FAKE/block-sync" ] && { touch "$FAKE/sync-running"; sleep 60; }; exit 0',
    "emaint": 'exit 0',
    "pgrep": 'exit 1',    # no emerge / emaint of somebody else runs (the CI host's own processes must not count)
    "eix-update": 'echo x >> "$FAKE/eix"; [ -e "$FAKE/block-eix" ] && { touch "$FAKE/eix-running"; sleep 60; }; exit 0',
}


class FirstbootResume(unittest.TestCase):
    def setUp(self):
        self.t = tempfile.TemporaryDirectory()
        d = self.t.name
        for sub in ("bin", "f", "hooks", "state", "run"):
            os.makedirs(os.path.join(d, sub))
        for name, body in CMDS.items():
            self.script(os.path.join(d, "bin", name), body)
        open(os.path.join(d, "f", "net"), "w").close()
        self.hook("10-a", "echo x >> \"$FAKE/hook-a\"")
        self.hook("20-b", "echo x >> \"$FAKE/hook-b\"; [ -e \"$FAKE/block-hook-b\" ] && { touch \"$FAKE/hook-b-running\"; sleep 60; }; exit 0")
        self.env = {"PATH": "/usr/bin:/bin", "HX_EXTRA_PATH": os.path.join(d, "bin"), "FAKE": os.path.join(d, "f"), "FIRSTBOOT_STATE_DIR": os.path.join(d, "state"),
                    "FIRSTBOOT_HOOK_DIR": os.path.join(d, "hooks"), "FIRSTBOOT_SETTLE": "0", "FIRSTBOOT_POLL": "1", "FIRSTBOOT_RETRY": "1",
                    "FIRSTBOOT_INCUS_LOG": os.path.join(d, "incus.log"), "FIRSTBOOT_INCUS_INIT": "/nonexistent",
                    "FIRSTBOOT_NETGUARD": os.path.join(d, "bin", "ng"),
                    "FIRSTBOOT_TREE_LOCK": os.path.join(d, "run", "tree.lock"), "FIRSTBOOT_YIELD_STEP": "1", "FIRSTBOOT_YIELD_MAX": "4"}
        self.marker = os.path.join(d, "state", "firstboot-done")

    def tearDown(self):
        self.t.cleanup()

    def script(self, path, body):
        with open(path, "w") as f:
            f.write("#!/bin/sh\n" + body + "\n")
        os.chmod(path, 0o755)

    def hook(self, name, body):
        self.script(os.path.join(self.t.name, "hooks", name), body)

    def f(self, name):
        return os.path.join(self.t.name, "f", name)

    def count(self, name):
        p = self.f(name)
        return len(open(p).read().split()) if os.path.exists(p) else 0

    def start(self):
        return subprocess.Popen(["sh", SCRIPT], env=self.env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, start_new_session=True)

    def power_cut(self, proc, flag):
        end = time.time() + 20
        while not os.path.exists(self.f(flag)) and time.time() < end:
            time.sleep(0.05)
        self.assertTrue(os.path.exists(self.f(flag)), "the step never started")
        os.killpg(proc.pid, signal.SIGKILL)
        proc.wait()
        subprocess.run(["pkill", "-9", "-f", os.path.join(self.t.name, "bin")], check=False)
        for flag_file in os.listdir(self.f("")):
            if flag_file.startswith("block-"):
                os.remove(self.f(flag_file))

    def finish(self):
        p = self.start()
        # No fixed limit: a slow or frozen CI VM must not fail this. Give up only when nothing the script
        # does (its flag, count and state files) has changed for 300 s.
        def progress():
            seen = []
            for root, _dirs, files in os.walk(self.t.name):
                seen += [(os.path.join(root, n), os.stat(os.path.join(root, n)).st_mtime_ns) for n in files if os.path.exists(os.path.join(root, n))]
            return sorted(seen)
        last, last_at = progress(), time.time()
        while True:
            try:
                out, _ = p.communicate(timeout=1)
                break
            except subprocess.TimeoutExpired:
                now = progress()
                if now != last:
                    last, last_at = now, time.time()
                elif time.time() - last_at > 300:
                    os.killpg(p.pid, signal.SIGKILL)
                    out, _ = p.communicate()
                    self.fail("first boot made no progress for 300 s:\n" + out)
        self.assertEqual(p.returncode, 0, out)
        return out

    def test_clean_run_completes_and_a_second_run_does_nothing_more(self):
        self.finish()
        self.assertTrue(os.path.exists(self.marker))
        self.assertFalse(os.path.exists(os.path.join(self.t.name, "state", "firstboot-state")))
        self.assertEqual((self.count("hook-a"), self.count("hook-b"), self.count("webrsync"), self.count("eix")), (1, 1, 1, 1))

    def test_power_cut_during_the_tree_sync_leaves_no_marker_and_rerun_completes_without_redoing_hooks(self):
        open(self.f("block-sync"), "w").close()
        p = self.start()
        self.power_cut(p, "sync-running")
        self.assertFalse(os.path.exists(self.marker), "a cut first boot must not count as done")
        self.assertTrue(os.path.exists(os.path.join(self.t.name, "state", "firstboot-state")))
        out = self.finish()
        self.assertTrue(os.path.exists(self.marker))
        self.assertEqual((self.count("hook-a"), self.count("hook-b")), (1, 1), "finished hooks are not run again")
        self.assertIn("resuming an interrupted first boot", out)
        self.assertEqual(self.count("eix"), 1)

    def fake_proc(self, pid, mnt):
        # a /proc of its own: the host's processes are never looked at. self is in mount namespace 1; pid is in `mnt`
        base = os.path.join(self.t.name, "proc")
        for who, ns in (("self", "mnt:[1]"), (str(pid), "mnt:[%d]" % mnt)):
            os.makedirs(os.path.join(base, who, "ns"), exist_ok=True)
            link = os.path.join(base, who, "ns", "mnt")
            if os.path.lexists(link):
                os.remove(link)
            os.symlink(ns, link)
        self.env["FIRSTBOOT_PROC"] = base
        self.script(os.path.join(self.t.name, "bin", "pgrep"), '[ -e "$FAKE/busy" ] && [ "$2" = emaint ] && { touch "$FAKE/pgrep-saw-it"; echo %d; exit 0; }; exit 1' % pid)

    def test_the_tree_sync_waits_for_an_emaint_or_emerge_of_somebody_else(self):
        # migrate-old-installs 64276: an owner's `emaint sync` and this script's emerge-webrsync rewrote one tree together and left it without its profiles
        self.fake_proc(4242, 1)      # same mount namespace as the first boot: this system's own emaint
        open(self.f("busy"), "w").close()
        p = self.start()
        # wait for the condition, not for a time: the script has seen the emaint (its pgrep answered) once the flag exists, however slow the host is
        end = time.time() + 300
        while not os.path.exists(self.f("pgrep-saw-it")) and time.time() < end and p.poll() is None:
            time.sleep(0.05)
        self.assertTrue(os.path.exists(self.f("pgrep-saw-it")), "the first boot never looked for another emaint")
        time.sleep(1.5)   # the script sleeps FIRSTBOOT_YIELD_STEP=1 between looks: a sync that ignored the emaint would have started by now
        self.assertEqual(self.count("webrsync"), 0, "the tree sync started while an emaint ran")
        os.remove(self.f("busy"))
        out, _ = p.communicate(timeout=60)
        self.assertEqual(p.returncode, 0, out)
        self.assertIn("first-boot tree sync waits for it", out)
        self.assertEqual(self.count("webrsync"), 1)
        self.assertTrue(os.path.exists(self.marker))

    def test_an_emerge_inside_a_container_or_of_another_job_on_the_host_does_not_hold_the_first_boot(self):
        self.fake_proc(4242, 2)      # another mount namespace (a container): cannot touch this system's trees
        open(self.f("busy"), "w").close()
        out = self.finish()
        self.assertNotIn("waits for it", out)
        self.assertEqual(self.count("webrsync"), 1)
        self.assertTrue(os.path.exists(self.marker))

    def test_an_own_emerge_that_never_ends_holds_the_sync_only_until_the_limit(self):
        self.fake_proc(4242, 1)
        open(self.f("busy"), "w").close()
        out = self.finish()
        self.assertIn("syncing anyway", out)
        self.assertTrue(os.path.exists(self.marker))

    def test_the_tree_sync_waits_for_the_tree_lock_and_gives_up_waiting_after_the_limit(self):
        import fcntl
        fd = os.open(self.env["FIRSTBOOT_TREE_LOCK"], os.O_CREAT | os.O_RDWR)
        fcntl.flock(fd, fcntl.LOCK_EX)
        try:
            out = self.finish()
        finally:
            os.close(fd)
        self.assertIn("another update holds the tree lock", out)
        self.assertIn("syncing anyway", out)       # a stuck holder cannot keep the first boot from finishing
        self.assertTrue(os.path.exists(self.marker))

    def test_power_cut_inside_a_hook_reruns_only_that_hook(self):
        open(self.f("block-hook-b"), "w").close()
        p = self.start()
        self.power_cut(p, "hook-b-running")
        self.assertEqual((self.count("hook-a"), self.count("hook-b")), (1, 1))
        self.finish()
        self.assertEqual((self.count("hook-a"), self.count("hook-b")), (1, 2))
        self.assertTrue(os.path.exists(self.marker))

    def test_power_cut_before_eix_resumes_at_eix_and_does_not_sync_again(self):
        open(self.f("block-eix"), "w").close()
        p = self.start()
        self.power_cut(p, "eix-running")
        self.assertFalse(os.path.exists(self.marker))
        self.finish()
        self.assertEqual(self.count("webrsync"), 1, "the finished tree sync is not repeated")
        self.assertEqual(self.count("eix"), 2)
        self.assertTrue(os.path.exists(self.marker))

    def test_a_failing_hook_is_retried_and_does_not_block_the_marker(self):
        self.hook("30-c", "echo x >> \"$FAKE/hook-c\"; exit 1")
        out = self.finish()
        self.assertIn("incomplete", out)
        self.assertTrue(os.path.exists(self.marker))
        self.assertEqual(self.count("hook-c"), 1)

    def test_a_torn_temp_file_is_not_a_marker_and_is_cleaned_up(self):
        torn = os.path.join(self.t.name, "state", "firstboot-done.tmp.4242")
        open(torn, "w").write("Thu")
        self.finish()
        self.assertFalse(os.path.exists(torn))
        self.assertTrue(open(self.marker).read().strip())

    def test_the_marker_is_written_whole_with_the_partial_note(self):
        self.env["FIRSTBOOT_MAX_FAILS"] = "1"
        self.script(os.path.join(self.t.name, "bin", "emerge-webrsync"), "echo broken; exit 1")
        self.finish()
        self.assertIn("partial: tree sync failed", open(self.marker).read())

    def test_webrsync_same_day_snapshot_message_is_not_a_failed_sync(self):
        # emerge-webrsync exits 1 with "...local timestamp is possibly identical to the timestamp of the latest snapshot" when the tree is current
        self.env["FIRSTBOOT_MAX_FAILS"] = "1"
        self.script(os.path.join(self.t.name, "bin", "emerge-webrsync"), 'echo " * The current local timestamp is possibly identical to the"; exit 1')
        self.finish()
        self.assertNotIn("partial", open(self.marker).read())

    def test_no_network_for_a_while_asks_the_network_guard_once(self):
        os.remove(self.f("net"))
        self.script(os.path.join(self.t.name, "bin", "ng"), 'echo "$*" >> "$FAKE/ng"; touch "$FAKE/net"')
        self.env["FIRSTBOOT_NETGUARD_AFTER"] = "1"
        out = self.finish()
        self.assertEqual(open(self.f("ng")).read().split("\n")[0], "doctor --repair")
        self.assertEqual(self.count("ng") if False else len(open(self.f("ng")).read().strip().splitlines()), 1)
        self.assertIn("asking horcrux-netguard", out)
        self.assertTrue(os.path.exists(self.marker))


INCUS = """#!/bin/sh
# a fake Incus whose `admin init --minimal` can be cut after the pool: $FAKE/cut-after-pool
S="$FAKE/state"; mkdir -p "$S"
case "$*" in
 "info") exit 0 ;;
 "storage list --format csv") [ -e "$S/pool" ] && echo default,dir; exit 0 ;;
 "storage create default dir") touch "$S/pool"; exit 0 ;;
 "network show incusbr0") [ -e "$S/net" ]; exit $? ;;
 "network create incusbr0") touch "$S/net"; exit 0 ;;
 "profile device show default") [ -e "$S/root" ] && echo "root:"; [ -e "$S/eth0" ] && echo "eth0:"; exit 0 ;;
 "profile device add default root"*) touch "$S/root"; exit 0 ;;
 "profile device add default eth0"*) touch "$S/eth0"; exit 0 ;;
 "admin init --minimal")
    touch "$S/pool"
    # the power cut: the script dies with the pool made, and this fake dies with it (it must not go on to make the bridge while the test asserts)
    [ -e "$FAKE/cut-after-pool" ] && { pkill -9 -f horcrux-incus-init; exit 137; }
    touch "$S/net" "$S/root" "$S/eth0"; exit 0 ;;
esac
exit 0
"""


class IncusResume(unittest.TestCase):
    def setUp(self):
        self.t = tempfile.TemporaryDirectory()
        d = self.t.name
        os.makedirs(os.path.join(d, "bin"))
        os.makedirs(os.path.join(d, "f"))
        for name, body in (("incus", INCUS), ("rc-update", "#!/bin/sh\necho incus\n"), ("rc-service", "#!/bin/sh\nexit 0\n")):
            with open(os.path.join(d, "bin", name), "w") as f:
                f.write(body if body.startswith("#!") else "#!/bin/sh\n" + body)
            os.chmod(os.path.join(d, "bin", name), 0o755)
        self.env = {"PATH": "/usr/bin:/bin", "HX_EXTRA_PATH": os.path.join(d, "bin"), "FAKE": os.path.join(d, "f"),
                    "INCUS_INIT_MARKER": os.path.join(d, "marker"), "INCUS_INIT_STARTED": os.path.join(d, "started"),
                    "INCUS_POLL": "0.1", "HX_SYSTEMD_RUN_DIR": os.path.join(d, "nosd")}

    def tearDown(self):
        self.t.cleanup()

    def run_script(self):
        return subprocess.run(["sh", INCUS_INIT], env=self.env, capture_output=True, text=True, timeout=30)

    def have(self, name):
        return os.path.exists(os.path.join(self.t.name, "f", "state", name))

    def test_init_cut_after_the_pool_is_completed_by_the_next_run(self):
        open(os.path.join(self.t.name, "f", "cut-after-pool"), "w").close()
        self.run_script()                                           # the script dies after the init created the pool (power cut)
        self.assertTrue(self.have("pool") and not self.have("net"))
        self.assertFalse(os.path.exists(self.env["INCUS_INIT_MARKER"]), "a cut init is not marked done")
        self.assertTrue(os.path.exists(self.env["INCUS_INIT_STARTED"]))
        os.remove(os.path.join(self.t.name, "f", "cut-after-pool"))
        r = self.run_script()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertTrue(all(self.have(x) for x in ("pool", "net", "root", "eth0")), "pool, bridge and both profile devices exist")
        self.assertFalse(os.path.exists(self.env["INCUS_INIT_STARTED"]))
        self.assertIn("cut short", open(self.env["INCUS_INIT_MARKER"]).read())

    def test_an_administrators_own_pool_is_not_touched(self):
        os.makedirs(os.path.join(self.t.name, "f", "state"))
        open(os.path.join(self.t.name, "f", "state", "pool"), "w").close()
        self.assertEqual(self.run_script().returncode, 0)
        self.assertFalse(self.have("net"), "no stamp of ours: an existing setup is left alone")


if __name__ == "__main__":
    unittest.main()

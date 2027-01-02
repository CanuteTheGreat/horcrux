"""The installer's downloads do not give up because one try failed (horcrux_profile.retry_download, Sys.run, pkgupdate, machineprofile).

Each test is one of the failures a real mirror shows: the network away for three minutes, a mirror that answers 503, a mirror that hangs, a file that
arrives cut short. Time is virtual (E._sleep / E._now advance a clock that the fake commands read), the commands are real processes."""
import http.server
import importlib.util
import os
import socketserver
import stat
import sys
import tempfile
import threading
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
LI = os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer")
sys.path.insert(0, LI)
from liveinst import dlwait, machineprofile as MP, pkgupdate as PU, resume  # noqa: E402

_spec = importlib.util.spec_from_file_location("horcrux_profile", os.path.join(LI, "horcrux_profile.py"))
E = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(E)
dlwait._E = E          # one engine for the installer side too (its clock is the one the tests drive)


class Clock:
    def __init__(self, path):
        self.t, self.path, self.sleeps, self.hooks = 0.0, path, [], []
        self.write()

    def write(self):
        with open(self.path, "w") as f:
            f.write(str(int(self.t)))

    def sleep(self, s):
        self.t += s
        self.sleeps.append(s)
        self.write()
        for h in list(self.hooks):
            h(self.t)

    def now(self):
        return self.t


class Base(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(prefix="dlretry-test-")
        self.bin = os.path.join(self.d, "bin")
        os.makedirs(self.bin)
        self.clock = Clock(os.path.join(self.d, "clock"))
        self.ctl = os.path.join(self.d, "control")
        self.distdir = os.path.join(self.d, "distfiles")
        os.makedirs(self.distdir)
        self.calls = os.path.join(self.d, "calls")
        self.patches = [mock.patch.object(E, "_sleep", self.clock.sleep), mock.patch.object(E, "_now", self.clock.now),
                        mock.patch.object(E, "DL_CONTROL", self.ctl),
                        mock.patch.object(dlwait, "CONTROL", self.ctl),
                        mock.patch.dict(os.environ, {"PATH": self.bin + os.pathsep + os.environ["PATH"], "DISTDIR": self.distdir,
                                                     "HORCRUX_DL_CLOCK": self.clock.path, "HORCRUX_DL_CALLS": self.calls})]
        for p in self.patches:
            p.start()
        self.addCleanup(lambda: [p.stop() for p in self.patches])
        self.logs = []
        self.sy = E.Sys(None, log=self.logs.append)
        self.sy.install_mode = True
        # the tree does not exist on the test machine: the snapshot is the only way, so the wait is the required kind
        self.tree = mock.patch("os.path.isdir", side_effect=lambda p, _o=os.path.isdir: False if p == "/var/db/repos/gentoo/sys-apps" else _o(p))
        self.tree.start()
        self.addCleanup(self.tree.stop)

    def tearDown(self):
        import shutil
        shutil.rmtree(self.d, ignore_errors=True)

    def stub(self, name, body):
        p = os.path.join(self.bin, name)
        with open(p, "w") as f:
            f.write("#!/bin/sh\n" + body)
        os.chmod(p, os.stat(p).st_mode | stat.S_IXUSR)

    def calls_made(self):
        try:
            return [l.strip() for l in open(self.calls)]
        except OSError:
            return []


CLOCK = 'T=$(cat "$HORCRUX_DL_CLOCK"); echo "${GENTOO_MIRRORS:-none}" >> "$HORCRUX_DL_CALLS"\n'


class Outage(Base):
    def test_network_away_for_three_minutes_tree_snapshot(self):
        self.stub("emerge-webrsync", CLOCK + '[ "$T" -lt 180 ] && { echo "curl: (6) Could not resolve host: distfiles.gentoo.org" >&2; exit 1; }\n'
                                            'echo done > "$DISTDIR/snapshot-ok"; exit 0\n')
        self.sy.run(["emerge-webrsync", "-q"], check=False, capture=True)
        self.assertTrue(os.path.exists(os.path.join(self.distdir, "snapshot-ok")))
        self.assertGreaterEqual(self.clock.t, 180)
        paus = [int(l.split(" in ")[1].split(" s")[0]) for l in self.logs if l.startswith("DOWNLOAD-WAIT") and " in " in l]
        self.assertEqual(paus[:4], [5, 10, 20, 40], "growing pauses")
        mirrors = set(self.calls_made())
        self.assertGreaterEqual(len(mirrors), 2, "another mirror on a later try: " + str(mirrors))
        waits = [l for l in self.logs if l.startswith("DOWNLOAD-WAIT")]
        self.assertTrue(waits)
        self.assertIn("Gentoo tree snapshot", waits[0])
        self.assertIn("(DNS)", waits[0])
        self.assertIn("no time limit", waits[0])

    def test_outage_has_no_total_time_limit(self):
        self.stub("emerge-webrsync", CLOCK + '[ "$T" -lt 3600 ] && { echo "Network is unreachable" >&2; exit 1; }\nexit 0\n')
        self.sy.run(["emerge-webrsync", "-q"], check=False, capture=True)
        self.assertGreaterEqual(self.clock.t, 3600)          # an hour away, still waiting, then continued
        self.assertLessEqual(max(int(l.split(" in ")[1].split(" s")[0]) for l in self.logs if l.startswith("DOWNLOAD-WAIT") and " in " in l), 300)   # stops growing at five minutes

    def test_packages_wait_out_an_outage_too(self):
        self.stub("emerge", CLOCK + '[ "$T" -lt 180 ] && { echo "!!! Couldn\'t download \'x-1.gpkg.tar\'. Aborting." >&2; echo "Connection timed out" >&2; exit 1; }\n'
                                    'echo ">>> Installing (1 of 1) x-1"; exit 0\n')
        out = self.sy.run(["emerge", "--update", "--getbinpkg", "app-misc/x"], capture=False)
        self.assertEqual(out, 0)
        self.assertGreaterEqual(self.clock.t, 180)
        self.assertTrue(any("binary packages" in l for l in self.logs if l.startswith("DOWNLOAD-WAIT")))

    def test_binhost_index_failure_is_not_a_source_build_plan(self):
        self.stub("emerge", CLOCK + '[ "$T" -lt 60 ] && { echo "!!! Error fetching binhost package info from https://binhost.example/amd64"; echo "Connection timed out"; '
                                    'echo "[ebuild  N     ] app-misc/x-1"; exit 0; }\necho "[binary  N    ] app-misc/x-1"; exit 0\n')
        out = self.sy.run(["emerge", "--pretend", "--getbinpkg", "app-misc/x"], check=False, capture=True)
        self.assertIn("[binary", out)
        self.assertNotIn("[ebuild", out)


class Status503AndHang(Base):
    def test_mirror_503_goes_to_the_next_mirror(self):
        self.stub("emerge-webrsync", CLOCK + 'case "$GENTOO_MIRRORS" in https://distfiles.gentoo.org) echo "HTTP/1.1 503 Service Unavailable" >&2; exit 1;; esac\nexit 0\n')
        self.sy.run(["emerge-webrsync", "-q"], check=False, capture=True)
        made = self.calls_made()
        self.assertEqual(made[0], "https://distfiles.gentoo.org")
        self.assertNotEqual(made[-1], made[0])
        self.assertIn("HTTP 5xx", [l for l in self.logs if l.startswith("DOWNLOAD-WAIT")][0])
        self.assertIn("503 Service Unavailable", [l for l in self.logs if l.startswith("DOWNLOAD-WAIT")][0])

    def test_mirror_that_hangs_is_stopped_and_replaced(self):
        self.stub("emerge-webrsync", CLOCK + 'case "$GENTOO_MIRRORS" in https://distfiles.gentoo.org) sleep 30; exit 0;; esac\nexit 0\n')
        with mock.patch.dict(os.environ, {"HORCRUX_DL_IDLE": "1"}):
            self.sy.run(["emerge-webrsync", "-q"], check=False, capture=True)
        made = self.calls_made()
        self.assertEqual(made[0], "https://distfiles.gentoo.org")
        self.assertNotEqual(made[-1], made[0], "the hanging mirror was given up")
        self.assertTrue([l for l in self.logs if "server hangs" in l or "timed out" in l])

    def test_run_watched_kills_a_silent_process(self):
        rc, out = E.run_watched(["sh", "-c", "echo hi; sleep 30"], idle_s=1)
        self.assertEqual(rc, 124)
        self.assertIn("hi", out)
        rc, out = E.run_watched(["sh", "-c", "for i in 1 2 3; do echo tick; sleep 0.6; done"], idle_s=1)     # talking keeps it alive
        self.assertEqual(rc, 0)


class Truncated(Base):
    def test_truncated_snapshot_is_removed_and_fetched_again_elsewhere(self):
        part = os.path.join(self.distdir, "gentoo-20270102.tar.xz")
        self.stub("emerge-webrsync", CLOCK + f'case "$GENTOO_MIRRORS" in https://distfiles.gentoo.org) head -c 10 /dev/zero > {part}; echo "!!! Fetched file: gentoo-20270102.tar.xz VERIFY FAILED!" >&2; exit 1;; esac\n'
                                             f'[ -e {part} ] && {{ echo "the damaged file was still there" >&2; exit 1; }}\nexit 0\n')
        self.sy.run(["emerge-webrsync", "-q"], check=False, capture=True)
        self.assertFalse(os.path.exists(part))
        self.assertNotEqual(self.calls_made()[-1], self.calls_made()[0])

    def test_damaged_everywhere_ends_with_a_message_that_names_address_reason_and_cure(self):
        self.stub("emerge-webrsync", CLOCK + 'echo "!!! Fetched file: gentoo-20270102.tar.xz VERIFY FAILED! from https://distfiles.gentoo.org/snapshots/gentoo-20270102.tar.xz" >&2; exit 1\n')
        with self.assertRaises(E.DownloadError) as cm:
            self.sy.run(["emerge-webrsync", "-q"], check=False, capture=True)
        msg = str(cm.exception)
        self.assertIn("could not fetch the Gentoo tree snapshot", msg)
        self.assertIn("https://distfiles.gentoo.org/snapshots/gentoo-20270102.tar.xz", msg)      # the address
        self.assertIn("damaged", msg)                                                              # the reason
        self.assertIn("What to do:", msg)                                                           # and what to do
        self.assertEqual(len(self.calls_made()), E.DL_CORRUPT_MAX)


class Control(Base):
    def test_cancel_ends_the_wait_with_a_message(self):
        self.stub("emerge-webrsync", CLOCK + 'echo "Network is unreachable" >&2; exit 1\n')
        self.clock.hooks.append(lambda t: E.dl_control_request("cancel") if t > 30 else None)
        with self.assertRaises(E.DownloadCancelled) as cm:
            self.sy.run(["emerge-webrsync", "-q"], check=False, capture=True)
        self.assertIn("What to do:", str(cm.exception))

    def test_skip_is_refused_for_what_the_first_start_needs_and_taken_for_the_rest(self):
        attempts = []

        def attempt(m):
            attempts.append(m)
            return False, "Connection timed out"
        self.clock.hooks.append(lambda t: E.dl_control_request("skip") if t > 6 else None)
        with self.assertRaises(E.DownloadSkipped):
            E.retry_download("optional thing", attempt, ("a", "b"), required=False, log=self.logs.append)
        self.logs.clear()
        self.clock.hooks.clear()
        n = []

        def attempt2(m):
            n.append(m)
            E.dl_control_request("skip")
            return len(n) > 2, "Connection timed out"
        E.retry_download("needed thing", attempt2, (), required=True, log=self.logs.append)       # skip ignored, goes on until it works
        self.assertTrue([l for l in self.logs if "skip ignored" in l])

    def test_unknown_failure_of_a_reachable_address_is_a_real_error_not_an_endless_wait(self):
        def attempt(m):
            return False, "some message nobody knows"
        with mock.patch.object(E, "dl_reachable", return_value=True):
            with self.assertRaises(E.DownloadError) as cm:
                E.retry_download("thing", attempt, ("https://m",), log=self.logs.append)
        self.assertEqual(cm.exception.kind, "failed")

    def test_a_failed_emerge_that_is_not_the_network_is_not_retried(self):
        self.stub("emerge", CLOCK + 'echo "!!! All ebuilds that could satisfy app-misc/x have been masked." >&2; exit 1\n')
        with self.assertRaisesRegex(RuntimeError, "command failed"):
            self.sy.run(["emerge", "--update", "app-misc/x"])
        self.assertEqual(len(self.calls_made()), 1)


class Http(Base):
    """the profile bundle / answer file download against a real local HTTP server"""

    def serve(self, handler):
        srv = socketserver.ThreadingTCPServer(("127.0.0.1", 0), handler)
        srv.daemon_threads = True
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self.addCleanup(srv.shutdown)
        self.addCleanup(srv.server_close)
        return srv, f"http://127.0.0.1:{srv.server_address[1]}/profile.toml"

    def test_503_then_truncated_then_good(self):
        body = b"schema = 1\n" * 40
        seen = []

        class H(http.server.BaseHTTPRequestHandler):
            def do_GET(h):
                seen.append(1)
                if len(seen) == 1:
                    h.send_response(503)
                    h.end_headers()
                    return
                h.send_response(200)
                h.send_header("Content-Length", str(len(body)))
                h.end_headers()
                h.wfile.write(body if len(seen) > 2 else body[:100])      # second answer is cut short
            log_message = lambda *a: None
        _, url = self.serve(H)
        dst = os.path.join(self.d, "got")
        MP._download(url, dst, None, 5, log=self.logs.append)
        self.assertEqual(open(dst, "rb").read(), body)
        self.assertEqual(len(seen), 3)
        why = [l for l in self.logs if l.startswith("DOWNLOAD-WAIT")]
        self.assertEqual(len(why), 2)
        self.assertIn("HTTP 5xx", why[0])
        self.assertIn("503", why[0])
        self.assertIn("damaged or cut short", why[1])

    def test_server_away_for_three_minutes_then_back(self):
        body = b"x" * 500

        class H(http.server.BaseHTTPRequestHandler):
            def do_GET(h):
                h.send_response(200)
                h.send_header("Content-Length", str(len(body)))
                h.end_headers()
                h.wfile.write(body)
            log_message = lambda *a: None
        # nothing listens on the port until 180 virtual seconds are over: connection refused, like a machine with a cable pulled
        import socket
        s = socket.socket()
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
        s.close()
        started = []

        def maybe_start(t):
            if t >= 180 and not started:
                srv = socketserver.ThreadingTCPServer(("127.0.0.1", port), H)
                srv.daemon_threads = True
                threading.Thread(target=srv.serve_forever, daemon=True).start()
                started.append(srv)
                self.addCleanup(srv.shutdown)
                self.addCleanup(srv.server_close)
        self.clock.hooks.append(maybe_start)
        dst = os.path.join(self.d, "got")
        MP._download(f"http://127.0.0.1:{port}/p.toml", dst, None, 5, log=self.logs.append)
        self.assertEqual(open(dst, "rb").read(), body)
        self.assertGreaterEqual(self.clock.t, 180)

    def test_server_that_hangs_times_out_and_is_tried_again(self):
        body = b"y" * 100
        seen = []

        class H(http.server.BaseHTTPRequestHandler):
            def do_GET(h):
                seen.append(1)
                if len(seen) == 1:
                    threading.Event().wait(3)          # never answers within the client's timeout
                    return
                h.send_response(200)
                h.send_header("Content-Length", str(len(body)))
                h.end_headers()
                h.wfile.write(body)
            log_message = lambda *a: None
        _, url = self.serve(H)
        dst = os.path.join(self.d, "got")
        MP._download(url, dst, None, 1, log=self.logs.append)
        self.assertEqual(open(dst, "rb").read(), body)
        self.assertGreaterEqual(len(seen), 2)

    def test_wrong_token_is_a_message_not_an_endless_wait(self):
        class H(http.server.BaseHTTPRequestHandler):
            def do_GET(h):
                h.send_response(403)
                h.end_headers()
            log_message = lambda *a: None
        _, url = self.serve(H)
        with self.assertRaises(E.DownloadError) as cm:
            MP._download(url, os.path.join(self.d, "got"), "tok", 5, log=self.logs.append)
        self.assertIn(url, str(cm.exception))
        self.assertIn("403", str(cm.exception))
        self.assertIn("What to do:", str(cm.exception))
        self.assertEqual(self.clock.sleeps, [])


class FakeInst:
    def __init__(self, script):
        self.c, self.p = {}, {"update_version_atoms": []}
        self.target = tempfile.mkdtemp(prefix="dlretry-inst-")
        os.makedirs(f"{self.target}/etc")
        self.cmds, self.logs, self.progs, self.script = [], [], [], script
        self.watch_idle = None

    def log(self, l):
        self.logs.append(l)

    def prog(self, pct, note):
        self.progs.append((pct, note))

    def run(self, cmd, check=True, input_=None, line_cb=None, chroot=False, env=None):
        self.cmds.append((list(cmd), dict(env or {})))
        rc, out = self.script(list(cmd), dict(env or {}), self)
        for l in out.splitlines(True):
            (line_cb or self.log)(l)
        return rc


class PackageUpdateStage(Base):
    def run_update(self, script, **kw):
        i = FakeInst(script)
        self.addCleanup(__import__("shutil").rmtree, i.target, True)
        with mock.patch.object(PU, "image_info", return_value=("1", "20270102")):
            r = PU.run(i, probe=kw.get("probe", lambda: (True, "")))
        return i, r

    def test_tree_snapshot_outage_of_three_minutes_does_not_fail_the_update(self):
        def script(cmd, env, inst):
            k = " ".join(cmd)
            if k.startswith("emerge --sync"):
                return 1, "rsync: connection refused\n"
            if k.startswith("emerge-webrsync"):
                if self.clock.t < 180:
                    return 1, "curl: (6) Could not resolve host: distfiles.gentoo.org\n"
                os.makedirs(f"{inst.target}/var/db/repos/gentoo/profiles", exist_ok=True)
                open(f"{inst.target}/var/db/repos/gentoo/profiles/categories", "w").close()
                return 0, ""
            if k.startswith("emerge -p"):
                return 0, "[binary     U  ] sys-apps/foo-2::ctg [1]\n"
            if k.startswith("emerge "):
                return 0, ">>> Installing (1 of 1) sys-apps/foo-2::ctg\n"
            return 0, ""
        i, r = self.run_update(script)
        self.assertEqual(r["status"], "updated", r)
        self.assertGreaterEqual(self.clock.t, 180)
        self.assertTrue([n for _, n in i.progs if n.startswith("Waiting for the network")])       # what it waits for is on the progress line

    def test_plan_with_a_dead_binhost_index_waits_instead_of_reporting_a_compile(self):
        n = []

        def script(cmd, env, inst):
            k = " ".join(cmd)
            if k.startswith("emerge -p"):
                n.append(1)
                if self.clock.t < 120:
                    return 0, "!!! Error fetching binhost package info from 'https://binhost.errant.solutions/x'\nConnection timed out\n[ebuild  N     ] dev-lang/rust-1\n"
                return 0, "[binary     U  ] sys-apps/foo-2::ctg [1]\n"
            return 0, ""
        os.makedirs(tempfile.gettempdir(), exist_ok=True)
        i, r = self.run_update(script)
        self.assertEqual(r["status"], "updated", r)
        self.assertGreaterEqual(self.clock.t, 120)

    def test_skip_while_waiting_leaves_the_update_for_the_installed_system(self):
        def script(cmd, env, inst):
            k = " ".join(cmd)
            if k.startswith("emerge -p"):
                return 1, "!!! Error fetching binhost package info from 'https://b'\nConnection timed out\n"
            return 0, ""
        self.clock.hooks.append(lambda t: E.dl_control_request("skip") if t > 12 else None)
        i, r = self.run_update(script)
        self.assertEqual(r["status"], "later", r)
        self.assertIn("NOT updated yet", PU.result_text(r))
        self.assertIn("by itself as soon as it has a network", PU.result_text(r))
        self.assertTrue(PU.done_warning({"_pkg_update": r}))

    def test_cancel_stops_the_install_with_a_message(self):
        from liveinst import system
        def script(cmd, env, inst):
            if " ".join(cmd).startswith("emerge -p"):
                return 1, "!!! Error fetching binhost package info from 'https://b'\nConnection timed out\n"
            return 0, ""
        self.clock.hooks.append(lambda t: E.dl_control_request("cancel") if t > 12 else None)
        with self.assertRaises(system.InstallError) as cm:
            self.run_update(script)
        self.assertIn("cancelled", str(cm.exception))

    def test_binhost_probe_waits_while_a_route_exists_and_is_offline_without_one(self):
        probes = []

        def probe():
            probes.append(1)
            return (self.clock.t >= 180), "HTTP Error 503: Service Unavailable"
        i = FakeInst(lambda *a: (0, ""))
        with mock.patch.object(dlwait, "default_route", return_value=True):
            self.assertEqual(PU.default_route_wait(i, probe)[0], True)
        self.assertGreaterEqual(self.clock.t, 180)
        self.clock.t = 0
        with mock.patch.object(dlwait, "default_route", return_value=False), mock.patch.object(dlwait, "ROUTE_GRACE_S", 50):
            ok, why = PU.default_route_wait(i, lambda: (False, "Network is unreachable"))
        self.assertFalse(ok)          # no network configured at all: the supported offline install
        self.assertLess(self.clock.t, 400)


class KernelPreflightPatience(Base):
    def test_default_wait_goes_on_while_a_route_exists(self):
        calls = []

        def fetch(uri):
            calls.append(uri)
            if len(calls) < 6:
                raise OSError("HTTP Error 503")
            return "CPV: sys-kernel/gentoo-kernel-6.18.64_p1\n"
        with mock.patch.object(dlwait, "default_route", return_value=True), mock.patch.object(MP.time, "sleep", lambda s: None), \
                mock.patch.object(MP.time, "time", side_effect=self._ticker()):
            idx, err = MP._wait_index("https://b/amd64/t2", 10, lambda s: None, fetch, patient=True, log=self.logs.append)
        self.assertIn("gentoo-kernel", idx)
        self.assertTrue([l for l in self.logs if l.startswith("DOWNLOAD-WAIT")])

    def _ticker(self):
        t = [0]

        def tick():
            t[0] += 7
            return t[0]
        return tick


class Deferral(unittest.TestCase):
    """an install whose packages are all on the image does not download now: the installed system does it, and the installer says so"""

    def test_everything_on_the_image_means_no_download_at_install(self):
        import json as _json

        class Rec(E.Sys):
            def __init__(s, *a, **k):
                super().__init__(*a, **k)
                s.cmds = []

            def run(s, cmd, check=True, capture=False, env=None):
                s.cmds.append(list(cmd))
                return "" if capture else 0          # portageq has_version: 0 = installed
        with tempfile.TemporaryDirectory() as st, tempfile.TemporaryDirectory() as b:
            hook = os.path.join(st, "45-hook")
            mp = {"schema": 1, "machine": {"hostname": "box1", "edition": "server"}, "software": {"packages": ["app-editors/vim"]}}
            with mock.patch.object(E, "STATE", st), mock.patch.object(E, "GEN_DIR", st + "/generations"), mock.patch.object(E, "DEFERRED_HOOK", hook):
                sy = Rec(b, log=lambda *_: None)
                with mock.patch.object(E, "ensure_dirs", lambda *a, **k: os.makedirs(a[0], exist_ok=True)), \
                        mock.patch.object(E, "next_generation", return_value=(1, {})):
                    rec = E.apply(mp, [], sy, install=True, sync=True)
                self.assertTrue(rec.get("deferred"))
                flat = [c[0] for c in sy.cmds]
                self.assertNotIn("emerge-webrsync", flat)
                self.assertFalse([c for c in sy.cmds if c[:1] == ["emerge"] and "--deselect" not in c])
                self.assertTrue(os.path.exists(st + "/deferred.json"))
                self.assertIn("horcrux-profile apply", open(hook).read())
                self.assertTrue(os.access(hook, os.X_OK))
                with mock.patch.object(E, "load_json", return_value={}):
                    pass
                E.clear_deferred()
                self.assertFalse(os.path.exists(st + "/deferred.json"))

    def test_a_missing_package_is_not_deferred(self):
        class Rec(E.Sys):
            def run(s, cmd, check=True, capture=False, env=None):
                return 1 if cmd[:2] == ["portageq", "has_version"] else 0
        self.assertFalse(E.can_defer(Rec(None, log=lambda *_: None), [], ["app-editors/vim"]))
        self.assertFalse(E.can_defer(Rec(None, log=lambda *_: None), [], ["@set"]))
        lay = {"kernel": {"packages": ["sys-kernel/gentoo-kernel"]}}
        self.assertFalse(E.can_defer(Rec(None, log=lambda *_: None), [lay], []))

    def test_the_end_of_the_install_says_so(self):
        rows = PU.done_rows({"_profile_deferred": True})
        self.assertEqual(rows[0][0], "Machine profile")
        self.assertIn("at its first start", rows[0][1])


class Resume(unittest.TestCase):
    class Inst:
        def __init__(s, fs="ext4", luks=False, zfs=False):
            s.c = {"fs": fs, "disks": ["/dev/vdz"], "hostname": "h", "root_password": "a", "root_hash": "x"}
            s.target = tempfile.mkdtemp(prefix="resume-test-")
            s.logs = []
            s._luks, s._zfs = luks, zfs

        def luks(s): return s._luks
        def zfs(s): return s._zfs
        def log(s, l): s.logs.append(l)

    def test_fingerprint_ignores_secrets_and_follows_the_rest(self):
        a = self.Inst().c
        b = dict(a, root_password="other", root_hash="y")
        self.assertEqual(resume.fingerprint(a, "x"), resume.fingerprint(b, "x"))
        self.assertNotEqual(resume.fingerprint(a, "x"), resume.fingerprint(dict(a, hostname="other"), "x"))
        self.assertNotEqual(resume.fingerprint(a, "x"), resume.fingerprint(a, "y"))

    def test_only_plain_filesystems_resume(self):
        self.assertTrue(resume.eligible(self.Inst("ext4")))
        self.assertTrue(resume.eligible(self.Inst("xfs")))
        self.assertFalse(resume.eligible(self.Inst("xfs", luks=True)))
        self.assertFalse(resume.eligible(self.Inst("zfs", zfs=True)))

    def test_journal_roundtrip_and_refusals(self):
        i = self.Inst()
        i.layout = lambda d: {4: "/dev/vdz4"}
        with mock.patch.object(resume, "image_build", return_value="x"):
            resume.save(i, ["disk", "extract", "keymap"])
        path = os.path.join(i.target, resume.JOURNAL_REL)
        self.assertTrue(os.path.exists(path))

        def sh_factory(journal_dir):
            def sh(cmd):
                if cmd[0] == "mount":
                    os.makedirs(resume.SCRATCH, exist_ok=True)
                    # the "mounted" root is the journal's own tree
                    if os.path.lexists(resume.SCRATCH) and not os.path.islink(resume.SCRATCH):
                        os.rmdir(resume.SCRATCH)
                    os.symlink(journal_dir, resume.SCRATCH)
                if cmd[0] == "umount":
                    os.unlink(resume.SCRATCH)
                return 0
            return sh
        from liveinst import incomplete
        with mock.patch.object(incomplete, "is_interrupted", return_value=True), mock.patch.object(resume, "image_build", return_value="x"), \
                mock.patch.object(resume, "SCRATCH", os.path.join(i.target, "scratch")):
            rec = resume.find(i, sh=sh_factory(i.target))
            self.assertEqual(rec["done"], ["disk", "extract", "keymap"])
            i.c["hostname"] = "changed"
            self.assertIsNone(resume.find(i, sh=sh_factory(i.target)))
            self.assertTrue([l for l in i.logs if "starts from scratch" in l])
        with mock.patch.object(incomplete, "is_interrupted", return_value=False):
            self.assertIsNone(resume.find(i, sh=sh_factory(i.target)))        # a disk that does not carry our notice is never continued


class SharedWithPatronus(unittest.TestCase):
    def test_the_retrying_code_is_in_the_common_tree(self):
        here = os.path.join(HERE, "..")
        for f in ("overlay/usr/lib/live-installer/horcrux_profile.py", "overlay/usr/lib/live-installer/liveinst/dlwait.py",
                  "overlay/usr/lib/live-installer/liveinst/resume.py"):
            self.assertTrue(os.path.exists(os.path.join(here, f)), f)


if __name__ == "__main__":
    unittest.main()

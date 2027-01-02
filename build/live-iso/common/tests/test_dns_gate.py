"""The DNS/DNSSEC gate run after the restart of an installed Patronus (qemu-test.py DNS_GATE): a client-style query with the DO bit to the router's
resolver; AD in the answer is the validation. Proven here against a fake UDP resolver, so the verdict logic needs no VM."""
import importlib.util
import os
import socket
import struct
import subprocess
import sys
import threading
import unittest

COMMON = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, COMMON)


def gate_source():
    sp = importlib.util.spec_from_file_location("qt_dns", os.path.join(COMMON, "qemu-test.py"))
    m = importlib.util.module_from_spec(sp)
    sp.loader.exec_module(m)
    return m.DNS_GATE


class FakeResolver:
    def __init__(self, ad, rcode=0, answers=1):
        self.flags = 0x8180 | (0x20 if ad else 0) | rcode
        self.answers = answers
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind(("127.0.0.1", 0))
        self.sock.settimeout(0.2)
        self.port = self.sock.getsockname()[1]
        self.stop = False
        self.t = threading.Thread(target=self.run, daemon=True)
        self.t.start()

    def run(self):
        while not self.stop:
            try:
                q, a = self.sock.recvfrom(4096)
            except OSError:
                continue
            self.sock.sendto(q[:2] + struct.pack(">HHHHH", self.flags, 1, self.answers, 0, 0) + q[12:], a)

    def close(self):
        self.stop = True
        self.t.join()
        self.sock.close()


def run_gate(port, **env):
    e = dict(os.environ, UNBOUND_GATE_PORT=str(port), UNBOUND_GATE_SERVERS="127.0.0.1", UNBOUND_GATE_SECONDS="3")
    e.update(env)
    return subprocess.run([sys.executable, "-I", "-c", gate_source()], capture_output=True, text=True, env=e, timeout=60).stdout


class DnsGate(unittest.TestCase):
    def test_validated_answer_is_green(self):
        r = FakeResolver(ad=True)
        self.addCleanup(r.close)
        out = run_gate(r.port, UNBOUND_GATE_RUNNING="1", UNBOUND_GATE_CONF="auto-trust-anchor-file /var/lib/unbound/root.key")
        self.assertIn("DNS-ANSWER-OK", out)
        self.assertIn("DNSSEC-AD-OK", out)

    def test_answer_without_the_ad_flag_is_not_validation(self):
        r = FakeResolver(ad=False)
        self.addCleanup(r.close)
        out = run_gate(r.port, UNBOUND_GATE_RUNNING="1", UNBOUND_GATE_CONF="auto-trust-anchor-file /var/lib/unbound/root.key")
        self.assertIn("DNS-ANSWER-OK", out)
        self.assertIn("DNSSEC-NO-AD", out)
        self.assertNotIn("DNSSEC-AD-OK", out)

    def test_servfail_is_no_answer(self):
        r = FakeResolver(ad=False, rcode=2, answers=0)
        self.addCleanup(r.close)
        out = run_gate(r.port, UNBOUND_GATE_RUNNING="1", UNBOUND_GATE_CONF="auto-trust-anchor-file /var/lib/unbound/root.key")
        self.assertIn("DNS-NO-ANSWER", out)
        self.assertNotIn("DNS-ANSWER-OK", out)

    def test_nothing_listening_is_no_answer(self):
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
        s.close()
        out = run_gate(port, UNBOUND_GATE_RUNNING="1", UNBOUND_GATE_CONF="auto-trust-anchor-file /x")
        self.assertIn("DNS-NO-ANSWER", out)

    def test_dnssec_off_in_the_config_is_said(self):
        r = FakeResolver(ad=False)
        self.addCleanup(r.close)
        out = run_gate(r.port, UNBOUND_GATE_RUNNING="1", UNBOUND_GATE_CONF="")
        self.assertIn("DNS-ANSWER-OK", out)
        self.assertIn("DNSSEC-OFF", out)

    def test_a_resolver_that_is_not_running_is_said(self):
        out = run_gate(1, UNBOUND_GATE_RUNNING="0")
        self.assertIn("UNBOUND-NOT-RUNNING", out)

    def test_the_tightened_directory_is_asked_again_after_an_unbound_restart(self):
        src = open(os.path.join(COMMON, "qemu-test.py")).read()
        self.assertIn("chown root:unbound $d && chmod 0750 $d", src)
        self.assertIn('"VARDIR root:unbound:750" in o3', src)
        self.assertLess(src.index("TIGHTEN_UNBOUND_VAR, 200"), src.index("dns-answers-with-var-0750-after-unbound-restart"))

    def test_the_keep_marker_does_not_count_as_a_file_in_the_directory(self):
        # run 75515: keepdir leaves .keep_net-dns_unbound-0 in /etc/unbound/var; "empty" never held and the directory stayed 0770
        import tempfile
        src = open(os.path.join(COMMON, "qemu-test.py")).read()
        cond = "find $d -mindepth 1 ! -name '.keep*'"
        self.assertIn(cond, src)
        with tempfile.TemporaryDirectory() as d:
            open(os.path.join(d, ".keep_net-dns_unbound-0"), "w").close()
            r = subprocess.run(["sh", "-c", 'test -z "$(find %s -mindepth 1 ! -name \'.keep*\')" && echo TIGHTEN' % d], capture_output=True, text=True)
            self.assertIn("TIGHTEN", r.stdout)
            open(os.path.join(d, "root-anchors.txt"), "w").close()
            r = subprocess.run(["sh", "-c", 'test -z "$(find %s -mindepth 1 ! -name \'.keep*\')" && echo TIGHTEN' % d], capture_output=True, text=True)
            self.assertNotIn("TIGHTEN", r.stdout)

    def test_the_gate_runs_after_the_last_restart_of_patronus_only(self):
        src = open(os.path.join(COMMON, "qemu-test.py")).read()
        i = src.index("                if n == a.restarts:\n                    if a.project == \"patronus\":\n                        self.dns_gate()")
        self.assertLess(i, src.index("boot{n}-guest-reset"))


if __name__ == "__main__":
    unittest.main()

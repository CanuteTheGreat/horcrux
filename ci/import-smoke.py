"""Exercise the CLI binary against a recording HTTP stand-in (no hypervisor)."""

from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import threading

requests = []


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.do_POST()

    def do_POST(self):
        body = json.loads(
            self.rfile.read(int(self.headers.get("Content-Length", 0))) or b"{}"
        )
        requests.append((self.command, self.path, body))
        result = {"id": "vm1"}
        if self.path.endswith(("/libvirt", "/proxmox")):
            result = {"job": "j"}
        if self.path.endswith("/status"):
            result = {"state": "failed" if body.get("job") == "bad" else "done"}
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(result).encode())


def run(args, expected, code=0):
    before = len(requests)
    proc = subprocess.run(
        [sys.argv[1], "--server", url, "--output", "json", *args],
        capture_output=True,
        text=True,
        timeout=10,
    )
    assert proc.returncode == code, (args, proc.stderr)
    assert "test-secret" not in proc.stdout + proc.stderr
    assert [p for _, p, _ in requests[before:]] == expected, args
    if expected:
        json.loads(proc.stdout)


with HTTPServer(
    ("127.0.0.1", 0), Handler
) as server, tempfile.TemporaryDirectory() as directory:
    url = f"http://127.0.0.1:{server.server_port}"
    threading.Thread(target=server.serve_forever, daemon=True).start()
    password = Path(directory) / "password"
    password.write_text("test-secret\n")
    base = "/api/vms/import/"
    for group, route, source, select in [
        ("proxmox", "/api/import/proxmox", ["--dir", "/pve"], ["--guest", "42"]),
        ("ova", base + "ovf", ["--source", "/a.ova"], []),
        (
            "esxi",
            base + "esxi",
            ["--host", "host", "--username", "root", "--password-file", str(password)],
            ["--datastore", "data", "--folder", "vm"],
        ),
        ("libvirt", base + "libvirt", [], ["--domain", "vm"]),
        ("image", base + "image", ["--source", "/a.raw"], []),
        ("hyperv", base + "image", ["--source", "/export"], []),
    ]:
        prefix = ["import", group]
        disk = group in ("image", "hyperv")
        job = group in ("proxmox", "libvirt")
        preview = route + ("/plan" if group == "proxmox" else "/preview")
        run(
            prefix + ["list"] + source,
            [route + "/list" if group in ("esxi", "libvirt") else preview],
        )
        run(prefix + ["plan"] + source + select, [preview])
        if group == "esxi":
            assert requests[-1][2]["password"] == "test-secret"
            run(prefix + ["list", "--host", "host", "--password", "forbidden"], [], 2)
        if disk:
            assert requests[-1][2]["hyperv"] == (group == "hyperv")
            run(prefix + ["run"] + source + ["--id", "vm1"], [], 2)
            select = ["--id", "vm1", "--replace-disk"]
        run(
            prefix + ["run"] + source + select,
            ["/api/vms/vm1/import-disk" if disk else route]
            + ([route + "/status"] if job else []),
        )
        run(prefix + ["status", "vm1"], [route + "/status" if job else "/api/vms/vm1"])
        if job:
            run(prefix + ["status", "bad"], [route + "/status"], 1)
            run(prefix + ["run", "--no-wait"] + source + select, [route])
        if group in ("proxmox", "ova", "libvirt"):
            run(prefix + ["cleanup", "vm1"], [base + "cleanup/preview"])
            run(prefix + ["cleanup", "vm1", "--confirm"], [base + "cleanup"])
            assert requests[-1][2]["confirm"] is True
    for view, endpoint in {
        "interfaces": "system/network/interfaces",
        "dns": "system/network/dns",
        "ntp": "system/time/ntp",
        "health": "system/health",
        "services": "system/services",
        "isos": "storage/isos",
        "ipsets": "firewall/ipsets",
        "aliases": "firewall/aliases",
        "firewall": "firewall/options",
        "firewall-log": "firewall/log",
    }.items():
        run(["inspect", view], ["/api/" + endpoint])
        assert requests[-1][0] == "GET"
    server.shutdown()
print("six import sources and ten inspection actions passed")

#!/usr/bin/env python3
"""Real Linux sandbox lifecycle, dataplane and headless browser test.

Run in a throwaway KVM test container with CAP_NET_ADMIN, IPv4 forwarding,
QEMU's D-Bus display, iproute2, nft, FFmpeg, Playwright Chromium, the API
binary and the qcow2 produced by tools/sandbox/build-debian-xfce.sh.
Usage: sandbox_e2e.py API_BINARY GOLDEN_QCOW2
"""
import hashlib
import json
import os
from pathlib import Path
import socket
import sqlite3
import ssl
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

from playwright.sync_api import sync_playwright
# --- hx_goto begin (identical in every test that starts a VM before its first page; source and check: hx_goto.py) ---
def _hx_goto_retry():
    """Chromium aborts a load with net::ERR_NETWORK_CHANGED when the host's network moves (a VM just started adds a tap):
    ask again, 4 tries 1.5 s apart, for exactly that error (run 66984). Any other error is raised at once."""
    from playwright.sync_api import Page
    if getattr(Page.goto, "_hx_retry", False):
        return
    orig = Page.goto

    def goto(self, *a, **kw):
        for i in range(4):
            try:
                return orig(self, *a, **kw)
            except Exception as e:
                if "net::ERR_NETWORK_CHANGED" not in str(e) or i == 3:
                    raise
                print(f"[goto] net::ERR_NETWORK_CHANGED, again ({i + 1}/3)", flush=True)
                time.sleep(1.5)
    goto._hx_retry = True
    Page.goto = goto


_hx_goto_retry()
# --- hx_goto end ---

from hx_qga import call as qga, run as qga_run

PORT = int(os.environ.get("HX_SANDBOX_TEST_PORT", 18006))
BASE = f"https://127.0.0.1:{PORT}"
TLS = ssl._create_unverified_context()
ADMIN_PASSWORD = "sandbox-throwaway-admin"
VIEWER_PASSWORD = "sandbox-throwaway-user"
PUBLIC = "203.0.113.42"
PRIVATE = "10.77.0.42"
MANAGEMENT = "203.0.113.43"


def check(cond, what):
    if not cond:
        raise AssertionError(what)
    print("ok -", what, flush=True)


def call(method, path, body=None, token=None, expected=(200, 201, 202, 204)):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(BASE + "/api" + path, method=method, headers=headers,
                                 data=None if body is None else json.dumps(body).encode())
    try:
        with urllib.request.urlopen(req, context=TLS, timeout=600) as res:
            code, raw = res.status, res.read()
    except urllib.error.HTTPError as err:
        code, raw = err.code, err.read()
    if code not in expected:
        raise AssertionError(f"{method} {path}: {code} {raw[:700]!r}")
    if not raw or code >= 400:
        return None
    return json.loads(raw) if "application/json" in res.headers.get("Content-Type", "") else raw.decode()


def wait(fn, secs=90):
    end = time.monotonic() + secs
    last = None
    while time.monotonic() < end:
        try:
            value = fn()
            if value:
                return value
        except (OSError, RuntimeError, TimeoutError) as err:
            last = str(err)
        time.sleep(0.5)
    raise AssertionError(f"timed out waiting for {fn}: {last}")


def run(*cmd):
    return subprocess.check_output(cmd, text=True).strip()


def login(name, password):
    return call("POST", "/auth/login", {"username": name, "password": password})["ticket"]


def network_target():
    # Both test addresses live on the same target. Their routes have the
    # same next-hop and the same HTTP service answers on both.
    run("ip", "netns", "add", "hxs-target")
    run("ip", "link", "add", "hxs-test-link", "type", "veth", "peer", "name", "target", "netns", "hxs-target")
    run("ip", "addr", "add", "10.77.0.1/30", "dev", "hxs-test-link")
    run("ip", "link", "set", "hxs-test-link", "up")
    run("ip", "-n", "hxs-target", "addr", "add", "10.77.0.2/30", "dev", "target")
    run("ip", "-n", "hxs-target", "link", "set", "target", "up")
    for address in (PUBLIC, PRIVATE):
        run("ip", "-n", "hxs-target", "addr", "add", address + "/32", "dev", "target")
        run("ip", "route", "add", address + "/32", "via", "10.77.0.2")
    run("ip", "-n", "hxs-target", "route", "add", "default", "via", "10.77.0.1")
    target = subprocess.Popen(["ip", "netns", "exec", "hxs-target", sys.executable, "-m", "http.server", "8080"],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for address in (PUBLIC, PRIVATE):
        wait(lambda: urllib.request.urlopen(f"http://{address}:8080", timeout=2).status == 200)
    return target


def management_target():
    run("ip", "addr", "add", MANAGEMENT + "/32", "dev", "lo")
    target = subprocess.Popen([sys.executable, "-m", "http.server", "8080", "--bind", MANAGEMENT],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    wait(lambda: urllib.request.urlopen(f"http://{MANAGEMENT}:8080", timeout=2).status == 200)
    return target


def exercise(bin_path, image, root):
    env = dict(os.environ, HORCRUX_DATA_DIR=str(root), HORCRUX_VM_STORAGE=str(root / "vms"),
               HORCRUX_DATABASE_URL=f"sqlite://{root}/db", HORCRUX_SSL_DIR=str(root / "ssl"),
               HORCRUX_HOST="127.0.0.1", HORCRUX_PORT=str(PORT), HORCRUX_HTTP_REDIRECT_PORT="0",
               HORCRUX_CONSOLE_SETTINGS=str(root / "console.json"), ADMIN_PASSWORD=ADMIN_PASSWORD,
               RATE_LIMIT_MAX_REQUESTS="100000", AUTH_RATE_LIMIT_MAX_REQUESTS="100000",
               HORCRUX_BOOT_ID_FILE=str(root / "bootid"))
    (root / "bootid").write_text("first")
    (root / "images").mkdir()
    golden = root / "images" / "golden.qcow2"
    run("cp", "--sparse=always", image, str(golden))
    share = root / "share"
    share.mkdir()
    (share / "readme").write_text("host-only write")
    log = (root / "api.log").open("w")
    process = subprocess.Popen([bin_path], env=env, stdout=log, stderr=subprocess.STDOUT)

    def admin(method, path, body=None, expected=(200, 201, 202, 204)):
        return call(method, path, body, token, expected)

    def disk(session):
        name = session["id"]
        return root / "vms" / "sandbox" / name / (name + ".qcow2")

    def guest(session, command):
        sock = disk(session).with_suffix(".qga.sock")
        return qga_run(str(sock), "/bin/sh", ["-c", command], timeout=20)

    def ready(session):
        return wait(lambda: guest(session, "pgrep -x xfce4-session")[0] == 0, 180)

    def gone(session):
        ident = session["id"]
        with sqlite3.connect(root / "db") as db:
            exists = db.execute("SELECT 1 FROM vms WHERE id=?", (ident,)).fetchone()
            row = db.execute("SELECT 1 FROM config_objects WHERE kind='sandbox_session' AND id=?", (ident,)).fetchone()
        return not any((exists, row, disk(session).parent.exists(),
                        Path(f"/run/netns/{ident}").exists(),
                        Path(f"/etc/netns/{ident}").exists(),
                        Path(f"/run/horcrux-vm-{ident}.pid").exists(),
                        ident in run("nft", "list", "tables")))

    try:
        wait(lambda: call("GET", "/health") is not None)
        token = login("admin", ADMIN_PASSWORD)
        admin("POST", "/vms", {"id": "golden", "name": "Sandbox Golden", "hypervisor": "qemu",
                                "cpus": 2, "memory": 1024, "disk_size": 4, "architecture": "x86_64",
                                "status": "stopped", "display": {"protocol": "none"},
                                "hardware": {"guest_agent": True, "adv": {"vmgenid": "auto"}}})
        vm = admin("POST", "/vms/golden/import-disk", {"source": str(golden)})
        base_disk = Path(vm["disks"][0]["path"])
        base_sock = str(base_disk.with_suffix(".qga.sock"))
        admin("POST", "/vms/golden/start")
        wait(lambda: qga_run(base_sock, "/usr/bin/pgrep", ["-x", "xfce4-session"])[0] == 0, 180)
        check(qga_run(base_sock, "/bin/sh", ["-c", "echo warm >/run/hx-warm; sync"])[0] == 0,
              "XFCE is running on the golden image")
        policy = admin("GET", "/nodes/guest-power")["node"]
        policy["save_encryption"] = "allow_unencrypted"
        admin("PUT", "/nodes/guest-power", policy)
        saved = admin("POST", "/vms/golden/save-state")
        check(Path(saved["state_file"]).is_file(), "golden running state saved")
        admin("PUT", "/sandbox/settings", {"base": "golden", "allow_full_network": True,
              "shares": {"fixtures": str(share)}, "presets": {"offline": {"network": "off"}}})
        admin("POST", "/vms/golden/start", expected=(409,))
        before = hashlib.file_digest(base_disk.open("rb"), "sha256").hexdigest()

        admin("POST", "/roles", {"name": "SandboxUser", "description": "Disposable desktop",
                                 "privileges": ["VM.Sandbox"]})
        for user in ("sandboxer", "other"):
            admin("POST", "/users", {"username": user, "password": VIEWER_PASSWORD,
                                    "email": f"{user}@example.test"})
            admin("POST", "/acl", {"path": "/vms", "role": "SandboxUser",
                                  "subject_type": "user", "subject": user})
        owner, other = (login(user, VIEWER_PASSWORD) for user in ("sandboxer", "other"))
        a = call("POST", "/sandbox", {"options": {"startup_command": "touch /root/launch-a"}}, owner)
        b = admin("POST", "/sandbox", {"preset": "offline", "options": {"clipboard": True}})
        check(a["resumed"] and b["resumed"], f"warm launches in {a['start_ms']} ms and {b['start_ms']} ms")
        check(a["options"]["network"] == "internet-only" and not a["options"]["clipboard"],
              "default uses internet-only and disables clipboard")
        check(a["id"] != b["id"] and ready(a) and ready(b), "two separate desktops run together")
        wait(lambda: guest(a, "test -e /root/launch-a")[0] == 0)
        check(guest(a, "test -f /run/hx-warm")[0] == 0 and
              guest(b, "test ! -e /root/launch-a")[0] == 0, "RAM is resumed and guest writes are isolated")

        info = json.loads(run("qemu-img", "info", "-U", "--output=json", str(disk(a))))
        check(info["full-backing-filename"] == str(base_disk), "sandbox boots from a qcow2 overlay")
        call("GET", a["console_url"].removeprefix("/api"), token=other, expected=(404,))
        check(call("GET", "/sandbox", token=other) == [], "one sandbox user cannot see another's guest")
        call("POST", "/sandbox", {}, expected=(401,))
        call("POST", "/sandbox/" + a["id"] + "/keep", token=owner, expected=(403,))

        def curl_in(session, address):
            return guest(session, f"curl -fsS -o /dev/null --connect-timeout 3 http://{address}:8080")[0]
        wait(lambda: curl_in(a, PUBLIC) == 0)
        check(curl_in(a, PRIVATE) != 0 and curl_in(a, MANAGEMENT) != 0 and curl_in(b, PUBLIC) != 0,
              "internet-only reaches the routed target and blocks LAN and node addresses; off has no route")
        full = admin("POST", "/sandbox", {"options": {"network": "full"}})
        wait(lambda: curl_in(full, PRIVATE) == 0)
        check(True, "full mode can reach the same LAN service")
        admin("DELETE", f"/sandbox/{full['id']}")
        check(wait(lambda: gone(full)), "stop removes the VM record, link, nft table and files")

        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(headless=True, args=["--no-sandbox"])
            ctx = browser.new_context(ignore_https_errors=True)
            response = ctx.request.post(BASE + "/api/auth/login",
                                        data={"username": "sandboxer", "password": VIEWER_PASSWORD})
            check(response.ok, "browser authenticated as sandbox owner")
            page = ctx.new_page()
            page.goto(BASE + a["console_url"])
            page.wait_for_function("window.hxc?.framesDecoded > 3 || window.hxc?.state === 'failed'", timeout=120000)
            check(page.evaluate("window.hxc.framesDecoded") > 3,
                  f"headless browser receives desktop frames ({page.evaluate('window.hxc.lastError')})")
            check(page.evaluate("window.hxc.hello.clipboard") is False, "sandbox console denies clipboard by default")
            page.close()
            check(wait(lambda: gone(a)), "closing the console destroys its sandbox")

            console = browser.new_context(ignore_https_errors=True)
            response = console.request.post(BASE + "/api/auth/login",
                                            data={"username": "admin", "password": ADMIN_PASSWORD})
            check(response.ok, "browser authenticated for Keep")
            page = console.new_page()
            if os.environ.get("HORCRUX_UI_DIR"):
                # The UI's own login keeps the session ticket in localStorage and sends it as a
                # Bearer token, which needs no CSRF token (34c275cd: cookie-only POSTs now do).
                # A login made through the request API leaves only the cookie, so every UI POST
                # was refused 403 'missing or invalid X-CSRF-Token'. Seed what the UI login stores.
                ticket = response.json()["ticket"]
                console.add_init_script(
                    f"localStorage.setItem('horcrux_auth_token', {json.dumps(ticket)})")
                page.goto(BASE + "/vms")
                net = []
                page.on("requestfailed", lambda r: net.append(f"FAILED {r.method} {r.url} {r.failure}"))
                page.on("response", lambda r: net.append(f"{r.status} {r.request.method} {r.url}")
                        if r.request.method != "GET" else None)
                page.on("console", lambda m: net.append(f"console.{m.type}: {m.text[:200]}"))

                # The browser runs on the node under test and the launch builds the sandbox's
                # veth link and address while the POST is in flight. Chromium treats any host
                # address change as a network change and aborts in-flight fetches with
                # net::ERR_NETWORK_CHANGED, so the UI saw "Failed to fetch" for a launch that
                # had succeeded (CI run 14266). Send that one request through Playwright's own
                # HTTP client: the page, click, fetch and navigation are unchanged.
                def launch_request(route):
                    if route.request.method == "POST":
                        route.fulfill(response=route.fetch(timeout=120000))
                    else:
                        route.continue_()
                page.route("**/api/sandbox", launch_request)
                page.get_by_role("button", name="Sandbox", exact=True).click(timeout=90000)
                # Resolve on commit, not load, and say what the page showed if it never navigated
                # (run 14192: the launch POST reached the server and started the VM, yet the wait
                # timed out with no clue whether the UI errored, never navigated, or just never fired load).
                try:
                    page.wait_for_url("**/api/sandbox/*/console", timeout=90000, wait_until="commit")
                except Exception as exc:
                    alert = page.locator("[role=alert]").all_inner_texts()
                    raise AssertionError(f"one click did not open the desktop: url={page.url} alert={alert} "
                                         f"sandboxes={[s['id'] for s in admin('GET', '/sandbox')]} net={net[-12:]}") from exc
                ui_session = next(s for s in admin("GET", "/sandbox")
                                  if BASE + s["console_url"] == page.url)
                page.wait_for_function("window.hxc?.framesDecoded > 3", timeout=120000)
                page.close()
                check(wait(lambda: gone(ui_session)), "one click opens the desktop from the VM list")
                page = console.new_page()
            page.goto(BASE + b["console_url"])
            # A disposable desktop is destroyed when its console closes, so the console cannot be
            # reconnected to wait for the guest tools: the session re-sends its hello when the
            # guest announces clipboard support late, and the page must pick that up.
            deadline = time.monotonic() + 120
            while True:
                # An idle desktop encodes few frames: wiggle the pointer so some arrive.
                for step in range(40):
                    page.mouse.move(300 + step * 5, 300 + step * 3)
                    if page.evaluate("window.hxc?.framesDecoded > 3 || window.hxc?.state === 'failed'"):
                        break
                    time.sleep(0.5)
                if (page.evaluate("window.hxc?.framesDecoded") > 3 and
                        page.evaluate("window.hxc?.hello?.clipboard") is True):
                    break
                if time.monotonic() >= deadline:
                    raise AssertionError(
                      f"console of the clipboard sandbox streams frames with clipboard "
                      f"({page.evaluate('window.hxc?.lastError')}, {page.evaluate('JSON.stringify(window.hxc?.hello)')[:200]})")
                time.sleep(1)
            check(True, "console of the clipboard sandbox streams frames with clipboard")
            clip = "runuser -u sandbox -- env DISPLAY=:0 XAUTHORITY=/home/sandbox/.Xauthority xclip -selection clipboard -o"
            page.evaluate("window.hxc.sendClipboard('sandbox clipboard works')")
            wait(lambda: guest(b, clip)[1].strip() == "sandbox clipboard works")
            check(True, "enabled clipboard reaches the XFCE user's selection")
            check(guest(b, "echo retained >/root/keep-check; sync")[0] == 0, "wrote into the kept sandbox")
            with page.expect_response(lambda r: r.url.endswith("/keep"), timeout=120000) as response:
                page.get_by_role("button", name="Keep this sandbox").click()
            check(response.value.ok, "Keep succeeds from the browser console")
            kept = response.value.json()
            page.get_by_role("button", name="Saved as a VM").wait_for()
            page.close()
            browser.close()

        info = json.loads(run("qemu-img", "info", "-U", "--output=json", str(disk(b))))
        check(kept["id"] == b["id"] and "backing-filename" not in info and
              guest(b, "grep -qx retained /root/keep-check")[0] == 0,
              "Keep preserves the running guest and flattens its disk")

        started = time.monotonic()
        cold = admin("POST", "/sandbox", {"options": {"network": "off", "share": "fixtures", "memory_mb": 1280}})
        check(not cold["resumed"] and ready(cold),
              f"custom hardware cold boot: {cold['start_ms']} ms to QEMU, {time.monotonic() - started:.1f} s to XFCE")
        check(guest(cold, "grep -qx 'host-only write' /mnt/sandbox/readme")[0] == 0,
              "the golden image makes the share available at /mnt/sandbox")
        shared = guest(cold, "mkdir -p /tmp/share; umount /mnt/sandbox; mount -t 9p -o trans=virtio,version=9p2000.L,rw sandbox /tmp/share 2>&1; "
                             "echo mount=$?; cat /tmp/share/readme 2>&1; touch /tmp/share/escape 2>&1; echo touch=$?")
        check("host-only write" in shared[1] and "touch=0" not in shared[1],
              f"the guest can read the optional share and cannot write to it ({shared[1].strip()!r})")
        # Use a guest-initiated graceful shutdown so the API notices a QEMU exit.
        qga(str(disk(cold).with_suffix(".qga.sock")), "guest-exec",
            {"path": "/bin/systemctl", "arg": ["poweroff"]})
        check(wait(lambda: gone(cold)), "guest poweroff discards the sandbox")

        expiring = admin("POST", "/sandbox", {"options": {"network": "off", "time_limit_secs": 5}})
        check(wait(lambda: gone(expiring)), "time limit discards an unattended sandbox")
        orphan = admin("POST", "/sandbox", {"options": {"network": "internet-only"}})
        process.kill()
        process.wait(timeout=10)
        (root / "bootid").write_text("second")
        process = subprocess.Popen([bin_path], env=env, stdout=log, stderr=subprocess.STDOUT)
        wait(lambda: call("GET", "/health") is not None)
        token = login("admin", ADMIN_PASSWORD)
        check(wait(lambda: gone(orphan)), "startup reaps orphaned QEMU, overlay, records and network")
        check(guest(b, "grep -qx retained /root/keep-check")[0] == 0,
              "a kept VM survives manager restart")
        check(before == hashlib.file_digest(base_disk.open("rb"), "sha256").hexdigest()
              and Path(saved["state_file"]).is_file(), "golden disk and saved state survive all launches")
        admin("PUT", "/sandbox/settings", {"base": None})
        admin("DELETE", "/vms/golden/saved-state")
        admin("PUT", "/sandbox/settings", {"base": "golden"})
        cold = admin("POST", "/sandbox", {"options": {"network": "off"}})
        check(not cold["resumed"] and ready(cold) and guest(cold, "test ! -e /run/hx-warm")[0] == 0,
              "missing golden running state falls back to a clean cold boot")
        admin("DELETE", "/sandbox/" + cold["id"])
        admin("POST", f"/vms/{b['id']}/stop")
        admin("POST", f"/vms/{b['id']}/start")
        check(ready(b) and guest(b, "grep -qx retained /root/keep-check")[0] == 0,
              "the kept VM cold-boots independently with its guest data")
        admin("POST", f"/vms/{b['id']}/stop")
        admin("DELETE", f"/vms/{b['id']}")
    except BaseException:
        log.flush()
        print((root / "api.log").read_text()[-18000:], file=sys.stderr)
        raise
    finally:
        process.terminate()
        process.wait(timeout=20)
        # Close only QEMU processes created under this fixture's data dir,
        # including the ordinary base if setup failed before it was saved.
        for path in root.rglob("*.qmp.sock"):
            try:
                with socket.socket(socket.AF_UNIX) as qmp:
                    qmp.settimeout(3)
                    qmp.connect(str(path))
                    qmp.sendall(b'{"execute":"qmp_capabilities"}\n{"execute":"quit"}\n')
            except OSError:
                pass
        log.close()


def main():
    if len(sys.argv) != 3:
        raise SystemExit(__doc__)
    target = network_target()
    management = management_target()
    try:
        # Short prefix leaves room for QEMU's AF_UNIX socket suffixes.
        with tempfile.TemporaryDirectory(prefix="hs-") as root:
            exercise(str(Path(sys.argv[1]).resolve()), sys.argv[2], Path(root))
    finally:
        target.terminate()
        target.wait(timeout=10)
        management.terminate()
        management.wait(timeout=10)
        run("ip", "addr", "delete", MANAGEMENT + "/32", "dev", "lo")
        run("ip", "link", "delete", "hxs-test-link")
        run("ip", "netns", "delete", "hxs-target")


if __name__ == "__main__":
    main()

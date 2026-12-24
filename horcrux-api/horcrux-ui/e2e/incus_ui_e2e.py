#!/usr/bin/env python3
"""Browser E2E of the LXD/Incus consoles against a real horcrux-api + Incus.

The API and this build's UI run in a privileged Incus sibling sharing this
job's network namespace (horcrux-api/tests/incus_e2e.sh serve). Everything
is done the way a user does it in the browser.

MODE=ct: create an Incus container from the Create Container form, start it,
         open its Console from the list (log in on /dev/console, run a
         command) and its Terminal (exec PTY, run a command).
MODE=vm: (KVM runner) an Incus VM's console page offers Serial + SPICE but
         no VNC; log in on the serial console and run a command; SPICE shows
         the relay endpoint and downloads a working .vv file.
No page may tell the user to use a CLI console.
"""
import json
import os
import re
import ssl
import subprocess
import time
import urllib.error
import urllib.request

from playwright.sync_api import sync_playwright
from e2e_timing import expect  # scales every time limit by this host's measured speed (e2e_timing.py)

BASE = os.environ.get("BASE_URL", "https://127.0.0.1:8008")
# The API serves HTTPS from the node-local CA: trust that CA when given
# (HORCRUX_CA_FILE), otherwise accept the self-signed certificate.
_CA = os.environ.get("HORCRUX_CA_FILE")
SSL_CTX = ssl.create_default_context(cafile=_CA) if _CA else ssl._create_unverified_context()
MODE = os.environ.get("MODE", "ct")
# Runs a command inside the Incus sibling (fixtures only, e.g. passwd -d).
SIBLING_EXEC = os.environ.get("SIBLING_EXEC", "bash horcrux-api/tests/incus_e2e.sh exec")
CT = "e2e-incus-ct"
VM = "e2e-incus-vm"
CLI_HINT = re.compile(r"incus console|lxc console|use the console|--type=vga", re.I)
_TOKEN = []


def log(msg):
    print(f"[incus-ui-e2e:{MODE}] {msg}", flush=True)


def token():
    if not _TOKEN:
        r = urllib.request.Request(
            f"{BASE}/api/auth/login",
            data=json.dumps({"username": "admin", "password": "admin"}).encode(),
            headers={"Content-Type": "application/json"},
        )
        body = json.load(urllib.request.urlopen(r, timeout=30, context=SSL_CTX))
        _TOKEN.append(body.get("ticket") or body.get("token"))
    return _TOKEN[0]


def api(method, path, body=None, timeout=1200):
    r = urllib.request.Request(
        f"{BASE}/api{path}",
        data=None if body is None else json.dumps(body).encode(),
        method=method,
        headers={"Content-Type": "application/json", "Authorization": f"Bearer {token()}"},
    )
    try:
        with urllib.request.urlopen(r, timeout=timeout, context=SSL_CTX) as resp:
            text = resp.read().decode()
            return resp.status, (json.loads(text) if text else None)
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()


def sibling(cmd):
    p = subprocess.run(f"{SIBLING_EXEC} {cmd}", shell=True, capture_output=True, text=True)
    return p.returncode, p.stdout + p.stderr


def wait_for(fn, what, timeout=120):
    end = time.time() + timeout
    while time.time() < end:
        try:
            if fn():
                return True
        except AssertionError:
            pass
        time.sleep(3)
    raise AssertionError(f"timed out: {what}")


def no_cli_hint(page, where):
    text = page.locator("body").inner_text()
    m = CLI_HINT.search(text)
    assert not m, f"{where} tells the user to use a CLI: ...{text[max(0, m.start() - 80):m.end() + 80]}..."


def login(page):
    page.goto(f"{BASE}/login")
    page.locator("input[type=text], input:not([type])").first.fill("admin")
    page.locator("input[type=password]").fill("admin")
    page.locator("button[type=submit]").click()
    page.wait_for_url(f"{BASE}/")


def getty_login(page, inp, out, what):
    """Press Enter until a login prompt (or shell) shows, log in, run a command."""
    def prompt():
        inp.press("Enter")
        time.sleep(2)
        t = out.inner_text()
        return "login:" in t or re.search(r"#\s*$", t)
    wait_for(prompt, f"{what}: login prompt", 240)
    if out.inner_text().rstrip().endswith("login:"):
        inp.fill("root")
        inp.press("Enter")
        expect(out).to_contain_text("#", timeout=60000)
    inp.fill("echo ui-console-$((6*7))")
    inp.press("Enter")
    expect(out).to_contain_text("ui-console-42", timeout=60000)
    log(f"ok: {what}: logged in and ran a command from the browser")


def run_ct(page):
    api("DELETE", f"/containers/{CT}")
    page.goto(f"{BASE}/containers/create")
    page.fill("#ct-name", CT)
    page.locator("#ct-runtime").select_option("incus")
    page.fill("#ct-image", "alpine/3.22")
    page.locator("#ct-memory-custom").check()
    page.fill("#ct-memory-input", "256")
    page.locator("#ct-submit").click()
    page.wait_for_url(f"{BASE}/containers", timeout=600000)
    row = page.locator(f"tr[data-container-id='{CT}']")
    expect(row).to_contain_text("incus", timeout=30000)
    # Start is only enabled while the container is stopped ("Start after
    # creating" may already have started it).
    start = row.get_by_role("button", name="Start")
    if start.is_enabled():
        start.click()
    wait_for(lambda: sibling(f"incus exec {CT} -- cat /etc/alpine-release")[0] == 0, "container running")
    rc, out = sibling(f"incus exec {CT} -- passwd -d root")
    assert rc == 0, out
    log("ok: Incus container created from the form (alpine) and started")

    # Console from the list row
    page.goto(f"{BASE}/containers")
    row = page.locator(f"tr[data-container-id='{CT}']")
    row.locator("a.container-console").click()
    page.wait_for_url(re.compile(rf".*/containers/{CT}/console\?runtime=incus"))
    expect(page.locator("#console-runtime")).to_have_value("incus", timeout=30000)  # the wasm app may still say "Loading..." on a loaded host (run 59058)
    expect(page.get_by_text("● connected")).to_be_visible(timeout=30000)
    getty_login(page, page.locator("#console-input"), page.locator("#console-output"), "container console")
    no_cli_hint(page, "container console page")

    # Terminal (exec PTY)
    page.goto(f"{BASE}/containers/{CT}/exec?runtime=incus")
    expect(page.locator("#console-runtime")).to_have_value("incus", timeout=30000)  # the wasm app may still say "Loading..." on a loaded host (run 59058)
    page.locator("#console-connect").click()
    expect(page.get_by_text("● connected")).to_be_visible(timeout=30000)
    cmd = page.locator("#console-input")
    cmd.fill("echo ui-pty-$((6*7))")
    cmd.press("Enter")
    expect(page.locator("#console-output")).to_contain_text("ui-pty-42", timeout=60000)
    log("ok: container terminal round-trip from the browser")
    no_cli_hint(page, "container terminal page")

    # bash + readline (most images: Debian, Ubuntu, Arch, Gentoo, Fedora), typed
    # key by key after a pause, like a person. Busybox ash above is the easy
    # case; a shell that is "connected" but never answers must fail here.
    bash_ct = CT + "-bash"
    api("DELETE", f"/containers/{bash_ct}")
    sibling(f"incus delete -f {bash_ct}")
    st, body = api("POST", "/containers", {
        "id": bash_ct, "name": bash_ct, "runtime": "incus", "memory": 256, "cpus": 1,
        "rootfs": os.environ.get("CT_BASH_IMAGE", "debian/13"), "status": "stopped",
    })
    assert st == 200, (st, body)
    st, body = api("POST", f"/containers/{bash_ct}/start")
    assert st == 200, (st, body)
    wait_for(lambda: sibling(f"incus exec {bash_ct} -- sh -c 'command -v bash'")[0] == 0, "bash container running", 240)
    page.goto(f"{BASE}/containers/{bash_ct}/exec?runtime=incus")
    expect(page.locator("#console-runtime")).to_have_value("incus", timeout=30000)  # the wasm app may still say "Loading..." on a loaded host (run 59058)
    page.get_by_label("Command to run (default /bin/sh)").fill("/bin/bash")
    box = page.locator("#console-input")
    # Send before Connect keeps the line and says so (it used to swallow it).
    box.fill("echo not-sent")
    page.get_by_role("button", name="Send").click()
    expect(page.locator("#console-error")).to_contain_text("Not connected", timeout=10000)
    assert box.input_value() == "echo not-sent", "the unsent line was thrown away"
    box.fill("")
    page.locator("#console-connect").click()
    expect(page.get_by_text("● connected")).to_be_visible(timeout=30000)
    out = page.locator("#console-output")
    expect(out).to_contain_text(re.compile(r"[#$]"), timeout=30000)
    time.sleep(15)
    for i, (word, enter) in enumerate((("alpha", False), ("beta", True), ("gamma", False)), 1):
        box.click()
        box.press_sequentially(f"echo ui-bash-{word}-$((6*7)) && echo ran > /tmp/hx-{word}", delay=30)
        if enter:
            box.press("Enter")
        else:
            page.get_by_role("button", name="Send").click()
        expect(out).to_contain_text(f"ui-bash-{word}-42", timeout=30000)
        rc, got = sibling(f"incus exec {bash_ct} -- cat /tmp/hx-{word}")
        assert rc == 0 and got.strip() == "ran", f"{word}: the typed command did not run in the container: {got!r}"
        log(f"ok: bash terminal: typed command {i} ({word}) echoed in the page and ran in the container")
    api("POST", f"/containers/{bash_ct}/stop")
    api("DELETE", f"/containers/{bash_ct}")
    sibling(f"incus delete -f {bash_ct}")

    api("POST", f"/containers/{CT}/stop")
    api("DELETE", f"/containers/{CT}")


def run_vm(page):
    for v in (api("GET", "/vms")[1] or []):
        if isinstance(v, dict) and v.get("name") == VM:
            api("DELETE", f"/vms/{v['id']}")
    sibling(f"incus delete -f {VM}")
    # Create VM form: Incus hypervisor + an image other than the old
    # hardcoded default (ubuntu/22.04).
    page.goto(f"{BASE}/vms/create")
    page.locator(".form-group", has_text="VM Name").locator("input").fill(VM)
    page.locator("#vm-hypervisor").select_option("incus")
    for rid, val in (("vm-memory", "1024"), ("vm-disk", "10")):
        page.check(f"#{rid}-custom")
        page.fill(f"#{rid}-input", val)
    # The image field switches to LXD/Incus instance images.
    expect(page.locator("#vm-image")).to_have_attribute("placeholder", re.compile("debian/12"))
    page.fill("#vm-image", "ubuntu/24.04")
    page.locator("button[type=submit]").click()
    page.wait_for_url(re.compile(rf"{re.escape(BASE)}/vms/(?!create$)[^/]+$"), timeout=600000)
    vm = next(v for v in api("GET", "/vms")[1] if v["name"] == VM)
    vid = vm["id"]
    assert vm["hypervisor"] == "incus", vm
    st, body = api("POST", f"/vms/{vid}/start")
    assert st == 200, body
    wait_for(lambda: sibling(f"incus exec {VM} -- true")[0] == 0, "VM agent", 300)
    rc, rel = sibling(f"incus exec {VM} -- sh -c '. /etc/os-release; echo $VERSION_ID'")
    assert rc == 0 and "24.04" in rel.split(), f"VM runs the image chosen in the form (ubuntu 24.04), got {rel!r}"
    log("ok: Incus VM created from the Create VM form runs the chosen image (ubuntu 24.04)")
    rc, out = sibling(f"incus exec {VM} -- passwd -d root")
    assert rc == 0, out

    page.goto(f"{BASE}/vms/{vid}/console")
    sel = page.locator("#console-type")
    expect(sel).to_have_value("serial", timeout=30000)
    assert sel.locator("option[value='vnc']").count() == 0, "VNC offered for an Incus VM"
    assert sel.locator("option[value='spice']").count() == 1
    getty_login(page, page.locator(".serial-input"), page.locator("#serial-output"), "VM serial console")
    no_cli_hint(page, "VM serial console page")

    sel.select_option("spice")
    expect(page.locator("#spice-endpoint")).to_contain_text("SPICE is listening on", timeout=60000)
    with page.expect_download() as dl:
        page.locator("#spice-vv").click()
    vv = open(dl.value.path()).read()
    assert "type=spice" in vv and "password=" in vv and re.search(r"port=\d+", vv), vv
    log("ok: SPICE panel shows the relay and the .vv downloads")
    no_cli_hint(page, "VM SPICE console page")

    api("POST", f"/vms/{vid}/stop")
    api("DELETE", f"/vms/{vid}")


def main():
    errors = []
    with sync_playwright() as p:
        browser = p.chromium.launch()
        # TLS trust in the browser is covered by ui_e2e.py; here only the pages matter.
        page = browser.new_page(accept_downloads=True, ignore_https_errors=True)
        page.on("console", lambda m: m.type == "error" and errors.append(m.text))
        page.on("dialog", lambda d: d.accept())
        login(page)
        try:
            if MODE == "vm":
                run_vm(page)
            else:
                run_ct(page)
        except BaseException:
            print(f"[incus-ui-e2e:{MODE}] page at failure ({page.url}):\n" + page.locator("body").inner_text()[-3000:])
            print(f"[incus-ui-e2e:{MODE}] browser console errors: {errors[-10:]}")
            print(sibling("sh -c \"grep -v 'Failed to broadcast' /tmp/api.log | tail -40; incus list\"")[1])
            raise
        browser.close()
    log("PASS")


if __name__ == "__main__":
    main()

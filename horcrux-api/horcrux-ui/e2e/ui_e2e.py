#!/usr/bin/env python3
"""Browser end-to-end test of the Horcrux web UI against a real horcrux-api.

Runs in CI (`UI E2E` job in .forgejo/workflows/ci.yml): horcrux-api serves the
trunk-built UI on BASE_URL and talks to the host's real Docker daemon. Every
check drives the UI the way a user does (headless Chromium via Playwright)
and then verifies the effect independently with the docker CLI, so a button
that "does nothing" or a list that lies fails the run.

Covers the daily-QA findings:
  * "Create Container" button did nothing (no handler, no route)
  * containers page crashed on `missing field image`; Created showed N/A
  * dashboard "missing field cpu_usage"
  * events feed printed raw JSON blobs
  * stack services had no shared network / DNS; ports were dropped;
    removed stacks lingered until a manual refresh
  * /favicon.ico 404 on every page
  * Monitoring > Notifications and Metrics Explorer called routes that did
    not exist (a channel test must really reach a webhook receiver; the
    explorer must chart real samples)

It also covers access control end to end over HTTPS (the browser trusts the node's
local CA, so WebAuthn runs in a real secure context):
  * login page, authenticator-app (TOTP) enrollment from the Account
    Security page, then a login that asks for the code
  * security key enrollment and login with Chromium's virtual authenticator
  * permission grants, groups, realms and the certificate page
"""
import base64
import hashlib
import hmac
import http.server
import json
import os
import ssl
import struct
import re
import socket
import subprocess
import threading
import time
import urllib.error
import urllib.request

from playwright.sync_api import sync_playwright

import e2e_runner as runner
from e2e_timing import expect, scale_page, scaled_secs

BASE = os.environ.get("BASE_URL", "https://localhost:8006")
# Trust the node's local CA when given (CI), never skip verification silently.
_CA = os.environ.get("HORCRUX_CA_FILE")
SSL = ssl.create_default_context(cafile=_CA) if _CA else ssl._create_unverified_context()
TFA_USER = "e2e-tfa-user"
TFA_PASS = "e2e-tfa-pass-1"


def urlopen(req):
    return urllib.request.urlopen(req, context=SSL)


def totp_code(secret_b32, t=None):
    """RFC 6238 code (SHA1, 6 digits, 30 s) - what an authenticator app shows."""
    key = base64.b32decode(secret_b32 + "=" * (-len(secret_b32) % 8))
    counter = int((t or time.time()) // 30)
    h = hmac.new(key, struct.pack(">Q", counter), hashlib.sha1).digest()
    o = h[19] & 15
    return "%06d" % ((struct.unpack(">I", h[o:o + 4])[0] & 0x7FFFFFFF) % 1000000)
# These names live in the runner's SHARED docker daemon: several UI E2E jobs (main + feature
# branches) run on one host at once, so fixed names collided ("Conflict. The container name
# /e2e-ui-ct is already in use", main run 32010) and cleanup() removed the other job's
# containers. Suffix them per run/attempt/task (a local run falls back to the pid).
_RUN = "-".join(filter(None, (os.environ.get("GITHUB_RUN_ID"), os.environ.get("GITHUB_RUN_ATTEMPT")))) or str(os.getpid())
CT = f"e2e-ui-ct-{_RUN}"
STACK = f"e2e-ui-stack-{_RUN}"
EV_CT = f"e2e-ui-events-{_RUN}"
SDN_NET = "e2esdn0"
REP_VM = "e2e-rep-vm"
REP_CLONE = "e2e-rep-linked"
BK_VM = "e2e-bk-restored"
BK_JOB = "e2e-bk-job"
DISP_VM = "e2e-display-vm"
NOTIFY = "e2e-notify-hook"
NOTIFY_EDIT = "e2e-notify-edit"
NOTIFY_EDITED = "e2e-notify-edited"
ALERT_RULE = "e2e-alert-rule"
TPL_VM = "e2e-tpl-vm"
TPL_NAME = "e2e-tpl"
TPL_CLONE = "e2e-tpl-linked"
_TOKEN = []


def token():
    if not _TOKEN:
        req = urllib.request.Request(f"{BASE}/api/auth/login",
                                     data=json.dumps({"username": "admin", "password": "admin"}).encode(),
                                     headers={"Content-Type": "application/json"})
        _TOKEN.append(json.load(urlopen(req))["ticket"])
    return _TOKEN[0]


def _req(method, path, tok, body=None):
    data = json.dumps(body).encode() if body is not None else None
    r = urllib.request.Request(f"{BASE}{path}", data=data, method=method,
                               headers={"Authorization": f"Bearer {tok}", "Content-Type": "application/json"})
    try:
        with urlopen(r) as resp:
            raw = resp.read()
            return json.loads(raw) if raw else None
    except urllib.error.HTTPError as e:
        if method == "DELETE":
            return None
        raise AssertionError(f"{method} {path} -> {e.code}: {e.read()[:300]}")


def api_get(path, tok):
    return _req("GET", path, tok)


def api_post(path, tok, body):
    return _req("POST", path, tok, body)


def docker(*args, check=False):
    r = subprocess.run(["docker", *args], capture_output=True, text=True)
    if check and r.returncode != 0:
        raise AssertionError(f"docker {' '.join(args)} failed: {r.stderr}")
    return r


def docker_pull(image, tries=4):
    """`docker pull` with a retry for a registry that answers 5xx / times out (Docker Hub 502 Bad Gateway on the HEAD
    manifest request failed a whole part, run 276038). Only the external step is retried; an unknown image or a denied
    pull fails at once."""
    r = None
    for i in range(tries):
        r = docker("pull", "-q", image)
        if r.returncode == 0:
            return r
        err = r.stderr.lower()
        transient = any(t in err for t in ("502", "503", "504", "bad gateway", "timeout", "timed out", "tls handshake",
                                            "connection reset", "temporary failure", "eof", "service unavailable"))
        if not transient:
            break
        time.sleep(5 * (i + 1))
    raise AssertionError(f"docker pull -q {image} failed: {r.stderr}")


def docker_state(name):
    r = docker("inspect", "--format", "{{.State.Status}}", name)
    return r.stdout.strip() if r.returncode == 0 else None


def wait_for(fn, what, timeout=60):
    deadline = time.time() + scaled_secs(timeout)
    last = None
    while time.time() < deadline:
        last = fn()
        if last:
            return last
        time.sleep(1)
    raise AssertionError(f"timed out waiting for {what} (last={last!r})")


def _remove_stack_and_wait():
    """Take this run's stack away through the API and wait until its containers and network are gone.
    The retry of the stacks section deploys the SAME stack name again: when attempt 1 timed out on a loaded host with its
    deploy or its Remove still running server side, the late rollback/remove of attempt 1 deleted the network the retry
    had just created ("network e2e-ui-stack-..._default not found" at container start, run 301170). Waiting for the
    condition (nothing of the stack left) instead of racing it."""
    try:
        _req("DELETE", f"/api/stacks/{STACK}", token())
    except Exception as e:  # noqa: BLE001 - not deployed (404) or server not up yet: nothing to wait for
        print(f"cleanup: stack {STACK}: {e}")
    for n in (f"{STACK}_web", f"{STACK}_cache"):
        docker("rm", "-f", n)
    deadline = time.time() + scaled_secs(120)
    while time.time() < deadline:
        left = [n for n in (f"{STACK}_web", f"{STACK}_cache") if docker_state(n)]
        docker("network", "rm", f"{STACK}_default")
        if not left and docker("network", "inspect", f"{STACK}_default").returncode != 0:
            return
        time.sleep(1)
    print(f"cleanup: stack {STACK} still has containers/network after the wait")


def cleanup():
    for n in (CT, EV_CT):
        docker("rm", "-f", n)
    _remove_stack_and_wait()
    try:
        tok = token()
        for j in api_get("/api/replication/jobs", tok) or []:
            if j.get("source_vm_id") == REP_VM:
                _req("DELETE", f"/api/replication/jobs/{j['id']}", tok)
        _req("DELETE", f"/api/backup-jobs/{BK_JOB}", tok)
        for b in api_get(f"/api/backups?target_id={REP_VM}", tok) or []:
            _req("PUT", f"/api/backups/{b['id']}", tok, {"protected": False})
            _req("DELETE", f"/api/backups/{b['id']}", tok)
        _req("DELETE", f"/api/vms/{BK_VM}", tok)
        # Linked clones first: their base can't be deleted while they exist.
        for v in api_get("/api/vms", tok) or []:
            if v.get("name") == REP_CLONE:
                _req("DELETE", f"/api/vms/{v['id']}", tok)
        _req("DELETE", f"/api/vms/{REP_VM}", tok)
        for v in api_get("/api/vms", tok) or []:
            if v.get("name") == TPL_CLONE:
                _req("DELETE", f"/api/vms/{v['id']}", tok)
        for t in api_get("/api/templates", tok) or []:
            if t.get("name") == TPL_NAME:
                _req("DELETE", f"/api/templates/{t['id']}", tok)
        _req("DELETE", f"/api/vms/{TPL_VM}", tok)
        _req("DELETE", f"/api/cni/networks/{SDN_NET}", tok)
        for ch in api_get("/api/notifications/channels", tok) or []:
            if ch.get("name") in (NOTIFY, NOTIFY_EDIT, NOTIFY_EDITED):
                _req("DELETE", f"/api/notifications/channels/{ch['id']}", tok)
        for r in api_get("/api/alerts/rules", tok) or []:
            if r.get("name") == ALERT_RULE:
                _req("DELETE", f"/api/alerts/rules/{r['id']}", tok)
        for v in api_get("/api/vms", tok) or []:
            if v.get("name") == DISP_VM:
                try:
                    _req("POST", f"/api/vms/{v['id']}/stop", tok, {})
                except AssertionError:
                    pass
                time.sleep(1)
                _req("DELETE", f"/api/vms/{v['id']}", tok)
        _req("DELETE", f"/api/users/{TFA_USER}", tok)
        _req("DELETE", "/api/groups/e2e-ui-group", tok)
        _req("DELETE", "/api/access/realms/e2e-ui-ldap", tok)
    except Exception as e:  # server may not be up yet on the first call
        print(f"cleanup: {e}")


def static_checks():
    cleanup()
    docker_pull("busybox:latest")

    # favicon is a real image, not a 404
    with urlopen(f"{BASE}/favicon.ico") as r:
        assert r.status == 200 and r.headers.get_content_type() != "text/html", r.headers
    with urlopen(f"{BASE}/favicon.png") as r:
        assert r.headers.get_content_type() == "image/png", r.headers

    # SPA deep links are served with 200 (they used to be 404 + index.html),
    # while a missing asset is still a real 404 and not the HTML shell.
    for path in ("/login", "/vms", "/backup/jobs", "/monitoring/alerts"):
        with urlopen(f"{BASE}{path}") as r:
            assert r.status == 200 and r.headers.get_content_type() == "text/html", (path, r.status)
    try:
        urlopen(f"{BASE}/pkg/horcrux-ui.css")
        raise AssertionError("/pkg/horcrux-ui.css: expected 404")
    except urllib.error.HTTPError as e:
        assert e.code == 404, e.code
    # Every page load must fetch only resources that exist (the UI used to
    # request /pkg/horcrux-ui.css, a cargo-leptos path trunk never builds).


# ---------------------------------------------------------------------------------------------------------------
# Sections. The script used to be one 800-line function in one browser session: a slip at minute 25 cost the whole
# job and every later check went unrun. Now each section below has its own browser session, its own login and its
# own test data (make_rep_vm / make_display_vm / its own cleanup()), so it can run alone (E2E_ONLY=name[,name]).
# A section that fails is run ONCE more, alone, in a fresh session; the log says so (SECTION-RETRY) and, when the
# second try passes, the section is listed as FLAKY and counted (E2E-SUMMARY, E2E_FLAKY_FILE, a CI warning). It is
# never hidden: the owner reads that list. A product error (uncaught JS exception, wasm panic, 404 resource) is
# never retried: it fails the section at once, with the panic text.
# ---------------------------------------------------------------------------------------------------------------
console_errors = []
js_exceptions = []
js_panics = []
missing_resources = []
SECTIONS = []   # (name, needs_login, fn)


def section(name, login=True):
    def deco(fn):
        SECTIONS.append((name, login, fn))
        return fn
    return deco


def make_rep_vm():
    """The stopped VM several sections work on (own copy per section; cleanup() removes it and its clones/backups)."""
    api_post("/api/vms", token(), {"id": REP_VM, "name": REP_VM, "hypervisor": "qemu",
                                   "architecture": "x86_64", "cpus": 1, "memory": 128,
                                   "disk_size": 1, "status": "stopped"})


def make_display_vm():
    """A stopped VM for the power / hardware / passthrough / volume sections; returns its id."""
    created = api_post("/api/vms", token(), {"id": DISP_VM, "name": DISP_VM, "hypervisor": "qemu",
                                             "architecture": "x86_64", "cpus": 1, "memory": 512,
                                             "disk_size": 10, "status": "stopped",
                                             "display": {"protocol": "spice", "video": "qxl",
                                                         "sound": "intel-hda"}})
    return (created or {}).get("id") or next(v["id"] for v in api_get("/api/vms", token()) if v["name"] == DISP_VM)


# Playwright's injected hit-target check calls root.elementsFromPoint on the click target's root node; when a list
# re-renders (reload after Send test) between its resolve and its check the row is detached, its root is a plain
# element, and the injected script itself throws. Not app code (no such call in the repo); real page errors still
# fail the run.
def _pageerror(e, url):
    if "root.elementsFromPoint is not a function" in str(e):
        return
    js_exceptions.append(f"{url}: {e}")


# A delete prompt asks for the VM ID (like Proxmox): answer it the way a user does. The ONE dialog handler of a page
# (accepts confirm/prompt). Never add page.once("dialog", ...) next to it: both would accept the same dialog and
# Playwright raises "Dialog.accept: Cannot accept dialog which is already handled".
def answer_dialog(d):
    if d.type == "prompt":
        m = re.search(r"Type the VM ID \((.+?)\) to confirm", d.message)
        d.accept(m.group(1) if m else d.default_value)
    else:
        d.accept()


def _watch(pg):
    scale_page(pg)
    pg.on("pageerror", lambda e: _pageerror(e, pg.url))
    # Rust panics (console_error_panic_hook) are the root cause behind "unreachable executed" and wasm-bindgen's
    # "closure invoked recursively or after being dropped": keep the message, it names the file and line.
    pg.on("console", lambda m: m.type == "error" and console_errors.append(m.text))
    pg.on("console", lambda m: "panicked" in m.text and js_panics.append(f"{pg.url}: {m.text[:400]}"))
    # a session check that does not answer 200 sends the app to /login: say so in the log (a page found on /login
    # instead of the expected page is otherwise unexplained)
    pg.on("response", lambda r: "/api/auth/me" in r.url and r.status != 200
          and print(f"AUTH-ME-NOT-200 status={r.status} page={pg.url}", flush=True))
    pg.on("requestfailed", lambda r: "/api/auth/me" in r.url
          and print(f"AUTH-ME-FAILED {r.failure} page={pg.url}", flush=True))


def make_session(browser):
    context = browser.new_context()
    context.on("page", _watch)
    page = context.new_page()
    page.on("dialog", answer_dialog)
    page.on(
        "response",
        lambda r: r.status == 404
        and r.request.resource_type in ("document", "stylesheet", "script", "image", "font")
        and r.url.startswith(BASE)
        and missing_resources.append(r.url),
    )
    return context, page


def _assert_clean(mark):
    """Errors of the product (not of the test) seen since `mark`: these are never retried."""
    exc = js_exceptions[mark[0]:]
    pan = js_panics[mark[1]:]
    bad = [e for e in console_errors[mark[2]:] if "favicon" in e or "missing field" in e]
    miss = sorted(set(missing_resources[mark[3]:]))
    assert not exc, f"uncaught JS exceptions (blank UI?): {exc}; wasm panics: {pan}"
    assert not pan, f"wasm panics: {pan}"
    assert not bad, f"console errors: {bad}"
    assert not miss, f"page loads fetched missing resources (404): {miss}"


def _product_errors(mark):
    try:
        _assert_clean(mark)
    except AssertionError as e:
        return str(e)
    return ""


def run_section(browser, name, login, fn):
    def body():
        context, page = make_session(browser)
        try:
            if login:
                ui_login(page, "admin", "admin")
                page.wait_for_url(f"{BASE}/", timeout=60000)
            fn(page, context)
        finally:
            try:
                context.close()
            except Exception:  # noqa: BLE001
                pass

    runner.run_section(
        "ui_e2e.py", name, body, before=cleanup, product_errors=_product_errors,
        snapshot=lambda: (len(js_exceptions), len(js_panics), len(console_errors), len(missing_resources)))


def main():
    static_checks()
    only = {x for x in os.environ.get("E2E_ONLY", "").split(",") if x}
    unknown = only - {n for n, _, _ in SECTIONS}
    assert not unknown, f"E2E_ONLY names no section: {sorted(unknown)} (sections: {[n for n, _, _ in SECTIONS]})"
    with sync_playwright() as p:
        browser = p.chromium.launch()
        for name, login, fn in SECTIONS:
            if only and name not in only:
                continue
            run_section(browser, name, login, fn)
        browser.close()
    flaky = runner.finish("ui_e2e.py")
    print("UI E2E: all checks passed" + (f" ({len(flaky)} flaky section(s): {[f[1] for f in flaky]})" if flaky else ""))


@section("login-dashboard", login=False)
def sec_login_dashboard(page, context):
    # ---- login ---------------------------------------------------------
    page.goto(f"{BASE}/login")
    # Logged out: no app chrome (no menu of pages that need a session; the crest on the card is the brand),
    # card version = build version. Layout of the page itself: login_layout_e2e.py.
    expect(page.locator("nav.navbar.logged-out")).to_have_count(1, timeout=30000)
    expect(page.locator("nav.navbar .navbar-menu")).to_be_hidden()
    expect(page.locator("p.version")).not_to_have_text("Version 0.1.0")
    page.locator("input[type=text], input:not([type])").first.fill("admin")
    page.locator("input[type=password]").fill("admin")
    page.locator("button[type=submit]").click()
    page.wait_for_url(f"{BASE}/")

    # ---- dashboard reads node metrics (was: missing field cpu_usage) ---
    page.goto(f"{BASE}/")
    cpu = page.locator(".stat-card", has_text="CPU Usage").locator(".stat-value")
    expect(cpu).to_have_text(re.compile(r"^\d+(\.\d)?%$"), timeout=45000)
    expect(page.get_by_text("Could not reach the backend")).to_have_count(0)
    theme_checks(page)


@section("notifications-alerts", login=True)
def sec_notifications_alerts(page, context):
    # ---- Monitoring > Notifications: create a webhook channel, Test it --
    # A local receiver stands in for the webhook target; the test message
    # must really arrive and the card's counter must go up.
    received = []

    class Hook(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            n = int(self.headers.get("Content-Length") or 0)
            received.append(json.loads(self.rfile.read(n) or b"null"))
            self.send_response(204)
            self.end_headers()

        def log_message(self, *a):
            pass

    hook = http.server.HTTPServer(("127.0.0.1", 0), Hook)
    threading.Thread(target=hook.serve_forever, daemon=True).start()
    page.goto(f"{BASE}/monitoring/notifications")
    page.get_by_role("button", name="Create Channel").first.click()
    page.get_by_placeholder("Enter channel name").fill(NOTIFY)
    page.locator(".modal-content select").first.select_option("webhook")
    page.get_by_placeholder("https://api.example.com/webhooks/alerts").fill(
        f"http://127.0.0.1:{hook.server_port}/e2e")
    page.locator(".modal-content .modal-footer").get_by_role("button", name="Create Channel").click()
    card = page.locator(f".channel-card[data-channel-name='{NOTIFY}']")
    expect(card).to_be_visible(timeout=30000)
    card.get_by_role("button", name="Test").click()
    page.get_by_role("button", name="Send Test Notification").click()
    expect(page.locator("#notifications-notice")).to_contain_text(NOTIFY, timeout=30000)
    assert wait_for(lambda: received, "webhook test delivery"), received
    assert received[0]["event"] == "test", received
    expect(card.locator(".stat-value.success")).to_have_text("1", timeout=30000)

    # ---- Monitoring > Notifications: Edit a webhook channel that has
    # bearer auth + a header secret. The Edit button used to do nothing;
    # a renamed channel must keep its secrets and still deliver them. ---
    hits = []

    class AuthHook(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            n = int(self.headers.get("Content-Length") or 0)
            self.rfile.read(n)
            hits.append((self.path, {k.lower(): v for k, v in self.headers.items()}))
            self.send_response(204)
            self.end_headers()

        def log_message(self, *a):
            pass

    auth_hook = http.server.HTTPServer(("127.0.0.1", 0), AuthHook)
    threading.Thread(target=auth_hook.serve_forever, daemon=True).start()
    hook_url = f"http://127.0.0.1:{auth_hook.server_port}/e2e-edit?k=urlsecret"
    chan = {
        "name": NOTIFY_EDIT, "description": None, "channel_type": "webhook",
        "enabled": True,
        "config": {"type": "Webhook", "url": hook_url, "method": "POST",
                   "headers": {"X-Api-Key": "hdr-secret"},
                   "auth": {"type": "BearerToken", "token": "tok-e2e"}},
    }
    created = _req("POST", "/api/notifications/channels", token(), chan)
    assert "urlsecret" not in json.dumps(created), created
    # A masked secret on create is refused, not stored literally.
    for bad_cfg in (
        {"headers": {"X-Api-Key": "********"}, "auth": None},
        {"headers": {}, "auth": {"type": "BearerToken", "token": "********"}},
    ):
        bad = json.loads(json.dumps(chan))
        bad["name"] = NOTIFY_EDIT + "-bad"
        bad["config"].update(bad_cfg)
        r = urllib.request.Request(
            f"{BASE}/api/notifications/channels", data=json.dumps(bad).encode(), method="POST",
            headers={"Authorization": f"Bearer {token()}", "Content-Type": "application/json"})
        try:
            urlopen(r)
            raise AssertionError(f"masked secret accepted on create: {bad_cfg}")
        except urllib.error.HTTPError as e:
            assert e.code == 400, e.code
    page.goto(f"{BASE}/monitoring/notifications")
    card = page.locator(f".channel-card[data-channel-name='{NOTIFY_EDIT}']")
    expect(card).to_be_visible(timeout=30000)
    # The tab counter is reactive (it used to stay at its first value).
    n_channels = len(api_get("/api/notifications/channels", token()))
    expect(page.locator(".tab-button").first).to_have_text(f"Notification Channels ({n_channels})")
    card.get_by_role("button", name="Edit").click()
    modal = page.locator("#edit-channel-modal")
    expect(modal).to_be_visible(timeout=10000)
    expect(modal.locator("h2")).to_have_text("Edit Notification Channel")
    # The form is pre-filled, with the URL and header value masked.
    url_in = modal.get_by_placeholder("https://api.example.com/webhooks/alerts")
    expect(url_in).to_have_value(re.compile(r"^http://127\.0\.0\.1:\d+/\*{8}$"))
    assert "urlsecret" not in modal.inner_text()
    modal.get_by_placeholder("Enter channel name").fill(NOTIFY_EDITED)
    modal.get_by_role("button", name="Save Changes").click()
    card = page.locator(f".channel-card[data-channel-name='{NOTIFY_EDITED}']")
    expect(card).to_be_visible(timeout=30000)
    expect(page.locator(f".channel-card[data-channel-name='{NOTIFY_EDIT}']")).to_have_count(0)
    expect(page.locator("#edit-channel-modal")).to_have_count(0)
    card.get_by_role("button", name="Test").click()
    page.get_by_role("button", name="Send Test Notification").click()
    expect(page.locator("#notifications-notice")).to_contain_text(NOTIFY_EDITED, timeout=30000)
    got = wait_for(lambda: hits, "edited webhook channel delivery")
    path, hdrs = got[-1]
    assert path == "/e2e-edit?k=urlsecret", path
    assert hdrs.get("authorization") == "Bearer tok-e2e", hdrs
    assert hdrs.get("x-api-key") == "hdr-secret", hdrs
    auth_hook.shutdown()

    # ---- Monitoring > Alert Center: a rule made in the form really fires
    # (the page used to fail with "invalid type: map, expected a string"
    # for any rule, and rules were never evaluated at all).
    def events(kind):
        return [m for m in received if isinstance(m, dict) and m.get("event") == kind]

    page.goto(f"{BASE}/monitoring/alerts")
    page.get_by_role("button", name="Create Alert Rule").first.click()
    page.fill("#rule-name", ALERT_RULE)
    page.locator("#rule-metric").select_option("node_load")
    page.locator("#rule-operator").select_option("greaterthan")
    page.fill("#rule-threshold", "-1")
    page.fill("#rule-duration", "0")
    page.locator("#rule-severity").select_option("critical")
    # Preview: the unsaved condition is evaluated against this node's live load
    page.locator("#rule-preview").click()
    expect(page.locator("#rule-preview-result")).to_contain_text("1 of 1 matching target(s) would fire", timeout=30000)
    assert not [r for r in api_get("/api/alerts/rules", token()) if r["name"] == ALERT_RULE], "preview must not save"
    page.locator("#rule-submit").click()
    rcard = page.locator(f".alert-rule-card[data-rule-name='{ALERT_RULE}']")
    expect(rcard).to_be_visible(timeout=30000)
    expect(rcard).to_contain_text("Node load average (1 min) > -1")
    expect(page.locator("#alert-center-error")).to_have_count(0)
    rule = next(r for r in api_get("/api/alerts/rules", token()) if r["name"] == ALERT_RULE)
    assert rule["severity"] == "critical" and rule["enabled"], rule
    assert rule["condition"] == {"metric_type": "node_load", "operator": "greaterthan",
                                 "threshold": -1.0, "target_pattern": "*",
                                 "duration_seconds": 0}, rule

    rcard.get_by_role("button", name="Test").click()
    page.get_by_role("button", name="Send Test Alert").click()
    expect(page.locator("#alert-center-notice")).to_contain_text(
        re.compile(r"[1-9]\d* delivered"), timeout=30000)
    assert wait_for(lambda: events("alert_test"), "test alert delivery"), received

    # The server's evaluator (every 15 s) fires it from the node's load.
    page.get_by_role("button", name=re.compile(r"^Active Alerts")).click()
    active = page.locator(f".active-alert-card[data-rule-name='{ALERT_RULE}']")

    def fired():
        page.get_by_role("button", name="Refresh").click()
        page.wait_for_timeout(500)
        return active.count() > 0

    wait_for(fired, "rule to fire", timeout=90)
    expect(active).to_contain_text("firing")
    assert wait_for(lambda: events("alert"), "fired alert delivery"), received
    # Silence: stays listed, marked silenced, the API holds the silence; then lifted
    active.get_by_role("button", name="Silence").click()
    expect(active).to_contain_text("silenced until", timeout=30000)
    sil = api_get("/api/alerts/silences", token())
    assert len(sil) == 1 and sil[0]["target"] and sil[0]["created_by"] == "admin", sil
    active.get_by_role("button", name="Unsilence").click()
    expect(active).not_to_contain_text("silenced until", timeout=30000)
    assert api_get("/api/alerts/silences", token()) == []
    active.get_by_role("button", name="Acknowledge").click()
    expect(active).to_contain_text("acknowledged", timeout=30000)
    expect(active).to_contain_text("admin")

    # Edit: an unreachable threshold resolves the alert into the history.
    page.get_by_role("button", name=re.compile(r"^Alert Rules")).click()
    rcard.get_by_role("button", name="Edit").click()
    expect(page.locator("#rule-name")).to_have_value(ALERT_RULE)
    page.fill("#rule-threshold", "1000000")
    page.locator("#rule-submit").click()
    expect(page.locator("#alert-center-notice")).to_contain_text("updated", timeout=30000)
    expect(rcard).to_contain_text("> 1000000")
    rule = next(r for r in api_get("/api/alerts/rules", token()) if r["name"] == ALERT_RULE)
    assert rule["condition"]["threshold"] == 1000000, rule
    assert not [a for a in api_get("/api/alerts/active", token()) if a["rule_id"] == rule["id"]]
    page.get_by_role("button", name="Alert History").click()
    hist = page.locator(".alert-history-table tbody tr", has_text=ALERT_RULE)
    expect(hist.filter(has_text="resolved").first).to_be_visible(timeout=30000)

    # Disable, then Delete.
    page.get_by_role("button", name=re.compile(r"^Alert Rules")).click()
    rcard.get_by_role("button", name="Disable").click()
    expect(rcard.locator(".status-disabled")).to_be_visible(timeout=30000)
    assert not next(r for r in api_get("/api/alerts/rules", token())
                    if r["name"] == ALERT_RULE)["enabled"]
    rcard.get_by_role("button", name="Delete").click()
    expect(rcard).to_have_count(0, timeout=30000)
    assert not [r for r in api_get("/api/alerts/rules", token()) if r["name"] == ALERT_RULE]
    hook.shutdown()


@section("metrics-explorer", login=True)
def sec_metrics_explorer(page, context):
    # ---- Monitoring > Metrics Explorer: real samples, real chart --------
    page.goto(f"{BASE}/monitoring/metrics")
    metric = page.locator(".metric-selector select")
    expect(metric.locator("option[value='horcrux_node_load1']")).to_have_count(1, timeout=30000)
    metric.select_option("horcrux_node_load1")
    page.get_by_role("button", name="Execute Query").click()
    # avg(...) of the node series = one plotted series with real points
    expect(page.locator("#metrics-chart svg .series")).to_have_count(1, timeout=30000)
    assert int(page.locator("#metrics-chart svg .series").get_attribute("data-points")) >= 1
    expect(page.get_by_text(re.compile(r"Data Points: [1-9]"))).to_be_visible()
    expect(page.get_by_text("Query failed")).to_have_count(0)


@section("container-create-stop", login=True)
def sec_container_create_stop(page, context):
    tok = token()
    # ---- Create Container button -> form -> real container -------------
    page.goto(f"{BASE}/containers")
    page.locator("#create-container-btn").click()
    page.wait_for_url(f"{BASE}/containers/create")
    page.fill("#ct-name", CT)
    # This suite verifies effects with the docker CLI; Podman is the form's
    # default runtime, so pick Docker explicitly (Podman: ci.yml "Podman e2e").
    page.locator("#ct-runtime").select_option("docker")
    page.fill("#ct-image", "busybox:latest")
    # Memory is a slider like the Create VM form; 64 MB is below its first
    # stop, so use the Custom override (and check it reaches Docker)
    expect(page.locator("#ct-memory-slider")).to_be_visible()
    expect(page.locator("#ct-cpus-slider")).to_be_visible()
    page.locator("#ct-memory-custom").check()
    page.fill("#ct-memory-input", "64")
    page.fill("#ct-env", "E2E=1")
    page.fill("#ct-ports", "8080")
    page.fill("#ct-command", "httpd -f -p 8080")
    page.locator("#ct-submit").click()
    page.wait_for_url(f"{BASE}/containers", timeout=120000)

    row = page.locator(f"tr[data-container-id='{CT}']")
    expect(row).to_be_visible(timeout=30000)
    expect(row).to_contain_text("busybox:latest")
    expect(row).to_contain_text("running", timeout=30000)
    created_cell = row.locator("td").nth(5)
    expect(created_cell).not_to_have_text("N/A")

    assert wait_for(lambda: docker_state(CT) == "running", "container running"), "not running"
    info = json.loads(docker("inspect", CT, check=True).stdout)[0]
    assert "E2E=1" in info["Config"]["Env"], info["Config"]["Env"]
    assert info["Config"]["Cmd"] == ["httpd", "-f", "-p", "8080"], info["Config"]["Cmd"]
    assert info["Config"]["Labels"].get("horcrux.id") == CT, info["Config"]["Labels"]
    assert info["HostConfig"]["Memory"] == 64 * 1024 * 1024, info["HostConfig"]["Memory"]
    bindings = info["HostConfig"]["PortBindings"]
    assert "8080/tcp" in bindings, bindings

    # form validation error is shown, not swallowed
    page.goto(f"{BASE}/containers/create")
    page.fill("#ct-name", "bad name")
    page.fill("#ct-image", "busybox:latest")
    page.locator("#ct-submit").click()
    expect(page.locator("#create-container-error")).to_contain_text("name", timeout=30000)
    assert page.url == f"{BASE}/containers/create"

    # Finding 13: only runtimes that work on this node are offered (live
    # probe), the rest are named with how to enable them; the textareas are
    # as wide as the inputs.
    probe = api_get("/api/containers/runtimes", tok)
    works = [r["runtime"] for r in probe["runtimes"] if r["available"]]
    assert "docker" in works, probe   # this job runs next to a real Docker daemon
    page.goto(f"{BASE}/containers/create")
    page.locator("#ct-image").wait_for()
    offered = page.locator("#ct-runtime option").evaluate_all("els => els.map(e => e.value)")
    assert offered == works, (offered, works)
    if any(r["compiled"] and not r["available"] for r in probe["runtimes"]):
        expect(page.locator("#ct-runtime-unavailable")).to_be_attached()
    widths = {
        sel: page.locator(sel).bounding_box()["width"]
        for sel in ("#ct-image", "#ct-memory", "#ct-cpus", "#ct-ports", "#ct-env", "#ct-volumes")
    }
    # Memory and CPUs share a row; ports/env/volumes span the full width.
    assert abs(widths["#ct-ports"] - widths["#ct-image"]) < 2, widths
    assert abs(widths["#ct-env"] - widths["#ct-image"]) < 2, widths
    assert abs(widths["#ct-volumes"] - widths["#ct-image"]) < 2, widths
    assert widths["#ct-memory"] > 100 and widths["#ct-cpus"] > 100, widths

    # Finding 16: Timezone/Locale list what the node has and include its own value.
    cfg = api_get("/api/system/config", tok)
    opts = api_get("/api/system/config/options", tok)
    assert len(opts["timezones"]) > 8 and cfg["timezone"] in opts["timezones"], opts["timezones"][:5]
    assert cfg["locale"] in opts["locales"], (cfg["locale"], opts["locales"][:5])
    page.goto(f"{BASE}/system/config")
    tz = page.locator("select:has(option[value='%s'])" % cfg["timezone"]).first
    expect(tz).to_have_value(cfg["timezone"], timeout=30000)
    expect(tz.locator("option")).to_have_count(len(opts["timezones"]), timeout=30000)  # the node's zones (list loads after the value)

    # ---- Stop / Delete from the list reflect real state ----------------
    page.goto(f"{BASE}/containers")
    row = page.locator(f"tr[data-container-id='{CT}']")
    row.get_by_role("button", name="Stop").click()
    try:
        expect(row).to_contain_text("stopped", timeout=60000)
    except AssertionError:
        # Lab run vmc-1117-0403: the row stayed "running" for 60 s. Say why
        # (page error banner, what the API and Docker report) so the next
        # failure names its cause instead of only the stale row.
        try:
            api_state = [c.get("status") for c in api_get("/api/containers", tok) if c.get("id") == CT]
        except Exception as e:  # noqa: BLE001
            api_state = f"api error: {e}"
        print(f"STOP-DIAG page text: {page.locator('body').inner_text()[:600]!r}", flush=True)
        print(f"STOP-DIAG api status: {api_state}; docker state: {docker_state(CT)}", flush=True)
        raise
    assert wait_for(lambda: docker_state(CT) == "exited", "container exited")
    row.get_by_role("button", name="Delete").click()
    # The runner host's `docker rm` of a stopped container is occasionally very slow (train run 38443: the
    # API logged Deleting 19:37:46 -> deleted 19:40:54, 3 min, then the row went); the row only leaves after
    # the API answers, so give the removal a budget that covers a slow daemon, not 60 s.
    expect(page.locator(f"tr[data-container-id='{CT}']")).to_have_count(0, timeout=300000)
    assert wait_for(lambda: docker_state(CT) is None, "container removed")


@section("container-events", login=True)
def sec_container_events(page, context):
    # ---- container created outside Horcrux shows up --------------------
    docker("run", "-d", "--name", EV_CT, "busybox:latest", "sleep", "600", check=True)
    page.goto(f"{BASE}/containers")
    expect(page.locator(f"tr[data-container-id='{EV_CT}']")).to_contain_text("running", timeout=30000)

    # ---- events feed is a readable table -------------------------------
    page.goto(f"{BASE}/containers/events")
    page.locator("select:has(option[value=docker])").first.select_option("docker")
    page.get_by_role("button", name="Connect").click()
    expect(page.get_by_text("● live")).to_be_visible(timeout=30000)
    docker("stop", "-t", "1", EV_CT, check=True)
    ev = page.locator("#events-table tbody tr", has_text=EV_CT).filter(has_text="die")
    expect(ev.first).to_be_visible(timeout=30000)
    # times follow the browser's own zone and clock style (e.g. "12/23/2026, 12:28:35 PM UTC"), named zone included
    expect(ev.first.locator("td").first).to_have_text(re.compile(r"^\d{1,4}[/.-]\d{1,2}[/.-]\d{1,4},? \d{1,2}:\d\d:\d\d(\s?[AP]M)?\s+\S+$", re.I))
    docker("rm", "-f", EV_CT)


@section("stacks", login=True)
def sec_stacks(page, context):
    # ---- stacks: shared network + DNS + ports; remove updates list -----
    page.goto(f"{BASE}/containers/stacks")
    page.locator("#stack-name").fill(STACK)
    page.locator("select:has(option[value=docker])").first.select_option("docker")
    page.locator("textarea").fill(
        "services:\n"
        "  cache:\n"
        "    image: busybox:latest\n"
        "    command: [\"sleep\", \"600\"]\n"
        "  web:\n"
        "    image: busybox:latest\n"
        "    command: [\"httpd\", \"-f\", \"-p\", \"80\"]\n"
        "    ports:\n"
        "      - \"80\"\n"
        "    environment:\n"
        "      ROLE: web\n"
        "    depends_on: [cache]\n"
    )
    page.get_by_role("button", name="Deploy Stack").click()
    stack_row = page.locator("tr", has_text=STACK)
    expect(stack_row).to_be_visible(timeout=120000)
    web, cache = f"{STACK}_web", f"{STACK}_cache"
    assert wait_for(lambda: docker_state(web) == "running", "stack web running")
    nets = json.loads(docker("inspect", web, check=True).stdout)[0]["NetworkSettings"]["Networks"]
    assert f"{STACK}_default" in nets, nets
    winfo = json.loads(docker("inspect", web, check=True).stdout)[0]
    assert "ROLE=web" in winfo["Config"]["Env"], winfo["Config"]["Env"]
    assert "80/tcp" in winfo["HostConfig"]["PortBindings"], winfo["HostConfig"]["PortBindings"]
    r = docker("exec", web, "ping", "-c", "1", "-W", "3", "cache")
    assert r.returncode == 0, f"no DNS for service 'cache': {r.stdout} {r.stderr}"
    stack_row.get_by_role("button", name="Remove").click()
    expect(page.locator("tr", has_text=STACK)).to_have_count(0, timeout=60000)
    assert wait_for(lambda: docker_state(web) is None and docker_state(cache) is None, "stack removed")
    assert docker("network", "inspect", f"{STACK}_default").returncode != 0, "stack network left behind"


@section("sdn-firewall", login=True)
def sec_sdn_firewall(page, context):
    # ---- SDN: default Networking tab creates a real CNI network --------
    page.goto(f"{BASE}/network")
    page.get_by_role("button", name="+ Create CNI Network").click()
    page.get_by_placeholder("cni0").fill(SDN_NET)
    page.get_by_placeholder("10.244.0.0/24").fill("10.251.0.0/24")
    page.get_by_placeholder("10.244.0.1").fill("10.251.0.1")
    page.locator(".modal-footer").get_by_role("button", name="Create").click()
    expect(page.get_by_text(SDN_NET).first).to_be_visible(timeout=30000)
    assert any(n["name"] == SDN_NET for n in api_get("/api/cni/networks", token())), "CNI network not in API"
    # Attach dialog: a picker of running containers (the real attach with
    # CNI plugins is tests/sdn_cni_e2e.sh), and no attachments yet.
    page.locator("tr", has_text=SDN_NET).get_by_role("button", name="Attach container").click()
    expect(page.locator("#cni-attach-modal")).to_be_visible(timeout=10000)
    running = [c["id"] for c in api_get("/api/containers", token()) or [] if c.get("status") == "running"]
    if running:
        expect(page.locator(f"#cni-attach-container option[value='{running[0]}']")).to_have_count(1, timeout=10000)
    else:
        expect(page.get_by_text("No running container")).to_be_visible(timeout=10000)
    page.locator("#cni-attach-modal").get_by_role("button", name="Cancel").click()
    expect(page.get_by_text("No container is attached to an SDN network")).to_be_visible(timeout=10000)
    # Policies tab says whether the rules reached nftables.
    page.get_by_role("button", name="SDN Policies").click()
    expect(page.locator("#policy-enforcement")).to_be_visible(timeout=30000)

    # ---- firewall Apply really reaches the API -------------------------
    page.get_by_role("button", name="Firewall").click()
    page.get_by_role("button", name="Apply Rules").click()
    # CI's job container has no CAP_NET_ADMIN: the page must then show the
    # real nftables error (the real apply is the "Firewall apply (real
    # nftables)" CI step); with privileges it shows the success notice.
    outcome = page.locator("#network-notice, .alert-error")
    expect(outcome.first).to_be_visible(timeout=30000)
    text = outcome.first.inner_text()
    assert "applied" in text or "nftables" in text, f"firewall apply outcome: {text!r}"


@section("vm-snapshot", login=True)
def sec_vm_snapshot(page, context):
    make_rep_vm()
    # ---- VM snapshot: the Create Snapshot dialog really creates one ----
    page.goto(f"{BASE}/snapshots")
    page.locator(".vm-selector select").select_option(REP_VM)
    page.get_by_role("button", name="Create Snapshot").click()
    page.fill("#snap-name", "e2e-snap")
    page.locator("#snap-submit").click()
    expect(page.locator("#snapshot-notice")).to_contain_text("e2e-snap", timeout=60000)
    expect(page.get_by_text("e2e-snap").first).to_be_visible(timeout=30000)
    snaps = api_get(f"/api/vms/{REP_VM}/snapshots", token())
    assert any(s["name"] == "e2e-snap" for s in snaps), snaps
    # ... rollback and delete name the snapshot (never its id) and report back.
    srow = page.locator("tr[data-snapshot-name='e2e-snap']")
    expect(srow.locator(".snapshot-parent")).to_have_text("-")
    srow.get_by_role("button", name="Restore").click()  # confirm accepted by the dialog handler
    # the notice names the snapshot and says what was really rolled back (disks, settings, memory)
    expect(page.locator("#snapshot-notice")).to_contain_text("snapshot e2e-snap", timeout=60000)
    expect(page.locator("#snapshot-notice")).to_contain_text("Rolled back")
    page.get_by_role("button", name="Create Snapshot").click()
    page.fill("#snap-name", "e2e-snap2")
    page.locator("#snap-submit").click()
    srow2 = page.locator("tr[data-snapshot-name='e2e-snap2']")
    expect(srow2.locator(".snapshot-parent")).to_have_text("e2e-snap", timeout=60000)
    srow2.get_by_role("button", name="Delete").click()
    expect(page.locator("#snapshot-notice")).to_contain_text("Snapshot e2e-snap2", timeout=60000)
    expect(page.locator("#snapshot-notice")).to_contain_text("deleted")
    expect(srow2).to_have_count(0, timeout=30000)
    assert not any(s["name"] == "e2e-snap2" for s in api_get(f"/api/vms/{REP_VM}/snapshots", token()))


@section("vm-clone-replication", login=True)
def sec_vm_clone_replication(page, context):
    make_rep_vm()
    # ---- VM clone from the VM list: dialog, linked mode, base protected
    page.goto(f"{BASE}/vms")
    page.locator(f"tr[data-vm-id='{REP_VM}']").get_by_role("button", name="Clone").click()
    page.fill("#clone-name", REP_CLONE)
    page.select_option("#clone-mode", "linked")
    expect(page.locator("#clone-linked-help")).to_be_visible()
    page.locator("#clone-submit").click()
    expect(page.locator("#vm-notice")).to_contain_text(REP_CLONE, timeout=120000)
    cvm = next(v for v in api_get("/api/vms", token()) if v["name"] == REP_CLONE)
    cid = cvm["id"]
    assert re.fullmatch(r"vm-\d+", cid), f"clone id not in Create VM's scheme: {cid}"
    expect(page.locator(f"tr[data-vm-id='{cid}']")).to_be_visible(timeout=30000)
    info = json.loads(subprocess.run(
        ["qemu-img", "info", "--output=json", "-U", cvm["disks"][0]["path"]],
        capture_output=True, text=True, check=True).stdout)
    base = info.get("full-backing-filename") or info.get("backing-filename")
    rep_disk = api_get(f"/api/vms/{REP_VM}", token())["disks"][0]["path"]
    assert base and os.path.realpath(base) == os.path.realpath(rep_disk), info
    # ... it's a clone job on the Clones page ...
    page.goto(f"{BASE}/clones")
    expect(page.locator(f"tr.clone-job-row[data-target-name='{REP_CLONE}']")).to_contain_text(
        "completed", timeout=30000)
    # ... and Delete on its base is refused with the reason shown.
    page.goto(f"{BASE}/vms")
    page.locator(f"tr[data-vm-id='{REP_VM}']").get_by_role("button", name="Delete").click()
    expect(page.locator("#vm-notice")).to_contain_text("linked clone", timeout=30000)
    expect(page.locator("#vm-notice")).to_contain_text(cid)
    assert api_get(f"/api/vms/{REP_VM}", token())["id"] == REP_VM
    assert os.path.isfile(rep_disk), "base disk deleted under a linked clone"

    page.goto(f"{BASE}/replication")
    page.locator("#create-replication-btn").click()
    page.locator("#rep-vm").select_option(REP_VM)
    page.fill("#rep-node", "node-b")
    page.fill("#rep-pool", "tank")
    page.locator("#rep-submit").click()
    expect(page.locator("tr", has_text=REP_VM).first).to_be_visible(timeout=30000)
    assert any(j["source_vm_id"] == REP_VM for j in api_get("/api/replication/jobs", token()))


@section("backups", login=True)
def sec_backups(page, context):
    make_rep_vm()
    # ---- backups: back up from /backup, verify, restore to a new VM --
    page.goto(f"{BASE}/backup")
    expect(page.locator(f"#backup-target option[value='{REP_VM}']")).to_have_count(1, timeout=30000)
    page.locator("#backup-target").select_option(REP_VM)
    page.locator("#backup-now-btn").click()
    expect(page.locator("#backup-notice")).to_contain_text("written", timeout=180000)
    row = page.locator(f"tr.backup-row[data-target-id='{REP_VM}']").first
    expect(row).to_be_visible(timeout=30000)
    bid = row.get_attribute("data-backup-id")
    archive = api_get(f"/api/backups/{bid}", token())["path"]
    assert os.path.getsize(archive) > 0, archive
    page.locator(f"tr.backup-row[data-backup-id='{bid}'] .verify-btn").click()
    expect(page.locator(f"tr.backup-row[data-backup-id='{bid}'] .verify-state")).to_contain_text("OK", timeout=120000)
    assert api_get(f"/api/backups/{bid}", token())["verify_state"] == "ok"
    page.locator(f"tr.backup-row[data-backup-id='{bid}'] .restore-btn").click()
    page.fill("#restore-target", BK_VM)
    page.locator("#restore-submit").click()
    expect(page.locator("#backup-notice")).to_contain_text(BK_VM, timeout=180000)
    restored = api_get(f"/api/vms/{BK_VM}", token())
    assert restored["id"] == BK_VM and os.path.isfile(restored["disks"][0]["path"]), restored


@section("backup-jobs-retention", login=True)
def sec_backup_jobs_retention(page, context):
    make_rep_vm()
    # ---- backup jobs: create from the form, Run now, result shown -----
    page.goto(f"{BASE}/backup/jobs")
    page.locator("#new-job-btn").click()
    page.fill("#job-id", BK_JOB)
    page.locator(f"#job-targets input[value='{REP_VM}']").check()
    page.locator("#job-submit").click()
    job_row = page.locator(f"tr.job-row[data-job-id='{BK_JOB}']")
    expect(job_row).to_be_visible(timeout=30000)
    job_row.locator(".run-btn").click()
    expect(page.locator(f"tr.job-row[data-job-id='{BK_JOB}'] .job-last-run")).to_contain_text("OK", timeout=180000)
    assert any(b.get("job_id") == BK_JOB for b in api_get(f"/api/backups?target_id={REP_VM}", token()))
    # ... an "all guests" job needs no list; the checked guests become exclusions.
    page.locator("#new-job-btn").click()
    page.fill("#job-id", BK_JOB + "-all")
    page.select_option("#job-selection", "all")
    page.locator(f"#job-targets input[value='{REP_VM}']").check()
    page.locator("#job-enabled").uncheck()
    page.locator("#job-submit").click()
    all_row = page.locator(f"tr.job-row[data-job-id='{BK_JOB}-all']")
    expect(all_row.locator(".job-targets")).to_contain_text(f"All VMs and containers except {REP_VM}",
                                                            timeout=30000)
    j = api_get(f"/api/backup-jobs/{BK_JOB}-all", token())
    assert j["all_guests"] is True and j["exclude"] == [REP_VM] and j["targets"] == [], j
    _req("DELETE", f"/api/backup-jobs/{BK_JOB}-all", token())
    # ... the VM page's Backups tab lands on that guest's backups.
    page.goto(f"{BASE}/vms/{REP_VM}")
    page.locator("#vm-tab-backups").click()
    expect(page.locator("#backup-filter")).to_have_value(REP_VM, timeout=30000)
    expect(page.locator("#backup-target")).to_have_value(REP_VM, timeout=30000)

    # ---- retention preview + verify-all pages render real data --------
    page.goto(f"{BASE}/backup/retention")
    page.locator("#prune-target").select_option(REP_VM)
    page.fill("#prune-keep-0", "1")
    page.locator("#prune-preview").click()
    expect(page.locator("#prune-notice")).to_contain_text("would be removed", timeout=30000)
    page.goto(f"{BASE}/backup/verify")
    page.locator("#verify-all-btn").click()
    expect(page.locator("#verify-summary")).to_contain_text("0 failed", timeout=180000)


@section("access-control", login=True)
def sec_access_control(page, context):
    access_control_checks(context, page)


@section("vm-display", login=True)
def sec_vm_display(page, context):
    # ---- VM display: Create VM form -> console page -> live consoles ----
    page.goto(f"{BASE}/vms/create")
    page.locator(".form-group", has_text="VM Name").locator("input").fill(DISP_VM)
    for rid, val in (("vm-memory", "512"), ("vm-disk", "10")):
        page.check(f"#{rid}-custom")
        page.fill(f"#{rid}-input", val)
    page.select_option("#disp-protocol", "spice")
    page.select_option("#disp-video", "qxl")
    page.select_option("#disp-sound", "ich9-intel-hda")
    vm_posts = []
    page.on("request", lambda r: r.method == "POST" and "/api/vms" in r.url
            and vm_posts.append(f"{r.method} {r.url}"))
    page.on("response", lambda r: r.request.method == "POST" and "/api/vms" in r.url
            and vm_posts.append(f"-> {r.status} {r.url}"))
    page.locator("button[type=submit]").click()
    try:
        page.wait_for_url(re.compile(rf"{re.escape(BASE)}/vms/(?!create$)[^/]+$"), timeout=120000)
    except Exception:
        # Say WHY the form did not navigate (error banner, disabled button, requests seen).
        err = page.locator("p.error")
        banner = err.first.inner_text() if err.count() else "(no error banner)"
        btn = page.locator("button[type=submit]").first
        # A form the browser refuses to submit (HTML5 validation) shows no banner and
        # sends no request: list the fields it rejected and the name the page holds.
        invalid = page.evaluate(
            "() => [...document.querySelectorAll('form :invalid')].map(e => "
            "`${e.id || e.name || e.tagName}=${JSON.stringify(e.value)}: ${e.validationMessage}`)")
        name_now = page.locator("#vm-name").input_value() if page.locator("#vm-name").count() else "(no #vm-name)"
        raise AssertionError(
            f"Create VM did not open the new VM's page from {page.url}: banner={banner!r}; "
            f"submit disabled={btn.is_disabled()}; text={btn.inner_text()!r}; "
            f"invalid fields={invalid or 'none'}; #vm-name={name_now!r}; "
            f"POST /api/vms seen: {vm_posts or 'none'}") from None
    dvm = next(v for v in api_get("/api/vms", token()) if v["name"] == DISP_VM)
    vid = dvm["id"]
    assert dvm["display"] == {"protocol": "spice", "video": "qxl", "sound": "ich9-intel-hda"}, dvm

    # stopped VM: the console page's Display settings switch it to VNC
    page.goto(f"{BASE}/vms/{vid}/console")
    page.select_option("#disp-protocol", "vnc")
    # the sound card stays (VNC carries no audio: a warning says so)
    expect(page.locator("#disp-sound-warning")).to_be_visible(timeout=10000)
    page.locator("#save-display").click()
    expect(page.locator("#display-notice")).to_contain_text("Saved", timeout=30000)
    d = api_get(f"/api/vms/{vid}", token())["display"]
    assert d["protocol"] == "vnc" and d["sound"] == "ich9-intel-hda", d

    # A stopped VNC guest must never navigate to a console or open a
    # websocket; the stopped message and display settings stay usable.
    stopped_console_requests = []
    stopped_websockets = []
    def record_stopped_request(request):
        if f"/api/console/{vid}/" in request.url and any(
            part in request.url for part in ("/novnc", "/vnc", "/ticket")
        ):
            stopped_console_requests.append(request.url)
    def record_stopped_websocket(ws):
        stopped_websockets.append(ws.url)
    page.on("request", record_stopped_request)
    page.on("websocket", record_stopped_websocket)
    page.goto(f"{BASE}/vms/{vid}/console")
    expect(page.locator("#console-stopped")).to_contain_text("start it to get a live console", timeout=30000)
    expect(page.locator("#console-start")).to_be_visible()
    expect(page.locator("#disp-protocol")).to_be_visible()
    expect(page.locator("#console-placeholder")).to_have_count(1)
    expect(page.locator("iframe.console-iframe")).to_have_count(0)
    expect(page.locator("#console-status")).to_have_count(0)
    assert "Connecting..." not in page.locator("body").inner_text()
    assert '"VALIDATION_ERROR"' not in page.locator("body").inner_text()
    assert not stopped_console_requests, stopped_console_requests
    assert not stopped_websockets, stopped_websockets
    page.remove_listener("request", record_stopped_request)
    page.remove_listener("websocket", record_stopped_websocket)

    # Start from the VM list; noVNC in the console page really connects
    # to QEMU's VNC server (password-protected, through the ticketed
    # WebSocket proxy).
    page.goto(f"{BASE}/vms")
    page.locator(f"tr[data-vm-id='{vid}']").get_by_role("button", name="Start").click()
    expect(page.locator(f"tr[data-vm-id='{vid}']")).to_contain_text(
        re.compile("running", re.IGNORECASE), timeout=60000)  # list shows "Running"
    page.goto(f"{BASE}/vms/{vid}/console")
    expect(page.frame_locator("iframe.console-iframe").locator("#status")).to_have_text(
        "Connected", timeout=90000)
    # The console controls sit in the page toolbar above the screen: the
    # indicator shows the state and nothing covers the guest's top rows.
    expect(page.locator("#console-status")).to_contain_text("Connected", timeout=30000)
    for bid in ("#console-cad", "#console-paste", "#console-fullscreen", "#console-popout"):
        expect(page.locator(bid)).to_be_visible()
    vnc_frame = next(f for f in page.frames if f != page.main_frame and "/novnc" in f.url)
    vnc_hits = vnc_frame.evaluate("""() => {
        const c = document.querySelector('canvas').getBoundingClientRect();
        return [[5, 5], [5, 39], [c.width - 5, 5], [c.width / 2, 20]].map(
            ([x, y]) => (document.elementFromPoint(c.left + x, c.top + y) || {}).tagName);
    }""")
    assert vnc_hits == ["CANVAS"] * 4, f"something covers the guest's top rows: {vnc_hits}"

    # Back to SPICE: stop, switch in the console page, start; the SPICE
    # panel shows the endpoint and the .vv download works with the
    # browser's own session.
    page.goto(f"{BASE}/vms")
    page.locator(f"tr[data-vm-id='{vid}']").get_by_role("button", name="Stop").click()
    expect(page.locator(f"tr[data-vm-id='{vid}']")).to_contain_text("stopped", timeout=60000)
    page.goto(f"{BASE}/vms/{vid}/console")
    page.select_option("#disp-protocol", "spice")
    page.select_option("#disp-sound", "intel-hda")
    page.locator("#save-display").click()
    expect(page.locator("#display-notice")).to_contain_text("Saved", timeout=30000)
    page.goto(f"{BASE}/vms")
    page.locator(f"tr[data-vm-id='{vid}']").get_by_role("button", name="Start").click()
    expect(page.locator(f"tr[data-vm-id='{vid}']")).to_contain_text(
        re.compile("running", re.IGNORECASE), timeout=60000)  # list shows "Running"
    page.goto(f"{BASE}/vms/{vid}/console")
    expect(page.locator("#spice-endpoint")).to_contain_text("127.0.0.1:", timeout=30000)
    href = page.locator("#spice-vv").get_attribute("href")
    # urllib with the node CA (Playwright's request context is Node's TLS
    # stack, which doesn't trust the CA the browser was given).
    vv_req = urllib.request.Request(href if href.startswith("http") else f"{BASE}{href}",
                                    headers={"Authorization": f"Bearer {token()}"})
    with urlopen(vv_req) as vv:
        assert vv.status == 200, vv.status
        body = vv.read().decode()
    assert "type=spice" in body and "enable-usbredir=1" in body, body
    page.goto(f"{BASE}/vms")
    page.locator(f"tr[data-vm-id='{vid}']").get_by_role("button", name="Stop").click()
    expect(page.locator(f"tr[data-vm-id='{vid}']")).to_contain_text("stopped", timeout=60000)


@section("vm-power", login=True)
def sec_vm_power(page, context):
    vid = make_display_vm()
    vm_power_checks(page, vid)


@section("s3-gateway", login=True)
def sec_s3_gateway(page, context):
    s3_gateway_checks(page)


@section("monitoring-dashboard", login=True)
def sec_monitoring_dashboard(page, context):
    monitoring_dashboard_checks(page)


@section("users-edit", login=True)
def sec_users_edit(page, context):
    users_edit_checks(page)


@section("nas-share", login=True)
def sec_nas_share(page, context):
    nas_share_checks(page)


@section("nas-protection", login=True)
def sec_nas_protection(page, context):
    nas_protection_checks(page)


@section("template", login=True)
def sec_template(page, context):
    template_checks(page)


@section("vm-hardware", login=True)
def sec_vm_hardware(page, context):
    vid = make_display_vm()
    vm_hardware_checks(page, vid)


@section("passthrough", login=True)
def sec_passthrough(page, context):
    vid = make_display_vm()
    passthrough_checks(page, vid)


@section("metric-server", login=True)
def sec_metric_server(page, context):
    metric_server_checks(page)


@section("ovf-import", login=True)
def sec_ovf_import(page, context):
    ovf_import_checks(page)


@section("esxi-import", login=True)
def sec_esxi_import(page, context):
    esxi_import_checks(page)


@section("storage-volume", login=True)
def sec_storage_volume(page, context):
    vid = make_display_vm()
    storage_volume_checks(page, vid)


@section("cluster-nodes", login=True)
def sec_cluster_nodes(page, context):
    cluster_nodes_checks(context)


@section("ceph-placement", login=True)
def sec_ceph_placement(page, context):
    ceph_placement_checks(page)


THEME_CONTRAST_JS = r"""
(() => {
  const dark = matchMedia('(prefers-color-scheme: dark)').matches;
  const parse = c => { const m = c.match(/rgba?\(([^)]+)\)/); if (!m) return null; const p = m[1].split(/[ ,\/]+/).filter(Boolean).map(Number); return {r:p[0],g:p[1],b:p[2],a:p.length>3?p[3]:1}; };
  const over = (f,b) => ({r:f.r*f.a+b.r*(1-f.a),g:f.g*f.a+b.g*(1-f.a),b:f.b*f.a+b.b*(1-f.a),a:1});
  const lin = v => { v/=255; return v<=0.03928? v/12.92 : Math.pow((v+0.055)/1.055,2.4); };
  const L = c => 0.2126*lin(c.r)+0.7152*lin(c.g)+0.0722*lin(c.b);
  const ratio = (a,b) => { const x=L(a),y=L(b); return (Math.max(x,y)+0.05)/(Math.min(x,y)+0.05); };
  const canvas = dark ? {r:18,g:18,b:18,a:1} : {r:255,g:255,b:255,a:1};
  function bgOf(el) {
    const chain = []; let skip = false;
    for (let e = el; e; e = e.parentElement) {
      const cs = getComputedStyle(e);
      if (cs.backgroundImage && cs.backgroundImage !== 'none' && /gradient|url/.test(cs.backgroundImage)) { skip = true; break; }
      const c = parse(cs.backgroundColor); if (c && c.a > 0) { chain.push(c); if (c.a >= 1) break; }
    }
    if (skip) return null;
    let base = canvas; for (let i = chain.length - 1; i >= 0; i--) base = over(chain[i], base);
    return base;
  }
  const bad = [];
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  const seen = new Set(); let n = 0;
  while (walker.nextNode()) {
    const t = walker.currentNode; if (!t.nodeValue.trim()) continue;
    const el = t.parentElement; if (!el || seen.has(el)) continue; seen.add(el);
    if (['SCRIPT','STYLE','NOSCRIPT','OPTION'].includes(el.tagName)) continue;
    const r = el.getBoundingClientRect(); const cs = getComputedStyle(el);
    if (r.width < 1 || r.height < 1 || cs.visibility === 'hidden' || cs.display === 'none' || parseFloat(cs.opacity) === 0) continue;
    const fgc = parse(cs.color); const bg = bgOf(el); if (!fgc || !bg) continue;
    const fg = over(fgc, bg); n++;
    const size = parseFloat(cs.fontSize), bold = parseInt(cs.fontWeight) >= 700;
    const need = (size >= 24 || (size >= 18.66 && bold)) ? 3 : 4.5;
    const cr = ratio(fg, bg);
    if (cr < need) bad.push({txt: t.nodeValue.trim().slice(0, 40), cr: +cr.toFixed(2), need, fg: cs.color, bg: `rgb(${Math.round(bg.r)},${Math.round(bg.g)},${Math.round(bg.b)})`, tag: el.tagName + '.' + (el.className && el.className.baseVal === undefined ? el.className : '')});
  }
  return {dark, checked: n, bad};
})()
"""


def theme_checks(page):
    """Owner rule 2026-10-30: the UI follows the device's light/dark setting by default, live (no reload),
    with readable text in both schemes. The page is already logged in (real dashboard, real data)."""
    shots = os.environ.get("THEME_SHOTS_DIR")
    bgs = {}
    for scheme in ("light", "dark"):
        page.emulate_media(color_scheme=scheme)  # live switch: no reload, no navigation
        page.wait_for_timeout(400)
        bgs[scheme] = page.evaluate("getComputedStyle(document.body).backgroundColor")
        res = page.evaluate(THEME_CONTRAST_JS)
        assert res["dark"] == (scheme == "dark"), res
        assert res["checked"] > 10, f"theme scan saw too little text in {scheme}: {res}"
        assert not res["bad"], f"{scheme}: text below the WCAG AA contrast ratio: {res['bad'][:8]}"
        assert page.evaluate("getComputedStyle(document.documentElement).colorScheme") == "light dark"
        if shots:
            os.makedirs(shots, exist_ok=True)
            page.screenshot(path=f"{shots}/dashboard-{scheme}.png", full_page=False)
    assert bgs["light"] != bgs["dark"], f"page background did not change with the device scheme: {bgs}"
    metas = page.evaluate(
        "Array.from(document.querySelectorAll('meta[name=theme-color]')).map(m => m.media)")
    assert any("light" in m for m in metas) and any("dark" in m for m in metas), metas
    page.emulate_media(color_scheme="no-preference")


def passthrough_checks(page, vid):
    """Host Devices page (IOMMU status, PCI table, mediated devices) and the
    VM Hardware passthrough panel. CI runners have no vfio devices, so the
    device itself is refused by the host - and the UI shows why."""
    tok = token()
    page.goto(f"{BASE}/gpu")
    expect(page.locator("#pci-status")).to_contain_text("IOMMU", timeout=30000)
    st = api_get("/api/gpu/pci/status", tok)
    expect(page.locator("#pci-status")).to_contain_text(st["message"][:40])
    expect(page.locator("#pci-table")).to_be_visible()
    devs = api_get("/api/gpu/pci/devices", tok)
    page.select_option("#pci-class", "bridge")
    want = len([d for d in devs if d["class_name"] == "bridge"])
    if want:
        expect(page.locator("tr.pci-row")).to_have_count(want, timeout=30000)
        # a bridge is never offered for passthrough
        expect(page.locator(".pci-bind")).to_have_count(0)
    else:
        expect(page.locator("#pci-empty")).to_be_visible(timeout=30000)
    expect(page.locator("#mdev-section")).to_be_visible()
    mt = api_get("/api/gpu/mdev/types", tok)
    if not mt:
        expect(page.locator("#mdev-none")).to_be_visible()
    # VM Hardware > Host PCI devices: add by address, host refuses on Save
    page.goto(f"{BASE}/vms/{vid}/hardware")
    expect(page.locator("#vm-hostpci-fieldset")).to_be_visible(timeout=30000)
    expect(page.locator("#vm-hostpci-none")).to_be_visible()
    page.fill("#vm-hostpci-manual", "0000:ff:1f.7")
    page.locator("#vm-hostpci-add-manual").click()
    expect(page.locator(".vm-hostpci-row[data-device='0000:ff:1f.7']")).to_have_count(1)
    page.locator("#vm-hw-save").click()
    expect(page.locator("#vm-hw-error")).to_contain_text("does not exist", timeout=30000)
    assert not api_get(f"/api/vms/{vid}", tok)["hardware"].get("hostpci"), "refused device was stored"
    page.locator(".vm-hostpci-remove").click()
    expect(page.locator("#vm-hostpci-none")).to_be_visible()
    # PCI/mdev VMs are pinned: the migration API says why (running + hostpci
    # cannot be set up here without a device, so the unit tests cover that)


def metric_server_checks(page):
    """Monitoring > Metric Servers: add an InfluxDB 2.x server in the form,
    send a test (a real receiver gets the line protocol with the token), the
    row shows the result, edit keeps the token, a refusing target shows its
    error, Graphite over TCP, delete."""
    tok = token()
    got = []
    mode = {"status": 204}

    class H(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            n = int(self.headers.get("content-length", 0))
            got.append((self.path, {k.lower(): v for k, v in self.headers.items()}, self.rfile.read(n).decode()))
            self.send_response(mode["status"])
            body = b"" if mode["status"] == 204 else b'{"message":"token rejected"}'
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *a):
            pass

    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    gl = socket.socket()
    gl.bind(("127.0.0.1", 0))
    gl.listen(5)
    glines = []

    def graphite_accept():
        while True:
            try:
                c, _ = gl.accept()
            except OSError:
                return
            data = b""
            while True:
                chunk = c.recv(65536)
                if not chunk:
                    break
                data += chunk
            glines.append(data.decode())
            c.close()

    threading.Thread(target=graphite_accept, daemon=True).start()
    for old in api_get("/api/observability/metric-servers", tok):
        _req("DELETE", f"/api/observability/metric-servers/{old['id']}", tok)

    page.goto(f"{BASE}/monitoring/metric-servers")
    expect(page.locator("#ms-empty")).to_be_visible(timeout=30000)
    page.locator("#ms-add-influx").click()
    page.fill("#ms-name", "e2e-influx")
    page.fill("#ms-host", "127.0.0.1")
    page.fill("#ms-port", str(srv.server_address[1]))
    page.fill("#ms-org", "lab")
    page.fill("#ms-bucket", "hx")
    page.fill("#ms-token", "E2E-TOKEN")
    page.fill("#ms-interval", "3600")
    page.locator("#ms-save").click()
    row = page.locator("tr.ms-row[data-name='e2e-influx']")
    expect(row).to_be_visible(timeout=30000)
    shown = json.dumps(api_get("/api/observability/metric-servers", tok))
    assert "E2E-TOKEN" not in shown, shown
    n0 = len(got)
    row.locator(".ms-test").click()
    expect(page.locator("#ms-notice")).to_contain_text("data points", timeout=30000)
    assert len(got) > n0, got
    path, hdrs, body = got[-1]
    assert path.startswith("/api/v2/write?org=lab&bucket=hx"), path
    assert hdrs.get("authorization") == "Token E2E-TOKEN", hdrs
    assert "horcrux_node,node=" in body and "memory_total_bytes=" in body, body
    expect(row.locator(".ms-status")).to_contain_text("points", timeout=30000)
    # edit (token field shows the mask) keeps the stored token
    row.locator(".ms-edit").click()
    expect(page.locator("#ms-token")).to_have_value("********")
    page.fill("#ms-interval", "1800")
    page.locator("#ms-save").click()
    expect(page.locator("#ms-notice")).to_contain_text("Saved", timeout=30000)
    row.locator(".ms-test").click()
    expect(page.locator("#ms-notice")).to_contain_text("data points", timeout=30000)
    assert got[-1][1].get("authorization") == "Token E2E-TOKEN", got[-1][1]
    # a target that refuses: the row says why
    mode["status"] = 401
    row.locator(".ms-test").click()
    expect(page.locator("#ms-error")).to_contain_text("401", timeout=30000)
    expect(row.locator(".ms-status")).to_contain_text("failed", timeout=30000)
    mode["status"] = 204
    # Graphite over TCP
    page.locator("#ms-add-graphite").click()
    page.fill("#ms-name", "e2e-graphite")
    page.fill("#ms-host", "127.0.0.1")
    page.fill("#ms-port", str(gl.getsockname()[1]))
    page.fill("#ms-prefix", "e2e.hx")
    page.fill("#ms-interval", "3600")
    page.locator("#ms-save").click()
    grow = page.locator("tr.ms-row[data-name='e2e-graphite']")
    expect(grow).to_be_visible(timeout=30000)
    grow.locator(".ms-test").click()
    expect(page.locator("#ms-notice")).to_contain_text("data points", timeout=30000)
    wait_for(lambda: glines, "graphite delivery")
    assert "e2e.hx.nodes." in glines[-1] and ".cpu_percent " in glines[-1], glines[-1]
    # delete both, one after the other: each row must be gone (and stay gone
    # after the list reloads) before the next delete
    for name, r in (("e2e-influx", row), ("e2e-graphite", grow)):
        r.locator(".ms-delete").click()
        expect(page.locator("#ms-notice")).to_contain_text(f"Removed {name}", timeout=30000)
        expect(r).to_have_count(0, timeout=30000)
    expect(page.locator("tr.ms-row")).to_have_count(0, timeout=30000)
    left = api_get("/api/observability/metric-servers", tok)
    assert left == [], f"metric servers left after delete: {left}"
    srv.shutdown()
    gl.close()


def ovf_import_checks(page):
    """VMs > Import OVF / OVA: an OVA (real qemu-img VMDK + descriptor, served
    from a URL like a vendor download) is previewed in the UI (mapped CPU,
    memory, disk bus, NIC, warnings) and imported; the VM exists with a
    converted qcow2 disk of the same size."""
    import shutil
    import tempfile
    tok = token()
    work = tempfile.mkdtemp(prefix="e2e-ovf-")
    raw = os.path.join(work, "d.raw")
    with open(raw, "wb") as f:
        f.write(bytes(i % 251 for i in range(1 << 20)))
    subprocess.run(["qemu-img", "resize", "-f", "raw", raw, "1G"], check=True, capture_output=True)
    subprocess.run(["qemu-img", "convert", "-f", "raw", "-O", "vmdk", "-o", "subformat=streamOptimized",
                    raw, os.path.join(work, "e2e-disk1.vmdk")], check=True, capture_output=True)
    ovf = """<?xml version="1.0"?>
<Envelope xmlns="http://schemas.dmtf.org/ovf/envelope/1" xmlns:ovf="http://schemas.dmtf.org/ovf/envelope/1"
 xmlns:rasd="http://schemas.dmtf.org/wbem/wscim/1/cim-schema/2/CIM_ResourceAllocationSettingData">
 <References><File ovf:href="e2e-disk1.vmdk" ovf:id="f1"/></References>
 <DiskSection><Info>d</Info><Disk ovf:capacity="1" ovf:capacityAllocationUnits="byte * 2^30" ovf:diskId="d1" ovf:fileRef="f1"/></DiskSection>
 <VirtualSystem ovf:id="e2e"><Info>vm</Info><Name>E2E OVF Guest</Name>
  <OperatingSystemSection ovf:id="94"><Info>os</Info><Description>Debian GNU/Linux 12 (64-bit)</Description></OperatingSystemSection>
  <VirtualHardwareSection><Info>hw</Info>
   <Item><rasd:ElementName>cpu</rasd:ElementName><rasd:InstanceID>1</rasd:InstanceID><rasd:ResourceType>3</rasd:ResourceType><rasd:VirtualQuantity>2</rasd:VirtualQuantity></Item>
   <Item><rasd:AllocationUnits>byte * 2^20</rasd:AllocationUnits><rasd:ElementName>mem</rasd:ElementName><rasd:InstanceID>2</rasd:InstanceID><rasd:ResourceType>4</rasd:ResourceType><rasd:VirtualQuantity>384</rasd:VirtualQuantity></Item>
   <Item><rasd:ElementName>scsi</rasd:ElementName><rasd:InstanceID>3</rasd:InstanceID><rasd:ResourceSubType>lsilogic</rasd:ResourceSubType><rasd:ResourceType>6</rasd:ResourceType></Item>
   <Item><rasd:ElementName>disk</rasd:ElementName><rasd:HostResource>ovf:/disk/d1</rasd:HostResource><rasd:InstanceID>4</rasd:InstanceID><rasd:Parent>3</rasd:Parent><rasd:ResourceType>17</rasd:ResourceType></Item>
   <Item><rasd:Connection>LAN</rasd:Connection><rasd:ElementName>nic</rasd:ElementName><rasd:InstanceID>5</rasd:InstanceID><rasd:ResourceSubType>VmxNet3</rasd:ResourceSubType><rasd:ResourceType>10</rasd:ResourceType></Item>
   <Item><rasd:ElementName>cd</rasd:ElementName><rasd:InstanceID>6</rasd:InstanceID><rasd:ResourceType>15</rasd:ResourceType></Item>
  </VirtualHardwareSection></VirtualSystem></Envelope>"""
    with open(os.path.join(work, "e2e.ovf"), "w") as f:
        f.write(ovf)
    subprocess.run(["tar", "-cf", os.path.join(work, "e2e.ova"), "-C", work, "e2e.ovf", "e2e-disk1.vmdk"], check=True)
    probe = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    probe.connect(("192.0.2.1", 9))
    mirror = probe.getsockname()[0]
    probe.close()
    handler = lambda *a, **k: http.server.SimpleHTTPRequestHandler(*a, directory=work, **k)
    srv = http.server.ThreadingHTTPServer((mirror, 0), handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    url = f"http://{mirror}:{srv.server_address[1]}/e2e.ova"
    for v in api_get("/api/vms", tok):
        if v["id"].startswith("ovf-e2e-ovf-guest"):
            _req("DELETE", f"/api/vms/{v['id']}", tok)

    page.goto(f"{BASE}/vms")
    page.get_by_role("link", name="Import", exact=True).click()
    page.get_by_role("link", name="OVA / OVF").click()
    page.wait_for_url(f"{BASE}/vms/import-ovf")
    page.fill("#ovf-source", url)
    page.locator("#ovf-preview").click()
    plan = page.locator("#ovf-plan")
    expect(plan).to_contain_text("E2E OVF Guest", timeout=60000)
    expect(plan).to_contain_text("2 CPU(s), 384 MB memory")
    expect(page.locator("tr.ovf-disk")).to_have_count(1)
    expect(page.locator("tr.ovf-disk")).to_contain_text("scsi")
    expect(page.locator("#ovf-nics")).to_contain_text("virtio")
    expect(page.locator("#ovf-warnings")).to_contain_text("CD-ROM")
    assert not [v for v in api_get("/api/vms", tok) if v["name"] == "E2E OVF Guest"], "preview created a VM"
    page.locator("#ovf-import").click()
    expect(page.locator("#ovf-done")).to_contain_text("Imported as VM ovf-e2e-ovf-guest", timeout=180000)
    vm = next(v for v in api_get("/api/vms", tok) if v["id"] == "ovf-e2e-ovf-guest")
    assert vm["cpus"] == 2 and vm["memory"] == 384 and vm["disks"][0]["disk_type"] == "scsi", vm
    info = subprocess.run(["qemu-img", "info", "--output=json", vm["disks"][0]["path"]],
                          check=True, capture_output=True, text=True).stdout
    assert '"format": "qcow2"' in info and "1073741824" in info, info
    page.get_by_role("link", name="Open its hardware").click()
    page.wait_for_url(f"{BASE}/vms/ovf-e2e-ovf-guest/hardware")
    expect(page.locator("#vm-hw-cpus")).to_have_value("2", timeout=30000)
    # a refused source: the page says why
    page.goto(f"{BASE}/vms/import-ovf")
    page.fill("#ovf-source", "/etc/passwd")
    page.locator("#ovf-preview").click()
    expect(page.locator("#ovf-error")).to_contain_text("local import sources", timeout=30000)
    _req("DELETE", "/api/vms/ovf-e2e-ovf-guest", tok)
    srv.shutdown()
    shutil.rmtree(work, ignore_errors=True)


def esxi_import_checks(page):
    """VMs > Import from ESXi against a mock ESXi datastore browser (HTTPS,
    self-signed, basic auth): list, preview, import (disk bytes survive),
    a wrong password shows why."""
    import base64 as b64
    import shutil
    import tempfile
    tok = token()
    work = tempfile.mkdtemp(prefix="e2e-esxi-")
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=esxi.test",
                    "-keyout", f"{work}/k.pem", "-out", f"{work}/c.pem"], check=True, capture_output=True)
    flat = bytes(i % 249 for i in range(1 << 20))
    q = "?dcPath=ha%2ddatacenter&amp;dsName=datastore1"

    def page_of(items):
        return ("<html><body><table>" + "".join(f'<tr><td><a href="{h}">{t}</a></td></tr>' for h, t in items)
                + "</table></body></html>").encode()
    vmx = ('displayName = "esxi-e2e"\nguestOS = "ubuntu-64"\nnumvcpus = "2"\nmemsize = "512"\n'
           'scsi0.present = "TRUE"\nscsi0:0.present = "TRUE"\nscsi0:0.fileName = "e2e.vmdk"\n'
           'ethernet0.present = "TRUE"\nethernet0.virtualDev = "vmxnet3"\nethernet0.networkName = "LAN"\n').encode()
    site = {
        "/folder": page_of([(f"/folder{q}", "datastore1")]),
        "/folder@ds": page_of([(f"/folder/esxi-e2e{q}", "esxi-e2e/")]),
        "/folder/esxi-e2e@ds": page_of([(f"/folder/esxi-e2e/e2e.vmx{q}", "e2e.vmx"), (f"/folder/esxi-e2e/e2e.vmdk{q}", "e2e.vmdk"),
                                        (f"/folder/esxi-e2e/e2e-flat.vmdk{q}", "e2e-flat.vmdk")]),
        "/folder/esxi-e2e/e2e.vmx": vmx,
        "/folder/esxi-e2e/e2e.vmdk": b'createType="vmfsThin"\nRW 2048 VMFS "e2e-flat.vmdk"\n',
        "/folder/esxi-e2e/e2e-flat.vmdk": flat,
    }
    want_auth = "Basic " + b64.b64encode(b"root:esxi-pass").decode()

    class H(http.server.BaseHTTPRequestHandler):
        def _serve(self, head):
            from urllib.parse import urlsplit, unquote
            u = urlsplit(self.path)
            path = unquote(u.path)
            key = path + "@ds" if "dsName=" in u.query and (path + "@ds") in site else path
            if self.headers.get("Authorization") != want_auth:
                code, body = 401, b"no"
            elif key in site:
                code, body = 200, site[key]
            else:
                code, body = 404, b"missing"
            self.send_response(code)
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            if not head:
                self.wfile.write(body)

        def do_GET(self):
            self._serve(False)

        def do_HEAD(self):
            self._serve(True)

        def log_message(self, *a):
            pass

    probe = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    probe.connect(("192.0.2.1", 9))
    mirror = probe.getsockname()[0]
    probe.close()
    srv = http.server.ThreadingHTTPServer((mirror, 0), H)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(f"{work}/c.pem", f"{work}/k.pem")
    srv.socket = ctx.wrap_socket(srv.socket, server_side=True)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    for v in api_get("/api/vms", tok):
        if v["id"].startswith("ovf-esxi-e2e"):
            _req("DELETE", f"/api/vms/{v['id']}", tok)

    page.goto(f"{BASE}/vms")
    page.get_by_role("link", name="Import", exact=True).click()
    page.get_by_role("link", name="VMware ESXi").click()
    page.wait_for_url(f"{BASE}/vms/import-esxi")
    page.fill("#esxi-host", f"{mirror}:{srv.server_address[1]}")
    page.uncheck("#esxi-verify")  # local self-signed stand-in
    page.fill("#esxi-pass", "wrong")
    page.locator("#esxi-list").click()
    expect(page.locator("#esxi-error")).to_contain_text("refused the user name / password", timeout=30000)
    page.fill("#esxi-pass", "esxi-pass")
    page.locator("#esxi-list").click()
    row = page.locator("tr.esxi-vm[data-folder='esxi-e2e']")
    expect(row).to_be_visible(timeout=30000)
    row.locator(".esxi-preview").click()
    expect(page.locator("#esxi-plan")).to_contain_text("esxi-e2e -> VM ovf-esxi-e2e", timeout=30000)
    expect(page.locator("#esxi-plan")).to_contain_text("2 CPU(s), 512 MB memory")
    expect(page.locator("li.esxi-disk")).to_contain_text("scsi0:0 on scsi")
    expect(page.locator("#esxi-warnings")).to_contain_text("vmxnet3")
    assert not [v for v in api_get("/api/vms", tok) if v["id"].startswith("ovf-esxi-e2e")], "preview created a VM"
    page.locator("#esxi-import").click()
    expect(page.locator("#esxi-done")).to_contain_text("Imported as VM ovf-esxi-e2e", timeout=180000)
    vm = next(v for v in api_get("/api/vms", tok) if v["id"] == "ovf-esxi-e2e")
    assert vm["cpus"] == 2 and vm["memory"] == 512, vm
    raw = os.path.join(work, "back.raw")
    subprocess.run(["qemu-img", "convert", "-O", "raw", vm["disks"][0]["path"], raw], check=True, capture_output=True)
    with open(raw, "rb") as f:
        assert f.read(1 << 20) == flat, "disk bytes did not survive the copy + conversion"
    _req("DELETE", "/api/vms/ovf-esxi-e2e", tok)
    srv.shutdown()
    shutil.rmtree(work, ignore_errors=True)


def cluster_nodes_checks(context):
    """/ha/cluster on a fresh node: the local node is listed (the API used
    to return [] until a cluster was created), it has no Remove button, and a
    registered peer can be removed through a confirm dialog. The Idle power-down
    panel below the node table lists every node too (rows `.power-row`): the node
    rows are selected without them."""
    tok = token()
    nodes = api_get("/api/cluster/nodes", tok)
    local = [n for n in nodes if n["is_local"]]
    assert len(local) == 1, f"GET /api/cluster/nodes must list this node once: {nodes}"
    usage = api_get("/api/cluster/local-usage", tok)
    assert local[0]["memory_total"] == usage["memory_total"] > 0, (local[0], usage)
    assert local[0]["cpu_cores"] == usage["cpu_cores"] > 0, (local[0], usage)

    page = context.new_page()  # own dialog handling (the main page accepts all)
    dialogs = []
    answer = {"accept": False}

    def on_dialog(d):
        dialogs.append(d.message)
        d.accept() if answer["accept"] else d.dismiss()

    page.on("dialog", on_dialog)
    peer = "e2e-peer"
    try:
        api_status_delete = urllib.request.Request(
            f"{BASE}/api/cluster/nodes/{peer}", method="DELETE",
            headers={"Authorization": f"Bearer {tok}"})
        try:
            urlopen(api_status_delete)
        except urllib.error.HTTPError as e:
            assert e.code == 404, e.code
        page.goto(f"{BASE}/ha/cluster")
        me = page.locator("#cluster-node-table tbody tr", has_text="(this node)")
        expect(me).to_have_count(1, timeout=30000)
        expect(page.get_by_text("No cluster nodes configured")).to_have_count(0)
        expect(me).to_contain_text(local[0]["name"])
        expect(me.get_by_text("online", exact=True)).to_be_visible()
        expect(me.get_by_role("button", name="Remove")).to_have_count(0)
        qp = api_get("/api/cluster/quorum/plan", tok)
        expect(page.locator("#quorum-summary")).to_contain_text(
            f"{qp['total_votes']} votes in total; quorum needs {qp['quorum']}", timeout=30000)

        # Idle power-down: the automatic-loop switch drives PUT /api/cluster/power/auto
        auto0 = api_get("/api/cluster/power/auto", tok)
        if not auto0["forced_by_env"]:
            want = not auto0["enabled"]
            expect(page.locator("#power-auto-state")).to_contain_text(
                "Automatic power-down: " + ("on" if auto0["enabled"] else "off"), timeout=30000)
            try:
                page.locator("#power-auto-toggle").click()
                expect(page.locator("#power-auto-state")).to_contain_text(
                    "Automatic power-down: " + ("on" if want else "off"), timeout=30000)
                assert api_get("/api/cluster/power/auto", tok)["enabled"] is want
            finally:
                req = urllib.request.Request(
                    f"{BASE}/api/cluster/power/auto", method="PUT",
                    data=json.dumps({"enabled": auto0["enabled"]}).encode(),
                    headers={"Authorization": f"Bearer {tok}", "Content-Type": "application/json"})
                urlopen(req)

        # add a peer through the dialog, then remove it
        page.get_by_role("button", name="Add Node").first.click()
        page.get_by_placeholder("node-02").fill(peer)
        page.get_by_placeholder("192.168.1.100").fill("192.0.2.77")
        page.get_by_role("button", name="Add Node").last.click()
        row = page.locator("#cluster-node-table tbody tr", has_text=peer)
        expect(row).to_have_count(1, timeout=30000)

        # Cancel in the confirm dialog: nothing happens
        row.get_by_role("button", name="Remove").click()
        page.wait_for_timeout(1000)
        assert dialogs and f"Remove node {peer}" in dialogs[-1], dialogs
        expect(row).to_have_count(1)
        assert any(n["name"] == peer for n in api_get("/api/cluster/nodes", tok))

        # Confirm: DELETE /api/cluster/nodes/e2e-peer
        answer["accept"] = True
        row.get_by_role("button", name="Remove").click()
        # The success message shows as soon as the DELETE answers and clears
        # itself 3 s later, while the table reload that drops the row loads
        # several endpoints: on a busy runner the row can vanish after the
        # message is gone. Check the message first, then the row.
        expect(page.get_by_text(f"Node '{peer}' removed")).to_be_visible(timeout=30000)
        expect(page.locator("#cluster-node-table tbody tr", has_text=peer)).to_have_count(0, timeout=30000)
        assert not any(n["name"] == peer for n in api_get("/api/cluster/nodes", tok))
        expect(page.locator("#cluster-node-table tbody tr", has_text="(this node)")).to_have_count(1)
    finally:
        page.close()
    print("UI E2E: /ha/cluster lists this node, Remove node (confirm/cancel/delete), Quorum panel passed")


def ceph_placement_checks(page):
    """/storage/ceph shows where OSDs and monitors may go (GET /api/ceph/placement),
    also on a node with no Ceph cluster: this single node has no storage role/uplink
    proof, so the page must show exactly what the API says."""
    tok = token()
    plan = api_get("/api/ceph/placement", tok)
    page.goto(f"{BASE}/storage/ceph")
    osd = ", ".join(plan["osd_nodes"]) or "none"
    mon = ", ".join(plan["mon_nodes"]) or "none"
    expect(page.locator("#ceph-placement-osd")).to_have_text(f"OSD hosts: {osd}", timeout=30000)
    expect(page.locator("#ceph-placement-mon")).to_have_text(f"Monitor hosts: {mon}")
    for node, why in plan["osd_refused"]:
        expect(page.locator("#ceph-placement-refused")).to_contain_text(f"{node} cannot host OSDs: {why}")
    for w in plan["warnings"]:
        expect(page.locator("#ceph-placement-warnings")).to_contain_text(w)
    print("UI E2E: Ceph page placement panel matches /api/ceph/placement passed")


def vm_power_checks(page, vid):
    """The VM's own page has Proxmox-style power controls that really work (Start, then Stop after its
    confirmation), a deleted/mistyped VM and an unknown address say so with a way on, and no error text
    shows "HTTP 4xx" or a raw JSON object. `vid` is stopped on entry and on exit."""
    page.goto(f"{BASE}/vms/{vid}")
    bar = page.locator("#vm-power-bar")
    expect(bar).to_be_visible(timeout=30000)
    expect(page.locator("#vm-power-state")).to_contain_text("stopped", timeout=30000)
    expect(page.locator("#vm-power-stop")).to_be_disabled()
    expect(page.locator("#vm-power-shutdown")).to_be_disabled()
    page.locator("#vm-power-start").click()
    expect(page.locator("#vm-power-notice")).to_contain_text("is running", timeout=90000)
    expect(page.locator("#vm-power-state")).to_contain_text("running", timeout=30000)
    expect(page.locator("#vm-power-start")).to_be_disabled()
    page.locator("#vm-power-stop").click()  # confirm accepted by the page's dialog handler
    expect(page.locator("#vm-power-notice")).to_contain_text("is stopped", timeout=90000)
    expect(page.locator("#vm-power-state")).to_contain_text("stopped", timeout=30000)

    page.goto(f"{BASE}/vms/no-such-vm-e2e")
    expect(page.locator("#vmd-missing")).to_contain_text("VM not found", timeout=30000)
    expect(page.locator("#vmd-missing a[href='/vms']")).to_be_visible()
    body = page.locator("body").inner_text()
    assert "HTTP 404" not in body and '{"' not in body, body[:400]

    # the Hardware page has the same power controls and tabs, and a missing VM is explained there too
    page.goto(f"{BASE}/vms/{vid}/hardware")
    expect(page.locator("#vm-power-bar")).to_be_visible(timeout=30000)
    expect(page.locator("#vm-power-start")).to_be_enabled()
    expect(page.locator("#vm-tabs a", has_text="Summary")).to_have_attribute("href", f"/vms/{vid}")
    page.goto(f"{BASE}/vms/no-such-vm-e2e/hardware")
    expect(page.locator("#vm-hw-missing")).to_contain_text("no-such-vm-e2e", timeout=30000)
    expect(page.locator("#vm-hw-loading")).not_to_contain_text("Loading")

    page.goto(f"{BASE}/no/such/page")
    expect(page.locator("#page-not-found")).to_contain_text("/no/such/page", timeout=30000)
    expect(page.locator("#page-not-found a[href='/']")).to_be_visible()
    print("UI E2E: VM power bar, VM not found, unknown page passed")


def vm_hardware_checks(page, vid):
    """ISO library download, VM Hardware page (CD-ROM, boot order, CPUs),
    Host Bridges page, and the Migration Center's resource cards (they were
    rendered once, empty, before the VM list loaded - no Migrate button)."""
    # ---- Infrastructure > ISO Images: download from a URL ---------------
    iso_dir = "/tmp/e2e-isosrc"
    os.makedirs(iso_dir, exist_ok=True)
    with open(f"{iso_dir}/e2e-ui.iso", "wb") as f:
        f.write(b"\0" * 65536)
    handler = lambda *a, **k: http.server.SimpleHTTPRequestHandler(*a, directory=iso_dir, **k)
    # The API refuses to download from the node's own loopback, so the
    # mirror listens on this host's primary address (a UDP connect only
    # picks the source address; nothing is sent).
    probe = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    probe.connect(("192.0.2.1", 9))
    mirror = probe.getsockname()[0]
    probe.close()
    srv = http.server.ThreadingHTTPServer((mirror, 0), handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    tok = token()
    _req("DELETE", "/api/storage/isos/e2e-ui.iso", tok)
    page.goto(f"{BASE}/storage/isos")
    page.fill("#iso-url", f"http://{mirror}:{srv.server_address[1]}/e2e-ui.iso")
    page.locator("#iso-download").click()
    expect(page.locator("tr.iso-row[data-iso='e2e-ui.iso'] .iso-status")).to_have_text("ready", timeout=60000)
    iso = next(i for i in api_get("/api/storage/isos", tok) if i["name"] == "e2e-ui.iso")

    # ---- VM > Hardware: CD-ROM + boot order + CPUs, saved ----------------
    page.goto(f"{BASE}/vms")
    page.locator(f"tr[data-vm-id='{vid}']").get_by_role("link", name="Hardware").click()
    page.wait_for_url(f"{BASE}/vms/{vid}/hardware")
    expect(page.locator("#vm-cdrom option", has_text="e2e-ui.iso")).to_have_count(1, timeout=30000)
    page.select_option("#vm-cdrom", iso["path"])
    page.select_option("#vm-boot", "cdrom")
    page.fill("#vm-hw-cpus", "2")
    page.locator("#vm-hw-save").click()
    expect(page.locator("#vm-hw-notice")).to_contain_text("Saved", timeout=30000)
    v = api_get(f"/api/vms/{vid}", tok)
    assert v["cpus"] == 2 and v["hardware"]["cdrom"] == iso["path"], v
    assert v["hardware"]["boot"] == ["cdrom", "disk"], v["hardware"]
    # "Add network card" adds a row (or explains there is no bridge yet,
    # with a link to Host Bridges - never a dead end).
    page.locator("#vm-nic-add").click()
    expect(page.locator(".vm-nic-row")).to_have_count(1)
    if page.locator("#vm-no-bridges").count():
        page.locator("#vm-no-bridges a").click()
        page.wait_for_url(f"{BASE}/network/bridges")
    # eject so the ISO can be deleted
    _req("PUT", f"/api/vms/{vid}/config", tok, {"hardware": {"cdrom": None}})
    _req("DELETE", "/api/storage/isos/e2e-ui.iso", tok)

    # ---- VM > Hardware: System (CPU type, chipset) + Disks -----------------
    # (the NIC step above may have followed the link to Host Bridges)
    page.goto(f"{BASE}/vms/{vid}/hardware")
    expect(page.locator("#vm-system")).to_be_visible(timeout=30000)
    page.select_option("#vm-cpu-type", "qemu64")
    page.select_option("#vm-machine", "q35")
    page.locator("#vm-hw-save").click()
    expect(page.locator("#vm-hw-notice")).to_contain_text("Saved", timeout=30000)
    v = api_get(f"/api/vms/{vid}", tok)
    assert v["hardware"].get("cpu_type") == "qemu64" and v["hardware"].get("machine") == "q35", v["hardware"]
    n_disks = len(v["disks"])
    page.fill("#vm-disk-add-size", "1")
    page.select_option("#vm-disk-add-bus", "scsi")
    page.locator("#vm-disk-add").click()
    expect(page.locator("#vm-disk-notice")).to_contain_text("Added", timeout=30000)
    expect(page.locator(".vm-disk-row")).to_have_count(n_disks + 1)
    v = api_get(f"/api/vms/{vid}", tok)
    assert len(v["disks"]) == n_disks + 1 and v["disks"][-1]["disk_type"] == "scsi", v["disks"]
    last = page.locator(f".vm-disk-row[data-disk='{n_disks}']")
    last.locator(".vm-disk-delete-file").check()
    last.locator(".vm-disk-detach").click()
    expect(page.locator("#vm-disk-notice")).to_contain_text("detached", timeout=30000)
    assert len(api_get(f"/api/vms/{vid}", tok)["disks"]) == n_disks
    # per-disk I/O limits: edit, save, reload, clear
    row0 = page.locator(".vm-disk-row[data-disk='0']")
    row0.locator(".vm-disk-bps-rd").fill("100")
    row0.locator(".vm-disk-bps-wr").fill("40")
    row0.locator(".vm-disk-iops-wr").fill("500")
    row0.locator(".vm-disk-apply").click()
    expect(page.locator("#vm-disk-notice")).to_contain_text("disk0 saved", timeout=30000)
    thr = api_get(f"/api/vms/{vid}", tok)["disks"][0].get("throttle")
    assert thr == {"bps_rd": 104857600, "bps_wr": 41943040, "iops_wr": 500}, thr
    page.reload()
    row0 = page.locator(".vm-disk-row[data-disk='0']")
    expect(row0.locator(".vm-disk-bps-rd")).to_have_value("100", timeout=30000)
    expect(row0.locator(".vm-disk-bps-wr")).to_have_value("40")
    expect(row0.locator(".vm-disk-iops-rd")).to_have_value("")
    for c in ("bps-rd", "bps-wr", "iops-wr"):
        row0.locator(f".vm-disk-{c}").fill("")
    row0.locator(".vm-disk-apply").click()
    expect(page.locator("#vm-disk-notice")).to_contain_text("disk0 saved", timeout=30000)
    assert not api_get(f"/api/vms/{vid}", tok)["disks"][0].get("throttle"), "limits cleared"
    _req("PUT", f"/api/vms/{vid}/config", tok, {"hardware": {"machine": "i440fx"}})

    # ---- Infrastructure > Host Bridges renders -----------------------------
    page.goto(f"{BASE}/network/bridges")
    expect(page.locator("#bridge-table")).to_be_visible(timeout=30000)
    expect(page.locator("#bridge-create-form")).to_be_visible()

    # ---- HA > Migration Center lists the VM with a Migrate button -----------
    # A standalone node has no target: the page says so and offers no Migrate button at all.
    page.goto(f"{BASE}/ha/migration")
    card = page.locator("#migration-vm-grid .resource-card", has_text=v["name"])
    expect(card).to_have_count(1, timeout=30000)
    expect(page.locator("#migration-no-peers")).to_contain_text("not part of a cluster", timeout=30000)
    expect(card.get_by_role("button", name="Migrate")).to_have_count(0)

    # With an online peer in the node list (stubbed: CI has one node) Migrate opens the dialog.
    # (route.fetch would not trust the node's CA, so the real list comes from api_get)
    nodes = api_get("/api/cluster/nodes", tok)
    peer = dict(nodes[0]) if nodes else {"architecture": "x86_64", "cpu_cores": 2}
    peer.update({"id": 9999, "name": "e2e-peer", "ip": "192.0.2.2", "status": "online", "is_local": False})
    page.route("**/api/cluster/nodes", lambda route: route.fulfill(json=nodes + [peer]))
    page.goto(f"{BASE}/ha/migration")
    card = page.locator("#migration-vm-grid .resource-card", has_text=v["name"])
    expect(card).to_have_count(1, timeout=30000)
    expect(page.locator("#migration-no-peers")).to_have_count(0)
    migrate = card.get_by_role("button", name="Migrate")
    expect(migrate).to_be_enabled(timeout=30000)
    migrate.click()
    expect(page.locator(".modal-content", has_text="Migrate Resource")).to_be_visible()
    # a stopped VM is offered an offline migration
    expect(page.locator(".modal-content select").nth(1)).to_have_value("offline")
    page.locator(".modal-content .modal-close").click()
    page.unroute("**/api/cluster/nodes")
    srv.shutdown()

    # ---- Monitoring overview buttons do something (they had no handler) --
    page.goto(f"{BASE}/monitoring")
    with page.expect_download(timeout=30000) as dl:
        page.locator("#monitoring-export").click()
    data = json.loads(open(dl.value.path()).read())
    assert "exported_at" in data and "node" in data and "vms" in data, data
    page.get_by_role("link", name="Configure Alerts").click()
    page.wait_for_url(f"{BASE}/monitoring/alerts")


def storage_volume_checks(page, vid):
    """Storage page volume view and VM disks placed on a storage pool."""
    import shutil
    tok = token()
    # disk-backed dir: /tmp is a tmpfs on Debian 13 nodes (< 1 GB free on a 2 GB VM), where creating the 1 GB
    # volume is refused with "Not enough space in pool ... Available: 0GB" (VM-cluster ui.flows, 2026-11-10)
    pool_dir = "/var/tmp/e2e-ui-pool"
    shutil.rmtree(pool_dir, ignore_errors=True)
    os.makedirs(pool_dir)
    pool = api_post("/api/storage/pools", tok,
                    {"name": "e2e-ui-pool", "storage_type": "directory", "path": pool_dir})
    pid = pool["id"]

    # ---- Infrastructure > Storage: list / create / grow / delete volumes --
    page.goto(f"{BASE}/storage")
    card = page.locator(".storage-card", has_text="e2e-ui-pool")
    expect(card).to_have_count(1, timeout=30000)
    card.locator(".pool-volumes-toggle").click()
    vols = card.locator(".pool-volumes")
    expect(vols.locator(".empty-volumes")).to_be_visible(timeout=30000)
    vols.locator(".pool-volume-name").fill("e2e-vol")
    vols.locator(".pool-volume-size-input").fill("1")
    vols.locator(".pool-volume-create-btn").click()
    row = vols.locator("tr.pool-volume[data-volume='e2e-vol']")
    expect(row).to_have_count(1, timeout=30000)
    assert os.path.isfile(f"{pool_dir}/e2e-vol.qcow2")
    row.locator(".pool-volume-grow-size").fill("2")
    row.locator(".pool-volume-grow").click()
    expect(vols.locator(".pool-volume-notice")).to_contain_text("is now 2.0 GB", timeout=30000)
    row.locator(".pool-volume-delete").click()
    expect(row).to_have_count(0, timeout=30000)
    assert not os.path.exists(f"{pool_dir}/e2e-vol.qcow2")

    # ---- VM > Hardware: Add disk on the pool ------------------------------
    page.goto(f"{BASE}/vms/{vid}/hardware")
    expect(page.locator("#vm-disk-add-storage option", has_text="e2e-ui-pool")).to_have_count(1, timeout=30000)
    n_disks = len(api_get(f"/api/vms/{vid}", tok)["disks"])
    page.fill("#vm-disk-add-size", "1")
    page.select_option("#vm-disk-add-storage", pid)
    page.locator("#vm-disk-add").click()
    expect(page.locator("#vm-disk-notice")).to_contain_text("Added", timeout=30000)
    d = api_get(f"/api/vms/{vid}", tok)["disks"][-1]
    assert d.get("storage") == pid and d["path"].startswith(pool_dir + "/"), d
    assert os.path.isfile(d["path"]), d
    expect(page.locator(f".vm-disk-row[data-disk='{n_disks}'] .vm-disk-pool")).to_have_text("e2e-ui-pool")

    # The pool lists the VM's disk and refuses to delete it.
    page.goto(f"{BASE}/storage")
    card = page.locator(".storage-card", has_text="e2e-ui-pool")
    card.locator(".pool-volumes-toggle").click()
    name = os.path.basename(d["path"])[: -len(".qcow2")]
    row = card.locator(f"tr.pool-volume[data-volume='{name}']")
    expect(row).to_have_count(1, timeout=30000)
    row.locator(".pool-volume-delete").click()
    expect(card.locator(".pool-volume-error")).to_contain_text("is a disk of VM", timeout=30000)
    assert os.path.isfile(d["path"])

    # ---- Create VM: disk0 on the pool --------------------------------------
    page.goto(f"{BASE}/vms/create")
    expect(page.locator("#vm-create-disk0-storage option", has_text="e2e-ui-pool")).to_have_count(1, timeout=30000)

    # ---- Create VM: "Add disk" rows, disk1 on the pool -----------------------
    # (the first click used to loop forever re-rendering the rows and crash
    # the tab; edits in one row must survive adding/removing others)
    page.locator(".form-group", has_text="VM Name").locator("input").fill("e2e-ui-multidisk")
    for rid, val in (("vm-memory", "512"), ("vm-disk", "10")):
        page.check(f"#{rid}-custom")
        page.fill(f"#{rid}-input", val)
    page.locator("#vm-create-add-disk").click()
    expect(page.locator(".vm-create-disk")).to_have_count(1, timeout=10000)
    disk1 = page.locator(".vm-create-disk[data-disk='1']")
    expect(page.locator("#vm-create-disk1-storage option", has_text="e2e-ui-pool")).to_have_count(1)
    page.select_option("#vm-create-disk1-storage", pid)
    disk1.locator(".vm-create-disk-size").fill("1")
    disk1.locator(".vm-create-disk-size").dispatch_event("change")
    page.select_option("#vm-create-disk1-bus", "scsi")
    # a second row, removed again: disk1 keeps its pool, size and bus
    page.locator("#vm-create-add-disk").click()
    expect(page.locator(".vm-create-disk")).to_have_count(2, timeout=10000)
    page.locator(".vm-create-disk[data-disk='2']").get_by_role("button", name="Remove").click()
    expect(page.locator(".vm-create-disk")).to_have_count(1, timeout=10000)
    expect(page.locator("#vm-create-disk1-storage")).to_have_value(pid)
    expect(disk1.locator(".vm-create-disk-size")).to_have_value("1")
    expect(page.locator("#vm-create-disk1-bus")).to_have_value("scsi")
    page.locator("button[type=submit]").click()
    # Create opens the new VM's page (like Proxmox), not the list.
    page.wait_for_url(re.compile(rf"{re.escape(BASE)}/vms/(?!create$)[^/]+$"), timeout=120000)
    mvm = next(v for v in api_get("/api/vms", tok) if v["name"] == "e2e-ui-multidisk")
    assert len(mvm["disks"]) == 2, mvm["disks"]
    md = mvm["disks"][1]
    assert md.get("storage") == pid and md["path"].startswith(pool_dir + "/"), md
    assert md["size_gb"] == 1 and md["disk_type"] == "scsi", md
    assert os.path.isfile(md["path"]), md
    assert not mvm["disks"][0].get("storage") and not mvm["disks"][0]["path"].startswith(pool_dir), mvm["disks"][0]
    _req("DELETE", f"/api/vms/{mvm['id']}", tok)
    assert not os.path.exists(md["path"]), md

    # Clean up: detach + delete the pool disk, then the pool.
    _req("DELETE", f"/api/vms/{vid}/disks/{n_disks}?delete_file=true", tok)
    assert not os.path.exists(d["path"])
    _req("DELETE", f"/api/storage/pools/{pid}", tok)
    shutil.rmtree(pool_dir, ignore_errors=True)


def _free_port():
    import socket
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def _s3_get(port, bucket, key, ak, sk, region="us-east-1"):
    """GET an object with an access key, signed by curl (SigV4)."""
    r = subprocess.run(["curl", "-s", "-o", "/dev/null", "-w", "%{http_code}",
                        "--aws-sigv4", f"aws:amz:{region}:s3", "--user", f"{ak}:{sk}",
                        f"http://127.0.0.1:{port}/{bucket}/{key}"], capture_output=True, text=True)
    return int(r.stdout.strip() or 0)


def s3_gateway_checks(page):
    """NAS > S3 Gateway page end to end against the real server (silo + mcli
    installed by ci/install-s3-gateway.sh): start, bucket, upload, download,
    S3 user, access key used by a real S3 client, Rotate, Disable, Delete,
    bucket delete, stop."""
    tok = token()
    _req("POST", "/api/nas/s3/stop", tok, {})
    port, cport = _free_port(), _free_port()
    _req("PUT", "/api/nas/s3/config", tok, {"address": "127.0.0.1", "port": port, "console_port": cport})
    page.goto(f"{BASE}/nas/s3")
    expect(page.locator("#s3-state")).to_have_text("Stopped", timeout=30000)
    expect(page.locator("#s3-missing")).to_have_count(0)
    page.locator("#s3-start").click()
    try:
        expect(page.locator("#s3-state")).to_have_text("Running", timeout=200000)
    except AssertionError:
        err = page.locator("#s3-error")
        print("S3-DIAG error alert:", err.inner_text() if err.count() else "(none)")
        print("S3-DIAG api status:", _req("GET", "/api/nas/s3/status", tok))
        raise
    expect(page.locator("#s3-endpoint")).to_contain_text(f":{port}")

    bucket = "e2e-ui-bucket"
    page.locator("#s3-bucket-name").fill(bucket)
    page.locator("#s3-bucket-create").click()
    row = page.locator(f"tr[data-bucket='{bucket}']")
    expect(row).to_be_visible(timeout=30000)
    row.locator(".s3-browse").click()
    expect(page.locator("#s3-objects")).to_be_visible()
    payload = b"hello from the Horcrux UI\n"
    page.set_input_files("#s3-upload-file", files=[{"name": "hello.txt", "mimeType": "text/plain", "buffer": payload}])
    # Like a user, take longer than one status poll (3 s) between choosing the
    # file and clicking Upload: a poll that re-renders the form loses the file
    # ("Choose a file to upload").
    page.wait_for_timeout(4000)
    assert page.eval_on_selector("#s3-upload-file", "e => e.files.length") == 1, "chosen file lost before Upload"
    page.locator("#s3-upload").click()
    expect(page.locator("tr[data-key='hello.txt']")).to_be_visible(timeout=30000)
    with page.expect_download(timeout=30000) as dl:
        page.locator("tr[data-key='hello.txt'] .s3-download").click()
    assert open(dl.value.path(), "rb").read() == payload

    # S3 user (read-only) and an access key for it
    page.locator("#s3-tab-users").click()
    page.locator("#s3-user-name").fill("e2e-ui-user")
    page.select_option("#s3-user-policy", "readonly")
    page.locator("#s3-user-create").click()
    expect(page.locator("tr[data-user='e2e-ui-user']")).to_be_visible(timeout=30000)
    expect(page.locator("#s3-secret")).to_be_visible()
    page.locator("#s3-secret button").click()

    page.locator("#s3-tab-keys").click()
    page.select_option("#s3-key-user", "e2e-ui-user")
    page.locator("#s3-key-desc").fill("e2e ui key")
    page.locator("#s3-key-create").click()
    expect(page.locator("#s3-secret")).to_be_visible(timeout=30000)
    ak = page.locator("#s3-secret-access").inner_text().strip()
    sk = page.locator("#s3-secret-secret").inner_text().strip()
    assert len(sk) >= 20, sk
    assert _s3_get(port, bucket, "hello.txt", ak, sk) == 200, "new key reads the object"
    page.locator("#s3-secret button").click()
    key_row = page.locator(f"tr[data-key='{ak}']")
    expect(key_row).to_contain_text("e2e-ui-user")

    # Rotate: the page shows a new secret; the old one is refused
    key_row.locator(".s3-key-rotate").click()
    expect(page.locator("#s3-secret")).to_contain_text("New secret", timeout=30000)
    sk2 = page.locator("#s3-secret-secret").inner_text().strip()
    assert sk2 and sk2 != sk
    page.locator("#s3-secret button").click()
    assert _s3_get(port, bucket, "hello.txt", ak, sk) == 403, "old secret refused after Rotate"
    assert _s3_get(port, bucket, "hello.txt", ak, sk2) == 200, "rotated secret works"

    # Disable / Enable
    key_row.locator(".s3-key-toggle").click()
    expect(key_row).to_have_attribute("data-enabled", "false", timeout=30000)
    assert _s3_get(port, bucket, "hello.txt", ak, sk2) == 403, "disabled key refused"
    key_row.locator(".s3-key-toggle").click()
    expect(key_row).to_have_attribute("data-enabled", "true", timeout=30000)

    # Delete key (confirm dialog accepted by the page handler)
    key_row.locator(".s3-key-delete").click()
    expect(key_row).to_have_count(0, timeout=30000)
    assert _s3_get(port, bucket, "hello.txt", ak, sk2) == 403, "deleted key refused"

    page.locator("#s3-tab-users").click()
    page.locator("tr[data-user='e2e-ui-user'] .s3-user-delete").click()
    expect(page.locator("tr[data-user='e2e-ui-user']")).to_have_count(0, timeout=30000)

    page.locator("#s3-tab-buckets").click()
    page.locator(f"tr[data-bucket='{bucket}'] .s3-bucket-delete").click()
    expect(page.locator(f"tr[data-bucket='{bucket}']")).to_have_count(0, timeout=30000)

    page.locator("#s3-stop").click()
    expect(page.locator("#s3-state")).to_have_text("Stopped", timeout=60000)
    import socket
    try:
        socket.create_connection(("127.0.0.1", port), timeout=2).close()
        raise AssertionError("S3 port still open after Stop")
    except OSError:
        pass
    print("UI E2E: S3 gateway (start, bucket, upload/download, user, key rotate/disable/delete, stop) passed")


def monitoring_dashboard_checks(page):
    """Monitoring overview draws real trend charts; Monitoring > Dashboards
    creates, saves, reloads, edits and deletes a user-defined dashboard."""
    page.goto(f"{BASE}/monitoring")
    cpu = page.locator("#performance-trends .metric-panel[data-query='horcrux_node_cpu_usage_percent']")
    expect(cpu.locator("polyline.series")).to_have_count(1, timeout=60000)
    expect(page.locator("#performance-trends")).not_to_contain_text("coming soon")
    page.select_option("#trend-range", "900")
    expect(cpu.locator("polyline.series")).to_have_count(1, timeout=30000)

    for d in api_get("/api/monitoring/dashboards", token()):
        if d["name"].startswith("E2E dashboard"):
            _req("DELETE", f"/api/monitoring/dashboards/{d['id']}", token())
    page.goto(f"{BASE}/monitoring/dashboards")
    expect(page.locator("body")).not_to_contain_text("coming soon")
    page.locator("#create-dashboard").click()
    expect(page.locator("#dashboard-editor")).to_be_visible()
    page.locator("#dash-name").fill("E2E dashboard")
    page.select_option("#dash-range", "15m")
    page.locator("#add-panel").click()
    p2 = page.locator(".panel-editor[data-index='1']")
    p2.locator(".panel-title").fill("Load now")
    p2.locator(".panel-title").press("Tab")
    p2.locator(".panel-query").fill("horcrux_node_load1")
    p2.locator(".panel-query").press("Tab")
    p2.locator(".panel-chart").select_option("stat")
    page.locator("#save-dashboard").click()
    expect(page.locator("#dashboard-title")).to_have_text("E2E dashboard", timeout=30000)
    page.wait_for_url(re.compile(r".*/monitoring/dashboards\?id=.+"), timeout=30000)
    expect(page.locator("#dashboard-view .metric-panel")).to_have_count(2)
    expect(page.locator("#dashboard-view .metric-panel").nth(0).locator("polyline.series")).to_have_count(1, timeout=60000)
    expect(page.locator("#dashboard-view .metric-panel").nth(1).locator(".stat-value")).to_have_count(1, timeout=60000)

    # saved: survives a full reload
    url = page.url
    page.goto(url)
    expect(page.locator("#dashboard-title")).to_have_text("E2E dashboard", timeout=30000)
    expect(page.locator("#dashboard-view .metric-panel")).to_have_count(2)
    stored = [d for d in api_get("/api/monitoring/dashboards", token()) if d["name"] == "E2E dashboard"]
    assert len(stored) == 1 and [p["query"] for p in stored[0]["panels"]] == [
        "horcrux_node_cpu_usage_percent", "horcrux_node_load1"], stored

    # edit: rename, drop the first panel
    page.locator("#edit-dashboard").click()
    page.locator("#dash-name").fill("E2E dashboard v2")
    page.locator(".panel-editor[data-index='0'] .panel-remove").click()
    page.locator("#save-dashboard").click()
    expect(page.locator("#dashboard-title")).to_have_text("E2E dashboard v2", timeout=30000)
    expect(page.locator("#dashboard-view .metric-panel")).to_have_count(1)

    page.locator("#delete-dashboard").click()
    expect(page.locator("#dashboard-notice")).to_contain_text("deleted", timeout=30000)
    assert not [d for d in api_get("/api/monitoring/dashboards", token()) if d["name"].startswith("E2E dashboard")]
    print("UI E2E: monitoring trends + user-defined dashboards passed")


def users_edit_checks(page):
    """Access > Users: the row's edit icon opens a working edit form."""
    tok = token()
    _req("DELETE", "/api/users/e2e-edit-user", tok)
    api_post("/api/users", tok, {"username": "e2e-edit-user", "password": "e2e-edit-pass-1"})
    page.goto(f"{BASE}/auth/users")
    row = page.locator("tr", has_text="e2e-edit-user")
    expect(row).to_be_visible(timeout=30000)
    row.locator(".edit-btn").click()
    expect(page.locator("#edit-user-panel")).to_be_visible()
    page.locator("#edit-comment").fill("edited from the UI")
    page.locator("#edit-email").fill("e2e-edit@errant.solutions")
    page.locator("#edit-save").click()
    expect(page.locator("#edit-user-panel")).to_have_count(0, timeout=30000)
    u = next(u for u in api_get("/api/users", tok) if u["username"] == "e2e-edit-user")
    assert u.get("comment") == "edited from the UI" and u.get("email") == "e2e-edit@errant.solutions", u
    expect(row).to_contain_text("edited from the UI", timeout=30000)
    _req("DELETE", "/api/users/e2e-edit-user", tok)
    print("UI E2E: users edit icon passed")


def nas_share_checks(page):
    """NAS > Shares: the dashboard's Create Share opens a working form (it linked to a route that did not
    exist), a created share is listed (the list used to fail to parse and always said "No shares"), Edit
    saves, Delete removes it."""
    tok = token()
    share_dir = "/tmp/e2e-nas-share"
    for s in api_get("/api/nas/shares", tok):
        if s["name"] == "e2e-share":
            _req("DELETE", f"/api/nas/shares/{s['id']}", tok)
    page.goto(f"{BASE}/nas")
    page.get_by_role("link", name="Create Share").click()
    expect(page.locator("#nas-share-form")).to_be_visible(timeout=30000)
    page.locator("#nas-share-name").fill("e2e-share")
    page.locator("#nas-share-path").fill(share_dir)
    page.locator("#nas-share-desc").fill("from the UI")
    page.locator("#nas-share-save").click()
    row = page.locator("tr.nas-share-row[data-share='e2e-share']")
    expect(row).to_contain_text("from the UI", timeout=30000)
    assert os.path.isdir(share_dir), share_dir
    row.locator(".nas-share-edit").click()
    expect(page.locator("#nas-share-path")).to_be_disabled()
    page.locator("#nas-share-desc").fill("edited")
    page.locator("#nas-share-save").click()
    expect(row).to_contain_text("edited", timeout=30000)
    s = next(s for s in api_get("/api/nas/shares", tok) if s["name"] == "e2e-share")
    assert s["description"] == "edited", s
    row.locator(".nas-share-delete").click()  # confirm accepted by the page's dialog handler
    expect(row).to_have_count(0, timeout=30000)
    assert not any(s["name"] == "e2e-share" for s in api_get("/api/nas/shares", tok))
    print("UI E2E: NAS shares create/edit/delete passed")


def nas_protection_checks(page):
    """NAS > Snapshots & Replication: a policy and a task made on the page are listed, "Run now" ends in a
    result the page shows (this node has no such pool, so the result is a failure with its reason; the same
    run on real pools is nas_zfs_auto_e2e.sh), the result is still there after a reload, Pause/Resume and
    Delete work. The list used to answer 500 (columns the migrations never made)."""
    tok = token()
    for p in api_get("/api/nas/snapshot-policies", tok):
        if p["name"].startswith("e2e-ui-"):
            _req("DELETE", f"/api/nas/snapshot-policies/{p['id']}", tok)
    for t in api_get("/api/nas/replication/tasks", tok):
        if t["name"].startswith("e2e-ui-"):
            _req("DELETE", f"/api/nas/replication/tasks/{t['id']}", tok)
    page.goto(f"{BASE}/nas/protection")
    expect(page.locator("#policy-table")).to_be_visible(timeout=30000)
    expect(page.locator("#protection-error")).to_have_count(0)
    page.locator("#pol-name").fill("e2e-ui-policy")
    page.locator("#pol-dataset").fill("e2enopool/data")
    page.locator("#pol-add").click()
    row = page.locator("tr.policy-row[data-name='e2e-ui-policy']")
    expect(row).to_contain_text("e2enopool/data", timeout=30000)
    expect(row).to_contain_text("never run")
    row.get_by_role("button", name="Run now").click()
    expect(row.locator(".last-result")).to_contain_text("failed", timeout=60000)
    msg = row.locator(".last-result").inner_text()
    assert len(msg.strip()) > len("failed") + 5, msg   # the reason is on the page
    page.reload()
    row = page.locator("tr.policy-row[data-name='e2e-ui-policy']")
    expect(row.locator(".last-result")).to_contain_text("failed", timeout=30000)
    row.get_by_role("button", name="Pause").click()
    expect(row).to_contain_text("(paused)", timeout=30000)
    row.get_by_role("button", name="Resume").click()
    expect(row).not_to_contain_text("(paused)", timeout=30000)
    page.locator("#task-name").fill("e2e-ui-task")
    page.locator("#task-source").fill("e2enopool/data")
    page.locator("#task-target").fill("e2enopool2/copy")
    page.locator("#task-schedule").fill("")
    page.locator("#task-add").click()
    trow = page.locator("tr.task-row[data-name='e2e-ui-task']")
    expect(trow).to_contain_text("this node", timeout=30000)
    trow.get_by_role("button", name="Run now").click()
    expect(trow.locator(".last-result")).to_contain_text("failed", timeout=60000)
    assert len(trow.locator(".last-result").inner_text().strip()) > len("failed") + 5
    row.get_by_role("button", name="Delete").click()  # confirm accepted by the page's dialog handler
    expect(row).to_have_count(0, timeout=30000)
    trow.get_by_role("button", name="Delete").click()
    expect(trow).to_have_count(0, timeout=30000)
    assert not any(p["name"].startswith("e2e-ui-") for p in api_get("/api/nas/snapshot-policies", tok))
    assert not any(t["name"].startswith("e2e-ui-") for t in api_get("/api/nas/replication/tasks", tok))
    print("UI E2E: NAS snapshot policies and replication tasks page passed")


def template_checks(page):
    """VM Templates (Operations menu): the row shows the template disk's real
    size, "New VM" deploys a linked clone backed by the template disk (with a
    link to the new VM), and Delete removes the template from the page."""
    tok = token()
    api_post("/api/vms", tok, {"id": TPL_VM, "name": TPL_VM, "hypervisor": "qemu",
                               "architecture": "x86_64", "cpus": 1, "memory": 128,
                               "disk_size": 1, "status": "stopped"})
    tpl = api_post("/api/templates", tok, {"vm_id": TPL_VM, "name": TPL_NAME})
    tid = tpl["id"]
    assert tpl.get("virtual_size_bytes") == 1024 ** 3, tpl
    page.goto(f"{BASE}/templates")
    row = page.locator(f".template-row[data-template-id='{tid}']")
    expect(row.locator(".template-size")).to_contain_text("1.0 GiB", timeout=30000)
    assert "0 B" != row.locator(".template-size").inner_text().strip()
    row.locator(".template-deploy").click()
    page.fill("#template-clone-name", TPL_CLONE)
    page.select_option("#template-clone-mode", "linked")
    expect(page.locator("#template-clone-linked-help")).to_be_visible()
    page.locator("#template-clone-submit").click()
    expect(page.locator("#template-notice-link")).to_be_visible(timeout=120000)
    assert wait_for(lambda: any(v["name"] == TPL_CLONE for v in api_get("/api/vms", tok)),
                    "VM deployed from the template", timeout=120)
    vm = next(v for v in api_get("/api/vms", tok) if v["name"] == TPL_CLONE)
    assert vm["disk_size"] == 1 and vm["disks"][0]["size_gb"] == 1, vm
    info = json.loads(subprocess.run(
        ["qemu-img", "info", "--output=json", "-U", vm["disks"][0]["path"]],
        capture_output=True, text=True, check=True).stdout)
    base = info.get("full-backing-filename") or info.get("backing-filename")
    assert base and os.path.realpath(base) == os.path.realpath(tpl["disk_path"]), info
    _req("DELETE", f"/api/vms/{vm['id']}", tok)
    row.locator(".template-delete").click()  # confirm accepted by the page's dialog handler
    expect(row).to_have_count(0, timeout=30000)
    assert not any(t["id"] == tid for t in api_get("/api/templates", tok))
    _req("DELETE", f"/api/vms/{TPL_VM}", tok)
    print("UI E2E: templates (real size, linked clone, delete) passed")


def ui_login(page, user, password):
    page.goto(f"{BASE}/login")
    page.fill("#login-username", user)
    page.fill("#login-password", password)
    page.locator("#login-submit").click()


def ui_logout(page):
    page.locator("#logout-button").click()
    page.wait_for_url(f"{BASE}/login")


def access_control_checks(context, page):
    tok = token()
    # http on the HTTPS port redirects
    plain = BASE.replace("https://", "http://", 1)

    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, *args, **kwargs):
            return None

    try:
        urllib.request.build_opener(NoRedirect).open(f"{plain}/vms")
        raise AssertionError("plain HTTP was served")
    except urllib.error.HTTPError as e:
        assert e.code == 308 and e.headers["Location"].startswith("https://"), (e.code, e.headers)

    # ---- admin pages: permissions/groups, realms, certificates ----------
    page.goto(f"{BASE}/auth/permissions")
    page.fill("#group-name", "e2e-ui-group")
    page.locator("#group-submit").click()
    expect(page.locator("#groups-table")).to_contain_text("e2e-ui-group", timeout=30000)
    assert any(g["name"] == "e2e-ui-group" for g in api_get("/api/groups", tok))

    page.goto(f"{BASE}/auth/realms")
    page.fill("#realm-name", "e2e-ui-ldap")
    page.locator("#realm-submit").click()
    expect(page.locator("#realms-table")).to_contain_text("e2e-ui-ldap", timeout=30000)
    realm = next(r for r in api_get("/api/access/realms", tok) if r["name"] == "e2e-ui-ldap")
    assert realm["realm_type"] == "ldap", realm

    page.goto(f"{BASE}/system/certificates")
    expect(page.locator("#cert-fingerprint")).not_to_have_text("", timeout=30000)
    before = page.locator("#cert-fingerprint").inner_text()
    page.fill("#cert-extra-san", "e2e-ui.horcrux.test")
    page.locator("#cert-regenerate").click()
    expect(page.locator("#cert-notice")).to_be_visible(timeout=30000)
    expect(page.locator("#cert-fingerprint")).not_to_have_text(before, timeout=30000)
    expect(page.locator("#cert-san")).to_contain_text("e2e-ui.horcrux.test")

    # ---- a user created by the admin logs in and enrolls TOTP -----------
    _req("DELETE", f"/api/users/{TFA_USER}", tok)
    api_post("/api/users", tok, {"username": TFA_USER, "password": TFA_PASS})
    api_post("/api/acl", tok, {"path": "/vms", "subject_type": "user", "subject": TFA_USER, "role": "VMUser"})
    ui_logout(page)
    ui_login(page, TFA_USER, TFA_PASS)
    page.wait_for_url(f"{BASE}/")
    expect(page.locator("#navbar-user")).to_contain_text(TFA_USER, timeout=30000)
    page.goto(f"{BASE}/auth/mfa")
    page.locator("#mfa-add-totp").click()
    expect(page.locator("#totp-setup svg")).to_be_visible(timeout=30000)
    secret = page.locator("#totp-secret").inner_text().strip()
    page.fill("#totp-code", totp_code(secret))
    page.locator("#totp-confirm").click()
    expect(page.locator("#recovery-codes")).to_be_visible(timeout=30000)
    expect(page.locator("#mfa-methods")).to_contain_text("Authenticator app")

    # ---- security key via Chromium's virtual authenticator --------------
    cdp = context.new_cdp_session(page)
    cdp.send("WebAuthn.enable")
    cdp.send("WebAuthn.addVirtualAuthenticator", {"options": {
        "protocol": "ctap2", "transport": "usb", "hasResidentKey": False,
        "hasUserVerification": True, "isUserVerified": True}})
    page.fill("#mfa-factor-name", "virtual key")
    page.locator("#mfa-add-webauthn").click()
    try:
        expect(page.locator("#mfa-notice")).to_contain_text("Security key added", timeout=30000)
    except AssertionError:
        # Say WHY (the page shows the API/browser error in #mfa-error).
        err = page.locator("#mfa-error")
        detail = err.inner_text() if err.count() else "(no #mfa-error shown)"
        raise AssertionError(f"security key registration failed: {detail}") from None
    expect(page.locator("#mfa-methods")).to_contain_text("virtual key")

    # ---- next login asks for the second factor: code ---------------------
    ui_logout(page)
    ui_login(page, TFA_USER, TFA_PASS)
    expect(page.locator("#tfa-step")).to_be_visible(timeout=30000)
    page.fill("#tfa-code", totp_code(secret, time.time() + 30))
    page.locator("#tfa-submit").click()
    page.wait_for_url(f"{BASE}/", timeout=30000)
    # ---- ... or the security key ------------------------------------------
    ui_logout(page)
    ui_login(page, TFA_USER, TFA_PASS)
    expect(page.locator("#tfa-webauthn")).to_be_visible(timeout=30000)
    page.locator("#tfa-webauthn").click()
    page.wait_for_url(f"{BASE}/", timeout=30000)
    expect(page.locator("#navbar-user")).to_contain_text(TFA_USER)
    # a VMUser can't open user administration data
    page.goto(f"{BASE}/auth/users")
    status = api_status("/api/users", page)
    assert status == [403], status
    ui_logout(page)
    _req("DELETE", f"/api/users/{TFA_USER}", tok)
    # The checks after this one run as the administrator again.
    ui_login(page, "admin", "admin")
    page.wait_for_url(f"{BASE}/", timeout=30000)
    expect(page.locator("#navbar-user")).to_contain_text("admin", timeout=30000)
    print("UI E2E: login, TOTP + security key 2FA, permissions, realms, certificates passed")


def api_status(path, page):
    """Status of GET `path` with the browser page's own stored token."""
    t = page.evaluate("() => localStorage.getItem('horcrux_auth_token')")
    try:
        urlopen(urllib.request.Request(f"{BASE}{path}", headers={"Authorization": f"Bearer {t}"}))
        return [200]
    except urllib.error.HTTPError as e:
        return [e.code]


if __name__ == "__main__":
    try:
        main()
    finally:
        cleanup()

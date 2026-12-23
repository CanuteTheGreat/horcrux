#!/usr/bin/env python3
"""Add User on a stock install, end to end in a real browser.

Server: root horcrux-api, no ADMIN_PASSWORD, host (PAM) accounts only (see add_user_stock_e2e.sh).
Checks what an administrator does the first time:
  1. the Create User button says why it is not available yet (never a bare grey button);
  2. Add User really creates the account (Linux user in the group of its role) and shows it;
  3. each new user signs in with the password that was set, with the rights of the role;
  4. the password can be reset and the role changed from the Edit panel;
  5. "Require a second factor" is honoured: the user enrolls an authenticator app, then the
     next sign-in asks for the code.
"""
import base64
import hashlib
import hmac
import json
import os
import re
import ssl
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.request

from playwright.sync_api import expect, sync_playwright

BASE = os.environ["BASE_URL"]
SIB = os.environ["SIBLING"]
ADMIN = os.environ.get("ADMIN_USER", "hxadmin")
ADMIN_PASS = os.environ["ADMIN_PASS"]
CTX = ssl._create_unverified_context()
PW = "pw-%s-1234"


def sib(*cmd):
    r = subprocess.run(["docker", "exec", SIB, *cmd], capture_output=True, text=True)
    return r.stdout.strip()


def groups_of(user):
    return sorted(sib("id", "-nG", user).split())


def login_api(user, password):
    r = urllib.request.Request(f"{BASE}/api/auth/login", method="POST",
                               data=json.dumps({"username": user, "password": password}).encode(),
                               headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(r, context=CTX) as resp:
            return resp.status, json.load(resp)
    except urllib.error.HTTPError as e:
        return e.code, None


def api_status(user_token, path):
    r = urllib.request.Request(f"{BASE}{path}", headers={"Authorization": f"Bearer {user_token}"})
    try:
        with urllib.request.urlopen(r, context=CTX) as resp:
            return resp.status
    except urllib.error.HTTPError as e:
        return e.code


def audit_failures():
    """Why the last sign-ins failed (the audit log has the reason; the answer is one generic 401)."""
    st, body = login_api(ADMIN, ADMIN_PASS)
    if st != 200:
        return "(audit unavailable)"
    r = urllib.request.Request(f"{BASE}/api/audit/events?limit=30", headers={"Authorization": f"Bearer {body['ticket']}"})
    with urllib.request.urlopen(r, context=CTX) as resp:
        ev = json.load(resp)
    return "; ".join(f"{e['user']}: {e['details']}" for e in ev if e["event_type"] == "LoginFailed")[:300]


def totp_code(secret_b32, t=None):
    key = base64.b32decode(secret_b32 + "=" * (-len(secret_b32) % 8))
    h = hmac.new(key, struct.pack(">Q", int((t or time.time()) // 30)), hashlib.sha1).digest()
    o = h[19] & 15
    return "%06d" % ((struct.unpack(">I", h[o:o + 4])[0] & 0x7FFFFFFF) % 1000000)


fails = []


def check(name, ok, detail=""):
    print(f"{'ok' if ok else 'FAIL'} - {name} {detail}", flush=True)
    if not ok:
        fails.append(name)


def new_ctx(browser, **kw):
    """A browser context that tolerates a loaded CI host: the first page load (the wasm bundle) can take far longer than 30 s."""
    ctx = browser.new_context(**kw)
    ctx.set_default_navigation_timeout(180000)
    ctx.set_default_timeout(60000)
    return ctx


def ui_login(page, user, password):
    page.goto(f"{BASE}/login")
    page.fill("#login-username", user)
    page.fill("#login-password", password)
    page.locator("#login-submit").click()


def why_text(page):
    w = page.locator("#create-user-why")
    return w.inner_text() if w.count() else ""


def add_user(page, name, password, role, why_checks=False):
    page.goto(f"{BASE}/auth/users")
    page.get_by_role("button", name=re.compile("Add User")).click()
    submit = page.get_by_role("button", name="Create User", exact=True)
    expect(submit).to_be_visible(timeout=30000)
    if why_checks:
        check("Create is disabled while empty", submit.is_disabled())
        why = page.locator("#create-user-why")
        check("...and says why (user name)", why.count() == 1 and "user name" in why.inner_text().lower(), why.inner_text() if why.count() else "(no reason shown)")
    page.fill("#username", name)
    page.fill("#email", f"{name}@example.test")
    if why_checks:
        check("...then the password length", why_text(page).find("8 characters") >= 0, why_text(page))
    page.fill("#password", password)
    page.fill("#confirm-password", password + "x")
    if why_checks:
        check("...then the mismatch", "not the same" in why_text(page), why_text(page))
    page.fill("#confirm-password", password)
    if why_checks:
        check("...then the role", "role" in why_text(page).lower(), why_text(page))
    page.select_option("#role", role)
    expect(submit).to_be_enabled()
    check("no reason is shown once the form is complete", page.locator("#create-user-why").count() == 0)
    submit.click()


def main():
    with sync_playwright() as p:
        browser = p.chromium.launch()
        ctx = new_ctx(browser, ignore_https_errors=True, timezone_id="America/Los_Angeles", locale="en-US")
        page = ctx.new_page()
        errors = []
        page.on("pageerror", lambda e: errors.append(str(e)))
        page.on("dialog", lambda d: d.accept())

        ui_login(page, ADMIN, ADMIN_PASS)
        page.wait_for_url(f"{BASE}/", timeout=60000)

        # ---- 1+2: Add User ---------------------------------------------------
        add_user(page, "alice1", PW % "alice1", "VMUser", why_checks=True)
        try:
            expect(page.locator("#user-created")).to_contain_text("alice1", timeout=30000)
            check("Add User reports success", True)
        except AssertionError:
            err = page.locator(".alert-error")
            check("Add User reports success", False, err.first.inner_text() if err.count() else "(no message)")
            browser.close()
            sys.exit(1)
        expect(page.locator("tr", has_text="alice1@pam")).to_be_visible(timeout=30000)
        check("the Linux account exists", sib("getent", "passwd", "alice1").startswith("alice1:"))
        check("...in the login group", "horcrux-users" in groups_of("alice1"), str(groups_of("alice1")))
        check("...without a shell", "nologin" in sib("getent", "passwd", "alice1") or "false" in sib("getent", "passwd", "alice1"))

        for name, role, grp in [("bob1", "Administrator", "horcrux-admin"), ("carol1", "VMAdmin", "horcrux-operator"),
                                ("erin1", "Auditor", "horcrux-viewer")]:
            add_user(page, name, PW % name, role)
            expect(page.locator("tr", has_text=f"{name}@pam")).to_be_visible(timeout=30000)
            check(f"{name} ({role}) is in {grp}", grp in groups_of(name), str(groups_of(name)))

        # ---- 3: sign in as each new user, with the rights of the role --------
        rights = {}
        for name, role in [("alice1", "VMUser"), ("bob1", "Administrator"), ("carol1", "VMAdmin"), ("erin1", "Auditor")]:
            st, body = login_api(name, PW % name)
            check(f"{name} signs in with the password that was set", st == 200 and body and body.get("ticket"), str(st) + ("" if st == 200 else " " + audit_failures()))
            if st == 200 and body:
                rights[name] = body["ticket"]
        st, _ = login_api("alice1", "not-the-password")
        check("a wrong password is refused", st == 401, str(st))
        if rights:
            check("Administrator may list users", api_status(rights.get("bob1", ""), "/api/users") == 200)
            check("VMUser may not list users", api_status(rights.get("alice1", ""), "/api/users") == 403)
            check("VMAdmin may not list users", api_status(rights.get("carol1", ""), "/api/users") == 403)
            check("every role may list VMs", all(api_status(t, "/api/vms") == 200 for t in rights.values()))
        # the same in the browser
        ctx2 = new_ctx(browser, ignore_https_errors=True)
        pg2 = ctx2.new_page()
        ui_login(pg2, "carol1", PW % "carol1")
        pg2.wait_for_url(f"{BASE}/", timeout=60000)
        expect(pg2.locator("#navbar-user")).to_contain_text("carol1", timeout=30000)
        ctx2.close()

        # ---- 4: reset the password and change the role from Edit --------------
        page.goto(f"{BASE}/auth/users")
        page.locator("tr", has_text="alice1@pam").locator(".edit-btn").click()
        page.fill("#edit-password", PW % "alice-new")
        page.select_option("#edit-role", "VMAdmin")
        page.locator("#edit-save").click()
        expect(page.locator("#edit-user-panel")).to_have_count(0, timeout=30000)
        st_old, _ = login_api("alice1", PW % "alice1")
        st_new, _ = login_api("alice1", PW % "alice-new")
        check("the old password stops working after a reset", st_old == 401, str(st_old))
        check("the new password works", st_new == 200, str(st_new))
        check("the role change moved the account to the group", "horcrux-operator" in groups_of("alice1"), str(groups_of("alice1")))

        # ---- 5: second factor ----------------------------------------------------
        page.goto(f"{BASE}/auth/users")
        page.locator("tr", has_text="erin1@pam").locator(".edit-btn").click()
        page.locator("#edit-tfa-required").check()
        page.locator("#edit-save").click()
        expect(page.locator("#edit-user-panel")).to_have_count(0, timeout=30000)
        ctx3 = new_ctx(browser, ignore_https_errors=True)
        pg3 = ctx3.new_page()
        ui_login(pg3, "erin1", PW % "erin1")
        pg3.wait_for_url(re.compile(r"/auth/mfa|/$"), timeout=60000)
        pg3.goto(f"{BASE}/auth/mfa")
        pg3.locator("#mfa-add-totp").click()
        expect(pg3.locator("#totp-secret")).to_be_visible(timeout=30000)
        secret = pg3.locator("#totp-secret").inner_text().strip()
        pg3.fill("#totp-code", totp_code(secret))
        pg3.locator("#totp-confirm").click()
        expect(pg3.locator("#recovery-codes")).to_be_visible(timeout=30000)
        pg3.locator("#logout-button").click()
        pg3.wait_for_url(f"{BASE}/login", timeout=30000)
        ui_login(pg3, "erin1", PW % "erin1")
        expect(pg3.locator("#tfa-step")).to_be_visible(timeout=30000)
        check("the next sign-in asks for the authenticator code", True)
        pg3.fill("#tfa-code", totp_code(secret, time.time() + 30))
        pg3.locator("#tfa-submit").click()
        pg3.wait_for_url(f"{BASE}/", timeout=30000)
        expect(pg3.locator("#navbar-user")).to_contain_text("erin1")
        check("...and signs in with it", True)
        ctx3.close()

        # ---- deleting the user takes the access away -----------------------------
        page.goto(f"{BASE}/auth/users")
        page.locator("tr", has_text="carol1@pam").locator(".delete-btn").click()
        expect(page.locator("tr", has_text="carol1@pam")).to_have_count(0, timeout=30000)
        st, _ = login_api("carol1", PW % "carol1")
        check("a deleted user can no longer sign in", st == 401, str(st))
        check("...and is out of the Horcrux groups", "horcrux-operator" not in groups_of("carol1"), str(groups_of("carol1")))

        check("no uncaught page errors", not errors, "; ".join(errors[:3]))
        browser.close()
    if fails:
        print("FAILED:", ", ".join(fails))
        sys.exit(1)
    print("Add User (stock install): create, password, roles, second factor, sign-in passed")


if __name__ == "__main__":
    main()

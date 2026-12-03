#!/usr/bin/env python3
"""The web client of hx_console_cluster_e2e, inside the client container.

  hxcc-browser.py BASE VM STATE_FILE [phone]

Signs in at BASE (the cluster's floating address), opens the Horcrux
Console page of VM and keeps it open, writing the page's own state (window.hxc:
connection state, session, serving node, frames decoded, resumes) to
STATE_FILE once a second, until STATE_FILE + ".stop" exists. `phone` opens it
as an Android phone (touch, the mobile web client): the same page every
phone and tablet uses. Screenshots go next to STATE_FILE.
"""
import json
import os
import sys
import time

from playwright.sync_api import sync_playwright

BASE, VM, STATE = sys.argv[1], sys.argv[2], sys.argv[3]
PHONE = len(sys.argv) > 4 and sys.argv[4] == "phone"

with sync_playwright() as p:
    b = p.chromium.launch(args=["--autoplay-policy=no-user-gesture-required"])
    if PHONE:
        ctx = b.new_context(ignore_https_errors=True, **p.devices["Pixel 7"])
    else:
        ctx = b.new_context(ignore_https_errors=True, viewport={"width": 1280, "height": 860})
    r = ctx.request.post(BASE + "/api/auth/login", data={"username": "admin", "password": "admin"})
    assert r.ok, f"login: {r.status} {r.text()}"
    page = ctx.new_page()
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.goto(f"{BASE}/api/console/{VM}/hxc")
    shots = 0
    last_state = None
    while not os.path.exists(STATE + ".stop"):
        try:
            st = page.evaluate("""() => { const h = window.hxc || {}; return {
                state: h.state, session: h.session, node: h.node, frames: h.framesDecoded,
                resumes: h.resumes, sessions: h.sessions, lastError: h.lastError,
                lastResumeMs: h.lastResumeMs, lastResumeError: h.lastResumeError,
                hasGrant: !!h.hasGrant, status: document.getElementById('status').textContent,
                width: (document.getElementById('screen') || {}).videoWidth }; }""")
        except Exception as e:  # noqa: BLE001 - page busy: try again
            st = {"state": "eval-error", "error": str(e)}
        st["page_errors"] = errors[-5:]
        st["t"] = time.time()
        tmp = STATE + ".tmp"
        with open(tmp, "w") as f:
            json.dump(st, f)
        os.replace(tmp, STATE)
        # a screenshot whenever the state changes (evidence)
        if st.get("state") != last_state and shots < 30:
            last_state = st.get("state")
            try:
                page.screenshot(path=f"{STATE}.{shots:02d}-{last_state}.png")
                shots += 1
            except Exception:  # noqa: BLE001
                pass
        time.sleep(1)
    page.screenshot(path=f"{STATE}.final.png")
    b.close()

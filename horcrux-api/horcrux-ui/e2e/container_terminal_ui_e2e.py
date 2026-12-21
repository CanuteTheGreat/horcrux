#!/usr/bin/env python3
"""Browser E2E of the container Terminal page (Docker).

The page is used the way a person does: open /containers/<name>/exec, press
Connect, wait for the shell prompt, type a command key by key into the input
box and press Send (and Enter). The echoed, executed output must show up in
the terminal pane, three times in a row, and the typed text must really have
run in the container (a marker file read back with the runtime CLI). Pressing
Send before connecting must say so instead of silently eating the line.

The Incus variant of the same flow lives in incus_ui_e2e.py (it needs the
nested Incus sibling); Podman is covered at the API level by
tests/container_terminal_e2e.py inside podman_e2e.sh.

Environment: BASE_URL (default https://localhost:8006), RUNTIME (docker).
"""
import os
import re
import subprocess
import sys
import time

from playwright.sync_api import expect, sync_playwright

BASE = os.environ.get("BASE_URL", "https://localhost:8006")
RUNTIME = os.environ.get("RUNTIME", "docker")
NAME = f"hx-term-ui-{RUNTIME}"


def log(msg):
    print(f"[container-terminal-ui:{RUNTIME}] {msg}", flush=True)


def sh(cmd, check=True):
    p = subprocess.run(cmd, shell=True, capture_output=True, text=True, stdin=subprocess.DEVNULL)
    if check and p.returncode != 0:
        raise AssertionError(f"`{cmd}` failed: {p.stderr.strip()} {p.stdout.strip()}")
    return p.stdout.strip()


def login(page):
    page.goto(f"{BASE}/login")
    page.locator("input[type=text], input:not([type])").first.fill("admin")
    page.locator("input[type=password]").fill(os.environ.get("ADMIN_PASSWORD", "admin"))
    page.locator("button[type=submit]").click()
    page.wait_for_url(f"{BASE}/")


def type_line(page, text, send_with_enter):
    box = page.locator("#console-input")
    box.click()
    box.press_sequentially(text, delay=30)
    if send_with_enter:
        box.press("Enter")
    else:
        page.get_by_role("button", name="Send").click()


def main():
    sh(f"{RUNTIME} rm -f {NAME}", check=False)
    sh(f"{RUNTIME} run -d --name {NAME} busybox:latest sleep 600")
    try:
        with sync_playwright() as p:
            browser = p.chromium.launch()
            page = browser.new_page(ignore_https_errors=True)
            errors = []
            page.on("pageerror", lambda e: errors.append(str(e)))
            login(page)
            page.goto(f"{BASE}/containers/{NAME}/exec?runtime={RUNTIME}")
            expect(page.locator("#console-runtime")).to_have_value(RUNTIME)

            # Send with no connection: the line stays and the page says why.
            page.locator("#console-input").fill("echo not-sent")
            page.get_by_role("button", name="Send").click()
            expect(page.locator("#console-error")).to_contain_text("Not connected", timeout=10000)
            assert page.locator("#console-input").input_value() == "echo not-sent", "the unsent line was thrown away"
            page.locator("#console-input").fill("")
            log("ok: Send before Connect keeps the line and says so")

            page.locator("#console-connect").click()
            expect(page.get_by_text("● connected")).to_be_visible(timeout=30000)
            out = page.locator("#console-output")
            expect(out).to_contain_text(re.compile(r"[#$]"), timeout=30000)
            log("ok: connected and the shell prompt is on screen")

            for i, (word, enter) in enumerate((("alpha", False), ("beta", True), ("gamma", False)), 1):
                type_line(page, f"echo ui-{word}-$((6*7)) && echo ran > /tmp/hx-{word}", enter)
                expect(out).to_contain_text(f"ui-{word}-42", timeout=30000)
                assert sh(f"{RUNTIME} exec {NAME} cat /tmp/hx-{word}") == "ran", f"{word}: the command did not run in the container"
                log(f"ok: typed command {i} ({word}) echoed in the terminal and ran in the container")
            assert not errors, f"uncaught page errors: {errors}"
            browser.close()
        log("PASS")
    finally:
        sh(f"{RUNTIME} rm -f {NAME}", check=False)


if __name__ == "__main__":
    try:
        main()
    except AssertionError as e:
        print(f"[container-terminal-ui:{RUNTIME}] FAIL: {e}")
        sys.exit(1)

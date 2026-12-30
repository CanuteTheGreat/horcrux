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

Every websocket frame the page sends or receives is recorded with a timestamp
and printed when a step fails, so a lost line shows on which side it vanished:
no "sent" frame = the page never sent it; a "sent" frame and no echo = the
server or container side.

Environment: BASE_URL (default https://localhost:8006), RUNTIME (docker),
COMMANDS (consecutive commands per input path, default 8; the typed-and-Enter
path and the typed-and-Send-button path each run this many on one session).
"""
import os
import re
import subprocess
import sys
import time

from playwright.sync_api import sync_playwright

from e2e_timing import expect, scaled_secs  # scales every time limit by this host's measured speed (e2e_timing.py)

BASE = os.environ.get("BASE_URL", "https://localhost:8006")
RUNTIME = os.environ.get("RUNTIME", "docker")
# A name of its own per run: CI jobs on one runner host share one Docker daemon,
# and two UI E2E jobs reaching this step together used a fixed name, so one run's
# `docker rm -f` (at its start or in `finally`) removed the container the other
# run's terminal was attached to. The page had sent the line; nothing came back
# (run 55128, 2026-12-21). Never remove anything but this run's own container.
NAME = f"hx-term-ui-{RUNTIME}-{os.getpid()}-{int(time.time())}{os.environ.get('NAME_SUFFIX', '')}"


def log(msg):
    print(f"[container-terminal-ui:{RUNTIME}] {msg}", flush=True)


def sh(cmd, check=True):
    p = subprocess.run(cmd, shell=True, capture_output=True, text=True, stdin=subprocess.DEVNULL)
    if check and p.returncode != 0:
        raise AssertionError(f"`{cmd}` failed: {p.stderr.strip()} {p.stdout.strip()}")
    return p.stdout.strip()


def run_container():
    """`docker run -d` with a retry for the host's own transient start failure: runc asks systemd (over dbus) for the
    container's cgroup scope and on a busy runner dbus answers "Message recipient disconnected from message bus without
    replying" (run 291518). The container never started, so running the same command again is safe; any other error
    fails at once."""
    for i in range(4):
        try:
            return sh(f"{RUNTIME} run -d --name {NAME} busybox:latest sleep 600")
        except AssertionError as e:
            msg = str(e)
            if i == 3 or not any(t in msg for t in ("disconnected from message bus", "unable to apply cgroup configuration",
                                                    "502 Bad Gateway", "503 Service Unavailable")):
                raise
            log(f"transient start failure, retrying ({i + 1}): {msg[:160]}")
            sh(f"{RUNTIME} rm -f {NAME}", check=False)
            time.sleep(3 * (i + 1))


def file_says(path, want, secs=30):
    """The command line is `echo ui-wN-42 && echo ran > /tmp/hx-wN`: the terminal shows the first echo BEFORE the shell
    writes the file, so on a busy host a read right after the output appeared found no file yet (docker exec cat:
    No such file or directory). Wait for what the test asserts, the file saying `want`, instead of reading it once."""
    deadline = time.time() + scaled_secs(secs)
    while True:
        p = subprocess.run(f"{RUNTIME} exec {NAME} cat {path}", shell=True, capture_output=True, text=True,
                           stdin=subprocess.DEVNULL)
        got = p.stdout.strip()
        if p.returncode == 0 and got == want:
            return got
        if time.time() > deadline:
            raise AssertionError(f"{path}: wanted {want!r}, got {got!r} {p.stderr.strip()}")
        time.sleep(0.25)


def login(page):
    page.goto(f"{BASE}/login")
    page.locator("input[type=text], input:not([type])").first.fill("admin")
    page.locator("input[type=password]").fill(os.environ.get("ADMIN_PASSWORD", "admin"))
    page.locator("button[type=submit]").click()
    page.wait_for_url(f"{BASE}/")


FRAMES = []
T0 = time.time()


def record_frames(page):
    def on_ws(ws):
        FRAMES.append((time.time() - T0, "open", ws.url))
        ws.on("framesent", lambda p: FRAMES.append((time.time() - T0, "sent", p if isinstance(p, str) else bytes(p))))
        ws.on("framereceived", lambda p: FRAMES.append((time.time() - T0, "recv", p if isinstance(p, str) else bytes(p))))
        ws.on("close", lambda _w: FRAMES.append((time.time() - T0, "close", "")))

    page.on("websocket", on_ws)


def dump_frames():
    print(f"[container-terminal-ui:{RUNTIME}] websocket frames ({len(FRAMES)}):")
    for t, kind, data in FRAMES:
        print(f"  {t:8.3f}s {kind:5} {data!r}"[:300])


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
    run_container()
    try:
        with sync_playwright() as p:
            browser = p.chromium.launch()
            page = browser.new_page(ignore_https_errors=True)
            record_frames(page)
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

            n = int(os.environ.get("COMMANDS", "8"))
            i = 0
            # Both input paths, many commands on ONE session: the first two
            # lines of a session were the only ones the first version of this
            # test covered.
            for enter in (False, True):
                for k in range(n):
                    i += 1
                    word = f"w{i}"
                    type_line(page, f"echo ui-{word}-$((6*7)) && echo ran > /tmp/hx-{word}", enter)
                    expect(out).to_contain_text(f"ui-{word}-42", timeout=30000)
                    assert file_says(f"/tmp/hx-{word}", "ran") == "ran", f"{word}: the command did not run in the container"
                    log(f"ok: command {i} ({'typed + Enter' if enter else 'typed + Send button'}) echoed in the terminal and ran in the container")
            sent = [d for _, k, d in FRAMES if k == "sent"]
            assert len(sent) >= 2 * n, f"page sent only {len(sent)} frames for {2 * n} commands"
            # The session ends visibly: when the container goes away the page
            # must say "disconnected" (it used to stay "connected" over a dead
            # terminal that took no input).
            sh(f"{RUNTIME} rm -f {NAME}")
            expect(page.get_by_text("○ disconnected")).to_be_visible(timeout=10000)
            log("ok: container removed under the terminal -> the page shows disconnected")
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
        dump_frames()
        sys.exit(1)

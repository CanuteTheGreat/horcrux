"""What the Android emulator journeys share about a slow host (runs 76924, 76889, 76256, 76020).

A starved emulator shows "<system app> isn't responding" dialogs (System UI, launcher, Play services) over the app under
test, and every tap or read that follows goes to the dialog. The rule, for every journey:
  * a step that finds such a dialog of ANOTHER package closes it ("Wait"), records it, and is repeated (`retrying`);
  * an "isn't responding" dialog or crash of OUR app is never closed and never hidden: it stays a red (the journeys'
    own-ANR check reads the log);
  * MAX_SYSTEM_ANRS of them in one run (default 3) end the run with its own result, exit 75 and "NOT RUN: host too slow":
    not a red of the app and not a green (the landing train reruns a job that ends this way once).
"""
import os
import re
import sys
import time

NOT_RUN_EXIT = 75
MAX_SYSTEM_ANRS = int(os.environ.get("HXA_MAX_SYSTEM_ANRS", "3"))
SYSTEM_ANRS = []     # (time, owner package) of every dialog of another package that was closed
OWN_ANR_DIALOGS = [] # window titles of dialogs naming our app: never closed


def focus_title(adb):
    """Title of the window that has the input focus ('' when unknown)."""
    out = adb("shell", "dumpsys", "window")
    m = re.search(r"mCurrentFocus=Window\{\S+ u\d+ ([^}\n]*)\}", out or "")
    return m.group(1).strip() if m else ""


def anr_owner(title):
    """Package named by an 'Application Not Responding: <pkg>' window title, else None."""
    m = re.search(r"Application Not Responding: (\S+)", title or "")
    return m.group(1) if m else None


def host_too_slow(reason, out_dir=None):
    msg = f"NOT RUN: host too slow: {reason}. The app and the node were not judged; this is neither a pass nor a failure of the app."
    print(msg, flush=True)
    if out_dir:
        try:
            with open(os.path.join(out_dir, "NOT-RUN"), "w") as f:
                f.write(msg + "\n")
        except OSError:
            pass
    sys.exit(NOT_RUN_EXIT)


def check_too_many(out_dir=None, limit=None):
    limit = MAX_SYSTEM_ANRS if limit is None else limit
    if len(SYSTEM_ANRS) >= limit:
        host_too_slow(f"{len(SYSTEM_ANRS)} system ANR dialogs in one run ({', '.join(sorted({o for _, o in SYSTEM_ANRS}))})", out_dir)


def close_system_anr(adb, pkg, tap_wait=None, out_dir=None, sleep=time.sleep):
    """True when a dialog of another package was on top and has been closed (recorded). A dialog of our own app is left alone."""
    title = focus_title(adb)
    owner = anr_owner(title)
    if owner is None:
        return False
    if owner == pkg:
        if title not in OWN_ANR_DIALOGS:
            OWN_ANR_DIALOGS.append(title)
        return False
    SYSTEM_ANRS.append((time.time(), owner))
    print(f"DEBUG system ANR dialog of {owner} on top ({len(SYSTEM_ANRS)} of {MAX_SYSTEM_ANRS} allowed): closing it with Wait, the step is repeated", flush=True)
    if not (tap_wait and tap_wait()):
        adb("shell", "input", "keyevent", "KEYCODE_BACK")     # Back answers the dialog with Wait
    sleep(2)
    check_too_many(out_dir)
    return True


def retrying(adb, pkg, step, tries=3, tap_wait=None, out_dir=None, sleep=time.sleep):
    """Run step(); when a foreign ANR dialog was on top before or after it, close it and run the step again (at most `tries` runs).
    The value of the last run is returned, so a step that stays red is judged by its own evidence."""
    r = None
    for _ in range(tries):
        before = len(SYSTEM_ANRS)
        closed = close_system_anr(adb, pkg, tap_wait, out_dir, sleep)     # a dialog already covering the step
        r = step()
        if close_system_anr(adb, pkg, tap_wait, out_dir, sleep) or closed or len(SYSTEM_ANRS) > before:
            continue
        return r
    return r

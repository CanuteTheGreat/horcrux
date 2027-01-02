"""Write a file into a guest through the QEMU guest agent, safe against a close that answers late.

The Windows agent stalls for a minute or more around a child exit, so guest-file-close (or -open, -write) can time out
while the agent still runs it later from its queue. A retry that opens the SAME path again then fails for good with
"being used by another process", because the first handle is still open (run 76258). So:

* a handle whose close was not confirmed is an orphan; before the path is opened again every orphan is closed again
  until the agent says closed or "handle not found" (its queued close got there first);
* "used by another process" on open is "not yet" (our own lost handle, or the queued close not yet run): wait and ask
  again until the grace ends;
* a real agent error (access denied, no such folder) fails at once.

One helper for every caller, not a copy per script. `call(cmd, args, timeout)` returns the agent's answer, raises
RuntimeError for an agent error (text starts with the command) and TimeoutError/OSError/ValueError for no answer.
"""
import base64
import time

BUSY = ("used by another process", "sharing violation", "being used")
GONE = ("not found", "not been found")
TRANSIENT = (TimeoutError, OSError, ValueError)


def _busy(e):
    return any(x in str(e).lower() for x in BUSY)


def _gone(e):
    return any(x in str(e) for x in GONE)


def close_pending(call, handles, end, log, sleep, now):
    """Ask again until every handle is closed or gone; raises TimeoutError when the grace ends first."""
    while handles:
        h = handles[0]
        try:
            call("guest-file-close", {"handle": h}, 60)
        except RuntimeError as e:
            if not _gone(e):
                raise
        except TRANSIENT as e:
            if now() >= end:
                raise TimeoutError(f"guest-file-close of handle {h} never confirmed: {e!r}")
            log(f"   guest-file-close: {e!r}, asking again until the handle is closed")
            sleep(2)
            continue
        handles.pop(0)


def put(call, chunks, remote, grace=300, log=print, sleep=time.sleep, now=time.time):
    """chunks: iterable of bytes, restarted from a fresh list on every attempt (pass a list or a re-iterable)."""
    end = now() + grace
    orphans = []
    while True:
        close_pending(call, orphans, end, log, sleep, now)
        h = None
        try:
            h = call("guest-file-open", {"path": remote, "mode": "wb"}, 60)
            for b in chunks:
                w = call("guest-file-write", {"handle": h, "buf-b64": base64.b64encode(b).decode()}, 60)
                if w.get("count") != len(b):
                    raise RuntimeError(f"guest-file-write: short write {w} of {len(b)}")
            hh, h = h, None
            orphans.append(hh)
            # the written file is read next (hash, run): its handle must really be closed
            close_pending(call, orphans, end, log, sleep, now)
            return
        except RuntimeError as e:
            if h is not None:
                orphans.append(h)
            if not _busy(e) or now() >= end:
                try:
                    close_pending(call, orphans, now() + 30, log, sleep, now)
                except (TimeoutError, RuntimeError):
                    pass
                raise
            log(f"   guest-file write of {remote}: {e}, waiting for the guest to let go of the file")
        except TRANSIENT as e:
            if h is not None:
                orphans.append(h)
            if now() >= end:
                raise
            log(f"   guest-file write of {remote}: {e!r}, starting the transfer again once the old handle is closed")
        sleep(5)

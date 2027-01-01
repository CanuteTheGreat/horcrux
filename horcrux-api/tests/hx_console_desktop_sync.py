"""Horcrux Console: dynamic resolution and clipboard through the native
desktop client (horcrux-console, run headless), for the guest e2e.

    from hx_console_desktop_sync import desktop_sync_e2e
    desktop_sync_e2e(check, results, out_dir, base_url, vm_id, bin_path, "admin", open_box="MetaLeft+KeyR")

The caller owns the VM (running, guest tools with the clipboard and resize
capabilities, a console user with VM.Console.Input + VM.Console.Clipboard,
and no other console session on the VM: one session at a time holds the
guest tools port). `open_box` is the key chord that opens a text field in the
guest that Ctrl+A / Ctrl+C / Ctrl+V / Ctrl+X work in (Win+R, the Run box, on
Windows). The real effects checked:

  * resize: the client asks for WxH, the guest tools switch the guest's
    display, and the client decodes pictures of that size;
  * guest -> client clipboard: text typed in the guest's box and copied there
    arrives at the client (`clip` channel);
  * client -> guest clipboard: text the client sends is pasted in the guest's
    box, cut again, and the cut text arrives back at the client.
"""
import hashlib
import json
import os
import ssl
import subprocess
import time
import urllib.parse


def _fingerprint(base_url):
    u = urllib.parse.urlparse(base_url)
    der = ssl.PEM_cert_to_DER_cert(ssl.get_server_certificate((u.hostname, u.port or 443)))
    return hashlib.sha256(der).hexdigest()


# a Windows guest under nested virtualisation links the guest tools seconds after a session starts and opens the Run box slowly
SLOW_GUEST = ["--tools-wait-secs", "60", "--keys-settle-ms", "2500"]


def _run(bin_path, base_url, vm_id, work, password, extra, timeout=240, slow=False):
    env = dict(os.environ, HORCRUX_PASSWORD=password, XDG_CONFIG_HOME=os.path.join(work, "cfg"),
               HOME=os.path.join(work, "home"))
    argv = [bin_path, "--headless", "--node", base_url, "--user", "admin", "--vm", vm_id,
            "--cert-sha256", _fingerprint(base_url), "--warmup-secs", "6"] + (SLOW_GUEST if slow else []) + extra
    # A Windows guest under nested virtualisation sometimes does not answer the
    # tools' port for a whole session (run 22781: the session after a short one
    # never got the tools' hello in 135 s, while the same guest linked at once
    # for the others). Only when the tools never linked at all (no clipboard,
    # no resize offered; nothing was tried in the guest yet that a second run
    # would repeat wrongly) a fresh session is tried, after the guest had time
    # to free its end of the port. The assertions on what the tools offer and
    # do are unchanged.
    attempts = 3 if slow else 1
    for n in range(attempts):
        p = subprocess.run(argv, env=env, capture_output=True, text=True, timeout=timeout)
        lines = [ln for ln in p.stdout.strip().splitlines() if ln.startswith("{")]
        rep = json.loads(lines[-1]) if lines else {}
        s = rep.get("sync") or {}
        linked = s.get("clipboard_allowed") is True or s.get("resize_allowed") is True
        if p.returncode != 0 or linked or n + 1 == attempts:
            break
        print(f"   desktop client: the guest tools did not link in session {n + 1}/{attempts}; a new session after 20 s", flush=True)
        time.sleep(20)
    return p.returncode, rep, p.stderr


def desktop_sync_e2e(check, results, out_dir, base_url, vm_id, bin_path, admin_password,
                     open_box="MetaLeft+KeyR", sizes=((1280, 720), (1024, 768)), name="desktop", slow_guest=False):
    work = os.path.join(out_dir, "desktop-sync")
    for d in ("cfg", "home"):
        os.makedirs(os.path.join(work, d), exist_ok=True)
    out = {}
    # ---- dynamic resolution
    for (w, h) in sizes:
        rc, rep, err = _run(bin_path, base_url, vm_id, work, admin_password, slow=slow_guest, extra= ["--resize", f"{w}x{h}"])
        s = rep.get("sync") or {}
        check(rc == 0 and s.get("resize_allowed") is True,
              f"{name}: the session offers dynamic resolution to the desktop client (hello.resize; rc {rc} {err.strip()[-200:]}; tools linked after {s.get('tools_linked_ms')} ms, hello {json.dumps(s.get('hello'))[:400]})")
        r = s.get("resize") or {}
        out[f"resize_{w}x{h}"] = r
        check(r.get("followed") is True and r.get("decoded_size") == [w, h],
              f"{name}: asked for {w}x{h}: the guest switched and the client decodes {r.get('decoded_size')} "
              f"(was {r.get('size_before')}, layouts {r.get('layouts')})")
        time.sleep(3)
    # ---- guest -> client clipboard: type in the guest's box, select all, copy
    tag = hashlib.sha256(str(time.time()).encode()).hexdigest()[:8]
    typed = f"hxc-clip-{tag}"
    rc, rep, err = _run(bin_path, base_url, vm_id, work, admin_password, slow=slow_guest, extra=
                        ["--keys", f"{open_box};text:{typed};ControlLeft+KeyA;ControlLeft+KeyC", "--clip-wait", "25"])
    s = rep.get("sync") or {}
    got = s.get("clip_received") or []
    out["guest_to_client"] = {"typed": typed, "received": got}
    check(s.get("clipboard_allowed") is True,
          f"{name}: the session offers the clipboard to the desktop client (hello.clipboard; rc {rc} {err.strip()[-200:]})")
    check(any(typed in t for t in got),
          f"{name}: text copied in the guest arrives in the desktop client ({got!r})")
    # ---- client -> guest clipboard: send, paste over the selection, cut it back
    time.sleep(3)
    sent = f"from the desktop {tag}"
    rc, rep, err = _run(bin_path, base_url, vm_id, work, admin_password, slow=slow_guest, extra=
                        ["--clip-send", sent,
                         "--keys", f"{open_box};ControlLeft+KeyV;text: ok;ControlLeft+KeyA;ControlLeft+KeyX",
                         "--clip-wait", "25"])
    s = rep.get("sync") or {}
    got = s.get("clip_received") or []
    out["client_to_guest"] = {"sent": sent, "received": got}
    check(any(sent + " ok" in t for t in got),
          f"{name}: text the desktop client put on the guest clipboard is pasted in the guest ({got!r})")
    results["desktop_sync"] = out
    return out

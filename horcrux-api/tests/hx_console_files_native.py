"""Horcrux Console C5: file/drive transfer and the guest printer through the
native desktop client (horcrux-console, run headless), for the guest e2e.

    from hx_console_files_native import desktop_files_e2e
    desktop_files_e2e(check, results, out_dir, base_url, vm_id, bin_path,
                      guest_sha, gexec, admin_password, print_cmd=lin_print)

The caller owns the VM (running, guest tools with the files capability, a
console user that has VM.Console.Files) and passes:

  check(cond, what, fatal=True)   the e2e's own assertion function
  results                         dict the e2e dumps as its JSON result
  out_dir                         scratch folder for files and logs
  base_url                        node URL, e.g. https://127.0.0.1:8006
  vm_id                           the VM to open
  bin_path                        the built horcrux-console binary
  guest_sha(relpath)              sha256 (hex) of a file under the guest's
                                  file root, or None
  gexec(vm_id, path, args)        guest-exec through the node (returns the
                                  guest agent's answer with exit_code)
  admin_password                  password of the console user ("admin")
  guest_home                      the guest's file root (the desktop user's
                                  home; "/root" in the VM tests)
  print_cmd()                     optional: prints a text file to the Horcrux
                                  printer in the guest (called once the
                                  client says it is waiting for the job);
                                  without it the print check is skipped

Linux guests only (it prepares files with /bin/sh). The client runs on the
test host with the system's FFmpeg libraries, like the other desktop e2e
runs, and pins the node's certificate by fingerprint.
"""
import hashlib
import json
import os
import shutil
import ssl
import subprocess
import threading
import time
import urllib.parse

DL_SIZE = 1048576 + 7  # the file the client downloads
UP_SIZE = 2 * 1024 * 1024  # the file the client uploads


def _fingerprint(base_url):
    u = urllib.parse.urlparse(base_url)
    der = ssl.PEM_cert_to_DER_cert(ssl.get_server_certificate((u.hostname, u.port or 443)))
    return hashlib.sha256(der).hexdigest()


def desktop_files_e2e(check, results, out_dir, base_url, vm_id, bin_path, guest_sha, gexec,
                      admin_password, print_cmd=None, guest_upload_dir="Downloads",
                      guest_download="docs/desktop-dl.bin", print_wait_secs=120,
                      warmup_secs=4, timeout_secs=300, guest_home="/root"):
    name = "desktop"
    work = os.path.join(out_dir, "desktop-files")
    shutil.rmtree(work, ignore_errors=True)
    for d in ("dl", "print", "cfg", "home"):
        os.makedirs(os.path.join(work, d))
    # files in the guest to list and download
    gdir = os.path.dirname(guest_download) or "."
    prep = gexec(vm_id, "/bin/sh", ["-c",
                 f"mkdir -p {guest_home}/{guest_upload_dir} {guest_home}/{gdir} && head -c {DL_SIZE} /dev/urandom > {guest_home}/{guest_download}"
                 + (f" && chown -R --reference={guest_home} {guest_home}/{guest_upload_dir} {guest_home}/{gdir}" if guest_home != "/root" else "")])
    check(prep.get("exit_code") == 0,
          f"{name}: files created in the guest ({(prep.get('stderr') or '')[-200:]!r})")
    # the file the client uploads
    data = os.urandom(UP_SIZE)
    want_up = hashlib.sha256(data).hexdigest()
    up_name = "hxc5-desktop-upload.bin"
    local_up = os.path.join(work, up_name)
    with open(local_up, "wb") as f:
        f.write(data)
    argv = [bin_path, "--headless", "--node", base_url, "--user", "admin", "--vm", vm_id,
            "--cert-sha256", _fingerprint(base_url), "--warmup-secs", str(warmup_secs),
            "--download-dir", os.path.join(work, "dl"), "--print-dir", os.path.join(work, "print"),
            "--files-list", "", "--files-timeout-secs", str(timeout_secs),
            "--upload", f"{local_up}:{guest_upload_dir}",
            "--download", f"{guest_download}:{os.path.join(work, 'dl')}"]
    if print_cmd:
        argv += ["--wait-print", str(print_wait_secs)]
    env = dict(os.environ, HORCRUX_PASSWORD=admin_password, XDG_CONFIG_HOME=os.path.join(work, "cfg"),
               HOME=os.path.join(work, "home"))
    t0 = time.time()
    p = subprocess.Popen(argv, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    lines, waiting = [], threading.Event()

    def read_err():
        for line in p.stderr:
            lines.append(line)
            if "waiting for a print job" in line:
                waiting.set()
    th = threading.Thread(target=read_err, daemon=True)
    th.start()
    out = {}
    out_t = threading.Thread(target=lambda: out.update(text=p.stdout.read()), daemon=True)
    out_t.start()
    printed = None
    if print_cmd:
        # the client is up and has finished its transfers when it waits
        if waiting.wait(timeout_secs + 120):
            printed = print_cmd()
        else:
            printed = {"exit_code": None, "stderr": "the client never waited for a print job"}
    try:
        p.wait(timeout=timeout_secs + print_wait_secs + 120)
    except subprocess.TimeoutExpired:
        p.kill()
    th.join(5)
    out_t.join(5)
    log = "".join(lines)
    with open(os.path.join(out_dir, "desktop-files.log"), "w") as f:
        f.write(out.get("text", "") + "\n" + log)
    check(p.returncode == 0, f"{name}: the desktop client ran with file checks (exit {p.returncode}: {log.strip()[-300:]})")
    rep = json.loads(out["text"].strip().splitlines()[-1])
    files = rep.get("files") or {}
    secs = time.time() - t0
    check(files.get("allowed") is True,
          f"{name}: the session offers files to the desktop client (hello.files; {files.get('error')})")
    # listing of the guest's file root
    lst = files.get("listing") or {}
    names = {e["name"]: e.get("dir") for e in (lst.get("entries") or [])}
    check(not lst.get("error") and names.get(guest_upload_dir) is True and names.get(gdir.split("/")[0]) is True,
          f"{name}: the desktop client lists the guest's file root {lst.get('root')!r}: {sorted(names)}")
    # upload
    ups = files.get("uploads") or []
    up = ups[0] if ups else {}
    gpath = up.get("guest_path")
    check(bool(gpath) and not up.get("error") and up.get("bytes") == UP_SIZE,
          f"{name}: upload finished in {up.get('secs', 0):.1f} s as {gpath!r} ({up.get('error')})")
    got = guest_sha(gpath or f"{guest_upload_dir}/{up_name}")
    check(got == want_up, f"{name}: the uploaded file in the guest is byte-identical (sha256 {got} vs {want_up})")
    results["desktop_files_upload"] = {"bytes": UP_SIZE, "secs": round(up.get("secs") or 0, 2)}
    # download
    downs = files.get("downloads") or []
    dn = downs[0] if downs else {}
    gsha = guest_sha(guest_download)
    check(not dn.get("error") and dn.get("bytes") == DL_SIZE and dn.get("sha256") == gsha and bool(gsha),
          f"{name}: the downloaded file is byte-identical to the guest's ({dn.get('bytes')} bytes, "
          f"sha256 {dn.get('sha256')} vs {gsha}, {dn.get('error')})")
    local = dn.get("local")
    check(bool(local) and os.path.dirname(local) == os.path.join(work, "dl") and os.path.getsize(local) == DL_SIZE,
          f"{name}: it was saved in the download folder ({local})")
    results["desktop_files_download"] = {"bytes": dn.get("bytes"), "secs": round(dn.get("secs") or 0, 2)}
    # the guest printer
    if print_cmd:
        check((printed or {}).get("exit_code") == 0,
              f"{name}: printed to the Horcrux printer in the guest "
              f"({((printed or {}).get('stdout', '') + (printed or {}).get('stderr', ''))[-200:]!r})")
        prints = files.get("prints") or []
        pr = prints[0] if prints else {}
        magic = open(pr["path"], "rb").read(5) if pr.get("path") and os.path.exists(pr["path"]) else b""
        check(bool(pr) and magic == b"%PDF-" and (pr.get("size") or 0) > 500
              and os.path.dirname(pr["path"]) == os.path.join(work, "print"),
              f"{name}: the print job reaches the desktop client as a PDF in the print folder "
              f"({pr.get('name')}, {pr.get('size')} bytes, {magic!r}, {files.get('error')})")
        results["desktop_files_print"] = {"bytes": pr.get("size")}
    results["desktop_files_total_secs"] = round(secs, 1)
    return files

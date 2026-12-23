#!/usr/bin/env python3
"""A default Windows 11 install, from `os_type: windows11` alone (runs INSIDE win_install_e2e.sh's node container).

Creates the VM through the real API with only the OS type (no device models, no driver paths in the answer file),
boots the Windows 11 installer, lets it install unattended, and proves that Windows Setup and the installed
system see the disk and the network card:

 * the installed Windows reports its disk (bus type SATA) and its network card (Intel 82574L, in-box driver)
   to a listener on the bridge: that call is the first thing the desktop does;
 * the DHCP server on the bridge gave the guest a lease;
 * QMP screendumps (PNG) of the installer and of the desktop with `Get-Disk` and `Get-NetAdapter` open.
Prints `WINDOWS_SEES_DISK_AND_NETWORK` at the end.
"""
import http.server
import json
import os
import socket
import subprocess
import sys
import threading
import time
import urllib.parse
import zlib
import struct

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from vm_pending_e2e import api, check, log, sh  # noqa: E402

SHOTS = os.environ.get("HX_SHOTS", "/hx/win/shots")
LIB = "/var/lib/hx/images"
VMID = "win11-os-type"
DONE = {}


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        u = urllib.parse.urlparse(self.path)
        if u.path == "/done":
            DONE.update({k: v[0] for k, v in urllib.parse.parse_qs(u.query).items()})
            DONE["at"] = time.time()
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b"ok")

    def log_message(self, *a):
        pass


def qmp(path, cmds):
    s = socket.socket(socket.AF_UNIX)
    s.connect(path)
    f = s.makefile("rw")
    f.readline()
    out = []
    for c in [{"execute": "qmp_capabilities"}] + cmds:
        f.write(json.dumps(c) + "\n")
        f.flush()
        while True:
            line = json.loads(f.readline())
            if "return" in line or "error" in line:
                out.append(line)
                break
    s.close()
    return out[1:]


def ppm_to_png(src, dst):
    d = open(src, "rb").read()
    parts = d.split(b"\n", 3)
    w, h = map(int, parts[1].split())
    px = parts[3]
    raw = b"".join(b"\x00" + px[y * w * 3:(y + 1) * w * 3] for y in range(h))

    def chunk(t, b):
        c = struct.pack(">I", len(b)) + t + b
        return c + struct.pack(">I", zlib.crc32(t + b) & 0xFFFFFFFF)

    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b"")
    open(dst, "wb").write(png)
    os.unlink(src)


def shot(sock, name):
    os.makedirs(SHOTS, exist_ok=True)
    ppm = f"{SHOTS}/{name}.ppm"
    qmp(sock, [{"execute": "screendump", "arguments": {"filename": ppm}}])
    ppm_to_png(ppm, f"{SHOTS}/{name}.png")
    log(f"  screenshot {name}.png")


def press(sock, keys):
    qmp(sock, [{"execute": "send-key", "arguments": {"keys": [{"type": "qcode", "data": k}]}} for k in keys])


ANSWER = r"""<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
  <settings pass="windowsPE">
    <component name="Microsoft-Windows-International-Core-WinPE" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <SetupUILanguage><UILanguage>en-US</UILanguage></SetupUILanguage>
      <InputLocale>en-US</InputLocale><SystemLocale>en-US</SystemLocale><UILanguage>en-US</UILanguage><UserLocale>en-US</UserLocale>
    </component>
    <component name="Microsoft-Windows-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <DiskConfiguration>
        <Disk wcm:action="add">
          <DiskID>0</DiskID><WillWipeDisk>true</WillWipeDisk>
          <CreatePartitions>
            <CreatePartition wcm:action="add"><Order>1</Order><Type>EFI</Type><Size>260</Size></CreatePartition>
            <CreatePartition wcm:action="add"><Order>2</Order><Type>MSR</Type><Size>16</Size></CreatePartition>
            <CreatePartition wcm:action="add"><Order>3</Order><Type>Primary</Type><Extend>true</Extend></CreatePartition>
          </CreatePartitions>
          <ModifyPartitions>
            <ModifyPartition wcm:action="add"><Order>1</Order><PartitionID>1</PartitionID><Format>FAT32</Format><Label>System</Label></ModifyPartition>
            <ModifyPartition wcm:action="add"><Order>2</Order><PartitionID>3</PartitionID><Format>NTFS</Format><Label>Windows</Label><Letter>C</Letter></ModifyPartition>
          </ModifyPartitions>
        </Disk>
      </DiskConfiguration>
      <ImageInstall><OSImage>
        <InstallFrom><MetaData wcm:action="add"><Key>/IMAGE/INDEX</Key><Value>1</Value></MetaData></InstallFrom>
        <InstallTo><DiskID>0</DiskID><PartitionID>3</PartitionID></InstallTo>
      </OSImage></ImageInstall>
      <UserData><AcceptEula>true</AcceptEula><FullName>Horcrux Test</FullName><Organization>Horcrux Test</Organization></UserData>
    </component>
  </settings>
  <settings pass="specialize">
    <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <ComputerName>HX-OSTYPE</ComputerName><TimeZone>UTC</TimeZone>
    </component>
  </settings>
  <settings pass="oobeSystem">
    <component name="Microsoft-Windows-International-Core" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <InputLocale>0409:00000409</InputLocale><SystemLocale>en-US</SystemLocale><UILanguage>en-US</UILanguage><UserLocale>en-US</UserLocale>
    </component>
    <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <OOBE><HideEULAPage>true</HideEULAPage><HideOnlineAccountScreens>true</HideOnlineAccountScreens><HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE><HideLocalAccountScreen>true</HideLocalAccountScreen><ProtectYourPC>3</ProtectYourPC></OOBE>
      <UserAccounts><LocalAccounts><LocalAccount wcm:action="add"><Name>hxtest</Name><Group>Administrators</Group>
        <Password><Value>HxTest-Throwaway-1</Value><PlainText>true</PlainText></Password></LocalAccount></LocalAccounts></UserAccounts>
      <AutoLogon><Enabled>true</Enabled><Username>hxtest</Username>
        <Password><Value>HxTest-Throwaway-1</Value><PlainText>true</PlainText></Password><LogonCount>5</LogonCount></AutoLogon>
      <FirstLogonCommands>
        <SynchronousCommand wcm:action="add"><Order>1</Order>
          <CommandLine>powershell -NoProfile -ExecutionPolicy Bypass -EncodedCommand @@REPORT@@</CommandLine>
          <Description>report the disk and the network card</Description></SynchronousCommand>
        <SynchronousCommand wcm:action="add"><Order>2</Order>
          <CommandLine>cmd /c start "" powershell -NoExit -Command "Get-Disk | Format-Table Number,FriendlyName,BusType,@{n='GB';e={[int]($_.Size/1GB)}}; Get-NetAdapter | Format-Table Name,InterfaceDescription,Status,LinkSpeed; Get-NetIPAddress -AddressFamily IPv4 | Format-Table InterfaceAlias,IPAddress"</CommandLine>
          <Description>show them on the desktop</Description></SynchronousCommand>
      </FirstLogonCommands>
    </component>
  </settings>
</unattend>
"""


# What the desktop's first logon reports to the node: the disk's bus and size, the card's name and state.
# Passed as -EncodedCommand (UTF-16LE base64): no quoting rules of the answer file or the command line apply.
REPORT_PS = (
    "$d=Get-Disk|Select-Object -First 1; $n=Get-NetAdapter|Select-Object -First 1;"
    "$u='http://10.77.0.1:8099/done?disk='+$d.BusType+'&size='+[int]($d.Size/1GB)"
    "+'&nic='+[uri]::EscapeDataString($n.InterfaceDescription)+'&status='+$n.Status;"
    "for($i=0;$i -lt 90;$i++){try{Invoke-WebRequest -UseBasicParsing $u|Out-Null;break}catch{Start-Sleep 5}}"
)


def answer_file():
    import base64

    enc = base64.b64encode(REPORT_PS.encode("utf-16-le")).decode()
    return ANSWER.replace("@@REPORT@@", enc)


def main():
    threading.Thread(
        target=lambda: http.server.ThreadingHTTPServer(("10.77.0.1", 8099), Handler).serve_forever(), daemon=True
    ).start()
    os.makedirs("/hx/answer", exist_ok=True)
    open("/hx/answer/autounattend.xml", "w").write(answer_file())
    sh(f"genisoimage -quiet -J -r -V HXANSWER -o {LIB}/answer.iso /hx/answer")
    isos = [i["name"] for i in api("GET", "/storage/isos")[1]]
    log(f"ISO library: {isos}")
    check("win11-eval.iso" in isos and "virtio-win.iso" in isos, "Windows 11 ISO and the driver disc are in the library")

    st, t = api("GET", "/vms/os-types")
    check(st == 200 and t["drivers_iso"], f"os-types reports the driver disc ({t.get('drivers_iso')})")

    # Only the OS type: no machine, firmware, TPM, disk bus or NIC model is given.
    st, vm = api("POST", "/vms", {
        "id": VMID, "name": "Windows 11 (os_type)", "hypervisor": "qemu", "architecture": "x86_64",
        "cpus": 4, "memory": 4096, "disk_size": 64, "status": "stopped", "display": {"protocol": "vnc"},
        # direct I/O: the guest's 64 GB of writes stay out of the host page cache (a shared CI memory cgroup)
        "disks": [{"path": "", "size_gb": 64, "disk_type": "sata", "cache": "none"}],
        "hardware": {"nets": [{"bridge": "hxbr0"}], "cdrom": f"{LIB}/win11-eval.iso",
                     "extra_cdroms": [f"{LIB}/answer.iso"]},
        "os_type": "windows11",
    })
    check(st == 201, f"create with os_type windows11 ({st} {vm if st >= 300 else ''})")
    hw = vm["hardware"]
    log("  preset: " + json.dumps({"machine": hw.get("machine"), "firmware": hw.get("firmware"), "tpm": hw.get("tpm"),
                                   "secure_boot": hw.get("secure_boot"), "disk": vm["disks"][0]["disk_type"],
                                   "nic": hw["nets"][0]["model"], "cdroms": hw.get("extra_cdroms")}))
    check(hw["machine"] == "q35" and hw["firmware"] == "ovmf" and hw["tpm"] and hw["secure_boot"], "q35, UEFI, Secure Boot, TPM")
    check(vm["disks"][0]["disk_type"] == "sata" and hw["nets"][0]["model"] == "e1000e", "SATA disk and e1000e card")
    check(any("virtio-win" in c for c in hw["extra_cdroms"]), "driver disc attached")

    st, r = api("POST", f"/vms/{VMID}/start")
    check(st in (200, 202, 204), f"start ({st} {r if st >= 300 else ''})")
    sock = f"/var/lib/hx/vms/{VMID}.qmp.sock"
    for _ in range(60):
        if os.path.exists(sock):
            break
        time.sleep(1)
    check(os.path.exists(sock), "QMP socket")

    # "Press any key to boot from CD or DVD": tap space while the firmware shows it.
    t0 = time.time()
    for _ in range(40):
        press(sock, ["spc"])
        time.sleep(1.5)
    shot(sock, "01-boot")
    seen_setup = False
    last_shot = 0
    deadline = t0 + 100 * 60
    while time.time() < deadline and "at" not in DONE:
        time.sleep(30)
        el = int(time.time() - t0)
        if time.time() - last_shot > 180:
            shot(sock, f"t{el:05d}")
            last_shot = time.time()
        if not seen_setup and os.path.exists("/tmp/dnsmasq.leases") and open("/tmp/dnsmasq.leases").read().strip():
            seen_setup = True
            log(f"  [{el}s] the guest got a DHCP lease: {open('/tmp/dnsmasq.leases').read().strip()}")
        try:
            st, v = api("GET", f"/vms/{VMID}")
        except Exception as e:  # the node may be busy: ask again
            log(f"  [{el}s] status poll failed ({e}); retrying")
            continue
        if st == 200 and v.get("status") not in ("Running", "running"):
            shot(sock, "stopped")
            raise SystemExit(f"VM is {v.get('status')} during the install")
    check("at" in DONE, "the installed Windows reported in (first logon)")
    log(f"  install to desktop: {int(DONE['at'] - t0)} s; Windows reported {DONE}")
    time.sleep(45)
    press(sock, ["esc"])  # close the Start menu if it is open
    time.sleep(3)
    shot(sock, "99-desktop")
    leases = open("/tmp/dnsmasq.leases").read().strip()
    check(bool(leases), f"DHCP lease on the bridge: {leases}")
    check(DONE.get("disk") == "SATA" and int(DONE.get("size", 0)) >= 60, f"Windows sees its disk: {DONE.get('disk')} {DONE.get('size')} GB")
    check("82574" in DONE.get("nic", "") or "Intel" in DONE.get("nic", ""), f"Windows sees its network card: {DONE.get('nic')} ({DONE.get('status')})")
    check(DONE.get("status") == "Up", "the card is Up")
    log("WINDOWS_SEES_DISK_AND_NETWORK")


if __name__ == "__main__":
    main()

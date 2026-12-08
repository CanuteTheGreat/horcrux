# Boot stub (netinstall for machines that cannot network-boot)

One generic USB stick image for every machine, built from this directory by CI (`.forgejo/workflows/netinstall-stub.yml`).
It does exactly one thing: bring up a **wired** NIC by DHCP, ask the netinstall server on this network what to do with
*this* machine (identified by its firmware DMI strings: manufacturer, product, serial, UUID; never by anything on the
stick), and run the server's answer: install (machine armed) or **exit to the next boot device** (not armed, unknown
machine, no server, no DHCP, no wired NIC). So the stub can stay plugged in permanently: it is harmless.

* **No secrets, no machine names, no addresses** on the stick. A lost stub reveals nothing. The server is found through
  proxyDHCP (the proxy offer's `next-server`, else the proxy's own server identifier: BIOS PXE menus carry no next-server),
  else the DHCP `next-server` unless that is the DHCP server itself (a router's default, not a netinstall pointer); the request is
  `http://<server>:8080/ni/v1/boot.ipxe?mfr=&product=&serial=&uuid=&mac=&ip=&netmask=&platform=&arch=`.
* **Wi-Fi is not supported** (the banner says so when no wired NIC is found).
* **On screen**: every step prints a `Horcrux netinstall stub: ...` line (what it thinks the machine is, which NIC, which
  server); on any failure `...; booting the next device in 5 s`. The server's answer prints the armed / not-armed banner.
* **BIOS + UEFI hybrid**, 40 MiB: MBR with one active FAT32 partition `HXNETSTUB`.
  UEFI: `EFI/BOOT/BOOTX64.EFI` = Fedora's Microsoft-signed shim -> `grubx64.efi` = our iPXE signed with the project
  Secure Boot key (enroll `ENROLL_THIS_KEY_IN_MOKMANAGER.cer` once in MokManager, as for the ISOs, or boot with Secure Boot
  off). BIOS: syslinux -> `ipxe.lkrn`; there "next device" = BIOS disk 0x81 (the stick is 0x80).
* **NIC drivers** (iPXE's own, independent of the firmware): Intel (e1000/e1000e incl. I219, igb, igc), Realtek PCI,
  ASIX AX88179/AX88178A (`axge`), USB CDC-ECM and CDC-NCM (Realtek RTL8153 in its ECM configuration, most USB-C adapters,
  Apple USB Ethernet), SMSC LAN95xx/75xx, Microchip LAN78xx; xHCI/EHCI/UHCI. Not covered: ASIX AX88772 (USB 2.0; iPXE has no
  driver), Wi-Fi, Thunderbolt Ethernet that only appears after the OS loads Thunderbolt.
* **Reproducible**: iPXE from the pinned commit `IPXE_COMMIT`, toolbox = pinned dated Gentoo stage3 + Portage snapshot,
  fixed `SOURCE_DATE_EPOCH`; CI builds twice and fails on any byte difference. sbsign signatures are not deterministic, so
  CI checks that each signed binary, with its signature removed, equals the reproducible build (PE checksum aside), and that
  the unsigned stub image is byte-identical across two assemblies.

## Files

| file | what |
|---|---|
| `IPXE_COMMIT`, `config/*.h`, `embed.ipxe` | the pin, iPXE build options (HTTP, script, `shim`, SBAT line `ipxe.horcrux,1`), the embedded script |
| `Dockerfile` | toolbox: gcc/binutils/perl, sys-boot/shim, sbsigntools, mtools, dosfstools, syslinux, git |
| `build-ipxe.sh` | `ipxe.efi` (native drivers: the stick), `snponly.efi` (firmware's NIC driver: firmware-PXE path), `undionly.kpxe` (BIOS PXE), `ipxe.lkrn` (BIOS stick) |
| `mk-stub-image.sh` | signs + assembles `horcrux-netinstall-stub.img` and the server payload `horcrux-netinstall-boot-x86_64.tar` |
| `ci-build.sh` | the CI driver (docker, no bind mounts): toolbox, double build, sign, checks |
| `publish.sh` | main only: release-signs and attaches tar + image + `horcrux-netinstall-SHA256SUMS` (+ `.asc`) to the `netinstall-daily` pre-release |
| `write-stub.sh` | writes the image to a stick: `write-stub.sh check <by-id>` / `write-stub.sh write <by-id> SIZE SHA256 < image` |
| `tests/` | static tests, image structure check, QEMU smoke test |

Server payload tar (`horcrux-netinstall-boot-x86_64.tar`): `shimx64.efi` + `mmx64.efi` (Fedora shim/MokManager), `grubx64.efi`
(= signed `snponly.efi`: firmware PXE loads `shimx64.efi` by TFTP, shim then loads `grubx64.efi` from the same TFTP directory),
`ipxe.efi` (signed, native drivers), `undionly.kpxe` (dnsmasq's BIOS `pxe-service` appends `.0`: serve it as `undionly.0`),
`ipxe.lkrn`, `horcrux-netinstall-stub.img`, `ENROLL_THIS_KEY_IN_MOKMANAGER.cer`, `BUILDINFO`, `SHA256SUMS`.

Contract for the server's `boot.ipxe` answer: an answer that does not install (not armed, unknown machine) prints its banner
and countdown and then simply **ends** (no `exit`, or `exit 0`); the stub then boots the next device at once (EFI / BIOS PXE:
exit to the firmware; BIOS stick: `sanboot` of the next BIOS disk, `${hxnextdrive}`). A failing answer (download error,
`exit 1`) is shown as "no usable answer" and ends the same way after 5 s.

## Writing a stick

`horcrux-netinstall make-stub /dev/disk/by-id/usb-...` runs `write-stub.sh`: only a whole removable USB disk (<= 128 GB, not a
partition, reached by a `/dev/disk/by-id/` path) that is blank or holds only our labels (`HORCRUX_LIVE HORCRUX-ANSWERS
HORCRUX-PROFILE EFIBOOT HXNETSTUB`) is accepted, re-checked right before `dd`; the image must hash to the expected sha256 and carry
the `HXNETSTUB` volume; after the write the stick is read back and compared. Same guard as `tools/answer-stick/write-stick.sh`.

## What is proven where

QEMU (CI, `tests/qemu_smoke.py`, every run): OVMF and SeaBIOS boot the stub from a USB stick on xHCI; with no NIC the banner
appears and the **firmware boots the next disk**; with a USB NIC that OVMF has no driver for (QEMU `usb-net`, CDC-ECM) iPXE's own
xHCI + ECM drivers get a DHCP lease and the test server receives the -smbios manufacturer/product/serial/UUID, answers
"not armed" and the next disk boots; Secure Boot on with the certificate as MOK: shim starts the signed iPXE, and refuses the same
stub with an unsigned iPXE. Where network namespaces are allowed (`--pxe`): an isolated bridge with a fake router (full DHCP, no
boot options) and the netinstall side (dnsmasq proxyDHCP + TFTP of the payload tar): the stub finds the server through proxyDHCP
alone; OVMF firmware PXE -> TFTP `shimx64.efi` -> TFTP `grubx64.efi` -> server; SeaBIOS PXE -> `undionly.0` -> server.

Only provable on the real machines:

* **Apple T2 Macs** (e.g. MacBookPro16,x with an RTL8153 USB NIC): T2 Macs cannot PXE/HTTP-boot Linux (Apple firmware has no generic UEFI
  network boot; NetBoot is not available on T2 Macs), so the stub is its network path. Apple's firmware starts the stub only with
  Startup Security Utility set to *No Security* and *Allow booting from external media* (as for any Linux install on a T2 Mac; Apple's
  firmware does not trust the Microsoft UEFI CA that signs shim, so Secure Boot stays off there). Stub on one USB-C port, the NIC on
  another. Whether iPXE's native xHCI driver and its ECM driver see the RTL8153 behind the T2/Thunderbolt USB-C controllers can only
  be shown on the Mac itself.
* **Surface Pro (1st gen)** (ONE USB port, here with an AX88179 `0b95:1790` NIC): iPXE's `axge` driver supports that chip, but the stub
  occupies the only port: stub + NIC need a powered USB hub (if one is at hand). Microsoft documents firmware PXE only for its own
  adapters/docks; a third-party AX88179 is not on that list, so firmware PXE with this NIC is not expected to work. Without a hub
  the unattended-install answer stick (docs/ISO-INSTALL.md) stays its path.
* Firmware PXE with the network FIRST in the boot order: after a not-armed `exit` the firmware tries its remaining network
  entries (PXE IPv6, HTTP boot v4/v6: about 3 minutes in OVMF) before the disk. Keep the disk first and pick network boot once
  (boot menu / BootNext) when a machine is armed, or disable the unused IPv6/HTTP network stack entries in the firmware setup.
* **Laptops with built-in Intel Ethernet** (e.g. a ThinkBook with I219-V): firmware PXE (proxyDHCP -> `shimx64.efi`); the stub is not needed.

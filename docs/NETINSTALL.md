# Network install (horcrux-netinstall)

Install Horcrux machines over the wired network instead of from a USB stick. Package `sys-apps/horcrux-netinstall`, run on one
small always-on machine or VM on the install LAN.

## Safe by default

Every machine that network-boots asks the server what to do and, unless an administrator **armed exactly that machine**, is told
to boot its local disk (iPXE `exit` back to the firmware, which moves on to the next boot entry). An arm is **one-shot** and
**expires** (default 2 h). A stray PXE boot, an unknown machine or a machine whose arm expired can never erase anything.

```
horcrux-netinstall arm HOST < arm.tar      # tar with answer.toml [+ bundle.tar]: secrets travel on stdin, never in argv
horcrux-netinstall status [HOST]           # armed / stage / expiry / last boot / which secrets are still on the server
horcrux-netinstall disarm HOST             # wipes the stored answer at once
horcrux-netinstall audit --tail 50         # JSON lines: arm, disarm, boot decisions, deliveries, wipes (no secrets)
```

## How a boot goes

1. **Discovery.** dnsmasq runs as a **proxyDHCP** (`dhcp-range=...,proxy`, `port=0`): the router stays the only DHCP server and
   is not changed; the proxy only adds the boot server to PXE clients' offers. `render-dnsmasq` refuses any non-proxy range or DNS.
2. **First stage.** UEFI firmware PXE loads `shimx64.efi` (Microsoft-signed shim) over TFTP, shim loads `grubx64.efi` from the same
   directory, which is **our signed iPXE**. Machines whose firmware cannot network-boot use the **boot stub stick** (same iPXE on a
   small USB stick, see below). iPXE asks `GET /ni/v1/boot.ipxe` with the machine's DMI strings (vendor, product, serial, UUID),
   MAC and address.
3. **Decision.** The server matches the DMI strings against `/etc/horcrux-netinstall/machines/<host>.toml` (exactly one entry;
   serial or UUID required, optional MAC list; the requesting NIC must be the one in the ARP table). The answer is a script that
   prints a banner (which machine it thinks it is, armed or not, what happens in 5 s) and then boots the local disk or the installer.
4. **Installer.** Kernel and initramfs are the **published, signed ISO's own** (imported with sha256 + release-key signature
   check, `horcrux-netinstall import <edition>`); the kernel runs through shim, so Secure Boot with the enrolled key works. A small
   extra initrd (`netaddon.cpio`, built from the same image: NIC drivers, curl, a dracut hook) puts the firmware's DHCP address on
   the NIC, downloads the live squashfs into RAM (sha256-checked), and fetches the answer file and profile bundle **once** over
   HTTPS (server CA pinned in the netaddon) with a **per-install one-time token** bound to the booting address. The server wipes its
   copy (zero-fill + unlink) right after delivery and disarms the machine. The stock installer then runs unattended
   (`horcrux.answers=/run/netinstall/answer.toml`) and re-checks the answer's own `[match]` before any disk is touched.
5. **After the install** `[media] boot_disk_next` makes the installed disk boot next; later network boots of the machine get
   "not armed" and go to the disk. The NIC stays plugged, so the installed system's initramfs SSH unlock (`[unlock] ssh = true`)
   is reachable from the first boot.

Requirements: RAM >= squashfs size + 1.5 GB (the live system runs from RAM; the hook refuses smaller machines with a clear message:
use the USB stick there), a wired NIC (Wi-Fi is not supported), and every package the machine profile needs reachable (the house
network, or the profile's `[offline]` payload inside the bundle for a machine that must install with no other network).

Inventory MACs: list **every** NIC the machine may boot from, including a USB Ethernet adapter (its MAC, not the laptop's), or
the boot is refused ("this NIC is not one of the MAC addresses of this machine"). Boot order: keep the **local disk first** and pick
network boot once (F12 / boot menu) or arm and use the stub; with the network first, every normal boot costs the firmware's own
PXE/HTTP timeouts (minutes on some firmware) before the disk.

## Machines

| Machine | Path | Why |
|---|---|---|
| ThinkPad/ThinkBook with built-in Ethernet | firmware UEFI PXE (enable "IPv4 network stack / PXE" in setup, F12 once) | firmware drives the NIC |
| Surface Pro with a third-party USB NIC | boot stub + NIC on a powered hub, else the USB stick | Surface firmware PXE-boots only Microsoft-listed adapters (Microsoft: third-party adapters do not support PXE boot); one USB port |
| Apple T2 MacBook | boot stub (Startup Security Utility: No Security + allow external boot) | T2 Macs have no UEFI PXE/HTTP boot for other systems |

## Boot stub stick

One generic, harmless stick for machines whose firmware cannot network-boot: shim + our signed iPXE (UEFI) and iPXE for BIOS,
with native drivers for USB Ethernet (ASIX AX88179/AX88178A, CDC-ECM/NCM incl. Realtek RTL8153 in ECM mode, SMSC, LAN78xx) and
PCI NICs. It holds no secrets and no machine identity (the machine is recognised by its DMI strings), so it can stay plugged in:
not armed means it exits to the next boot device after 5 s. Write it with `horcrux-netinstall make-stub /dev/disk/by-id/usb-...`
(refuses anything but a removable USB disk that is blank or carries only Horcrux labels). Build and CI: `tools/netinstall-stub/`.

## Set up

```
emerge sys-apps/horcrux-netinstall
cp /usr/share/horcrux-netinstall/netinstall.toml.example /etc/horcrux-netinstall/netinstall.toml   # listen_ip, lan_cidr, interface
horcrux-netinstall init                                   # directories + TLS CA/certificate
horcrux-netinstall import gnome-light                     # per edition, after each new daily/stable
horcrux-netinstall payload horcrux-netinstall-boot-x86_64.tar --sig SHA256SUMS.asc
horcrux-netinstall check
rc-update add horcrux-netinstall default; rc-update add horcrux-netinstall-proxydhcp default    # systemd: enable both units
```

Threat model in one line: install traffic stays on the LAN (`lan_cidr`), kernel/initramfs/squashfs are public and integrity-checked,
the answer file goes only over TLS to the address that made the armed boot request, once, within the arm window.

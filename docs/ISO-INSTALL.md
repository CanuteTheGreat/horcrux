# Installing Horcrux from the live ISO

Horcrux is a **security-first, headless hypervisor/server OS** (see [Security first](POSITIONING.md); VMs, containers, ZFS, clustering, web UI, API, SSH) with an **optional desktop**. It ships as a Gentoo-based
**live + installer ISO** (x86_64 UEFI **and** legacy BIOS, aarch64 UEFI; hybrid: the same file boots from a CD/VM *and* from a USB stick; see "Architectures").
The **server image is the product** and installs and runs with no display at all: serial console or SSH only, answer-file (unattended) install, web UI on
ports 443 (HTTPS) and 80 (redirect). A desktop (GNOME, KDE Plasma, or XFCE for small devices) is an optional edition layered on top of the same core (see "Layers").
It contains a **guided installer** (a text-mode wizard that works on a VGA/laptop screen and on a serial
console, plus a graphical one), an **unattended installer** driven by an answer file, and a live system you can look around in.
There is no default password anywhere: the installer makes you set one, and SSH on the installed system is
key-only unless you opt in.

## Layers

Horcrux is built in three layers; every fix that applies to every install lives in the lowest layer that needs it.

| layer | what | where |
|---|---|---|
| **core** | the headless server: kernel + ZFS (with `dist-kernel`, so every kernel update rebuilds the ZFS module, which is part of `sys-fs/zfs` since OpenZFS 2.4), installer, `horcrux-api` + web UI, chrony + the clock rules (`makestep 1 -1`, `rtcsync`, UTC RTC, sources re-resolved when a network comes up on dhcpcd/static/NetworkManager), the first-boot network wait + Portage tree sync, the overlay sync config, backup (restic to B2, 30 days, secrets provisioned after first boot), the password-separation and no-autologin rules | package `sys-apps/horcrux-core` (overlay `gentoo/`), image layer `build/live-iso/project/variants/core`, applied by `build.sh` to **every** image |
| **desktop edition** (optional) | GNOME on Wayland (OpenRC + elogind, `gnome-light`); the **XFCE edition** (`app-misc/horcrux-xfce-defaults`: XFCE + LightDM on OpenRC + elogind, no GNOME stack, for small machines) the **KDE edition** (`app-misc/horcrux-kde-defaults`: KDE Plasma on Wayland with an X11 fallback session, SDDM, kwallet-pam login wallet, OpenRC + elogind or systemd) follows the same pattern. Depends on core; adds only the desktop (`gnome-extra/horcrux-gnome-defaults`: tray icons, first-login Wi-Fi chooser, working login keyring) and generic desktop tools (Firefox, terminator, vim, virt-manager, CUPS, Bluetooth, ...) | `build/live-iso/project/variants/gnome-light` |
| **machine layers** (private) | per-machine layers kept outside the public images: machine-specific apps, kernels, firmware, restore helpers and backup lists for individual installs | private overlay (not in this repository) |

**Nothing personal or machine-specific is in a public image** (the server image and the public desktop editions). `build/live-iso/project/public-forbidden.txt` lists the
packages that must never appear in one; the core and desktop Dockerfiles and the QEMU gates (`zfs-enc-test.py --public`) fail on any of them.
A server install contains no `gui-libs`, `gui-wm`, `gnome-*`, Qt, Mesa or X/Wayland package (the three library dependencies Portage files under `x11-libs`/`x11-misc` for QEMU and the MIME database are allowed:
`libpciaccess`, `pixman`, `shared-mime-info`); the live graphical installer stack is removed again from a server install.

## Download

| | URL |
|---|---|
| Latest **daily** server image (rolling pre-release, replaced after the QEMU test passed) | `https://horcrux.errant.solutions/download/horcrux-server-openrc-daily-x86_64.iso` |
| SHA256 of it | `https://horcrux.errant.solutions/download/horcrux-server-openrc-daily-x86_64.iso.sha256` |
| Latest daily **XFCE** desktop image (OpenRC + elogind + LightDM, x86_64; small machines: runs in 4 GB RAM; encrypted ZFS or XFS + LUKS) | `https://horcrux.errant.solutions/download/horcrux-xfce-openrc-daily-x86_64.iso` (+ `.sha256`) |
| Latest daily **KDE Plasma** desktop image (OpenRC + elogind + SDDM, Wayland session by default with an X11 fallback, x86_64; the systemd twin is `horcrux-kde-systemd-daily-x86_64.iso`) | `https://horcrux.errant.solutions/download/horcrux-kde-openrc-daily-x86_64.iso` (+ `.sha256`) |
| Latest daily **GNOME (light)** desktop image (OpenRC + elogind, encrypted-ZFS + hibernate, Apple T2 ready, x86_64; no Apple firmware) | `https://horcrux.errant.solutions/download/horcrux-gnome-light-openrc-daily-x86_64.iso` (+ `.sha256`) |
| **Stable** build (only for `v*` releases that met the criteria below) | `https://horcrux.errant.solutions/download/horcrux-server-openrc-<tag>-x86_64.iso` (tag like `v0.2.0`; `...-gnome-light-openrc-<tag>-...` for the desktop) |

Always verify: `sha256sum -c horcrux-server-openrc-daily-x86_64.iso.sha256` (run it next to the downloaded files).

### Image names

`<product>-<desktop-env or "server">-<init>-<channel>-<arch>.iso`, one scheme for every image (defined once in `build/live-iso/common/image-name.sh`):

| part | values |
|---|---|
| product | `horcrux`, `patronus` (a private per-machine image adds its machine name: `horcrux-<machine>-gnome-light-openrc-...`) |
| desktop env | `server` (no desktop), `gnome-light` (GNOME on Wayland, small app set), `xfce` (XFCE + LightDM, OpenRC only), `kde` (KDE Plasma + SDDM, OpenRC and systemd); later others, each as its own name |
| init | `openrc` or `systemd` (both are built for every edition and architecture; see "OpenRC or systemd") |
| channel | `daily` (rolling pre-release) or the release tag (`v0.2.0`) |
| arch | `x86_64`, `aarch64` |

Build variant id = desktop env (`VARIANT=gnome-light build.sh`; `project/variants/gnome-light/`). `VARIANT=desktop` and `project/variants/desktop` are kept as aliases.
The workflow's `only=` input and the status marker use `<desktop env>-<init>-<arch>` (`only=gnome-light-openrc-x86_64`, marker `daily-status-gnome-light-openrc-x86_64`); the old `only=x86_64|aarch64|desktop` values still work.

| old name | new name |
|---|---|
| `horcrux-server-openrc-daily-x86_64.iso` | `horcrux-server-openrc-daily-x86_64.iso` |
| `horcrux-server-openrc-daily-aarch64.iso` | `horcrux-server-openrc-daily-aarch64.iso` |
| `horcrux-desktop-daily-x86_64.iso` | `horcrux-gnome-light-openrc-daily-x86_64.iso` |
| `patronus-daily-<arch>.iso` | `patronus-server-openrc-daily-<arch>.iso` |
| `horcrux-<tag>-<arch>.iso` (stable) | `horcrux-server-openrc-<tag>-<arch>.iso` |

The product-domain URLs of the old names answer **301** to the new names (also for `.sha256` and `-test-evidence.tgz`), so existing links keep working; the new names answer 302 to the GitHub release asset.
Note that the `.sha256` file names the NEW file name: rename the download or use `sha256sum` and compare by hand if you fetched an old URL.

## OpenRC or systemd

Every edition and architecture is built on both init systems, except the XFCE edition (OpenRC only for now; the KDE edition is built on both). The two images are the same product with the same installer; the file names differ only in the `<init>` token (`horcrux-server-openrc-daily-x86_64.iso` and `horcrux-server-systemd-daily-x86_64.iso`). The installed system keeps the init system of the ISO you booted: the installer has no switch for it. The systemd images use the same script-based initramfs and the same services, shipped as systemd units instead of OpenRC scripts. GNOME on systemd uses upstream `gnome-session` with systemd-logind (the OpenRC desktop uses elogind).

A systemd download is listed on the download page only after its image was published, and images are published only after the QEMU tests passed, so a systemd image that is not listed yet has not passed.

## Architectures

| arch | boot | serial console | built on | tested with | assets |
|---|---|---|---|---|---|
| **x86_64** | UEFI **and** legacy BIOS (hybrid ISO) | `ttyS0` | x86_64 KVM CI runner (`kvm-x86_64`) | QEMU/KVM, OVMF + SeaBIOS | `horcrux-server-openrc-daily-x86_64.iso` |
| **aarch64** | UEFI only (GRUB `arm64-efi`, `EFI/BOOT/BOOTAA64.EFI`); there is no BIOS on arm64 | `ttyAMA0` (PL011) | arm64 CI runner (`arm64`, native Graviton build, no emulation) | QEMU `virt` + AAVMF; **TCG** (the Graviton hosts have no `/dev/kvm`), timeouts x3 | `horcrux-server-openrc-daily-aarch64.iso` |
| riscv64 | UEFI only (GRUB `riscv64-efi`) | `ttyS0` | not built in CI yet | not tested | - |

Per-architecture facts (stage3 tag, GRUB target, EFI file name, serial device, squashfs filter, the **per-arch
binhost**) live in `build/live-iso/common/arch/<arch>.env|.binrepos.conf|.make.conf`. The rootfs build checks that
the binhost serves the rootfs's own `CHOST` (so an aarch64 build can never pull x86 packages or silently fall back
to compiling everything), and the BuildKit cache mounts are keyed by arch. Download URLs:

| | URL |
|---|---|
| daily aarch64 | `https://horcrux.errant.solutions/download/horcrux-server-openrc-daily-aarch64.iso` (+ `.sha256`) |
| stable aarch64 | `https://horcrux.errant.solutions/download/horcrux-server-openrc-<tag>-aarch64.iso` |

Each architecture has its own job, its own assets and its own status marker (`daily-status-<desktop env>-<init>-<arch>`, e.g.
`daily-status-server-openrc-aarch64`), so a failing arch never blocks the other. Test evidence is attached per arch
(`horcrux-<desktop env>-<init>-daily-<arch>-test-evidence.tgz`). Build one yourself on a native host: `ARCH=aarch64 build/live-iso/build.sh -o ./iso`
(`ALLOW_EMULATED=1` is needed to build a foreign arch under qemu-user; not supported for the app stage).
On arm64 machines the ISO is written to the stick exactly as on x86 (`dd`); firmware must be UEFI (Secure Boot off until arm64 Secure Boot is proven: see [Secure Boot](#secure-boot)).
Test it in QEMU: `qemu-system-aarch64 -machine virt -cpu max -m 4G -drive if=pflash,format=raw,readonly=on,file=AAVMF_CODE.fd -drive if=pflash,format=raw,file=VARS.fd -device qemu-xhci -device usb-storage,drive=iso -drive if=none,id=iso,file=horcrux-server-openrc-daily-aarch64.iso,format=raw -device virtio-gpu-pci -device usb-kbd -serial stdio`.

**riscv64** is not in CI: there is no RISC-V runner, the official binhost has only ~600 riscv64 packages (about 40 of the
ones the image needs would compile from source under emulation: QEMU, libvirt, docker, ZFS, GRUB, dracut, ...), no
`rust:bookworm` image and no `trunk` binary exist for it, and the registered binfmt handler needed for emulated builds is not present on the
runners. The code paths are ready (`arch/riscv64.env`, harness `--arch riscv64`); what is missing is a native builder or a
cross-compile stage for the app plus a long-running weekly emulated job.

## Write it to a USB stick (this ERASES the stick)

Linux (replace `/dev/sdX` - check with `lsblk`; **not** a partition like `sdX1`):

    sudo dd if=horcrux-server-openrc-daily-x86_64.iso of=/dev/sdX bs=4M conv=fsync status=progress
    sync

macOS: `diskutil list`, `diskutil unmountDisk /dev/diskN`, then
`sudo dd if=horcrux-server-openrc-daily-x86_64.iso of=/dev/rdiskN bs=4m`.

Windows: [Rufus](https://rufus.ie) -> select the ISO -> when asked choose **"Write in DD Image mode"**
(not "ISO Image mode"), or use balenaEtcher / `dd` for Windows. Ventoy also works.

The stick is a GPT disk with an EFI System Partition plus the ISO9660 data, so it boots on UEFI
machines (via `EFI/BOOT/BOOTX64.EFI`) and on BIOS machines (GRUB in the MBR).

## Boot menu

One menu with the same entries on the screen and on the serial port (COM1, 115200 8N1): on the screen GRUB draws it over the
product splash (the official logo; it falls back to the plain text console when the splash or font is missing), and it
mirrors the very same entry list as plain text on the serial line, so a serial console shows exactly what a monitor
shows. Every entry has a hotkey (press the digit); the default entry starts by itself after 6 seconds. UEFI and legacy BIOS
boot the same menu.

![boot menu, UEFI](images/boot/horcrux-grub-menu-uefi.png)
![boot menu, BIOS](images/boot/horcrux-grub-menu-bios.png)

| Key | Entry | What it does |
|---|---|---|
| `1` | **Graphical install** (default) | Starts the graphical installer (GTK4 in a cage kiosk) through the hook `/usr/libexec/live-installer-gui`; without a usable display it falls back to the text installer (see *Graphical installer*). |
| `2` | Install (text mode) | The guided text installer on the screen (tty1). |
| `3` | Advanced (expert) install | The text installer with `LIVE_INSTALLER_EXPERT=1`: every screen opens with its *Advanced options* shown. |
| `4` | Automated install (ERASES the target disk) | Answer-file install, see "Unattended install". No answer file: falls back to the guided installer. |
| `5` | **Rescue mode** | Finds installed systems and offers repairs, see "Rescue mode". |
| `6` | **Rescue (forensic, no-touch)** | Nothing is touched: all disks read-only at the block layer, see "Forensic rescue". |
| `7` | **Try it live** | Runs the full product from RAM with a random session password; the disks stay untouched. |
| `8` | Try it live with persistence | As 7, plus persistence on the USB stick (optionally LUKS-encrypted), see "Try it live". |
| `9` | Safe graphics (nomodeset) | The text installer with `nomodeset` for odd GPUs. |
| `0` | Memory test | memtest86+ (x86 only; the BIOS and the UEFI build are both on the ISO). ![memtest86+ from the UEFI menu](images/boot/horcrux-memtest-uefi.png) |
| `s` | Serial console (ttyS0 115200) > | The same entries again with the *kernel* console on the serial port: the installer / rescue menu / live session then runs on the UART (headless boxes, QEMU tests). |

The menu text is generated by `build/live-iso/common/boot/gen-grub-cfg.sh` (per architecture: other architectures
get their own UART name and no BIOS-only parts). Unit tests check every entry, hotkey and kernel flag.

## The guided installer

Keys: **Tab / Shift-Tab / Up / Down** move between fields, **Enter** goes to the next field (and presses the
highlighted button), **Left / Right / Space** change a choice or tick a box, in a list **type to filter**,
**Ctrl-U** clears a field, **Ctrl-L** repaints, **Esc** asks whether to abort. Nothing is written to a disk
before you type `ERASE` on the summary screen.

1. **Language, keyboard and time zone** - the edition this ISO installs, installed-system locale, console keymap, time zone (tap or type to filter the list).

   ![language, keyboard, time zone](images/installer/horcrux/01-language-keyboard-timezone.png)

2. **File system** - the default is **ZFS** (single disk or a two-disk **mirror**, pool `rpool`, lz4 compression). The installer falls back to **XFS** (in a **LUKS2** container where encryption is offered) when ZFS is unsuitable: **less than 8 GB RAM**, the ZFS module is not available for the kernel/architecture (e.g. riscv64), or the image does not ship ZFS (Patronus: plain XFS). The disk page says which and why. ext4 is never the default, only a manual choice. XFS+LUKS asks for a disk passphrase (>= 12 characters, typed at every boot), uses a 1 GiB unencrypted ESP + 1 GiB unencrypted `/boot` + LUKS2 (argon2id, memory cost 3/16 of RAM capped at 1 GiB) holding XFS, and trims weekly (`fstrim`, no `discard` mount option). The initramfs carries the USB/HID keyboard drivers (`xhci`, `usbhid`, `hid_multitouch`, `hid_microsoft`) so a Type Cover or USB keyboard works at the passphrase prompt. See [SURFACE.md](SURFACE.md).

   **Swap / hibernate** (same page, shown for every file system except ZFS; `swap = auto|none|hibernate` in the answer file):

   | | |
   |---|---|
   | **Server** (no battery, DMI chassis type is not a portable one) | **no swap at all**: no LVM, no swap partition, no swapfile, no swap entry in `fstab`: only zram (compressed RAM swap, `zram-swap` service). `auto` resolves to this. |
   | **Portable** (a *system* battery in `/sys/class/power_supply`, or DMI chassis type 8 Portable / 9 Laptop / 10 Notebook / 11 Handheld / 14 Sub Notebook / 30 Tablet / 31 Convertible / 32 Detachable; or a hardware profile such as Surface; or the *desktop* install type) | **encrypted hibernate swap of RAM x 1.125 rounded up to whole GiB** (4 GB tablet -> 4.5 GiB, 8 GB -> 9 GiB, 16 GB -> 18 GiB). On XFS+LUKS the LUKS2 container holds **LVM** (VG `hxvg`: LV `root` = XFS, LV `swap`), so the one passphrase unlocks both and the initramfs resumes from the swap LV *before any file system is mounted*. On ext4/XFS it is the plain swap partition (the image is **not encrypted** there: choose XFS+LUKS for a laptop). Peripheral batteries (wireless mouse/keyboard, scope `Device`) and a UPS do not count. |

   The installer shows what `auto` would do on this machine (the first option reads e.g. *Automatic: 4.5 GiB hibernate swap ... (hardware profile surface says swap = hibernate)*) and repeats it on the summary page; `Hibernate swap` / `No swap` override it. With `hibernate` the installer refuses a disk smaller than swap + 16 GiB; with `auto` it falls back to no swap and says so in the log. ZFS is not offered the choice yet (encrypted ZFS gets its own LUKS2 swap partition from the same stage: `liveinst/portableswap.py`).
   Portable installs also get: `resume=UUID=` on the kernel command line and the dracut `resume` module, elogind policy (lid close = suspend, power key = suspend, long press = power off, `HibernateMode=shutdown`, so `loginctl hibernate` works), and UPower's critical-battery action = **Hibernate** (when UPower is on the image). zram swap (priority 100) stays the first swap where the profile ships it; the disk swap has priority 10.

   ![file system](images/installer/horcrux/02b-filesystem-zfs-mirror.png)

3. **Target disk(s)** - every internal disk with model, size, bus type and its existing partitions; the USB stick you booted from is hidden. A ZFS mirror needs exactly two disks.


4. **Management network** - pick the NIC (link state, MAC, driver shown; Wi-Fi adapters are listed too and lead to a Wi-Fi screen with SSID scan and passphrase), the host name (FQDN), DHCP or a static address / gateway / DNS.


5. **Administrator account** - REQUIRED user name (a system user in `wheel` + `horcrux-admin`: you sign in to the console and to the web UI with it) and password (min. 12 characters, mixed, no guessable words; confirm; strength meter), an optional SSH public key, the notification e-mail, and the opt-in for SSH password login (off by default, with a warning when ticked). You sign in to the console and the web UI with this user name and password; `root` is not used for the web UI.

   ![administrator account](images/installer/horcrux/06b-administrator-account-filled.png)

6. **Summary** - everything you chose; you must type `ERASE` to confirm the wipe.


7. **Installing** - progress bar and live log (full log: `/var/log/live-installer.log`).

   ![installing](images/installer/horcrux/08-installing.png)

8. **Finished** - the web UI URL, how to log in, and a *Reboot* button (remove the stick first).


The installer screens are not pictured here: the older captures showed a web UI address and login that no longer match a fresh install (the web UI is on the standard HTTPS port 443; port 8006 is not listened on). The text of each step above is current.

After the install: remove the stick and boot. The web UI is at `https://<ip>` (self-signed
certificate; the administrator user name and password you set).

## Graphical installer (default)

The default boot entry, **Graphical install**, starts a kiosk (the `cage` Wayland compositor, one fullscreen window) running a
GTK4 installer. It is the same installer as the text one - both walk the same *stages* and write the same answer-file model - with:

* one screen per stage, a **step sidebar**, **Back / Next** (Alt+Left / Alt+Right), and an **Advanced options** expander on every screen that has expert settings;
* a **live disk-layout preview** (ESP/BIOS-boot, `/boot`, swap, root drawn to scale, next to the partitions that will be destroyed);
* **link state per NIC** (up / no link / Wi-Fi, address) refreshed live on the network screen;
* **mouse, keyboard and touch**: large hit targets (>= 44 px, the UI scale is capped so 1366x768 / 1368x912 panels never get a layout wider than the screen; the step list, the page and the pickers scroll, Back/Next stay pinned in a footer; tapping a text field opens the on-screen keyboard), an **on-screen keyboard** (top right) for machines without a keyboard, a searchable list instead of drop-downs for long lists (time zone, keyboard layout);
* **HiDPI**: the interface scales with the screen (override with `LIVEINST_SCALE=2`), plus **High contrast** and **Larger text** switches (top right);
* product branding (colour and monogram from the product profile).

If there is no usable display (no DRM device, `nomodeset`, a serial console, or the GUI cannot start) the installer **falls back to the text
installer automatically**. The text installer can also be chosen directly: boot entry *Install (text mode)* (hotkey `2`). In the *Serial console* submenu the
*Graphical install* entry keeps the GUI on the screen and gives the UART a root shell (support, tests). The keyboard layout chosen on the first screen is applied to the compositor too.

Support and tests: `/usr/libexec/live-installer-atspi tree|press|focus|settext` talks to the GUI through AT-SPI (the accessibility tree
is complete: every control has a name), and `/run/live-installer/gui-status.json` records the current screen.

### Install stages

The installer is a list of small stages, like FreeBSD's `bsdinstall`. Each stage can describe what it will do (`plan`) without touching
anything, and applies it in sequence. The GUI, the text installer and the answer file all run the same list; `live-installer --plan --answers
answer.toml` prints the plan of an answer file.

| stage | what it does |
|---|---|
| `keymap` | install type (not a choice: it **is the ISO's edition**, *Desktop (XFCE)* / *Desktop (KDE)* / *Desktop (GNOME)* on the desktop ISOs and *Server* on the Server ISO), language, keyboard layout, time zone (preselected from the live system, a DHCP tz-database option or the network location of the public address - `horcrux.geoip=0` on the kernel command line switches the last one off - and always editable; a desktop whose zone cannot be found asks for one instead of defaulting to UTC) |
| `hostname` | host name (FQDN) |
| `disk` | file system, disk(s), partition layout (ext4, XFS, ZFS single/mirror) |
| `extract` | copy the system image to the new root |
| `rootpass` | administrator password (web `admin` + console `root`), e-mail, optional SSH key |
| `netconfig` | interfaces and addressing (link state live; Wi-Fi) |
| `services` | which optional services start at boot |
| `hardening` | SSH on/off, key-only (password login is an opt-in with a warning), kernel/network sysctl hardening, login-first vs open console menu |
| `use_flags` | Portage USE flags (below) |
| `finish` | boot loader, unmount |

On a **Server** install the graphical stack is removed again from the installed system (it is live-only); a Desktop install keeps it.

### USE flags

The **Software** screen (graphical and text) lists *every* Portage USE flag with its description, grouped (security, networking,
virtualization, storage, graphics, audio/video, hardware, compression, languages, documentation/development, internationalization) and searchable by flag, description or package.

* **Presets**: *Recommended* (the tested image defaults; every package stays a pre-built binary), *Minimal* (no desktop/sound/docs/debug features), *Full* (extra protocols, compression, hardware features).
* **Portage sanity check**, live while you click: `REQUIRED_USE` violations are explained in plain language ("because 'c' is on, 'a' must be on"), USE-dependency and blocker conflicts between installed packages are reported the way Portage would, **product-critical flags** (listed in the profile, e.g. the QEMU/libvirt flags Horcrux needs) are hard errors, and **security warnings** appear when a protective flag (`pam`, `ssl`, `seccomp`, ...) is switched off or a risky one (`debug`, `X` on a server) is switched on. Errors block *Next*.
* **Binary or source?** The installed system boots from the image's binaries. Every package whose USE set you change must be rebuilt from source later (`emerge`); the page shows how many, with a time and build-space estimate (heuristic, 4 cores). The choices are written to `/etc/portage/package.use/00-live-installer` and the package list to `/etc/live-installer/use-rebuild-pending`.
* Data source: `/usr/share/live-installer/portage-meta.json.xz` (about 37 KiB), generated at build time from the Portage tree (`use.desc`, `use.local.desc`) and the installed-package database (IUSE, USE, REQUIRED_USE, USE-dependent dependencies, blockers); the Portage tree itself is not shipped.

Answer file keys (all optional; see also the examples above):

```toml
[global]
install_type = "server"            # only "server" today

[services]
disable = ["docker"]               # optional services only (see the services screen)

[hardening]
ssh = true                         # false = no SSH server
sysctl = true                      # kernel/network hardening
ssh_password_auth = false
console_menu_open = false

[use_flags]
preset = "minimal"                 # recommended | minimal | full
enable  = ["spice"]
disable = ["debug"]                # checked with the same sanity check as the GUI; errors abort with ANSWER-FILE-ERROR
```

## Unattended install (answer file)

Boot the *Automated install* entry with an **answer file** available in one of two ways:

* a volume (USB stick, disk, virtual disk) whose file-system label is **`HORCRUX-ANSWERS`** (ext4, FAT or ISO9660) holding `answer.toml`; or
* the kernel argument `horcrux.answers=https://server/answer.toml` (press `e` on the GRUB entry).

The file **must** carry a root password **hash** (never a plain password) and/or an SSH public key - without
either the installer refuses, because the system would be unreachable. Make a hash with
`openssl passwd -6` or `mkpasswd -m sha-512`.

```toml
[global]
keyboard = "us"
timezone = "Europe/Berlin"
hostname = "horcrux-1.example.com"
email = "ops@example.com"
root_password_hash = "$6$....."          # console login; omit if you only want key login
ssh_keys = ["ssh-ed25519 AAAA... admin@laptop"]
ssh_password_auth = false                 # default false: key-only root SSH

[disk]
filesystem = "ext4"                       # ext4 | xfs | zfs | xfs-luks (then also: luks_passphrase = "...", >= 12 chars)
disks = ["first"]                         # or ["/dev/nvme0n1"]; "first" = first internal non-USB disk >= 8 GB
swap = "auto"                             # auto (default: portable = encrypted hibernate swap, server = none) | none | hibernate
zfs_raid = "mirror"                       # with filesystem = "zfs": single | mirror (2+ disks) | stripe (2+, no redundancy)
                                          #   | raidz1 (3+ disks) | raidz2 (4+ disks); list every disk in disks = [...]
# zfs_pool = "rpool"                      # root pool name (default rpool; a letter first, then letters/digits/_-.:)

# [update]                                # products whose profile has update_channels (Patronus): the update channel,
# channel = "stable"                      #   one of the profile's list (first = default); shown on the Services page + summary

[network.management]
mode = "static"                           # or "dhcp"
iface = "auto"                            # NIC name, or auto = first wired NIC with a link
address = "192.168.1.50/24"
gateway = "192.168.1.1"
dns = ["192.168.1.1"]
```

Optional `[unlock]` table (opt-in remote ssh unlock of an encrypted install; see "Remote (ssh) unlock" below): `ssh = true`, `ssh_keys = [...]`, `net_wait_s = 30`.

### Bonded and VLAN-tagged management network

The management step (guided text and graphical installer, answer file, and the console menu's option 15 afterwards) can put the
node's address on a **bond** of several NICs and/or a **tagged 802.1Q VLAN**, so a node whose switch port only carries tagged
frames is reachable from the first boot:

```toml
[network.management]
mode = "dhcp"                             # or "static" + address / gateway / dns as above
interfaces = ["enp1s0", "enp2s0"]         # two or more = a bond; "all" = every wired NIC; one NIC = no bond
vlan = 42                                 # 1-4094; omit (or 0) = untagged
[network.management.bond]                 # only used with two or more interfaces; every key is optional
mode = "802.3ad"                          # active-backup (default) | 802.3ad | balance-alb | balance-tlb | balance-xor | balance-rr | broadcast
miimon = 100                              # link check interval, ms (default 100)
xmit_hash_policy = "layer3+4"             # 802.3ad / balance-xor / balance-tlb (default layer3+4)
lacp_rate = "fast"                        # 802.3ad: fast (default) | slow
name = "bond0"                            # default bond0
primary = "enp1s0"                        # active-backup / balance-alb / balance-tlb: preferred NIC
```

`802.3ad` needs an LACP group on the switch and member NICs that report link speed and duplex (Linux keeps an 802.3ad member
without them down; a virtio-net NIC reports them only when the hypervisor sets `speed=` / `duplex=`, which the
`MGMT-LINK-DIAG` lines show as `Speed: Unknown`); `active-backup` works on any switch and any NIC. The installer builds the same link on the live
system first, so DHCP on the tagged VLAN works during the install (`MGMT-LINK-LIVE ok ...` on the console). On the installed node the
bond and VLAN are configured by the init system's own network stack: netifrc (`/etc/conf.d/net`, service `net.bond0` or
`net.<nic>` in the default runlevel) on OpenRC, systemd-networkd (`/etc/systemd/network/10-mgmt-*.netdev/.network`) on systemd, and
NetworkManager keyfiles on desktop installs. dhcpcd keeps the address (DHCP or static) on the bond/VLAN interface and leaves the
member NICs and the VLAN parent alone. The layout is recorded in `/etc/horcrux/management-network.json`; the web UI shows and edits it
under Infrastructure > Management Link (`GET`/`PUT /api/network/management`, declarative section `management_network`). A change from
the UI or a declarative apply is written for the next boot unless "apply now" is chosen. Wrong names, VLAN ids, bond modes or
options stop an unattended install with a clear `ANSWER-FILE-ERROR`. Defaults can be changed per product in the installer profile
(`mgmt_bond_name`, `mgmt_bond_mode`, `mgmt_bond_miimon`, `mgmt_bond_xmit_hash_policy`, `mgmt_bond_lacp_rate`,
`mgmt_live_wait_secs` (default 40 s), `mgmt_network_record`); the API side reads `[management_network]` in config.toml
(`record_path`, `tool_path` = `/usr/bin/console-menu`, `tool_timeout_secs` = 120; env `HORCRUX_MGMT_NETWORK_*`).

The installed system has no web `admin` account: log in to the web UI (https, port 443) with the user from the answer file's `[user]` section (a system user in `wheel` + `horcrux-admin`, created by the installer; PAM). `[user]` is required for Horcrux. See [WEB-LOGIN-PAM.md](WEB-LOGIN-PAM.md).
The installer powers the machine off when it is done (`AUTOINSTALL-OK` on the console and in
`/var/log/autoinstall.log`). Invalid answer files stop with `ANSWER-FILE-ERROR ...` lines and start the guided installer instead.

### One stick for several machines (hardware-matched answer files)

An answer file may name the machine it is for. The installer checks it **before any disk is touched**; on any other machine it prints
`AUTOINSTALL-REFUSED ...` and **powers off** (whatever `autoinstall.after` says: never a restart into the stick, never the guided
installer). Nothing is written to any disk.

```toml
[match]                                   # every criterion given must hold
dmi = { sys_vendor = "LENOVO", product_name = "21AB", product_serial = "PF0ABCDE" }   # /sys/class/dmi/id/<key>, case/space-insensitive
macs = ["02:00:00:12:34:56"]              # at least one of them must be a NIC address of this machine (wired, Wi-Fi or USB);
                                          #   NOT on a USB stick (mk-answer-stick.py refuses it): see "One-port machines" below

[media]                                   # only for answer files read from a HORCRUX-ANSWERS volume
consume = true                            # after AUTOINSTALL-OK: zero-fill and delete this entry's answer file + profile on the volume
                                          #   (they hold the disk passphrase and hashes) and leave machines/<name>/INSTALLED
boot_disk_next = true                     # UEFI (not Apple): firmware boot entry for the installed disk, first in BootOrder + BootNext,
                                          #   so the restart after the install starts the installed system, not the stick again
```

DMI keys: `sys_vendor product_name product_version product_serial product_uuid product_family product_sku board_vendor board_name
board_serial chassis_vendor chassis_serial`. A volume for several machines holds one directory per machine:

```
HORCRUX-ANSWERS/machines/<name>/answer.toml     each MUST carry [match]
HORCRUX-ANSWERS/machines/<name>/profile/        optional machine-profile bundle ([profile] source = "/run/answers-media/profile")
HORCRUX-ANSWERS/machines/<name>/INSTALLED       left by consume (the [match] table + hostname + time, no secrets)
HORCRUX-ANSWERS/machines/<name>/boot.cfg        left by consume (UEFI): GRUB snippet that boots the installed disk (its ESP UUID)
```

Every refusal explains itself: the screen shows what the machine reports (its DMI strings and NIC addresses, or "network cards: NONE")
next to what the stick expects, key by key (`OK` / `DIFFERENT` / `NOT PRESENT`), for `autoinstall.refusedwait` seconds (default 600)
before the power-off, and the same text is written to `AUTOINSTALL-REFUSED.txt` on the answers volume (only the stick is written).
Every unattended run also leaves `AUTOINSTALL-LAST.log` there (the `AUTOINSTALL-*` lines only, never the answer file).

**One-port machines** (a Surface Pro: the stick takes the only USB port, so the USB network adapter is unplugged during the whole
install): match on `dmi` only, and give the machine profile an `[offline]` payload (`horcrux-profile stage-offline DIR` on a networked
throw-away copy of the same image: binary packages + ::gentoo) so the install needs no network at all (no DHCP, DNS, binhost, NTP).
When it is done the screen says **INSTALL DONE - 1. Remove the stick. 2. Plug in the network adapter.** and the machine restarts into
the installed disk (BootNext), where the initramfs shows the same words and waits; with `[unlock] ssh = true` it keeps looking for a
wired NIC for as long as the prompt waits (USB adapters: r8152, ax88179_178a, asix, cdc_ether/ncm, rndis_host, ... are in the
initramfs), takes a DHCP lease on whatever adapter appears and its key holder unlocks it over ssh: nobody types anything on the
machine. A failed install on a stick (`autoinstall.onfail=poweroff`, set by mk-answer-stick.py) shows the reason, keeps it on the
stick and powers off instead of restarting into the stick and installing again. CI: `common/answer-stick-test.py` (no NIC in the VM,
NIC hot-plugged at the unlock prompt; a machine with other DMI strings installs too, the stick's boot and ISO partitions stay byte-identical).

**One machine, no hardware check** (`mk-answer-stick.py --any-machine`): the stick holds exactly one machine's answer, `answer.toml` has no
`[match]` and says `[media] any_machine = true`. GRUB reads no SMBIOS, the installer logs `AUTOINSTALL-ANYMACHINE` and installs whatever machine boots
the stick, so there is no refusal path on it. Safety is in the disk choice (`disks = ["first"]` = the first fixed, non-USB, non-removable disk of
8 GB or more; `resolve_disk_spec` refuses a removable device) and in the stick never being written during the install except for the answer
entry wipe and the log. Not available on a stick with more than one machine.

Exactly one entry must match (none, or more than one = `AUTOINSTALL-REFUSED`, power off). A machine whose entry was consumed gets
`AUTOINSTALL-ALREADY-INSTALLED` and is not installed again.

`tools/answer-stick/mk-answer-stick.py` builds a whole USB stick image from the **published, signed ISOs, unmodified**. By default a
stick is for **one machine** and holds only the ISO that machine installs, so it carries only that machine's passphrase and hashes:

```
mk-answer-stick.py --out tablet.img --iso xfce=horcrux-xfce-openrc-daily-x86_64.iso --machine tablet:xfce=machines/tablet   # --timeout 3 (default)
```

Several machines (and editions) on one stick need `--multi-machine` (every machine's passphrase then travels on that stick until its
entry is consumed):

```
mk-answer-stick.py --multi-machine --out stick.img --iso xfce=horcrux-xfce-openrc-daily-x86_64.iso \
    --iso gnome=horcrux-gnome-light-openrc-daily-x86_64.iso --machine tablet:xfce=machines/tablet --machine laptop:gnome=machines/laptop
```

Layout (GPT): an EFI system partition with the image's own signed boot chain (shim -> signed GRUB -> signed kernel; Secure Boot on
with the key enrolled, or off), each ISO's ISO9660 file system as its own partition byte for byte, and an ext4 `HORCRUX-ANSWERS`
partition (files 0600 root, directories 0700). GRUB reads the machine's SMBIOS strings (`smbios` module, in every signed GRUB),
picks the matching entry and boots that image's *Automated install* kernel line after the timeout (no key press); an unknown machine
gets a message and is halted by GRUB; a machine whose entry is `INSTALLED` starts its installed system: the stick's GRUB runs the
installed disk's own `EFI/BOOT/grub.cfg` (found by the ESP UUID the installer left in `machines/<name>/boot.cfg`), else `exit`. The installer then checks the full `[match]` again (DMI + NIC addresses). The stick image is UEFI only
(no BIOS boot). Write it with `tools/answer-stick/write-stick.sh write <by-id> SIZE SHA256 MACHINE` (refuses anything but a blank or
Horcrux-labelled removable USB disk, and fails, zero-filling the answer partition, if the written answer volume holds any machine but
MACHINE; a comma list needs `--multi-machine`);
the answer files hold the disk passphrase in plain text until they are consumed, so keep the stick like a key until every machine is
installed.

## Machine profiles: one ISO, any machine

There is no per-machine ISO. The stock daily/stable ISO of an edition installs every machine; what makes a machine *that* machine is a
small declarative **machine profile** (`profile.toml`, schema 1) plus the **hardware layers** the installer detects.

* **Hardware layers** (`/usr/share/horcrux/hwlayers/*.toml`, package `sys-apps/horcrux-profile`): matched on PCI ids, DMI vendor/product
  and CPU vendor. Shipped: `apple-t2` (T2 Macs: t2linux kernel, Touch Bar, fans, audio), `microsoft-surface`, `intel-cpu`. A layer lists
  binary packages, Portage keywords/USE, services and, for Apple T2 Macs, the firmware package `sys-firmware/apple-t2-firmware-local`.
  Apple's Wi-Fi/Bluetooth firmware is not redistributable and never on the ISO or a binhost: before the disk is erased the installer
  reads it from the Mac itself (t2linux's `firmware-raw.tar.gz` on the EFI partition, or a macOS firmware tree) or from the profile
  bundle, converts it (t2linux's MIT-licensed method) and installs it as that local package, so the files are package-owned.
* **Machine profile**: host name, edition (`server`, `gnome-light`, `gnome`, `kde` or `xfce`; the profile must match the ISO's edition), time zone/locale/keymap, disks + file system + encryption, administrator and further users
  with their groups (administrators always get `wheel` + `portage`), Wi-Fi networks, extra repositories and binhosts, packages and
  sets, Portage USE/keywords/licences, services, files. Secrets are never in it: the disk passphrase and login password are typed at
  install (or given as hashes in the answer file); Wi-Fi keys and deploy keys travel in the bundle (`bundle:` paths), 0600.
* **Bundle** = `profile.toml` + the files it references, as a directory or `.tar.gz`. The installer finds it, first match wins:
  kernel argument `horcrux.profile=<https URL|path>` (optional `horcrux.profile_token=` bearer token; a QR code is just that URL),
  answer file `[profile] source = "..."`, or a volume labelled **`HORCRUX-PROFILE`** with `profile.toml` or `bundle.tar.gz`.

What the installer does: profile values fill the installer configuration (guided screens show them prefilled); the base system is
installed from the ISO as usual; then `horcrux-profile apply --install` runs inside the new system and installs the detected layers and
the profile **from binary packages only**. A package that would be compiled is refused, except from repositories the profile marks
`source_ok` (script/config-only overlays). An edition mismatch (a desktop profile on the server ISO) is refused before the disk is touched.
Packages that own `/etc/portage` keyword/USE/licence files for the rest of the profile go in `[software] preinstall`: they are
installed first, so Portage sees their files before it resolves everything else.

A GNOME or GNOME (light) edition on OpenRC also gets the Horcrux desktop-apps binary repository
(the `amd64/gnome` lane of the ctg binhost): common desktop applications built with the desktop's own USE flags,
so a profile can ask for them without compiling anything. `[software] edition_binrepos = false` leaves it out.

After the install the profile lives in `/var/lib/horcrux/profile/bundle/` and stays the source of truth:

```
horcrux-profile plan            # what would change (packages, files, groups, Wi-Fi, services)
horcrux-profile apply           # apply it: a new generation, with a boot-environment snapshot first
horcrux-profile generations     # list them
horcrux-profile rollback N      # roll back to the boot-environment snapshot taken before generation N (ZFS root)
```

Packages the profile no longer lists are deselected from `@world` (removed by the next `emerge --depclean`), files it no longer lists are
removed, so a reinstall with the same profile and an edited-and-applied profile converge to the same system. Example:

```toml
schema = 1

[machine]
hostname = "web-1"
edition = "server"           # server | gnome-light | gnome | kde | xfce (gnome and gnome-light share the GNOME ISO)
timezone = "UTC"

[disk]
disks = ["first"]
filesystem = "zfs"
encryption = true

[[users]]
name = "ops"
admin = true
groups = ["horcrux-admin"]
ssh_keys = ["ssh-ed25519 AAAA... ops@laptop"]

[hardware]
layers = "auto"              # or a list of layer ids, or "none"

[software]
packages = ["app-misc/tmux", "sys-apps/smartmontools"]

[[wifi]]
ssid = "Office"
psk_file = "bundle:secrets/office.psk"
```

Tested by `build/live-iso/common/machine-profile-test.py` (QEMU: stock ISO + profile, unlock, packages, groups, greeter, a declarative
add/remove as generations 2 and 3; `--fake-t2` adds a synthetic Mac EFI partition and checks the T2 layer and the firmware package).

## XFCE edition

`horcrux-xfce-openrc-daily-x86_64.iso` is the server core plus XFCE on X11 with the LightDM GTK greeter (OpenRC + elogind; no GNOME stack, no CUPS/avahi/virt-manager),
sized for machines with 4 GB of RAM (tablets, netbooks, old laptops). Same installer, same answer file: `install_type = "desktop"` plus a `[user]` section (the login
account; never the same password as the disk passphrase, root stays locked), or a machine profile with `edition = "xfce"`. XFS + LUKS (the installer's default below 8 GB of RAM)
or encrypted ZFS; portables get an encrypted hibernation swap. There is no autologin: LightDM shows the greeter after the disk unlock and no session exists until someone logs in.
Hardware layers (for example `microsoft-surface`) are applied on top by the profile engine. The CI gates are `qemu-test.py` (BIOS+CD ext4, UEFI+USB XFS+LUKS at 3800 MB),
`zfs-enc-test.py --desktop --hibernate` (encrypted ZFS), `zfs-enc-test.py --desktop --fs xfs-luks --mem 3800` (passphrase on serial and on a USB keyboard, LightDM greeter with no
session, encrypted swap, root locked, shadow-reuse and autologin gates, `emerge @world` resolves) and `machine-profile-test.py` with `tests/fixtures/profiles/generic-xfce`.

## Desktop editions: "Run virtual machines on this computer"

The *Desktop user* page of the graphical and the text installer (GNOME light, KDE, XFCE and every layer on them) has one box, **Run virtual machines on this computer**, unticked. Under it: *This turns on the Horcrux web page and the VM service. You can change it later.* If the CPU reports no virtualization support (or it is off in the firmware) the page says so next to the box; the box can still be ticked.
Ticked turns on what a server install turns on for VMs (`libvirtd`, `horcrux-api` = web page + VM service, `horcrux-guests`, `horcrux-ha-fence`) on OpenRC and systemd, and puts the installing user in `horcrux-admin`. Unticked, none of them is enabled, nothing listens, and the user is not in `horcrux-admin`. The summary page and the login text of the installed system show the choice and, when it is on, the web address. Change it later with `sudo horcrux-vm-host on|off` (see [ROLES.md](ROLES.md)); turning it off never stops a running guest without asking.
Answer file, desktop editions only (servers always run the manager and ignore it):

```toml
[desktop]
run_vms = false     # true = the box ticked. Default false; a file without the key installs as before and the manager stays off
```

Every desktop edition also carries **Horcrux Console** (the native client) in the menu, independent of the box.

## KDE edition

`horcrux-kde-openrc-daily-x86_64.iso` and `horcrux-kde-systemd-daily-x86_64.iso` are the server core plus KDE Plasma (Gentoo `desktop/plasma` profile, `plasma/systemd` on the systemd image),
with SDDM as the display manager on both init systems. The session is Plasma on Wayland by default (SDDM runs its greeter on kwin_wayland); the X11 session is installed as the fallback and
is offered in the session list. Firefox is the only browser. Same installer, same answer file: `install_type = "desktop"` plus a `[user]` section, or a machine profile with `edition = "kde"`.
There is no autologin: SDDM shows the greeter after the disk unlock and no session exists until someone logs in; the greeter process does not run as root. The login wallet is unlocked by
kwallet-pam (auth and session lines in the `sddm` PAM stacks, checked by `horcrux-kwallet-pam check`). On systemd the installer sets `graphical.target` as the default target, as for the other
desktop editions. The CI gates are `qemu-test.py` (BIOS+CD ext4, UEFI+USB ZFS mirror), `zfs-enc-test.py --desktop --hibernate` (SDDM greeter with no session, greeter not root, kwallet-pam stack,
encrypted ZFS) and `machine-profile-test.py` with `tests/fixtures/profiles/generic-kde`.

## Rescue mode

Boot entry **5** (serial: `s`, `5`). The rescue menu is plain text, identical on VGA and serial.

![rescue mode](images/boot/horcrux-rescue-vga.png)

It looks for installed systems on every disk except the stick you booted from: ext4 and XFS root file systems, LVM
volumes, **LUKS** containers (it asks to unlock them; the passphrase is typed on the console) and **ZFS** pools (imported
with `-N`, no mount until you choose; a pool last used by another host asks before `-f`). Every file system is probed
read-only first. The system you pick is mounted (with its `/boot`, `/boot/efi` and other local fstab file systems, never
swap) and the menu offers:

| Option | What it does |
|---|---|
| 1 Shell in the installed system | `chroot` with `/dev /proc /sys /run` bound; `exit` returns to the menu. |
| 2 Reset the admin password (Horcrux: the password of every wheel/horcrux-admin user, via chpasswd) | The same argon2id path as the console menu (`liveinst.consolemenu.argon2_encode`): the hash is written into the product's database in the installed system (`users` / `web_users`), web sessions are dropped, optionally the root console password is changed too, and - if the account has two-factor columns set - you are offered to disable them (lost token). No account yet: the first-boot password file is written instead. |
| 3 Restore a configuration backup | Lists `/var/backups/<product>/*.tar.gz` on the system and `*.tar.gz` on attached USB sticks; same checks as the console menu (manifest of this product, only the product's config paths, no links or devices); the current configuration is saved first. |
| 4 Reinstall the boot loader | `grub-install` for the firmware you booted (UEFI: `x86_64-efi` / `arm64-efi` / `riscv64-efi` into the mounted ESP with `--removable`; BIOS: `i386-pc` onto the disk(s) holding `/boot`) plus `grub-mkconfig` (ZFS root: the static `grub.cfg`). |
| 5 File system check | Unmounts the system and runs `e2fsck -f -p` (ext4), `xfs_repair` (XFS) or a scrub + `zpool status -v` (ZFS). |
| 6 / 7 | Choose another system / rescan; unlock an encrypted volume or import a pool by hand. |
| 8 / 9 / 0 | Live shell; reboot; leave (everything is unmounted, the pools are exported). |

Recovering a forgotten password: boot the stick, entry 5, option 2, type the new password twice, remove the stick and boot.
Because the console menu is protected by a login by default, this is the supported way back in. It needs physical access
to the machine, as any rescue boot does; **LUKS-encrypted systems stay protected** because the volume must be unlocked first.

## Forensic rescue (no-touch)

Boot entry **6**. For looking at a disk without changing a bit of it:

* every disk and partition is set **read-only at the block layer** (`blockdev --setro`, by the `live-forensic` service before udev starts and by a udev rule for devices that show up later): the kernel refuses writes whatever any tool or mount option does;
* RAID assembly and LVM autoactivation are masked, the initramfs gets `rd.md=0 rd.lvm=0 rd.luks=0`, **swap is never enabled**;
* **nothing is mounted automatically** - the menu starts with the disk list and you mount what you want, **read-only without journal replay** (`ro,noload` / `ro,norecovery`); ZFS pools are imported `-o readonly=on -N`; LUKS volumes are opened `--readonly`;
* only read-only tools are offered: disk list, read-only mount, read-only chroot, read-only file system check (`e2fsck -n`, `xfs_repair -n`, `zpool status`), SHA-256 of a whole disk or partition (chain of custody), and - after typing `WRITABLE` - unlocking **one named device** for saving evidence.

![forensic rescue](images/boot/horcrux-forensic-vga.png)

The QEMU test hashes the whole raw disk before and after a session (mount, chroot, `touch` attempts, `dd` and `mount -o rw`
attempts) and requires the two SHA-256 values to be identical.

## Try it live

Boot entry **7** starts the whole product from the stick, in RAM: the web service (and its helpers) come up with a
**random password for the throwaway `live-admin` user (a system account, PAM login) generated for this session** and shown on the console, together with the URL; there is no
default password and sshd stays off. Nothing is mounted from the internal disks and no swap is used, so the disks are
untouched (the QEMU test compares the disk hash before/after). Run `live-installer` from the live shell to install.

![try it live](images/boot/horcrux-live-vga.png)

**Persistence** (entry **8**): changes to `/etc`, `/root`, `/home`, `/var/lib` and `/var/log` are kept on a partition
labelled `HORCRUX-PERSIST` on the stick (overlay on top of the read-only system, so the image stays pristine). If none exists the
session offers to create it on the free space of the stick (or on a device you name), **optionally as a LUKS2 container**:
the passphrase is asked on the console (VGA and serial both ask; whoever answers first wins), never on the kernel command line, and
a wrong one is refused. `live-persist create --device /dev/sdX [--encrypt]` does the same from a shell. After unlocking, the product
services restart so the persisted configuration (and the admin password you set earlier) is used.

## What the boot-menu tests prove

`build/live-iso/common/boot-modes-test.py` runs under QEMU/KVM in **UEFI and BIOS** (daily workflow): the menu lists every entry on
the serial port and (BIOS) the VGA text buffer shows the same entries; every entry boots into its mode; forensic rescue leaves
the whole-disk SHA-256 unchanged and mounts/swaps nothing by itself; rescue finds the installed system, restores a backup, resets a
"forgotten" admin password, reinstalls the boot loader and runs fsck, after which the installed system boots and the **web UI accepts
the new password and refuses a wrong one**; the live session serves the product with its random password and leaves the disk hash
unchanged; encrypted persistence refuses a wrong passphrase, unlocks with the right one and keeps files across a reboot
(the marker is not in the raw device).

## Security defaults

* **No default password.** The live image has root locked (the consoles auto-login for physical access; **sshd is off**). The guided installer requires a password (>= 12 characters); the answer file requires a hash and/or an SSH key.
* **Installed system:** `PermitRootLogin prohibit-password` and `PasswordAuthentication no` - root can log in over SSH only with the key you gave. If you tick *Allow SSH password login* (or set `ssh_password_auth = true`) the installer sets `PermitRootLogin yes` + `PasswordAuthentication yes` and warns you.
* Horcrux: the web UI uses the system user you create (PAM), no web password is stored. Patronus: the web-UI admin password you type is stored only as a first-boot file that is deleted once the service is up.

## Encrypted ZFS root, boot environments, Apple T2 Macs, Desktop image

**Erase disk -> ZFS root with native encryption.** In the file-system screen choose ZFS and tick *Encrypt the disk*
(answer file: `[disk] filesystem = "zfs"`, `encryption = true`, `passphrase = "..."`; a hand-typed passphrase is the normal case).
Layout: 1 GiB FAT32 ESP + 2 GiB ext4 `/boot` (both unencrypted, GRUB must read them) + pool `rpool` on the rest
(`ashift=12`, `compression=zstd`, `autotrim=on`, `encryption=aes-256-gcm`, `keyformat=passphrase`, `pbkdf2iters=1000000`).
Datasets: `ROOT/horcrux` (the boot environment), `home`, `var/log`, `var/lib/libvirt` and `var/lib/horcrux/vms` (`recordsize=64K`; VM disks, never rolled back), `var/lib/docker` when Docker is part of the profile.
Servers: no swap on ZFS, a zram device (`zram-init`) is configured. Laptops/desktops (*Swap / hibernate* = auto on a battery/laptop chassis or the Desktop install type): see "Hibernate on encrypted ZFS" below. The passphrase is asked by the initramfs at every boot. It only
lives in the installer's memory and a 0600 file on tmpfs while `zpool create` runs (then overwritten and removed); it is never
logged or written to the installed system. A lost passphrase cannot be recovered.

**Boot environments (`horcrux-be`).** `horcrux-be list|snapshot|create|activate|rollback|pin|unpin|check|destroy` (`rollback` alone boots the previous version; design: docs/design/boot-environments.md; web UI: System > Boot Environments). Each BE is a dataset under
`rpool/ROOT` with its kernel in `/boot/be/<name>/`; GRUB lists every BE (static `grub.cfg`, regenerated by `horcrux-be`).
Before the first package operation of every `emerge` run a `pre-upgrade-<date>` snapshot is taken (portage `bashrc` hook,
at most one per 30 min, last 5 kept). Roll back from the GRUB menu (older entry) or with `horcrux-be rollback <BE>@<snapshot>`.

**Apple T2 Macs** (PCI `106b:1801`, e.g. MacBookPro15,x/16,x): detected automatically; see `docs/T2-MACS.md`. The installer
adds the T2 kernel, `apple-bce` + HID drivers to the initramfs (and refuses to finish if they are missing: the keyboard would
be dead at the passphrase prompt), `pm_async=off`, `tiny-dfr` (Touch Bar), `t2fanrd` (fans) and the t2linux audio profiles.
Wi-Fi/Bluetooth firmware is never on the ISO: the installer offers to import it from an existing install
(`/lib/firmware/brcm/*apple*`) or from a `firmware.tar`; later with `horcrux-t2-firmware PATH`.

**GNOME (light) edition** (`VARIANT=gnome-light build.sh`, formerly `desktop`; daily asset `horcrux-gnome-light-openrc-daily-x86_64.iso`, built and tested by the daily workflow as its own job: BIOS+CD ext4, UEFI+USB ZFS mirror, and the encrypted-ZFS desktop flow with the GDM greeter asserted on the VGA console): the server core plus GNOME on Wayland (OpenRC + elogind,
GDM), NetworkManager (wpa_supplicant backend; iwd stays installed as an opt-in), PipeWire, Firefox, terminator, vim, virt-manager/virt-install, CUPS, Bluetooth, fwupd, thermald, power-profiles-daemon. The
owner's own picks (Nextcloud client, Tailscale, ClamAV, rustup, keepalived, sshpass) are **not** in this public image any more: they live in the machine layers. The installer
shows the *Desktop user* screen on this image only (answer file: `install_type = "desktop"` + `[user]`).
**Hibernate on encrypted ZFS** (`swap = auto|none|hibernate`, answer file `[disk] swap`; `auto` = on for the Desktop install type or a
machine with a battery/portable chassis, off on servers). Partition 3 is a **LUKS2 swap partition** (RAM rounded up to GiB x 1.125,
e.g. 16 GB -> 18 GiB), never a zvol: OpenZFS cannot hibernate to a zvol. zram stays the first swap (priority 16383), the disk swap
(priority 10) holds the hibernation image. **One passphrase:** the swap and the pool share it; the initramfs (dracut module
`horcrux-unlock`) asks once, opens the swap, and hands the same passphrase to `zfs load-key` through a 0600 tmpfs file that is shredded
at once (if that fails, the stock ZFS prompt follows). **Order:** swap unlocked -> **resume** -> only then `zpool import` (importing
first and resuming afterwards corrupts the pool); the installer aborts when the initramfs hooks are not in that order. `loginctl
hibernate` works (elogind, `HibernateMode=shutdown`); lid = suspend, critical battery = hibernate.
QEMU test (`zfs-enc-test.py --desktop --hibernate`): install, passphrase once, marker + running process, hibernate, power off, boot,
passphrase once, same boot id, marker and process back, `zpool status` clean, scrub clean.

## Remote (ssh) unlock of an encrypted install (opt-in)

An encrypted install asks for its passphrase at every boot. On a machine nobody sits at (a lab laptop on a shelf, a headless box) the passphrase can instead be
typed **over the network**: a small `dropbear` in the initramfs, started on the wired network, accepts an **authorized key** and runs one forced command that
asks for the disk passphrase and hands it to the prompt that is waiting at the console. **Default OFF.**

Security model, in one paragraph: there is **no automatic unlock** and **nothing is stored** that could unlock the disk (no key file, no wrapped secret, no Tang/TPM
binding): the passphrase is still required, and the holder of an authorized key must know it. The console prompt keeps working (whoever answers first wins; the
network side never blocks it). A wrong passphrase over ssh is refused and the boot keeps waiting; a key that is not listed is refused; the sshd only runs the unlock
command (no shell, no forwarding, no password login). The initramfs lives on the unencrypted `/boot`: its host key is persistent per machine (so `known_hosts`
stays valid) but is not secret from someone who can read `/boot`; whoever can modify `/boot` can replace the initramfs anyway (Secure Boot is the control for
that, see below), so type the passphrase over ssh only to a host whose key you know (the installer log, `horcrux-unlock status` and `ssh-enable` print its fingerprint). The wired NIC gets its address by DHCP
(`net_wait_s` per attempt, retried until the boot continues; Wi-Fi is not used). The sshd and the DHCP client are stopped before the real system starts.
OpenRC images only for now (the module hooks the scripted OpenRC initramfs).

Answer file (and the same `[unlock]` table in a machine profile):

```toml
[unlock]
ssh = true                                  # default false
ssh_keys = ["ssh-ed25519 AAAA... agent"]    # public keys allowed to unlock; default: [global] ssh_keys (no options in front of the key)
net_wait_s = 30                             # seconds to wait for a DHCP lease per attempt in the initramfs (5..300, default 30)
```

The installer refuses `ssh = true` on an install that is not encrypted (ZFS with `encryption = true`, or XFS+LUKS) and without a valid key. The guided installers
(text and graphical) offer it on the disk page ("Remote (ssh) unlock" + one public key). Unlocking from a client:

```
ssh root@<machine>            # asks "Disk passphrase:" (no echo); the boot continues when it is right
printf '%s\n' "$PASS" | ssh -i agent_key root@<machine>      # non-interactive
```

It works for all three prompts: the Horcrux one-passphrase prompt (encrypted ZFS laptops with the LUKS2 hibernation swap: swap and pool open together and resume
still runs before the pool import), the stock ZFS prompt (servers), and the stock LUKS prompt (XFS+LUKS). The machine must be reachable on its DHCP address while it waits
(the lab finds it by MAC). Enable it later on an installed machine (needs `net-misc/dropbear`; rebuilds the initramfs of every installed kernel and syncs the boot environments):

```
horcrux-unlock ssh-enable --key 'ssh-ed25519 AAAA... name' [--key-file authorized_keys] [--net-wait 30]
horcrux-unlock status
horcrux-unlock ssh-disable
```

Files: `/etc/horcrux/unlock/authorized_keys` (public keys), `/etc/horcrux/unlock/dropbear_ed25519_host_key` (0600), `/etc/dracut.conf.d/93-horcrux-sshunlock.conf`; kernel
arguments `rd.hx.netwait=N` (only when not the default), `rd.hx.ssh=0` (one-off: skip it for this boot), `rd.hx.debug=1` (its log on the console). Package: `sys-kernel/horcrux-unlock`
(dracut module `horcrux-sshunlock`). Tested in QEMU for every encrypted layout (`zfs-enc-test.py --ssh-unlock`: boot waits, wrong key refused, wrong passphrase refused,
right passphrase boots, `ssh-disable`/`ssh-enable` cycle with the console prompt working in between).

**Changing the disk passphrase of an installed machine** (the ssh unlock needs no re-binding: nothing is derived from the passphrase): ZFS: `zfs change-key rpool`
(prompts) and, on a laptop with the hibernation swap, the swap partition shares the passphrase: `cryptsetup luksChangeKey <swap partition>` with the OLD then the NEW one
(find it with `grep rd.hx.swap /proc/cmdline`); XFS+LUKS: `cryptsetup luksChangeKey <the LUKS partition>`.

## Secure Boot

**Supported on x86_64, with a one-time key enrollment** (free, no paid signing; arm64: same chain, not proven yet). The ISO boots through shim
(Microsoft-signed) into our GRUB and kernel, signed with our own key. The first time you boot it with Secure Boot on, shim
shows *"Verification failed: (0x1A) Security Violation"* and opens MokManager: press Enter, press a key, choose **Enroll
key from disk**, pick the USB stick, then **ENROLL_THIS_KEY_IN_MOKMANAGER.cer**, **Continue**, **Yes**, **Reboot**. The
installer then boots with Secure Boot on, and so does the installed system (it gets the same chain plus a machine key for
kernel updates, enrolled once at its first reboot with the password shown at the end of the install). Leaving Secure Boot
off also works. Details, the certificate fingerprint and the configuration options: [SECURE-BOOT.md](SECURE-BOOT.md).

## Target-hardware notes

**Lenovo ThinkBook 16 G6 IRL (NVMe, UEFI, Intel Wi-Fi AX203)** - expected to work, **not yet tested on the real laptop**:
firmware setup: **F2** (or **Fn+F2**), or the **Novo button** (with the laptop off) -> *BIOS Setup*; Secure Boot can stay enabled (one-time key enrollment, see [Secure Boot](#secure-boot));
**F12** for the one-time boot menu, pick the USB stick (UEFI entry).
The kernel is Gentoo's generic distribution kernel with the full `linux-firmware` set; the AX203 Wi-Fi needs `iwlwifi` firmware (included; use `wpa_cli`/`wpa_passphrase`
or the installer's Wi-Fi screen). Intel SOF audio firmware (`sof-firmware`) and the Intel CPU microcode (loaded early from the initramfs) ship in the Desktop image
(microcode also in the server image). NVMe installs as `/dev/nvme0n1`. Hybrid graphics/touchpad/suspend were not exercised.

**Surface Pro (gen 1, Ivy Bridge i5-3317U, 4 GB, UEFI + Secure Boot, no Ethernet)** - **not tested on the real device**:
power off, hold *Volume Down* while pressing power to boot from USB (use a USB hub/adapter for the stick);
Secure Boot can stay on (enroll the key once, see [Secure Boot](#secure-boot)); the firmware menu is *Volume Up* while powering on.
The ISO is built for generic x86-64 (no AVX2 requirement; the Surface test runs `-cpu IvyBridge`), so it runs on Ivy Bridge. 4 GB RAM is enough for the live
system and installer (the live root is a RAM overlay; the image is read from the stick). There is **no wired NIC**: the
installer works offline (installs from the image), but the web UI needs the network afterwards - plug a USB Ethernet
adapter or join Wi-Fi (`nmtui` on the installed Surface desktop, `wpa_cli`/the installer's Wi-Fi screen on the live system); the Marvell 88W8797 `mwifiex` firmware (SDIO/USB/PCIe variants) ships in `linux-firmware`.
The Type Cover keyboard works if it presents as USB-HID (use a USB keyboard through a hub if the console does not react).

**Surface variant ISO** (`HW_PROFILE=surface build/live-iso/build.sh`, asset `horcrux-surface-<date>-x86_64.iso`): the same installer, plus the hardware profile
`gentoo/surface/` - the installer detects Microsoft Surface by DMI (`Microsoft Corporation` + `Surface with Windows 8 Pro` / `Surface Pro` / `Surface Pro 2`; any other `Surface*` gets the generic profile),
defaults to **XFS + LUKS**, adds the `button.lid_init_state=open` kernel option (buggy SP1/SP2 ACPI lid), and installs a lightweight touch desktop (sway, on-screen keyboard, pen/touch mapping, NetworkManager, zram) instead of a GNOME-class one that does not fit in 4 GB. Stock Gentoo kernel, **no linux-surface patches** for the SP1 (reasoning and sources in [SURFACE.md](SURFACE.md)). Emulated end to end (QEMU IvyBridge, 4 GiB, UEFI, USB-only keyboard at the LUKS prompt); the real tablet is still untested (touch, pen, Wi-Fi, Type Cover at the prompt, suspend).

Horcrux specifics: XFS+LUKS / ext4 / XFS / ZFS (single or mirror) from the wizard; the root partition fills the disk after ESP/BIOS-boot (512 MB / 1 MB), `/boot` (1 GB) and swap (up to 4 GB; XFS+LUKS: 1 GiB ESP, 1 GiB `/boot`, no swap partition on servers; portables get an LVM swap volume inside the LUKS container, see above). VM guests need VT-x (present on both laptops; on the Surface Pro 1 nested guests will be slow). ZFS wants more than 4 GB RAM (its ARC competes with guests): machines with less than 8 GB get **XFS+LUKS** by default, never ZFS.

## What is tested automatically

`.forgejo/workflows/live-iso-<variant>.yml (one workflow per image since 2026-11-06)` (daily, and on every `v*` tag) builds the ISO on a CI build host and runs
`build/live-iso/common/qemu-test.py` under QEMU/KVM. Five QEMU runs per build (four full installs plus the no-answer-file check; the headless server gate below is an additional run):

| run | firmware / media | installer | file system | network | SSH |
|---|---|---|---|---|---|
| 1 | BIOS + CD | answer file (unattended) | ext4 | DHCP | key-only |
| 2 | BIOS + CD | guided TUI over the **serial** console (scripted keystrokes) | XFS | static `10.0.2.77` | key-only |
| 3 | UEFI + USB stick | guided TUI on the **VGA** console (QMP keystrokes + screenshots) | ZFS mirror, 2 disks | static `10.0.2.88` | key-only |
| 4 | UEFI + USB stick | answer file (unattended) | ZFS mirror, 2 disks | static `10.0.2.99` | **password opt-in** |
| 5 | BIOS + CD | *Automated install* entry **without** an answer file: must refuse and start the guided installer on the VGA screen; the disk stays untouched | - | - | - |

Every run then reboots from the installed disk alone (no ISO) and asserts:

* the live system's sshd is **off** (nothing answers on port 22 while installing);
* the old default root password (`horcrux`) is **rejected** on the console, the chosen one works;
* SSH **refuses password root login** (offered auth methods are `publickey` only; a real `sshpass` attempt is refused), **accepts the configured key**, and `sshd -T` shows `permitrootlogin without-password` / `passwordauthentication no` (runs with the opt-in: password login works and the config says `yes`);
* the web UI/API answers over HTTPS **on the chosen IP** (QEMU forwards to that exact guest address; static addresses and DHCP are both covered), the admin login works (with the password typed in the wizard, or the generated first-boot password for answer-file runs);
* host name, time zone, root file system type and, for ZFS, `zpool status` ONLINE with a two-disk mirror.

After the install matrix, `boot-modes-test.py` runs the boot-menu / rescue / forensic / live / persistence tests (UEFI and BIOS, see "What the boot-menu tests prove"); they must pass too.

**Headless server gate** (`zfs-enc-test.py --server --public --late-network 90`, run by the daily job for `horcrux-server-openrc-daily-x86_64.iso` under KVM **and**
`horcrux-server-openrc-daily-aarch64.iso` under TCG; no VGA, no USB keyboard, no GPU): answer-file install to encrypted ZFS, passphrase typed on the **serial** console, then a
**reboot into the installed system** with the NIC link down at boot and a months-off hardware clock on every boot, and these checks on the installed server: no display
stack installed (`qlist -I`) and none in `emerge -pvuDN @world`, no X/Wayland process or display manager, serial console in use, core packages installed/package-owned/enabled and no service
`crashed`, backup wrapper present and not provisioned (no owner paths in the generic set), `sys-fs/zfs` `dist-kernel modules` rule, userland = loaded module = OpenZFS >= 2.4, a pool with `block_cloning_endian` active (foreign 2.4 fixture + one made in the guest) imports read-write, web UI answers from outside and in the guest, chrony steps the months-off clock
after the late network, `package-contents-complete` (no installed package with a missing file), a kernel module builds against the running kernel, the first-boot service waited for the network and finished without
showing `crashed`, no account password equals the disk passphrase, no display-manager autologin, no personal package from `public-forbidden.txt`, boot-environment rollback survives the reboot.

Publishing happens only when all of that passed. The run's serial logs, per-screen text captures and PNG
screenshots are attached to the release as `horcrux-server-openrc-daily-x86_64-test-evidence.tgz`. The workflow never turns the job
red on a failure (that would e-mail the owner); the result is recorded in the `daily-status-<desktop env>-<init>-<arch>` release marker instead.
Unit tests of the installer's validation rules (`common/tests`) run first.

Build it yourself on any x86_64 Docker host: `build/live-iso/build.sh -o ./iso` (BuildKit required; a
first build compiles QEMU/libvirt/ZFS and takes ~1 hour, cached rebuilds take minutes).

## Stable ISO criteria

A `v*` release gets a stable ISO attached (non-pre-release asset
`horcrux-<tag>-x86_64.iso` + `.sha256`) only when, on the **tagged commit**:

1. the repository's own CI is not red (`failure`/`error`) for that commit;
2. the ISO builds from the tag from scratch-equivalent inputs (Gentoo stage3 + binhost, the tag's source);
3. ISO size < 2 GiB (release asset limit) and its SHA256 verifies;
4. **all five** QEMU runs above pass (both firmware types, both media types, unattended + serial wizard + VGA wizard), including the SSH/web assertions;
5. no step reported `FAIL` in the evidence bundle (attached to the release).

If any criterion fails, nothing is attached and the failure is recorded in the `daily-status-<desktop env>-<init>-<arch>` marker
(mode `stable`). The previous release stays as is. Tags must be cut by the maintainers; the workflow
never creates tags or bumps versions.

## Console menu (installed system)

After the install, the system console (VGA tty1, and the serial line `ttyS0` when the install was done from a
serial/automated boot entry) shows an OPNsense-style menu instead of a bare shell. By default the console asks for
the root password first (log in, the menu starts); tick **Open console menu** in the installer (or
`console_menu_open = true` in `answer.toml` `[global]`) for the OPNsense behaviour where anyone at the console gets
the menu without a login. tty2-6 and SSH always give a normal login shell. `touch /etc/live-installer/no-console-menu`
turns the menu off.

| Option | What it does |
|---|---|
| 1 Assign interfaces | Pick the management NIC, then set its address (same dialog as option 2). Link state is shown per NIC; `d` = identify a port by unplug/replug. |
| 2 Set interface IP address | DHCP or static (address/prefix, gateway, DNS) for one NIC; Wi-Fi NICs can (re)connect through wpa_supplicant (dhcpcd does the DHCP; desktop editions use NetworkManager with the wpa_supplicant backend). Written to `/etc/dhcpcd.conf` (managed block) and applied at once. |
| 3 Reset the admin password | (Patronus) Sets a new web `admin` password directly in the product's database (argon2id), drops web sessions, optionally also sets the root console password. |
| 4 Reset to factory defaults | Type `RESET` to confirm; first writes a backup, then deletes the configuration database, re-applies the product's boot units and starts it with a new password. Interface roles and addresses are kept. |
| 5 / 6 | Power off / restart the machine (asks first). |
| 7 Ping host | Validated host name or address only (no shell metacharacters). |
| 8 Shell | Root shell; `exit` returns to the menu. |
| 9 Web UI URL and status | URL, uptime, service states, root fs, effective SSH settings, latest backups. |
| 10 Restore a configuration backup | Lists `/var/backups/horcrux/*.tar.gz` and `*.tar.gz` on any attached USB stick. Refuses archives of another product, with paths outside the product's config paths, or with links; takes a `pre-restore` backup first. |
| 11 Create a configuration backup | `/var/backups/horcrux/horcrux-config-manual-<time>.tar.gz` (consistent SQLite copy while the service runs), optionally copied to a USB stick. |
| 12 Restart the web UI | Restarts the web service through the init system (OpenRC or systemd) and waits until its port listens again. |
| 13 Turn SSH on or off | Shows whether sshd runs; stops + disables or enables + starts it (now and at boot). Warns first when you are connected over SSH. |
| 14 Live system view | `top` (q returns to the menu). |
| Product items | A product adds its own items with `console_items` in its installer profile (key, title, `run` argv, optional `show` argv, `ask` question whose answer fills `{answer}` as ONE argument, `confirm` + `then` argv run only after a yes). They are listed after 14; a key that clashes with a built-in one is ignored. |

Option 2 also asks for IPv6: `a`uto (router advertisements / DHCPv6, dhcpcd's default), `s`tatic (address/prefix,
`static ip6_address` + `noipv6rs`) or `n`one (`noipv6`). On a WAN/LAN product, option 1 asks for WAN, LAN and then any
number of OPT interfaces (OPT1, OPT2 ...; `n` when done) and writes `opt_interfaces = [...]` next to
`wan_interface`/`lan_interface`; a profile `roles_sync_cmd` (argv) then hands the new roles to the product at once.

Screen (real QEMU capture from the CI run, UEFI, VGA console): the login on a protected console.

![VGA login](images/console-menu/vga-login.png)

Tests (QEMU, UEFI + BIOS, serial and VGA): the serial runs drive options 9, 7 (including a rejected `x;reboot`), 2,
3, 11, 4, 10 and 5, and log in to the web UI with the new password after each reset (the old one must fail); the VGA run
logs in on tty1 by keyboard and checks that `console-menu` is the process on tty1. Both products.

## Shared installer source

`build/live-iso/common` in Horcrux is the master; Patronus `gentoo/live-iso/common` is a vendored copy.
`sync-common.sh --write-hash` (Horcrux, after editing) records `common/TREE.sha256`; `sync-common.sh --from <horcrux checkout>`
(Patronus) copies it. CI runs `--check` in both repos (and `--upstream` in Patronus) before the unit tests, so hand edits or a
stale copy are caught.

## Known gaps

* The installed system's `/etc/fstab` lists no `/boot` or ESP entry (the installer writes the root only through the kernel command line), so the rescue menu finds those partitions by their labels (`boot`, `ESP`).
* Rescue / forensic mode and Try-it-live are tested on x86_64 (UEFI + BIOS). aarch64 and riscv64 use the same code paths (arch-aware GRUB target / UART names) but are not exercised by the boot-modes test yet; memtest86+ is x86 only.
* **Secure Boot**: needs the one-time MokManager enrollment (see above); enrollment-free (turnkey) Secure Boot needs our own Microsoft-signed shim, see [secure-boot/shim-review.md](secure-boot/shim-review.md). riscv64 images are unsigned (no signed shim exists for it).
* **Real hardware**: only QEMU/KVM (OVMF + SeaBIOS, USB-storage and CD boot) is tested automatically. The ThinkBook and Surface Pro notes above are expectations, not results. In particular untested: Wi-Fi scan/connect (needs a real adapter; the code path is exercised only by unit logic), the *Auto-detect (replug the cable)* link detection, NVMe/eMMC device naming (`part_path` is unit-tested), the large console font on high-DPI panels (`setfont ter-v32n` when the framebuffer is >= 1600 px wide), touch/Type Cover input.
* The installer is text mode (curses); the graphical installer (see above) shares its stages and falls back to it when no display works.
* Installer language: only the *installed system's* locale/keymap are selectable; the wizard text is English.
* ZFS mirror: /boot (ext4) and the hibernation swap partition live on the first disk only, so the box boots only while disk 1 is healthy (the ESP/MBR is installed on both). No RAIDZ, no separate data pool yet (native encryption is supported, see above). The installer creates the pool with the installed system's `/etc/hostid` and the initramfs carries the same file, so the boot entries do NOT force the pool import: a pool another machine still has imported (a shared disk, a pool moved between hosts) is refused instead of silently taken over. Setting `ZFS_FORCE_IMPORT` in `/etc/horcrux/be.conf` (answer file `[disk] zfs_force_import`): `auto` (default) adds `zfsforce=1` only to an entry whose initramfs host id differs from the pool's or is unknown (an install made before this change keeps booting; `horcrux-be import-policy` shows each entry's decision and the next `horcrux-be grubcfg` or package update drops the force once the host ids match), `yes` forces every entry, `no` never. If a pool really was moved and the boot stops at the initramfs with "pool was previously in use from another system", press `e` on the GRUB entry, append `zfsforce=1` once, and boot; the pool then carries this machine's host id again. The rescue environment keeps `zfsforce=1` on the entry it writes (it repairs a pool from a foreign host).
* The notification e-mail is recorded in `/etc/horcrux/notify-email`; the product does not read it yet.
* The live image has no desktop; the Portage tree is stripped from the image, so run `emerge-webrsync` before using `emerge` on a live/installed system.
* **Follow-up (graphical installer, when agent A's `stages.py`/`gui.py` land):** the GTK stages must expose the same backend keys as the text wizard: `zfs_encrypt` + `zfs_passphrase` (+ confirm, min 12 chars, `zfsroot.passphrase_problem`), `swap` (`auto|none|hibernate`, shown for ZFS only when encrypted: `app.swap_field`), `t2` + `t2_firmware` (`app.s_t2`, shown on a T2 Mac only), `install_type = desktop` + `user_name/user_fullname/user_password/user_autologin` (`app.s_gnome`, Desktop image only). Everything is already plain config keys in `Installer.c`; the answer file drives all of it today.
* Hibernate/resume and the T2 profile are verified in QEMU only (the T2 PCI id is forced with `t2 = "yes"`); the real MacBookPro16,2 is untested.

## ZFS version and pool features

Horcrux ships OpenZFS 2.4 (`sys-fs/zfs` with `USE="rootfs dist-kernel modules"`: since 2.4 Gentoo builds the kernel module in
`sys-fs/zfs` itself, `sys-fs/zfs-kmod` is retired). It imports pools made by Proxmox VE 9 and other OpenZFS 2.4 systems read-write,
including pools with `feature@block_cloning_endian` active (OpenZFS 2.3 could only import those read-only).

- Installs made with OpenZFS 2.3 update on their own: `horcrux-autoupdate` moves the old images' `/etc/portage/package.mask/zfs` (the
  2.3 pair mask) aside and deselects `sys-fs/zfs-kmod`, then the normal update replaces it by `sys-fs/zfs[modules]` (binary packages from
  the binhost; built locally when the machine runs a kernel built from source). Reboot afterwards to load the new module.
  Updating by hand: `emerge --deselect sys-fs/zfs-kmod`, remove that mask file, `emerge -uDN @world`.
- Nothing ever runs `zpool upgrade`: existing pools keep their feature set, so an older Horcrux ISO, the Proxmox host a pool came from,
  or GRUB can still read them. Upgrade a pool by hand only when nothing older needs it.
- A pool created by a 2.4 install has the 2.4 features enabled and cannot be imported by OpenZFS 2.3 (older Horcrux ISOs as rescue systems).

## Memory headroom (hypervisors)

Servers and hypervisors never get disk swap: zram (`zram-swap`) is the only swap. `horcrux-api` runs a memory guard at start and every
five minutes: it bounds the ZFS ARC (RAM left after the running guests' configured RAM, QEMU overhead and a 3 GiB host reserve, at most a
quarter of RAM, at least 1 GiB; written live to `zfs_arc_max` and persisted in `/etc/modprobe.d/horcrux-zfs-arc.conf`), starts `zram-swap`
(OpenRC or systemd) when the host has no swap, and sets `oom_score_adj` for the guests named in `/etc/horcrux/memory.conf`.
`GET /api/nodes/memory` and the Node Health page show committed guest RAM against host RAM, ARC, zram, memory PSI and warnings.

`/etc/horcrux/memory.conf` (all optional):

    arc_max_mb=6144              # fixed ARC ceiling instead of the derived one
    arc_manage=no                # leave the ARC alone
    zram_manage=no               # never start zram
    oom_manage=no                # never touch oom_score_adj
    critical_guests=router,dns   # guest ids or names: protected from the OOM killer (-900)
    expendable_guests=lab        # killed first (+500)

# Graphics settings from the hardware (`horcrux-gpu`)

Portage's `VIDEO_CARDS` used to come from the profile (`amdgpu fbdev intel nouveau radeon radeonsi vesa dummy`), whatever GPU the machine had. A laptop with an
NVIDIA GPU built hashcat, steam-launcher, gdm, mutter and davinci-resolve without NVIDIA support, and per-machine `VIDEO_CARDS:` lines lived in hand-written
`package.use` files. `sys-apps/horcrux-gpu` (a dependency of `sys-apps/horcrux-core`: every install, headless nodes included) sets it from the hardware.

## What it does
`/usr/sbin/horcrux-gpu` reads the PCI display controllers (class 03xx) from sysfs: vendor and device id, and the driver bound to each.

| hardware | `VIDEO_CARDS` gets |
|---|---|
| Intel (any generation) | `intel` |
| AMD, `amdgpu` bound (or unbound) | `amdgpu radeonsi` |
| AMD, legacy `radeon` driver bound | `radeon r300 r600 radeonsi` |
| NVIDIA, proprietary driver bound, or `x11-drivers/nvidia-drivers` installed | `nvidia` |
| NVIDIA, `nouveau` bound (no proprietary driver installed) | `nouveau` |
| hybrids | the union of every GPU |
| virtio-gpu / VMware SVGA / VirtualBox / QXL | `virgl` / `vmware` / `vmware` / `qxl` |
| Bochs, Cirrus, Hyper-V video, no GPU | only the fallbacks |
| GPU bound to `vfio-pci` / `pci-stub` (passed through to a VM) | left out, listed in the state file |

Every list ends with the generic fallbacks `dummy fbdev vesa` (on arm64 and riscv64 `dummy fbdev`: `vesa` is an x86 driver that Gentoo's profile does not offer there, Portage would drop it). `horcrux-gpu detect` shows the result without writing anything.

## What it writes (all generated, owned by the package)
* `/etc/portage/profile/make.defaults`: `VIDEO_CARDS="-* ..."`. This is a profile layer, so a `VIDEO_CARDS` in `make.conf`, `make.conf.d` or the environment always wins.
* `/etc/portage/package.use/00-horcrux-video-cards-detected`: keeps `x11-libs/libdrm`, `llvm-runtimes/libclc` and `sys-power/switcheroo-control` on the flag set the
  binary host builds for the stock profile. Emerge runs with `--binpkg-respect-use=y`: without this a narrower `VIDEO_CARDS` turns their binary packages into
  source builds. (`media-libs/mesa` is not listed: each edition states its own mesa set, the one the Horcrux binary host builds.) Also the Intel VA-API generation
  for `sys-apps/horcrux-video-accel`, and on OpenRC with NVIDIA `gnome-base/gdm -video_cards_nvidia` (the flag only matters with systemd).
* `/etc/portage/package.use/00-horcrux-video-cards`: the static exceptions shipped by the package, each with its reason (`sys-apps/hwloc`, `x11-wm/mutter`).
* `/var/lib/horcrux/gpu/state.json`: what was found and written.

## Never overridden
A `VIDEO_CARDS` in `make.conf` (or a file it sources), a `/etc/portage/profile/make.defaults` that is not ours, a `package.use` kept as one file, and any
`package.use` line of yours: our files sort first, so Portage applies yours after ours. `/etc/horcrux/gpu.conf` with `mode=off` switches it off.
`horcrux doctor` says so when your setting leaves out a GPU the machine has.

## When it runs
The installer (in the target, on the machine's own hardware), first boot, when the package is installed or updated, and after every tree sync (daily through
`horcrux-autoupdate`), so added, removed or passed-through GPUs and a newly installed NVIDIA driver reach the next update. An image build (no booted init) writes nothing.

## Video acceleration
`sys-apps/horcrux-video-accel`, a dependency of the desktop editions only (it pulls libva and libdrm, which a headless server must not carry): Intel Broadwell and
newer get `media-libs/libva-intel-media-driver` (iHD), older GPUs `media-libs/libva-intel-driver` (i965). The Horcrux binary host builds both.

## `horcrux doctor`
Shows a `gpu` line: `PASS` with the GPUs and `VIDEO_CARDS`, or `WARN` with the exact fix when the files do not match the hardware (a GPU was added) or Portage resolves
another value. Same output: `horcrux-gpu check`.

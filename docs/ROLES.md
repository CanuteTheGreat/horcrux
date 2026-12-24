# Horcrux roles and the manager package

Every Horcrux edition is a headless server first (`sys-apps/horcrux-core`); optional capability arrives as one package per role.

| Package | What it is | Where it ships |
|---|---|---|
| `sys-apps/horcrux-core` | headless base: clock, first boot, backup, overlay sync, ZFS rules | every image |
| `app-emulation/horcrux-bin` | the **Horcrux manager** (API server, web UI, CLI), prebuilt; depends on `qemu[spice,usbredir,virtfs,vnc]`, libvirt, dnsmasq, bridge-utils | every image (installed by the core layer), so server, GNOME and every machine layer carry it |
| `sys-apps/horcrux-role-containers` | Incus, Podman, Buildah, Skopeo (Docker and Podman are in the server image; LXC comes with the manager, `horcrux-bin[lxc]`, on by default) | on demand: `emerge sys-apps/horcrux-role-containers` |
| `app-emulation/horcrux` | the source build of the manager (cargo + wasm UI; USE flags pick backends); blocked by `horcrux-bin` | on demand, for developers |

## Manager
* Server profile enables `horcrux-api` + `libvirtd` (+ `horcrux-guests`, `horcrux-ha-fence`); a desktop edition installs the package and asks one question in the installer: **"Run virtual machines on this computer"**, unticked by default. Unticked: none of those services is enabled, nothing listens, and the installing user is not put in `horcrux-admin`. Ticked: exactly what a server enables for VMs is enabled (OpenRC and systemd), and the user joins `horcrux-admin`.
* Change it later with one command, the same switch both ways: `sudo horcrux-vm-host on` / `sudo horcrux-vm-host off` / `horcrux-vm-host status` (sys-apps/horcrux-core; OpenRC and systemd). `off` disables the services at boot and never stops or deletes a running guest unasked: with guests running it leaves everything running and asks before stopping the services (`--yes` / `--no` answer for scripts).
* Answer file (desktop editions; default off, an old file without the key keeps working): `[desktop]` `run_vms = true`.
* Horcrux Console (`app-emulation/horcrux-console-bin`, the native client) is in every desktop edition whatever the box says, and in no server edition. It listens on nothing and starts nothing by itself; it is in `@world`, so normal system updates update it. When the box is ticked its connection window starts with this computer (`https://localhost/`) as the server; the login and the certificate check stay as for any server. An existing desktop install gets it only when its owner runs `emerge app-emulation/horcrux-console-bin`.
* Upgrade on an installed machine: `emerge -1 app-emulation/horcrux-bin` with a newer `horcrux-manager-<arch>.tar.zst` in `/usr/share/horcrux/prebuilt/` (or `HORCRUX_MANAGER_TARBALL=`); without one the daily-release asset `horcrux-manager-daily-<arch>.tar.zst` is fetched (`HORCRUX_MANAGER_URL=` overrides).
* The image build (`build/live-iso/project/Dockerfile.app`) cross-builds the tarball on Debian bookworm with the portable CPU baseline; the core layer emerges it and then drops the tarball.

## Keywords / USE for roles
`sys-apps/horcrux-repo-config` (already on every machine) ships `package.accept_keywords/horcrux-roles` and `package.use/horcrux-roles`: Portage reads them while resolving the role package, so they cannot ride along inside it. `gentoo/ci/portage-role-checks.sh` proves the role package resolves with only those files.

# Updating an installed Horcrux

An installed Horcrux never needs a new image to stay current. Images are for fresh installs; packages, security fixes and the product
itself (`app-emulation/horcrux-bin`, `sys-apps/horcrux-*`) arrive through Portage like on any Gentoo system. Policy and rollback in
detail: [UPDATE-POLICY.md](UPDATE-POLICY.md).

## The normal way (nothing to do)

`sys-apps/horcrux-autoupdate` runs nightly: sync, a ZFS boot-environment snapshot, the update below, restart of a replaced Horcrux
service. It never reboots. `horcrux-autoupdate check` shows the last run (exit 0 ok, 1 stale, 2 failed).

## By hand

```
emerge --sync            # or: emaint sync -a   (binhost-only: skip it)
emerge -avuUND --with-bdeps=y @world
```

* Binary packages come from the signed binhost first (`/etc/portage/binrepos.conf`, signature verified), source builds fill the gaps.
* Config files: `etc-update` / `dispatch-conf` after the run; Horcrux ships user-edited files (`/etc/conf.d/horcrux-api`) so they are
  never overwritten.
* Kernel: the new kernel, its initramfs (ZFS/LUKS) and the boot entries (also the side-by-side ESP entries) are written by the
  installkernel hooks; the previous kernel entry stays in the boot menu. Then reboot at a time that suits you.
* Services: a replaced `horcrux-api` is restarted by the hourly trigger of `horcrux-autoupdate` (`horcrux-autoupdate restart-services
  --now` restarts it right away); guests keep running.

## If the update does not resolve (a system installed before the fixes)

A system installed from an old image can show a slot conflict or a REQUIRED_USE error at the very first step, because the Portage
configuration that fixes it is delivered by a package that the failing resolution cannot install. Break the knot once:

```
emerge -1uv sys-apps/horcrux-repo-config sys-apps/horcrux-autoupdate sys-apps/horcrux-core
emerge -avuUND --with-bdeps=y @world
```

`horcrux-autoupdate` does this step by itself before the world update from the release that carries it on; on a system that is
already stuck, the two lines above are the whole repair. No hand-written `package.use` / `package.mask` / `package.accept_keywords`
lines are ever needed: if one is, that is a bug in a Horcrux package, please report it.

## Going back

* Whole system (ZFS): `horcrux-be rollback`, reboot (the `pre-upgrade-*` snapshot is taken before every update, by hand or not).
* One package: `emerge -1 =app-emulation/horcrux-bin-<previous>` (the binhost keeps the previous binary packages).
* Kernel: pick the previous entry in the boot menu.

## How this is kept true

`.forgejo/workflows/upgrade-path-nightly.yml` (once a day) installs the oldest image still in use and today's image in QEMU, runs
exactly the commands above, checks kernel/initramfs/boot entries and the services, reboots, and checks again.

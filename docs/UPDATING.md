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
* Config files: `/etc/horcrux/config.toml` is merged by Horcrux itself after every update (see
  [Configuration files: merge, not replace](#configuration-files-merge-not-replace)); `etc-update` / `dispatch-conf` are only needed for
  other packages' files. Horcrux ships user-edited files (`/etc/conf.d/horcrux-api`) so they are never overwritten.
  Do not run `etc-update --automode -5` / `horcrux-autoupdate` with `ETC_UPDATE=all` on a host whose files you edited: that replaces them.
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

## Configuration files: merge, not replace

An update never replaces `/etc/horcrux/config.toml` (the file you edit). The package ships the new default at
`/usr/share/horcrux/defaults/config.toml` and Horcrux merges it into your file, three ways:

| | file |
|---|---|
| base | the default the previous version shipped, kept in `/var/lib/horcrux/config-base/config.toml` (copied by `pkg_preinst`, advanced by every merge) |
| ours | your live `/etc/horcrux/config.toml` |
| theirs | the new default, `/usr/share/horcrux/defaults/config.toml` (else the newest `._cfgNNNN_config.toml`) |

Per key: a **new** key or section is added with its default (and its comments); every value **you** set is kept; a key that the new version
**removed** is commented out with a note (never dropped, your value stays readable); a **conflict** (you changed a key whose default also
changed) keeps your value and is reported; a key you never changed whose default moved takes the new default (reported as "updated"); a key
you deleted on purpose stays deleted; keys of your own are not touched. Your comments, blank lines and the order of the file are preserved.

Safety, every time: a timestamped backup (`/var/lib/horcrux/config-merge/backups/config.toml.<UTC time>.bak`, newest 30 kept), the result must
parse and load as a Horcrux configuration (when your file loaded before), every value you had must be unchanged, the file is replaced by an
atomic rename, and if anything fails **nothing changes** and the `._cfg` file stays. After a successful merge the `._cfg` files it resolved
are removed. On the first run of a system that predates this mechanism nothing was ever shipped before, so the current default only becomes
the base: nothing is added or commented out.

When it runs, without anyone asking: `horcrux-bin`'s `pkg_postinst` (OpenRC and systemd alike; skipped for image builds with `ROOT` set),
Packages > Upgrade / Upgrade all in the web UI (the task ends with the merge), `horcrux-autoupdate` (before `etc-update`), and `horcrux host update`.

```
horcrux host config merge --dry-run   # report + diff, writes nothing
horcrux host config merge             # merge now (what the update paths run)
horcrux host config merge --status    # the report of the last merge (--json for scripts)
horcrux host config merge --revert    # restore the backup the last merge took (the current file is kept as ...pre-revert.bak)
```

Settings > Node Configuration shows the result: "configuration updated: N keys added, M kept, K conflicts", the diff, the conflicts and
the commented-out keys, and a **Revert (restore backup)** button (admin; `GET /api/system/config-merge`, `POST /api/system/config-merge/revert`).
Values that look like secrets (names containing pass, secret, token, psk, key, auth) are hidden in the diff and the report.
A revert is sticky for that default: the base stays at the new default, so the merge does not redo itself until the next version ships
a different default. Hosts without `config.toml` (the daemon's built-in defaults apply) have nothing to merge.

Proof: `ci/config-merge-proof.sh` (CI, job `test`) runs the real binary against a root laid out as an updated system (previous default as
base, edited live file, `._cfg` present): merged file, settings unchanged, no `._cfg` left, backup, revert, invalid result rejected.

# Automatic updates (sys-apps/horcrux-autoupdate)

Every Horcrux install keeps itself current through Portage. Updates are on by default; the machine is never rebooted.
Pulled in by `sys-apps/horcrux-core` (-r5), so desktop and server installs both have it.

## What runs
Trigger: hourly, one per init system (init parity): `/etc/cron.d/horcrux-autoupdate` (OpenRC, cronie) or
`horcrux-autoupdate.timer` (systemd, enabled at install). The program starts an update only when `INTERVAL_HOURS` (24) have passed
since the last attempt, so a machine that was off at night catches up when it is next on.

One run (`horcrux-autoupdate run`), at nice 19 / ionice idle, under `flock` and skipped while another emerge runs (or on battery):
1. `emaint sync -a`. A repository that returns non-zero (typically an rsync mirror caught mid-update, whose tree fails Manifest
   verification so Portage keeps the old one) is synced again on its own, `SYNC_RETRIES` (2) times after `SYNC_RETRY_DELAY` (120 s);
   only then does the run fail, with the repository and the reason (`gentoo: Manifest mismatch for www-apps/Manifest.gz`) in the error.
   A non-zero exit with every repository at code 0 is a post-sync hook (eix-update): a warning (`check` exits 1), not a failed sync,
   as long as the gentoo tree's `metadata/timestamp.chk` is at most `SYNC_MAX_AGE_HOURS` (48) old.
   The package also installs `/etc/portage/repo.postsync.d/50-horcrux-md5-cache`: git overlays that ship no metadata cache get one
   from `egencache` after each sync (kept out of `git status`; never the gentoo repo or a repo whose cache is tracked in git). Without it
   eix-update falls back to `ebuild ... depend`, which current Portage refuses, and prints `cannot properly execute` per ebuild.
2. ZFS root: boot-environment snapshot `pre-upgrade-*` through `horcrux-be snapshot` (plain `zfs snapshot` if the tool is absent). No snapshot, no update.
3. `emerge --update --changed-use --newuse --deep --with-bdeps=y --keep-going @world` (`-uUND --with-bdeps=y`, the default on every install; `CHANGED_USE=no` drops `--changed-use`; an explicit `WITH_BDEPS=no` selects `--with-bdeps=n` for a host that must not carry build-only packages. On a headless server the first run therefore also merges ~80 build-only packages, compilers, headers and X11 libraries; the headless gate checks the shipped image, not a later update, and the depclean steps pass the same `--with-bdeps` switch so they never propose those packages for removal), binpkgs from the binhost first (`--getbinpkg --usepkg`); `app-emulation/horcrux-bin` is excluded from binpkgs (its ebuild fetches a tarball).
4. `emerge --depclean <packages>`: the `--pretend` list minus the protected kernel/ZFS/boot/firmware/Horcrux packages (`DEPCLEAN_KEEP`,
   kept and named in the status), when that is at most `DEPCLEAN_MAX` (20) packages. A bigger set usually means a package is missing
   from the world file: nothing is removed.
5. `@preserved-rebuild` when Portage preserved libraries.
6. `etc-update --preen` (trivial changes only; `ETC_UPDATE=all` selects `--automode -5`). Pending config files are counted in the status.
7. Restart of replaced services (below).

## Maintenance hold
While `/run/horcrux-autoupdate.hold` or `/etc/horcrux/autoupdate.hold` exists (an epoch number = until then; empty = until removed) no update starts. The hourly
`cron` run waits silently. `horcrux-autoupdate run` honours the hold too, unless a person types it at a terminal (stdin is a tty) or passes
`--ignore-hold`: a caller without a terminal (Rustinion's agent, a service, a script) gets one line `held until <time> (epoch N): maintenance hold <file>; nothing was
updated`, exit code 75 (EX_TEMPFAIL), and nothing changes (status.json is untouched, no failure is recorded). Rustinion reads exit 75 as "held until ...", not as an
error, and schedules no retry. The kernel page's Update button passes `--ignore-hold` (a person pressed it).

## Restarting the manager after an update
A merge replaces `/usr/bin/horcrux-api` on disk, but the running manager keeps executing the old, deleted file: an installed fix does not
run until the manager is restarted. After every update, and on every hourly trigger in between (an emerge by hand counts too), each
service in `RESTART_SERVICES` (`horcrux-ha-fence horcrux-api`) whose own program (`RESTART_PROGRAMS`) was replaced - its process's
`/proc/PID/exe` ends in `(deleted)` - is restarted: OpenRC `/etc/init.d/<svc> --nodeps restart` (services that `use` it, such as
`horcrux-guests`, are not stopped with it), systemd `systemctl restart <svc>.service` (`horcrux-guests` only `Wants=` it).
Guests keep running: QEMU and the container runtimes are not the manager's processes to kill. The step checks that before acting and
refuses with the reason when a restart would end them (a systemd unit without `KillMode=process`, OpenRC `rc_cgroup_cleanup=YES`), and
afterwards counts the guest processes of the service's cgroup that are still alive (`restarted horcrux-api (guests kept 3/3)`).
It waits, and the hourly trigger tries again, while somebody uses the manager (an accepted TCP connection on one of its listening ports:
web UI, API, console relay; or a client on one of its unix sockets: local viewer) or while a `horcrux-api guests` power pass runs.
`RESTART_IDLE=no` drops the wait, `horcrux-autoupdate restart-services [--now]` runs the step by hand, `RESTART_SERVICES_ENABLED=no`
turns it off. A waiting restart is in `restart-pending`, `status` and `check` (warning after `STALE_DAYS`, or when a restart failed).


## Restarting incusd after an incus/lxc update

An incus (or lxc) upgrade replaces `incusd` and liblxc on disk, but the running daemon keeps the old code. A new `incus` client against the old
daemon fails `incus exec` / `incus shell` for EVERY instance ("Failed to retrieve PID of executing child process") until the daemon is
restarted (2026-12-20: incus 7.7 -> 7.8). The same step that restarts the manager therefore also handles incus: when the main `incusd` process
runs a replaced program file or a replaced liblxc, or `incus version` shows a server version other than the installed binary's, it runs
OpenRC `rc-service incus restart` (the init script SIGTERMs the daemon on `restart`; a plain stop would shut the instances down, so a script
without that path is refused) or systemd `systemctl restart incus.service` (refused unless `KillMode=process|none`; socket activation keeps
clients queued). It then waits for `incus admin waitready`, checks that every instance that ran before still runs, and requires
`incus exec <running instance> -- true` to work (containers are probed before VMs). Anything else is `restart failed: incus: ...`, logged
in `restart.log`, syslog and `status`, and `check` goes critical. Per-container helpers (`[lxc monitor]`, `incusd forkproxy`) run the same
binary and keep the old program while their instance runs: they never count as drift. `INCUS_RESTART_ENABLED=no` turns it off.

**lxcfs is never restarted automatically.** Restarting it breaks the /proc views of the running containers. A running lxcfs whose program was
replaced is only reported by `check` (warning), until it is restarted by hand when the instances can be stopped, or at the next reboot.

`check` evaluates this live, also with `ENABLED=no`: stale incusd = warning until the hourly restart ran, critical after 2 h or a failed
restart. Rustinion already runs `horcrux-autoupdate check` on Horcrux hosts, so the alert reaches the agents without a separate detector.

## No moment without a library
A running node must never have a moment in which a program it needs (qemu-system-*, qemu-img, libvirt, the ZFS tools, sshd, the manager) cannot load a shared library.
Found 2026-12-27: `horcrux-restore-dev` (post-sync hook and the configuration step) merged binhost binaries with `--nodeps`; the binhost's curl needs
libnghttp2/libnghttp3/libngtcp2, which the installed image never had, so every program linked to libcurl failed for minutes ("qemu-img: error while loading
shared libraries: libnghttp3.so.9"). Now:
* the restore merges binaries WITH their declared dependencies (a library before its users) and first checks the plan against the binaries' own `REQUIRES`
  (binhost index) and the libraries installed or planned: a binary that would leave a program without a library is not merged and is named in the log;
* `/usr/sbin/horcrux-libcheck` (reads the ELF headers; also `--json`) is run by `horcrux-autoupdate` after the configuration step and after the world update; a gap
  is repaired at once (`horcrux-restore-dev --repair`) and recorded in the status step `libcheck`;
* `/run/horcrux-package-update` exists while packages are being replaced; horcrux-api retries a backup helper or a VM start that meets a loader failure for up to
  10 minutes (`HORCRUX_LIBRARY_GAP_WAIT_SECS`) and then answers 409 with a plain message (never INTERNAL_ERROR);
* test: `tools/vmtest/scenarios/update_no_gap.py` installs the published image (OpenRC or systemd), runs the update and samples every program every few seconds:
  any gap fails it (`--arg fix=0` = the image's own tools, red on images that carry horcrux-core <= r20; `--arg fix=1` = this checkout's tools, green).
A node that still carries horcrux-core <= r20 runs the old tool in the one update that brings r21 (its post-sync hook runs before any package is merged);
that update heals itself within the run (the old tool's repair step), and horcrux-api of that node has no retry yet.

## Reboots
Never executed. A new kernel, microcode, ZFS module, NVIDIA driver or systemd update is written to
`/var/lib/horcrux-autoupdate/reboot-required` (one reason per line) and `/run/reboot-required`. A later boot clears the marker.
No notification pops up; desktop shells and agents read the file.

## Failure visibility
`/var/lib/horcrux-autoupdate/status.json` (result, steps, merged, pending, reboot reasons, last_success, log path) and, after a failed
run, `/var/lib/horcrux-autoupdate/failed` (removed by the next good run). Logs: `/var/log/horcrux-autoupdate/run-*.log` (14 kept) and syslog tag `horcrux-autoupdate`.
`horcrux-autoupdate check` prints one line and exits 0 ok / 1 warning (no success for `STALE_DAYS`, 3) / 2 critical (failed, interrupted, or 2x stale):
wire it into a health check or a Rustinion custom check. Nothing is mailed.

## Config
`/etc/horcrux/autoupdate.conf` (all optional; see the file). `ENABLED=no` is read as `UPDATES=none`. Which builds to follow (`TRACK`) and what may be installed (`UPDATES`) are two settings kept in the database and edited with `horcrux updates` or System > Updates; the engine `horcrux-update-policy` turns them into Portage masks, so a hand-run `emerge @world` follows them too (docs/UPDATE-POLICY.md, "Tracks and the update policy"). Machine-specific values belong in a private overlay, not here.

## Tests
`gentoo/sys-apps/horcrux-autoupdate/tests` (unit, no Portage; fake /proc + cgroup trees for the restart step) and `tools/vmtest/scenarios/autoupdate_incus_openrc.py` (a fake incus upgraded under the real OpenRC restart semantics: exec breaks, restart keeps every instance PID, exec proven, lxcfs untouched) and `tools/vmtest/scenarios/autoupdate_openrc.py` (OpenRC guest, real KVM: run, lock, failed marker, reboot marker, crond trigger, with stand-in portage tools). The restart step is also exercised on a real installed host in `tools/vmtest/scenarios/host_shutdown_save.py` (a running VM keeps its QEMU process and memory across the restart, OpenRC and systemd). The systemd units are checked by `gentoo/ci/check-init-parity.py` and `systemd-analyze`.

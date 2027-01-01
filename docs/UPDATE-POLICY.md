# Versions, updates and rollback

This page is the policy for how Horcrux is versioned, how a node gets updates and how to go back
when an update goes wrong. The release history is in [CHANGELOG.md](../CHANGELOG.md).

## Version numbers

Horcrux uses [Semantic Versioning](https://semver.org/): `MAJOR.MINOR.PATCH`, tagged in git as
`vMAJOR.MINOR.PATCH` (pre-releases: `v1.2.0-rc.1`). The workspace version in `Cargo.toml`, the tag
and the CHANGELOG entry always match; CI refuses a release tag where they don't.

| Change | Before 1.0 (now) | From 1.0 on |
|---|---|---|
| API or CLI change that breaks existing callers, config format change that needs manual edits, removed feature or USE flag | minor (`0.x` -> `0.x+1`) | major |
| New feature, new API endpoint, new USE flag, additive database migration | minor or patch | minor |
| Bug fix, security fix, packaging fix | patch | patch |

Before 1.0 a minor release may break compatibility; the CHANGELOG says so under the release. The
1.0 exit criteria are in [ROADMAP.md](ROADMAP.md).

## Tracks and the update policy (owner's choice)

Two independent settings, the same names and order in the web UI (System > Updates), the CLI (`horcrux host update-policy`), the API
(`/api/system/updates/policy`), the installer and the configuration export, and the same as Patronus:

| Setting | Values | Meaning |
|---|---|---|
| **Track** | Stable, Testing, Daily | Stable = releases, Testing = release candidates, Daily = main. Only tracks that have a build for this machine are offered (read from the synced Horcrux overlay, never a fixed list, never an empty track); each shows its newest version and date. |
| **Updates** | None, In-series, All | **None**: nothing is installed and nothing is checked automatically; the manual Check and Update still work; security fixes will not arrive. **In-series**: only updates inside the installed series. **All**: also moves to a new series. |

Series: the major number from 1.0 on (1.2 to 1.5, never 2.0); before 1.0 it is `0.MINOR` (0.3.1 to 0.3.4, never 0.4.0), because
the policy above allows breaking changes there. A newer series is shown, never installed; when the installed series gets no more
fixes (a newer series is out; only one line is maintained) the page says so plainly.

* **Defaults.** New installs: Stable, In-series. Existing systems keep what they do today: automatic updates on = All, `ENABLED=no` =
  None, track Daily (every package version was a daily until the first release).
* **Only a real release is Stable (2026-12-31).** A plain `X.Y.Z` ebuild counts as a Stable (or, with `_rcN`, Testing) build only when it says so: its first line
  is `# horcrux-release-date: YYYY-MM-DD`, written by `bump-horcrux-bin.sh --release` when the weekly release job cuts it from the tarball the `vX.Y.Z` tag
  published. The ebuild template is not an ebuild of the overlay at all any more (`gentoo/app-emulation/horcrux-bin/files/horcrux-bin.ebuild.template`,
  `gentoo/sys-apps/horcrux-release/files/horcrux-release.ebuild.template`): it is no version, no release, never offered. Until 2026-12-31 the template
  `horcrux-bin-0.1.0.ebuild` was a published ebuild and counted as "the first Stable release", so Stable was never empty and a default install stayed on 0.1.x.
* **No release yet: Daily keeps going, and In-series does not stop it (2026-12-31).** While the chosen track has no build (Stable asked for, only dailies published),
  the machine follows the nearest track that has one (Daily) and the page says "Stable has no release yet; following Daily until it has one". While that
  fallback is active the series rule does not hold the update back: 0.1.x -> 0.2.0_pre must come, on Stable + In-series too. As soon as the first real release
  exists the normal rules apply again (Stable = releases, In-series = inside the installed series). What an owner **chose** stays: **None stays None** (nothing is
  installed), and a track that has builds keeps its series rule (Daily + In-series never crosses a series).
* **A newer build that is not installed says why (2026-12-31).** `horcrux updates` (and `horcrux-update-policy status`) and System > Updates show, under the
  versions, one sentence for the newest build that exists for this machine and is not installed: "Version X is available but not installed: Updates is None ..." /
  "... Updates is In-series and you are on series 0.1, which gets no more fixes. Set Updates to All ..." / "Version X exists on the Daily track; you follow Stable ..." /
  "Version X is available and will be installed by the next update run". The same text is `pending.text` in `horcrux-update-policy status --json`
  and `/api/system/updates/status` (`pending.reason`: `updates-none`, `series`, `track`, `next-run`). Silence was the real harm of the 0.1.x case.
* **Installs from before 2026-12-31 heal by themselves (measured in a VM from the published gnome image, 2026-12-31).** The old policy tool (horcrux-autoupdate
  before -r22) rewrites its mask at the next sync (it no longer sees the template, so it follows Daily and its `# track stable` lines become `# updates in-series`),
  but its In-series check still hides `0.2.0_pre...`; the mask names only `app-emulation/horcrux-bin` and `sys-apps/horcrux-release`, never
  `sys-apps/horcrux-autoupdate`. So the FIRST normal update (`emerge --sync; emerge -avuUND @world`, or the scheduled run) takes the new horcrux-autoupdate and the newest
  build of the old series (`0.1.0_p202612261737`, which the old mask no longer hides). The new autoupdate's `pkg_postinst` applies the new policy at once (the mask is
  rewritten with the new rules) and, when that lets a newer manager through, says in one line "Version X is available and will be installed by the next update run.
  Run the update once more (horcrux update, or emerge -avuUND @world); the scheduled update does it within the hour." and asks for a run at the next hourly trigger
  (`/var/lib/horcrux-autoupdate/run-again`, used up by that run). The SECOND update brings `0.2.0_pre...`; nobody has to do anything but wait an hour, and nothing is silent.
* **The release alarm.** `gentoo/ci/check-default-install-updates.py` (run after every overlay publication by `overlay-sync.yml`, and as a unit test on every push) and the
  real-Portage `tools/update-policy-proof/overlay_resolves.py` (daily; `release_alarm`) install the stub of every build a published image can carry with the DEFAULT
  settings and require that the normal update takes the newest published horcrux-bin. While no release exists that is the newest daily, whatever the series. Red =
  the published packages do not reach the machines: the release is not out, whatever the overlay says.
* **No downgrade.** Choosing a track whose newest build is older than the installed one keeps the installed build until the track passes it.
* **Held in Portage itself.** `horcrux-update-policy` writes `/etc/portage/package.mask/horcrux-update-policy` from the setting (after every
  change, every Horcrux overlay sync and before every update), so `emerge -uDN @world` by hand respects it too. It masks every version of
  `app-emulation/horcrux-bin` and `sys-apps/horcrux-release` the setting excludes, except the installed one; with None it also holds every
  other package of the Horcrux overlay at its installed version. Other Gentoo packages are updated by the scheduled run with In-series
  and All and left alone with None.
* **A pruned build stays resolvable (2026-12-27).** The overlay keeps only the newest 3 daily builds (2 releases) as real ebuilds; an older build is
  turned into an **alias ebuild** (`# horcrux-alias`, `ci/overlay-aliases.py`): the same IUSE and dependencies, no source, no phases, an install refused.
  A machine installed from an image or updated to a build that was pruned later keeps a visible ebuild of its own version, so a plain
  `emerge -uUND @world` plans no downgrade to the 0.1.0 template and never stops with "masked or don't exist" (before this, every Stable and Testing
  system installed from a published image planned `UD` for the manager and os-release, and so did Daily with Updates = None). The policy never offers an
  alias (it is on no track) and masks every alias except the installed build. `bump-horcrux-bin.sh` makes the alias instead of deleting; `overlay-sync.yml`
  refuses to publish an overlay that lost a version it ever published (`overlay-aliases.py check`, full history); `overlay-resolves-daily.yml` plans the
  update from every published build, on every track and setting and across track changes, against the published overlay and against main.
* **An update waits for its ready-made package (2026-12-27).** The binhost builds a version in several USE variants one after the other; in the hours between a Gentoo
  bump and the variant for this machine, a plain world update would compile the new version here (ffmpeg-8.1.4: only the server variant existed, every desktop planned
  an hour-long compile, on the stripped desktop images one that can also fail). After every sync `horcrux-wait-binary` plans the update; a package that would be
  compiled only because its binary for this machine's USE is missing is held: its exact new version goes into `/etc/portage/package.mask/horcrux-wait-binary`, the
  installed version stays, and the update page and `horcrux-autoupdate status` say "1 update waits for its ready-made package". A hand-run `emerge -avuUND @world` after the
  sync respects it. It waits at most `WAIT_BINARY_DAYS` (3; `0` = never) and then compiles like before. A security fix (a GLSA that lists the new version as unaffected
  and the installed one as vulnerable) is never held. The Update-now button / `horcrux-autoupdate run` lifts every hold. New packages, rebuilds for changed USE and our own
  ebuilds are not held.
* **None is silent.** The scheduled run (cron or the systemd timer, hourly trigger) does no sync, no snapshot, no emerge and contacts nothing; it only
  keeps the mask current from local data. Pressing Check (`horcrux host update-policy check`) syncs the overlay once; pressing Update
  (`horcrux host update`) installs what In-series would.
* **Where it is kept.** In the database (`config_objects`, kind `update_policy`); changing it needs admin rights (Sys.Modify) and is logged
  (audit log, task list, syslog, the page's history). `/etc/horcrux/autoupdate.conf` keeps working: a system with no stored setting is
  migrated from it, and a key edited by hand later (`ENABLED=`, `UPDATES=`, `TRACK=`) is imported once, so a hand-set value is never lost and
  never fights the page. The installer writes its choice as `/etc/horcrux/autoupdate.conf.d/10-installer.conf`, imported the same way.
* **No web service (laptop, desktop).** `horcrux host update-policy` (status), `horcrux host update-policy set --track stable --updates in-series`,
  `horcrux host update-policy check` work as root with nothing running; the same code and database as the web page.
* **Clusters.** One node at a time: a node does not start while another is updating, failed its last update or finished one less than
  10 minutes ago. A new series is installed only after the mixed state is checked: the series being installed must declare, in
  `profiles/horcrux-cluster-compat.json` of the overlay (`{"0.4": {"mixed_with": ["0.3"]}}`), that it runs beside the series every other node has, and every
  node must answer. A stale answer (the web service is down) blocks a series change and lets an update inside the series through.

* **One writer of the Portage trees at a time (2026-12-27).** A fresh install syncs the Portage tree in the background on its first boot (`horcrux-firstboot`, a
  snapshot written into the live tree). A second sync of the same tree at the same time (an owner's `emaint sync -a` right after the first login) left it without its
  profiles: `make.profile is not a symlink`, `Manifest verification failed`, or a sync that hung (migrate-old-installs run 64276, five legs). The first-boot sync and
  `horcrux-autoupdate` now take `/run/lock/horcrux-tree-sync.lock`, do not start while an `emerge`, `emaint` or `emerge-webrsync` of somebody else runs, and say why they
  wait (`/var/log/horcrux-firstboot.log`, the autoupdate log: "the Portage trees are being synced ...; trying again later"). A hand-run command cannot be stopped by a
  lock (Portage has none), so on an install made BEFORE this change: wait until `pgrep -f horcrux-firstboot` shows nothing (about 5 to 10 minutes after the first boot, `horcrux doctor`
  shows "first boot running" until then) and then run `emaint sync -a`. If a sync was cut: `rm -rf /var/db/repos/gentoo/.tmp-unverified-download-quarantine; emaint sync -a`.

## Release channels

| Channel | What it is | How often |
|---|---|---|
| Tagged release `vX.Y.Z` (track Stable; `_rc` = Testing) | Release binaries and web UI on the release page, release notes from the CHANGELOG, live ISOs built from the tag | When a green `main` is released with `ci/release.sh` |
| Daily (track Daily) | `app-emulation/horcrux-bin-0.1.0_pYYYYMMDDHHMM` (the old scheme; the versioning scheme names later ones `X.Y.Z_pre<stamp>`; never the ebuild template) in the Horcrux overlay and the daily live ISOs | After each passing live-ISO build of `main` |
| Live ebuild | `app-emulation/horcrux-9999`, built from `main` | Every commit |

A tagged release is only cut from a `main` commit whose full CI run (`ci.yml`) is green. Installed machines follow releases by default; the version numbering, the order of all builds and the channel switch are in [VERSIONING.md](VERSIONING.md).

## How a node is updated

The short version, with the manual commands and the repair for old installs, is [UPDATING.md](UPDATING.md).

Every installed node keeps itself current through Portage with `sys-apps/horcrux-autoupdate`
(on by default; details in [design/autoupdate.md](design/autoupdate.md)):

1. once a day: `emaint sync -a`;
2. a ZFS boot-environment snapshot `pre-upgrade-*` (no snapshot, no update);
3. `emerge -uDN @world`, binary packages first;
4. a guarded `--depclean`, `@preserved-rebuild`, trivial config file updates.

The node is never rebooted by an update. A new kernel, ZFS module, microcode or init system marks
`/var/lib/horcrux-autoupdate/reboot-required`; reboot when it suits you. Running VMs and containers
keep running while packages update. After an update of `app-emulation/horcrux` or `horcrux-bin`,
restart the API service (`rc-service horcrux-api restart` on OpenRC, `systemctl restart horcrux-api`
on systemd) to run the new version; guests are not affected by the restart.
Until you do, the web page (About, and "restart needed" next to the version), `horcrux versions` and `horcrux doctor`
say that the running service is older than the installed package, and a `horcrux` command the old service does not
know answers with that explanation and the restart command instead of "404 Not Found".

Status of the last run: `horcrux-autoupdate check` (exit 0 ok, 1 stale, 2 failed) and
`/var/lib/horcrux-autoupdate/status.json`. Turn unattended updates off with Updates = None (System > Updates, `horcrux host update-policy set --updates none`; the old
`ENABLED=no` in `/etc/horcrux/autoupdate.conf` is imported as None) and update by hand with `emerge -uDN @world` or from the web UI
(System > Packages); the boot-environment snapshot is taken the same way (a Portage hook), whichever
way the update is started.

### Database

Horcrux keeps its configuration in SQLite (`/var/lib/horcrux/horcrux.db`). Migrations run when the
API starts, are named, run once, and only add tables or columns, so data written by the previous
release keeps working (tested on every nightly run by `depth_upgrade`, which upgrades a database
made by the previous release tag). A change that removes or rewrites existing data is only allowed in
a release that is marked breaking in the CHANGELOG, and it says how to roll back.

## Rolling back

### Whole system (ZFS installs): boot environments

Every update starts with a `pre-upgrade-*` snapshot of the root file system, so the system as it
was before the update can be booted again ([design/boot-environments.md](design/boot-environments.md)):

- web UI: System > Boot Environments, "Roll back" on the snapshot, then reboot;
- CLI: `horcrux-be rollback` (newest pre-upgrade snapshot) or `horcrux-be rollback BE@snapshot`,
  then reboot.

Rollback clones the snapshot into a new boot environment and makes it the default; the environment
you leave stays in the boot menu, so undoing a rollback is one menu choice. VM disks, `/home`, logs,
libvirt and container storage live on their own datasets and are not rolled back. The Horcrux
database lives on the root file system, so it returns to its state at the snapshot: configuration
changes made after the update are undone with it.

### One package

To go back to the previous Horcrux build without rolling back the system:

1. `emerge --oneshot =app-emulation/horcrux-bin-<previous version>` (or `=app-emulation/horcrux-<x.y.z>`);
   the overlay keeps the last few daily `horcrux-bin` builds;
2. if the newer release changed the database, restore the copy from before the update
   (`/var/lib/horcrux/horcrux.db` from the `pre-upgrade-*` snapshot:
   `/.zfs/snapshot/<snapshot>/var/lib/horcrux/horcrux.db`);
3. restart `horcrux-api`.

Mask the bad version (`/etc/portage/package.mask`) so the next unattended update does not
reinstall it, and remove the mask once a fixed version is out.

### Non-ZFS installs

Without ZFS there are no boot environments. Back up `/etc/horcrux` and `/var/lib/horcrux` (minus
VM disks) before updating, and roll back by package as above.

## Supported versions and the security-fix window

Horcrux is a one-person project: there is no service-level agreement, and fixes are made on a best
effort basis. What is stated here is what the project commits to do.

| Version | Bug fixes | Security fixes |
|---|---|---|
| Latest minor release (`0.x.y`, today the newest tag) | yes, as patch releases | yes, as patch releases |
| Previous minor release | no | for 90 days after the first release of the next minor, when the fix applies without redesign |
| Anything older | no | no: update to a supported version |
| Daily channel and `horcrux-9999` | the current build only | the current build only |

From 1.0 on the same shape holds per major version: the latest minor of the current major gets all
fixes, the previous minor gets security fixes for 90 days after the next minor, and the previous
major gets security fixes for 12 months after the next major's first release.

Before 1.0 the honest limits are:

- there are no long-term support branches; compatibility between minors is not promised (see the
  version table above), so the previous-minor window may need a node to take a manual step, which
  the CHANGELOG describes;
- nodes with unattended updates enabled (the default) move to the newest build on their own within
  a day, so in practice they are always on the latest minor;
- "latest" means the newest tag in [CHANGELOG.md](../CHANGELOG.md), not an old daily build.

How a security fix reaches you: a patch release is cut as soon as the fix is ready and tested; it
reaches nodes through the daily channel and unattended updates within a day, and appears in the
CHANGELOG under the release. Report vulnerabilities as described in
[SECURITY.md](../SECURITY.md).

### Rolling back inside the supported window

A rollback by [boot environment or by package](#rolling-back) lands on a version that was supported
when you took it. If the version you roll back to has meanwhile left the table above, it receives
no further security fixes: roll back only to look for the cause, and update again as soon as a fixed
version is out.

### Related

- What a node sends over the network, and what it never sends: [PRIVACY.md](PRIVACY.md).
- Licenses of the software Horcrux is built from: `THIRD-PARTY-LICENSES.txt` (attached to every
  release, served by the web UI under System > About > Open-source licenses).

## Cutting a release (maintainers)

```
ci/release.sh 0.2.0        # on an up-to-date main whose ci.yml run is green
git push origin main v0.2.0
```

`ci/release.sh` sets the workspace version, regenerates `CHANGELOG.md` from the commits since the
last tag (`ci/changelog.py`), commits `release: v0.2.0` and creates the annotated tag. The tag push
runs `release.yml`, which checks that the tag, `Cargo.toml` and the CHANGELOG agree, builds the
release binaries and web UI, and publishes them with the CHANGELOG section as release notes.

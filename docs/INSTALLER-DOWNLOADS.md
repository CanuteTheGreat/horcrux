# The installer and its downloads

Since 2027-01-02 one failed download no longer ends an installation (upgrade-path-nightly 77171: one failed `emerge-webrsync` ended the whole unattended
install after 222 s, with the disk already partitioned). The graphical, the text and the unattended installer behave the same, and so does Patronus,
which vendors the same `build/live-iso/common` (`sync-common.sh`).

## What is downloaded, and what happens when it fails

| download | command | where | when it fails |
|---|---|---|---|
| answer file (https) | urllib | `system.find_answer_file` | waits |
| machine profile bundle (https) | urllib | `machineprofile.fetch` | waits; a 400/401/403/404/410 is an error message at once (wrong address or token) |
| binhost package index (kernel preflight) | urllib | `machineprofile.kernel_preflight` | waits 300 s, then, while a default route exists, with no limit; nothing is written to the disk before it |
| the binhost probe of the package update | urllib | `pkgupdate.default_route_wait` | waits while a route exists; no route for 120 s = offline install as before |
| Gentoo tree snapshot | `emerge --sync`, `emerge-webrsync` | `pkgupdate.run`, `horcrux_profile.apply` | waits, next mirror each try, a damaged file is deleted first |
| overlays (`horcrux`, profile repos) | `emaint sync -r` | `horcrux_profile.apply` | waits when the image has no copy, else the image's copy is used |
| binary packages, signing keys (getuto), binhost indexes | `emerge --getbinpkg` (plan, install, kernel transaction, stage-offline) | `horcrux_profile`, `pkgupdate` | waits |

Waiting means: try again after 5, 10, 20, 40, 80, 160 s, then every 300 s, on the next mirror (`GENTOO_MIRRORS` of make.conf first, then
distfiles.gentoo.org, leaseweb, utwente, osuosl), with **no total time limit** while the network is away. A try that prints nothing and moves no byte for 300 s
is a hung mirror: it is stopped and counts as a failed try. A file that arrives cut short or with a wrong checksum is a failed try too (6 of them, on
other mirrors, end with a message). Every wait is shown: a `DOWNLOAD-WAIT` line in the log and on the progress line ("Waiting for the network: ...").

A failure that is not the network (emerge cannot resolve, a masked package) is **not** waited for: it stops at once with emerge's own words.

## Skip and cancel

`touch /run/horcrux-download/skip` gives up the current **optional** download (the package update, an overlay the image already has): the installed
system does it later and the last screen says so. `touch /run/horcrux-download/cancel` stops the installation. The graphical installer shows two
buttons while it waits, the text installer the keys **S** and **C**. What the first start needs (the tree snapshot when packages are missing, the kernel
layer) cannot be skipped, only cancelled.

## Left for the installed system

When the image already has every package of the machine profile, the install does not sync or download at all (`can_defer`): the profile's files,
services and accounts are written, `/var/lib/horcrux/profile/deferred.json` and the hook `/usr/libexec/horcrux-firstboot.d/45-horcrux-profile-deferred`
are left, and the first boot (which waits for a network without a limit) runs `horcrux-profile apply`. The installer says so on its last screen
(`AUTOINSTALL-PACKAGES` line in the unattended one). A package update that was skipped or could not start is reported the same way (status `later`).

## When it cannot go on

The message names the address, the reason and what to do, for example
`could not fetch the Gentoo tree snapshot: the file arrived damaged or cut short (!!! Fetched file ... VERIFY FAILED) [address: https://distfiles.gentoo.org/...]. What to do: the mirror(s) hold a broken copy: try again later, or set another mirror in /etc/portage/make.conf (GENTOO_MIRRORS)`.
The unattended installer prints it as `AUTOINSTALL-FAILED ...` plus an `AUTOINSTALL-HINT` line.

## Starting the installer again

`liveinst/resume.py`: after the system is copied, every finished stage is written to `/var/lib/live-installer/resume.json` on the new root. The next run
(any of the three installers) continues there, without erasing the disk, **only when** the root is plain ext4/xfs (no encryption, no ZFS), the first sector
still carries the "installation not finished" notice, and the fingerprint (answers without secrets, disks, file system, image build) is the same.
Otherwise it starts from scratch, and the log says why (`resume: the install starts from scratch (...)`). `liveinst.resume=no` on the kernel command line turns it off.

## Tests

`build/live-iso/common/tests/test_download_retry.py`: a network that is away for three minutes (tree snapshot, packages, profile bundle), an hour, a mirror
that answers 503, a mirror that hangs, a truncated file, skip, cancel, deferral, resume. Real processes and a real local HTTP server, virtual time.

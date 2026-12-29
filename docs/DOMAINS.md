# Domains (Occlumency M2, lane "domains")

A **domain** is a VM that is cloned from a read-only **template**, carries a **trust label** (a colour and a text) that its guest cannot change,
and has one network zone or none. It is opt-in: a host that creates no template and no domain has no domain directory, no key file, no task and
no change in how its VMs start (the VM start path reads one atomic flag before it looks at domains at all).
Design: section 4 of the Occlumency design (no longer published in this repository). Comparison: [QUBES-COMPARISON.md](QUBES-COMPARISON.md).

## What it does

| | |
|---|---|
| Template | A disk image on this node (qcow2 or raw), copied into the store as version 1, 2, 3 ... Each version is read-only (qcow2 file mode 0444; on ZFS a zvol with `readonly=on` and one snapshot `@v<n>`) and is never changed after it exists. |
| Root | At **every start** the domain's root disk is thrown away and made again from the template's **current** version (qcow2: an overlay whose backing file is the version; ZFS: `zfs clone` of the snapshot). Whatever the guest wrote to its root is gone. |
| Home | A second disk, created once and kept across restarts. The template's OS has to mount the second disk where it wants its data (for example `/home`); Horcrux does not do that inside the guest. The home volume is **not** separately encrypted by Horcrux. |
| Template update | `update` adds a version and makes it current. A running domain keeps running on its old root and is shown as "update pending"; every domain uses the new version at its next start. |
| Disposable | Class `disposable`: no home volume. Stopping it, or the next start of the API after a crash, deletes the VM record, its disks, its sidecar files, its QEMU log and its signed record. |
| Vault | Class `vault`: no network device at all (see below). |
| Label | `trust` is one of red, orange, yellow, green, blue, black (a fixed palette, a label never carries a free-form colour) plus a text of 1 to 24 letters, digits, space, `_`, `-`. Colour is never the only signal: every view shows the text and the colour name. |
| Zone | A string, or `none`. A domain's single NIC is a tap on the host bridge `hxz-<zone>`. The bridges and the rules between them belong to the network and policy lanes of M2; **if the bridge does not exist the start is refused (409), never moved to another network.** |

Standard classes and their defaults: `work` blue/WORK zone work, `personal` green/PERSONAL, `vault` black/VAULT zone none, `untrusted` red/UNTRUSTED,
`disposable` orange/DISPOSABLE zone untrust, `custom` yellow/CUSTOM. Name, label and zone can be given at creation; the class cannot change later.

## The label cannot be forged by the guest

* The record (id, name, class, trust, text, zone, disposable, vsock CID) is stored in the node database and signed with HMAC-SHA256 under
  `<vm storage>/domains/label.key` (32 random bytes, mode 0600, created on first use; a file with another mode or size is refused, never replaced).
* A viewer gets the label only from `GET /api/domains/<id>/label`, which is built from the verified record. A record that fails verification is
  answered as a red `UNVERIFIED LABEL`, never with the stored colour or name; such a domain is not started and cannot be re-signed through the API.
* Guests reach the host only through their QEMU process, which runs as its own unprivileged account under seccomp ([VM-ISOLATION.md](VM-ISOLATION.md)), and the
  guest-tools channel. Neither can read or write the database or the key (tested as that account), and no code the guest talks to refers to the domain store
  (a source-scan test). A signature does not protect against root on the host: root can read the key.
* What the tests prove and do not prove: see "Verification".

## No network for a vault

A vault, and any domain whose zone is `none`, is held to this at four levels, each tested: creation refuses a zone for a vault; the stored VM config must
have no network card, no PCI or USB passthrough (the VM start path refuses otherwise, even when the stored config was edited behind the API); QEMU is started
with `-nic none`; and after QEMU is up the running command line is read from `/proc` (no `-netdev`, NIC device, `vfio-pci`, `usb-host` or TCP/UDP character device)
and QEMU is asked for its network cards (`query-rx-filter` must be empty), and the VM is killed if either finds anything.

## Start path

Domain VMs can only be started through `POST /api/domains/<id>/start` (the VM start path refuses a domain VM that holds no start ticket from the domain service),
because that call is what rebuilds the root. The VM routes `/api/vms/<id>` refuse start, delete and configuration changes of a domain's VM; stop, reboot and the
console keep working.

## API (RBAC area `/api/domains`)

| Route | Privilege |
|---|---|
| `GET /api/domains`, `GET /api/domains/<id>`, `GET /api/domains/<id>/label` | `VM.Audit` |
| `POST /api/domains` `{name, class, template, label?:{trust,text}, zone?, memory_mb?, cpus?, home_gb?}` | `VM.Allocate` on `/vms` |
| `POST /api/domains/<id>/start`, `/stop` | `VM.PowerMgmt` on `/vms/<id>` |
| `PUT /api/domains/<id>/label` `{trust, text}` | `VM.Config` on `/vms/<id>` |
| `DELETE /api/domains/<id>` | `VM.Allocate` on `/vms/<id>` |
| `GET/POST /api/domains/templates`, `POST /api/domains/templates/<name>/update` `{source_path}`, `GET/PUT /api/domains/settings` | `Sys.Modify` on `/` (reads: `VM.Audit`) |

`settings` chooses the store for NEW templates: `{"backend":"qcow2"}` (default) or `{"backend":"zfs","dataset":"rpool/horcrux"}` (templates under
`<dataset>/templates/<name>`, domains under `<dataset>/domains/<id>`). The source of a template must be an absolute path of a regular qcow2 or raw file without a
backing file or external data file.

CLI: `horcrux secure domain list | new NAME --class work --template T [--trust blue --text WORK --zone work] | start ID | stop ID | rm ID | label ID --trust T --text X | show-label ID`,
`horcrux secure domain template list | add NAME PATH | update NAME PATH`.

Other lanes read domains through `horcrux_vm::domain` (`list`, `events`, `label_for_viewer`).

## Verification

`horcrux-api/tests/domains_e2e.sh` (CI step in `ci.yml`) starts real QEMU (TCG) with real `qemu-img` in a privileged sibling container and checks, with the file system,
the database, `ip link`, `ps` and `getfacl` as evidence: root rebuilt at every start and home kept; template version files byte-identical after domains ran on them;
update applied at the next start; a disposable domain leaves no file, row, tap, process or ACL entry, also after a crash of the API and QEMU; the vault has no
`-netdev`/NIC on its command line and QEMU reports no network card, and a vault whose stored config was given a NIC is not started; a tampered record is shown
as unverified and not started; the VM's own account cannot read or write the key or the database; RBAC. The same
checks run on a real, file-backed ZFS pool (see "Not done yet" for what that proves); without ZFS the run prints `NOTICE zfs ... NOT proven` and CI fails instead.

Limits of that evidence, stated plainly: there is **no guest operating system** in the test, so a guest's writes to root and home are made with `qemu-io` on the
stopped images, and a "hostile guest" is its QEMU account, not code running inside a guest. QEMU runs under TCG inside a container, not on real hardware and not
on real KVM; the real-hardware behaviour of zvol permissions for the unprivileged QEMU account is not tested.

## Privileges this feature uses, and why

No new service, unit, capability, sudo rule or setuid file is added (`ci/privgate.py` finds nothing new). The domain code runs inside the existing root `horcrux-api`
and uses only what the per-guest QEMU isolation already uses:

| Privilege | Why | Limit |
|---|---|---|
| root file access to `<vm_storage>/domains` | create, chmod and delete template versions, roots and homes | directories are 0700, versions 0444; the key file is 0600 in a 0700 directory; the guest's QEMU account (uid >= 300000) cannot list or read them (tested) |
| `qemu-img`, and `zfs` when the ZFS store is chosen | overlay root, home volume, template snapshots, clones | argv only (no shell), dataset names validated, `-` and `@` refused first; the ZFS store is off unless chosen in settings |
| a tap on `hxz-<zone>` | the domain's NIC | only through the existing tap code owned by the VM's unprivileged account; no bridge is created here, and a missing bridge refuses the start |
| ACL grants on the images to the VM's account | QEMU runs unprivileged | the existing `isolation` grants, released by `isolation::forget` when the domain is removed |

## Init systems and restarts

`horcrux-api/tests/domains_init_e2e.sh` runs the repo's own service files (`horcrux-api.service`, `horcrux-api.initd`) in a Debian bookworm container whose PID 1 is
systemd, then openrc-init (CI runs both). With a disposable domain running, the service is restarted and then horcrux-api is killed with SIGKILL: nothing of the
disposable domain is left afterwards, persistent domains are still known, a running persistent domain is not touched by a service restart, and the vault still starts
with `-nic none`. A restart of the API therefore discards a running disposable domain (its QEMU is stopped and everything removed at start-up); that is by design.
This is Debian with each init, not a Gentoo stage3.

A host that has no domain records pays one atomic load and creates no key; `domain::init` does nothing until the first domain is created.

## Web page, viewer bar and what is not proven

* `/domains` in the web UI (Administration menu): create, start, stop, delete, change the label, add and update templates. The label is always a swatch plus its text
  plus the colour name, never colour alone; vault shows "no network device". `horcrux-api/horcrux-ui/e2e/domains_ui_e2e.py` (CI) checks light and dark at 1280 and 375 px
  width: contrast, no sideways scrolling, 44 px targets, request bodies.
* The Console viewer page draws a trust bar and frame from the signed record, server-side, outside the picture the guest sends; a record whose signature fails is
  shown as a red "UNVERIFIED LABEL". The test proves the host page content and that the guest has no file access to the key; no real guest drew on that picture.
* The `vsock_cid` of a domain is reserved and stored. On a host with the Occlumency role (or an active policy) QEMU gets a `vhost-vsock-pci` device with that CID **only** when the policy gives the domain a service to use (copy, file, link); other domains have no vsock device. See `OCCLUMENCY-POLICY.md`, "Connected to the domains".
* **Logs and names.** A disposable domain is not named by the user: whatever name is sent is replaced by a random `disposable-xxxxxx`. Since the real-world lane the
  random id, the random name and the tap name of a disposable domain are also registered with `horcrux_common::redact` at creation (and again in the sweep before
  removal), and every place that writes text replaces them with `disposable-domain`: the tracing console output, the audit log (memory and file) and the access log.
  The audit trail still says who created, started, stopped and deleted *a* disposable domain and when; it no longer holds which one. SQLite runs with
  `secure_delete=ON`, so deleted rows are overwritten, and after a disposable domain is removed the database is checkpointed (`wal_checkpoint(TRUNCATE)`) and
  vacuumed once per database file, so free pages and the write-ahead log keep no copy. The test (`domains_crypt_e2e.py`) reads the database file bytes, the WAL and
  the journal for the id and the name. Persistent domains keep the name the user chose. Not covered: systemd scope unit names (`horcrux-vm-<id>-qemu.scope`) in the
  journal of a systemd host; the real-host run measures this and `result.md` says what it found.

## Home encryption

The home volume of a domain can be encrypted at rest with QEMU's own LUKS layer (`format=luks`, key given as a `-object secret,file=` so it is never on a command
line), on both backends: a sparse `home.luks` file (qcow2 backend) or LUKS written into the zvol `<dataset>/domains/<id>/home` (ZFS backend). The root volume is
rebuilt from the template at every start and is not encrypted; it holds nothing of the user's.

Two modes, chosen when it is switched on:

* `host-key`: a random 256-bit key in a root-only file under `<domains dir>/keys/<id>.key`. It needs no person, so it is the only mode a server accepts, and the
  domain starts after any reboot exactly as before. It protects a pulled disk or a stolen backup of the pool, not an attacker with root on the running host
  (the key file is on the same machine). `GET /api/domains/:id/home-encryption` says whether the key directory itself sits on encrypted storage.
* `passphrase`: asked at every start (`start --passphrase-file F` or the `passphrase` field), nothing stored on the host; the key exists as a tmpfs file only during
  the start and is removed again. Allowed only on a desktop host (`HORCRUX_DESKTOP=1|0`, else an installed display manager). A server refuses it, because a person
  would be needed.

Boot rule: domains are only started through the domain API, never by the host at boot, so a missing or wrong key can never make a host hang or wait: the start
returns `409` at once with the reason.

**Losing the key.** Switching it on needs `acknowledge_key_loss=true` (CLI `--i-understand-losing-the-key-loses-the-data`); the refusal shows the full text first.
There is no recovery and no back door: without the key the home data is gone. Keep your own copy of the key (`GET .../home-encryption/key`, audited, for host-key)
or remember the passphrase. ZFS and other copy-on-write file systems keep old plaintext blocks in free space after the conversion; for that, encrypt the pool or
destroy and re-create the pool's free space if it matters.

**Converting an existing domain** (both directions, domain stopped): the data is copied into the new format, compared with `qemu-img compare`, and only then
committed (on ZFS the user property `horcrux:home-format` switches after verification). The domain record is the single source of truth and the volume of the
other format is removed by `reconcile_home`, which also runs at every start and in the sweep, so a power cut in the middle finishes or undoes the conversion
without losing the data. Disabling needs the key (passphrase) and leaves a plain volume.

**Space.** An encrypted volume cannot be sparse: zeros encrypt to bytes that look random, are written, and do not compress. An encrypted home therefore takes
its whole size on disk (plus 64 MiB for the LUKS header), and a conversion needs that much free space next to the old volume until the copy is verified. The
conversion looks at the free space first and refuses with the numbers when it is not there; before this check a copy that outgrew a small ZFS pool was found
only by the byte comparison afterwards (the comparison caught it, nothing was committed, but the message said only "differs").

## Not done yet

* Template replication between cluster nodes, adopting existing guests as domains (M3).
* The ZFS backend is proven by `domains_e2e.sh` on a real pool: the host's ZFS kernel module, a pool that is a file on the host with a name unique to the run
  (bind-mounted at the same path, because the kernel opens the file in the host's namespace), real `zfs clone`, `zfs snapshot` and `zfs destroy`. It covers the same
  claims as qcow2 (root thrown away, home kept, template update at the next start, disposable leaves no dataset, snapshot, device node, sidecar directory or other
  trace) and a crash in the middle of start (after the root clone), in the middle of stop (before and after the destroy) and in the start of a persistent domain.
  The crash is made by a `zfs` wrapper that stops before or after one subcommand while the test kills the API with SIGKILL. Limits: the container has no udev,
  so the test makes the `/dev/zvol/...` links itself; the userland (2.4.1) matches the kernel module only on rw-man-02, 03 and 06 (the other build hosts run 2.2.2:
  not tried); it is the host kernel's ZFS in a container, not a VM with its own kernel. Where a runner cannot do this, CI fails (`HX_REQUIRE_ZFS=1`); a run
  without that variable prints `NOTICE zfs ... NOT proven` and claims nothing.
  Real ZFS found three bugs the qcow2 run could not: a start could use the old device node of a destroyed root, `zfs destroy` could fail with "dataset is busy"
  right after QEMU exited (now retried), and the VM's sidecar directory under the sidecar root was left behind.
* Bridges per zone belong to the network lane; start is refused (409) while the zone's bridge is missing. On a host with the Occlumency role (or an active policy) start is also refused (409) while the policy's rules are not active in the kernel, and a running domain is stopped when its rules are lost. The name `net` cannot be used for a domain (it is the policy's name for the network VM).
* Real guest operating systems and real Horcrux hosts (`tools/domains-real/run-host.sh`, scenario `tools/vmtest/scenarios/domains_real_host.py`; run by hand on a KVM
  host, not in CI): the published weekly ISO is installed unattended with ZFS on root in KVM, booted, brought up to date with the normal update, the branch's
  `horcrux-api` is swapped in, and `horcrux-api/tests/domains_real_guest_e2e.py` runs on that host with nested-KVM Debian guests made from a template (start, work,
  template update at the next start, home kept, disposable leaves nothing, vault has no network seen from inside, encrypted home, conversion). The host is then
  rebooted to show it does not hang and its logs are searched for the names of disposable domains. Result (2026-12-29, rw-man-00b): OpenRC host and systemd host both
  pass with ZFS 2.4.4 (userland and module), kernel 6.18.71, QEMU 10.2.3. These hosts found two leaks the container run could not (libvirt printed
  "Domain not found ... domNNN" on stderr into the API log past the redaction; the scheduled vulnerability scanner wrote a record naming a disposable domain): both fixed
  (a domain's VM is never a scan target). Limits: an old image (2026-12-18) cannot be updated with a plain `emerge @world` (sqlite needs ICU headers the slimmed image lacks;
  a later plan has a slot conflict); on it only the product updater (`horcrux-autoupdate run`) is a supported path, see the result of the migrated-install run in the run notes.
  The old 2026-12-18 image was brought up to date with the product updater (`horcrux-autoupdate run`, update_cmd=autoupdate) and then passed the same suite and reboot check
  (a migrated installation; ZFS 2.4.4 after the update).
  Desktop guests (Debian + XFCE/LightDM): seen once in a hand-driven run on a real host (an active x11 session, the XFCE panel and desktop running, the X server answering a
  client, home kept over a template update), but the full run was killed by the lab host's memory limit before its log was saved, so it is **not proven** here.
  ZFS versions other than 2.4.x are not tried.

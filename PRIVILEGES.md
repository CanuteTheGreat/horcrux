# PRIVILEGES

Least privilege is the default here. Anything that runs as root, keeps broad
capabilities or a broad token must be named below, with the reason and what
limits it. CI (`ci/privgate.py`, workflow `privgate`) refuses a new or changed
unit, init script, ebuild, Dockerfile, compose file, sudo rule or workflow token
that is not named.

Line format (fields separated by `|`):

    - path-or-glob | justified | why it needs this | what limits it
    - path-or-glob | open      | why it is like this today | owner or lane

`justified` needs both a reason and a real limit. `open` is an existing gap, listed
honestly, not approved; it never covers a file added later or a new kind of
privilege on an existing file. Audit of 2026-12-22 (lane least-privilege-20261222).

## Entries

- .forgejo/workflows/build-iso.yaml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/bump-horcrux-bin.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/ci.yml | open | job container is privileged / mounts the runtime socket / host namespace; no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/console-android.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/console-desktop-macos.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/console-desktop-release.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/console-desktop-win-e2e.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/console-desktop.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/coverage-check.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/deploy-site.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/docs.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/gaming-handoff-e2e.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/gaming-wizard-e2e.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/guest-power.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/guest-tools.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/ha-failover.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/host-watchdog.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/hx-console-cluster.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/hx-console-e2e.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/hx-console-guest-e2e.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/incus-vm-console.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/ios-app.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/iso-guard.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/live-iso-gnome-light-openrc-x86_64.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/live-iso-gnome-light-systemd-x86_64.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/live-iso-kde-openrc-x86_64.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/live-iso-kde-systemd-x86_64.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/live-iso-nightly.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/live-iso-server-openrc-aarch64.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/live-iso-server-openrc-x86_64.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/live-iso-server-systemd-aarch64.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/live-iso-server-systemd-x86_64.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/live-iso-xfce-openrc-x86_64.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/mgmt-redundancy.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/mutation.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/netinstall-stub.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/nightly-depth.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/nightly-realistic-test.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/nightly-stress-test.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/occlumency-nested.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/overlay-sync.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/release.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/san-multipath.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/update-check.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/upgrade-path-nightly.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/vm-migration.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- .forgejo/workflows/vmtest.yml | open | no top-level permissions: block (default token scope) (existing, not yet narrowed) | lane: least-privilege-20261222
- ci/phone-lane/systemd/hx-phone-lane.service | justified | a systemd --user unit (install.sh copies it to ~/.config/systemd/user of the lane host's ordinary account, `User=` does not exist for user units): it only starts the lane's tick, which drives one test phone behind its lock and builds on the build host | it runs as that unprivileged account, never as system root: no capabilities, no sudo, no system service; it can only touch that account's files and the phone's adb (the lock script and a firewall that is never hand-edited stay package-managed)
- ci/phone-lane/systemd/phone-lane@.service | justified | a systemd --user unit (install.sh copies it to ~/.config/systemd/user of the lane host's ordinary account, `User=` does not exist for user units): it only starts the lane's tick for one app (SSHerpa, ETPhoneHome or JustTheTip), which drives one test phone behind its lock and builds on the build host | it runs as that unprivileged account, never as system root: no capabilities, no sudo, no system service; it can only touch that account's files and the phone's adb (the lock script and a firewall that is never hand-edited stay package-managed)
- deploy/openrc/horcrux | open | OpenRC service runs as root (command_user=root) (existing, not yet narrowed) | lane: least-privilege-20261222
- deploy/openrc/horcrux-guests | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- deploy/openrc/horcrux-ha-fence | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- deploy/openrc/horcrux-monitoring | open | OpenRC service runs as root (command_user=root) (existing, not yet narrowed) | lane: least-privilege-20261222
- deploy/systemd/horcrux-api.service | open | broad capabilities: CAP_DAC_OVERRIDE,CAP_SYS_ADMIN,CAP_SYS_PTRACE (existing, not yet narrowed) | lane: least-privilege-20261222
- deploy/systemd/horcrux-guests.service | open | systemd service runs as root (root) (existing, not yet narrowed) | lane: least-privilege-20261222
- deploy/systemd/horcrux-ha-fence.service | open | systemd service runs as root (root) (existing, not yet narrowed) | lane: least-privilege-20261222
- deploy/systemd/horcrux-monitoring.service | open | systemd service runs as root (root) (existing, not yet narrowed) | lane: least-privilege-20261222
- deploy/systemd/horcrux.service | open | systemd service runs as root (root) (existing, not yet narrowed) | lane: least-privilege-20261222
- docker-compose.yml | open | compose service is privileged (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-admin/rustinion-agent/files/rustinion.initd | open | OpenRC service runs as root (command_user=root) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-admin/rustinion-agent/files/rustinion.service | open | systemd service runs as root (root) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-emulation/horcrux-bin/files/horcrux-api.service | open | systemd service runs as root (root) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-emulation/horcrux-bin/files/horcrux-guests.service | open | systemd service runs as root (root) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-emulation/horcrux-bin/files/horcrux-ha-fence.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-emulation/horcrux-bin/files/horcrux-ha-fence.service | open | systemd service runs as root (root) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-emulation/horcrux/files/horcrux-api.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-emulation/horcrux/files/horcrux-api.service | open | systemd service runs as root (root) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-emulation/horcrux/files/horcrux-guests.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-emulation/horcrux/files/horcrux-guests.service | open | systemd service runs as root (root) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-emulation/qemu/files/qemu-binfmt.initd.head | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-emulation/qemu/qemu-11.2.0-r100.ebuild | open | ebuild installs a setuid/setgid file; ebuild sets file capabilities (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-misc/awccd/files/awccd.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-misc/awccd/files/awccd.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-misc/horcrux-test-machine/files/horcrux-test-klog.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-misc/horcrux-test-machine/files/horcrux-test-klog.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-misc/horcrux-test-machine/files/horcrux-test-netwatch.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-misc/horcrux-test-machine/files/horcrux-test-netwatch.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-misc/horcrux-test-machine/files/horcrux-test-power.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-misc/horcrux-test-machine/files/horcrux-test-power.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-misc/horcrux-test-machine/files/horcrux-test-watchdog.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/app-misc/horcrux-test-machine/files/horcrux-test-watchdog.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/net-misc/ctg-ssh-ca/files/ctg-ssh-ca-renew.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/net-misc/horcrux-time/files/horcrux-timesync.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/net-misc/horcrux-time/files/horcrux-timesync.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-measured/files/horcrux-measured-unlock.initd | justified[root] | opens the TPM-sealed vault dataset at boot: the dataset is mounted (mount(2): CAP_SYS_ADMIN) and its key loaded with zfs; OpenRC cannot run a one-shot start() under another account or cut a root service's capabilities itself | the script runs only /usr/libexec/horcrux-measured/run, which starts the program with HORCRUX_MEASURED_HARDEN=1: the program itself (crates/horcrux-measured/src/harden.rs, no external setpriv, which the old installs do not have) sets no_new_privs, cuts the capability bounding set to CAP_SYS_ADMIN alone (no DAC_OVERRIDE: the TPM is opened as group tss), clears inheritable and ambient capabilities, sets the groups to root and tss, checks the result in /proc/self/status, and refuses to run when any of that fails; does nothing unless `horcrux measured seal enable` was run by the owner; tested in the nested old install (tools/vmtest/scenarios/occlumency_measured.py)
- gentoo/sys-apps/horcrux-measured/files/horcrux-measured-unlock.service | justified[root,caps] | the same job under systemd: mounting the vault dataset needs CAP_SYS_ADMIN (the only capability kept) | CapabilityBoundingSet=CAP_SYS_ADMIN (all others dropped, so no CAP_DAC_OVERRIDE), NoNewPrivileges, SupplementaryGroups=tss for the TPM device, kernel module/log/tunable/cgroup/clock protection, AF_UNIX only, no realtime, no SUID/SGID, native syscalls only; no mount-namespace options because they would hide the vault from the host; does nothing unless sealing was enabled by the owner
- gentoo/sys-apps/horcrux-netvm/files/horcrux-netvm.initd | justified | the supervisor of the net service VM creates the zone bridges and the VM's taps and loads two nftables tables (root or CAP_NET_ADMIN) and starts QEMU through the unprivileged launcher, which must switch to the VM's own uid | it does nothing on a host with no /etc/horcrux/occlumency/netvm.toml and is never enabled by the package; QEMU itself runs as a per-VM uid with an empty capability set under seccomp (vm::isolation); the host has no network so the supervisor has no network exposure; its only listener is vsock 4040, which accepts only the net VM's CID
- gentoo/sys-apps/horcrux-netvm/files/horcrux-netvm.service | justified | same job as the OpenRC script. CAP_NET_ADMIN: bridges, taps, nftables. CAP_SETUID and CAP_SETGID: the launcher drops QEMU to the VM's own account. CAP_DAC_OVERRIDE and CAP_FOWNER: it sets POSIX ACLs for that account on exactly the files, devices and sockets the QEMU command line names (they belong to root or to other VMs' accounts). CAP_SETPCAP: the launcher empties the child's capability sets. CAP_SYS_RESOURCE: the memlock limit for a VFIO guest. CAP_KILL: ends a hung net VM | the bounding set names only these; no CAP_SYS_ADMIN, CAP_SYS_MODULE, CAP_SYS_PTRACE or CAP_SYS_RAWIO; AF_UNIX, AF_NETLINK and AF_VSOCK sockets only (no IP socket at all); ProtectKernelModules, PrivateTmp, ProtectHome; ConditionPathExists on netvm.toml keeps it inert on a host that did not choose the role
- gentoo/sys-apps/horcrux-svcvm/files/horcrux-svcvm.initd | justified | the supervisor of the USB VM and the audio VM starts QEMU through the unprivileged launcher, which must switch to each VM's own uid and hand it the VFIO group of the claimed controller (root or CAP_SETUID/CAP_DAC_OVERRIDE) | it does nothing on a host with no /etc/horcrux/occlumency/svcvm.toml and is never enabled by the package, so a host that updates to it changes nothing; QEMU itself runs as a per-VM uid with an empty capability set under seccomp (vm::isolation); the supervisor has no network capability and its only listener is vsock, which accepts only the VMs' and the domains' CIDs
- gentoo/sys-apps/horcrux-svcvm/files/horcrux-svcvm.service | justified | same job as the OpenRC script. CAP_SETUID and CAP_SETGID: the launcher drops QEMU to the VM's own account. CAP_DAC_OVERRIDE and CAP_FOWNER: it sets POSIX ACLs for that account on exactly the files and devices the QEMU command line names (they belong to root). CAP_SETPCAP: the launcher empties the child's capability sets. CAP_SYS_RESOURCE: the memlock limit for a VFIO guest. CAP_KILL: ends a hung VM | the bounding set names only these; no CAP_NET_ADMIN, CAP_SYS_ADMIN, CAP_SYS_MODULE, CAP_SYS_PTRACE or CAP_SYS_RAWIO; AF_UNIX and AF_VSOCK sockets only (no IP socket at all); ProtectKernelModules, PrivateTmp, ProtectHome; ConditionPathExists on svcvm.toml keeps it inert on a host that did not choose the role
- gentoo/sys-apps/horcrux-autoupdate/files/horcrux-autoupdate.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-backup/files/ctg-restic-backup.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-backup/files/ctg-restic-check.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-backup/files/ctg-restic-prune.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-be/files/horcrux-be-good.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-core/files/horcrux-watchdog.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-core/files/horcrux-watchdog.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-firstboot/files/horcrux-firstboot.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-firstboot/files/horcrux-firstboot.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-firstboot/files/horcrux-podman-restart.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-idle-gate/files/horcrux-idle-gate.sudoers | open | sudo rule: passwordless command(s) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-idle-gate/files/horcrux-idle-guard.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-idle-gate/files/horcrux-idle-guard.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-idle-gate/horcrux-idle-gate-1.ebuild | open | ebuild installs a sudo rule (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-netguard/files/horcrux-netguard.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-netguard/files/horcrux-netguard.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-netinstall/files/horcrux-netinstall-proxydhcp.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-netinstall/files/horcrux-netinstall-proxydhcp.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-netinstall/files/horcrux-netinstall.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-netinstall/files/horcrux-netinstall.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-occlumency-policy/files/horcrux-occlumency-policy.initd | justified | the OpenRC service runs `horcrux policy reapply` as root at boot: loading an nftables ruleset (netlink, CAP_NET_ADMIN) and writing /var/lib/horcrux/occlumency and /var/log/horcrux are root-only | one short command that exits at once and does nothing unless role.toml says occlumency; it reads only the policy file and the domain list, runs no guest data, and `stop` does not remove the rules
- gentoo/sys-apps/horcrux-occlumency-policy/files/horcrux-occlumency-policy.service | justified[root] | the systemd service loads an nftables ruleset at boot (netlink needs CAP_NET_ADMIN) and writes its own state and audit log, which are root-owned on purpose (a tamper-evident log) | oneshot; CapabilityBoundingSet=CAP_NET_ADMIN only, NoNewPrivileges, ProtectSystem=strict with two writable paths, AF_NETLINK/AF_UNIX only, no devices, no namespaces, no W+X memory
- gentoo/sys-apps/horcrux-occlumency/files/horcrux-handover.service | justified[root,caps] | gives the host's network card back to its driver when nobody confirmed a hand-over in time: that writes the PCI driver files in /sys (unbind, driver_override, drivers_probe: root-only files, so CAP_DAC_OVERRIDE) and moves the claim list in /etc/horcrux/occlumency; it also stops the net VM (CAP_KILL for its supervisor). It only asks whether a give-back is due and then starts horcrux-handover-revert.service, which does the work; it does not move the card itself, change addresses or routes, or load anything | starts only while /var/lib/horcrux/migrate/handover.json exists (armed, with a deadline of at least 60 s) and ends when the state is no longer pending; CapabilityBoundingSet is CAP_DAC_OVERRIDE and CAP_KILL only, no ambient capabilities, NoNewPrivileges, ProtectSystem=strict with writable /sys/bus/pci, /etc/horcrux/occlumency and /var/lib/horcrux/migrate, no network (AF_UNIX only), no devices, no namespaces, no W+X memory, seccomp @system-service without @privileged and @resources; it reads no input from anyone: the only inputs are its own state file and the clock. It is a plain sh script, so no second program runs in it
- gentoo/sys-apps/horcrux-occlumency/files/horcrux-handover-revert.service | justified[root] | gives the network card back to the host NOW: re-probes the PCI card (root-only sysfs files), stops the net VM, removes the address on the admin bridge and restarts the host's network service, which needs the full root rights that the sandboxed watcher unit does not have | oneshot; started only by the watcher when the state file says a hand-over is overdue, or by the boot service's check; it runs `horcrux-handover check`, which does nothing unless the state is moving/pending and due (or the boot menu entry "no network VM" is on); no input except the state file and the clock; no network listener, no data processed
- gentoo/sys-apps/horcrux-occlumency/files/horcrux-handover.initd | justified[root] | the same watcher on OpenRC; OpenRC cannot cut the capabilities of a root daemon (its `capabilities` option only adds ambient ones for a non-root user) and the unit's sandbox has no OpenRC equivalent | no_new_privs=yes, umask 077, start_pre refuses to start without the state file, runs only while a hand-over is pending, same script and same files as the systemd unit; narrowing needs a dedicated user with ambient CAP_DAC_OVERRIDE (open item: lane migrate-part2)
- gentoo/sys-apps/horcrux-occlumency/files/horcrux-occlumency.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/horcrux-occlumency/files/horcrux-occlumency.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/t2fanrd/files/t2fanrd.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/t2fanrd/files/t2fanrd.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/tiny-dfr/files/tiny-dfr.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-apps/tiny-dfr/files/tiny-dfr.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-cluster/ceph/ceph-21.2.0.ebuild | open | ebuild installs a sudo rule (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-cluster/ceph/files/ceph-mds_at.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-cluster/ceph/files/ceph-mds_at.service.conf | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-cluster/ceph/files/ceph-osd_at.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-cluster/ceph/files/ceph-osd_at.service.conf | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-cluster/ceph/files/rbdmap.initd-r1 | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-cluster/ceph/files/rbdmap.initd-r2 | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-kernel/horcrux-t2-config/files/horcrux-touchbar.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/sys-kernel/horcrux-t2-config/files/horcrux-touchbar.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/t2/live/Dockerfile | open | container image runs as root (no USER in final stage) (existing, not yet narrowed) | lane: least-privilege-20261222
- gentoo/t2/live/overlay/etc/init.d/hogshead-live | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- packaging/linux/horcrux-guest-agent.initd | open | OpenRC service runs as root (no command_user) (existing, not yet narrowed) | lane: least-privilege-20261222
- packaging/linux/horcrux-guest-agent.service | open | systemd service runs as root (no User=) (existing, not yet narrowed) | lane: least-privilege-20261222
- site/Dockerfile | open | container image runs as root (no USER in final stage) (existing, not yet narrowed) | lane: least-privilege-20261222
- tools/lending-bench/Dockerfile | open | container image runs as root (no USER in final stage) (existing, not yet narrowed) | lane: least-privilege-20261222
- tools/netinstall-stub/Dockerfile | open | container image runs as root (no USER in final stage) (existing, not yet narrowed) | lane: least-privilege-20261222

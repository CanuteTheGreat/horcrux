# VM isolation

Every QEMU process Horcrux starts runs as an unprivileged account of its own
under a seccomp filter, so a flaw in QEMU or in a device model gives the
attacker that one VM's files and nothing of the host.

## What a started VM gets

- A numeric account per VM (uid/gid from 300000, never in `/etc/passwd`),
  recorded in `<sidecar dir>/.isolation/`. The same VM always gets the same one.
- `setpriv --reuid --regid --clear-groups --no-new-privs`, an empty capability
  and bounding set, and `-sandbox on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny`.
- Access only to what its command line names: each disk and its qcow2 backing
  chain, UEFI variables, TPM socket, ISO, and `/dev/kvm`, `/dev/vhost-*`,
  `/dev/vfio/N` as needed. This is done with POSIX ACLs for that account on
  exactly those paths (plus `x` on the directories above them). Files a VM may
  write are also closed to "other". The grants are listed in
  `<sidecar dir>/.isolation/grants/<vm>.json` and removed when the VM stops.
- Sockets QEMU would create (QMP, serial, guest agent, console) are created by
  the manager and passed in as descriptors, so they appear at the same paths.
- Tap devices are created with the VM's account as owner.
- Save and restore pass an open file descriptor to QEMU (`fd:` URIs) instead
  of letting QEMU run `cat`; live migration is unchanged (it is TCP).

`GET /api/vms/{id}/isolation` reports `isolated`, the `uid`, the sandbox
string and, for a VM that is not isolated, the reason.

## When a VM stays as it was

Anything the sandbox or an unprivileged account cannot do is detected before
the start. The VM then starts the old way (root, no sandbox), the reason is
recorded and shown by the endpoint above, and the start never fails because of
it. Today that covers: Ceph/RBD disks, `json:` block definitions, 9p/virtfs/
fsdev shares, `-netdev bridge` (setuid helper), host serial/tty/pty/pipe
character devices, VNC/SPICE on a socket QEMU creates, s390 vfio-ap/ccw and
platform passthrough, tap devices with a script, USB host devices selected by
port or class, the `sandbox` namespace mode, and filesystems without ACL
support. A running VM is never changed: it moves over at its next full start.

`HORCRUX_VM_ISOLATION=off` turns the whole thing off on a node.

## Mixed-version clusters

Live migration between nodes with and without this change keeps working: the
wire format is QEMU's own, and the receiving side decides how its QEMU runs.

## What still runs as root

- `horcrux-api` itself, including the VNC/SPICE/serial relays and the console
  websocket handlers. These now have message-size, rate and ticket limits
  (single-use tickets, a cap on open tickets, size caps on every websocket) but
  still run in the manager process.
- The guest-tools channel parser (`horcrux-guest-proto`) runs in the manager
  (per-kind payload caps, entry counts and a fuzz target for each decoder).
- Moving the relays and parsers into an unprivileged helper process is not done.

## Not covered by an automated test here

ZFS volumes, NFS and Ceph storage, hugepages, PCI/VFIO passthrough, SR-IOV and
USB passthrough need hardware or services a CI container does not have. The code
grants access to the devices and files those setups name, and falls back with a
reason when it cannot; it has only been exercised with loop devices, files and
tap devices.

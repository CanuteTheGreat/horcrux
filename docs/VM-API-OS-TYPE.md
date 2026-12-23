# OS type at VM creation

`POST /api/vms` takes an optional `os_type` next to the usual VM config:

| `os_type` | machine | firmware | TPM | disk bus | NIC | more |
|---|---|---|---|---|---|---|
| `linux` | q35 | as sent | as sent | virtio | virtio | guest agent, balloon |
| `windows11` | q35 | UEFI + Secure Boot | TPM 2.0 (CRB) | **SATA** | **Intel e1000e** | CPU `max`, Hyper-V enlightenments, guest agent, virtio-win disc |
| `windows_server` | q35 | UEFI | as sent | SATA | e1000e | like `windows11`, no TPM/Secure Boot |
| `other` (or no `os_type`) | nothing is changed, used as sent | | | | | |

Windows install media has no virtio drivers, so a Windows VM gets a SATA disk and an
e1000e card that Windows Setup knows: a default install sees its disk and its network.
The virtio-win driver disc (a file named `virtio-win*.iso` in the ISO library) is attached
as an extra CD-ROM (`attach_drivers: false` leaves it out) to move to virtio later.
Without the disc in the library the VM is still created; `GET /api/vms/os-types` says so.

The preset replaces only the generic default (a virtio disk or card). A disk bus or NIC model
that the request names (scsi, nvme, ide, rtl8139, ...) is kept as sent, for every OS type.

For x86 QEMU VMs the types other than `other` also set hot-plug limits when unset
(`hardware.adv`: `max_cpus` 16, `max_memory_mb` 4x memory (at least 16 GiB), `hotplug_slots` 8),
so memory, CPUs, disks and cards can be added while the VM runs (see VM-API-PENDING.md).

Minimums are checked up front with an answer that says what to do:
Windows 11 needs 4096 MB and a 64 GB disk, Windows Server 2048 MB and 32 GB
(400 "...raise memory, or choose OS type \"Other\"..."). A host without OVMF or swtpm
refuses a type that needs them and names the package.

The chosen type is stored as `hardware.os_type`. Only x86-64 QEMU VMs are changed; the
field is accepted for others and stored.

## `GET /api/vms/os-types`

```json
{ "types": [ { "id": "windows11", "label": "Windows 11", "summary": "...", "windows": true,
               "min_memory_mb": 4096, "min_disk_gb": 64, "drivers_disc": true }, ... ],
  "drivers_iso": "/var/lib/horcrux/images/virtio-win.iso",
  "drivers_hint": "Add virtio-win.iso to the ISO library ..." }
```

## UI

Create VM has an "Operating system" select (QEMU, x86-64). It shows what the type sets, raises
memory and disk to the OS minimum, and says whether the driver disc will be attached.

## Test

`horcrux-api/tests/win_install_e2e.sh` installs Windows 11 from `os_type: windows11` alone
(unattended, no driver paths in the answer file) and checks that Windows reports a SATA disk and an
e1000e card that is Up and has a DHCP lease (screenshots from QMP `screendump`).

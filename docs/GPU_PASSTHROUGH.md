# GPU Passthrough Guide

> **Status (2026-12-22).** PCI passthrough is partial and has been tested in VMs only, not on real GPU hardware: saving a VM needs the device to be bound to `vfio-pci` already, the IOMMU is off by default on the test ISO, and there are no cluster-wide PCI mappings. The vGPU / mediated-device routes exist (NVIDIA vGPU, Intel GVT-g, AMD MxGPU are named below as the intended targets) but returned an empty type list on the audit machine and are untested on a capable GPU; there is no NVIDIA vGPU driver helper. Source: the function audit of 2026-12-22.

Horcrux has PCI passthrough for GPUs and routes for mediated-device (vGPU) types.

## Table of Contents

- [Overview](#overview)
- [Prerequisites](#prerequisites)
- [PCI Passthrough](#pci-passthrough)
- [Gaming VMs](#gaming-vms-windows-with-a-whole-gpu)
- [vGPU / mediated devices](#vgpu--mediated-devices-nvidia-vgpu-intel-gvt-g-amd-mxgpu)
- [API Reference](#api-reference)
- [Troubleshooting](#troubleshooting)

## Overview

GPU passthrough allows VMs to have direct access to physical GPU hardware for:
- High-performance graphics workloads
- Machine learning and AI training
- Video encoding/transcoding
- Gaming and VDI
- CAD/CAM applications

Targeted GPU virtualization technologies (only PCI passthrough is partly working, see the status above):

| Technology | Vendor | VMs per GPU | Live Migration |
|------------|--------|-------------|----------------|
| PCI Passthrough | All | 1 | No |
| NVIDIA vGPU (mdev) | NVIDIA | Multiple | No |
| AMD MxGPU (mdev) | AMD | Multiple | No |
| Intel GVT-g (mdev) | Intel | Up to 7 | No |

## Prerequisites

### Hardware Requirements

1. **CPU with IOMMU support**:
   - Intel: VT-d (Virtualization Technology for Directed I/O)
   - AMD: AMD-Vi (IOMMU)

2. **GPU Requirements**:
   - PCI Passthrough: Any PCIe GPU
   - NVIDIA vGPU: NVIDIA GRID/Tesla GPU with vGPU license
   - AMD MxGPU: AMD SR-IOV capable GPU
   - Intel GVT-g: 5th generation (Broadwell) or newer Intel integrated GPU

### BIOS/UEFI Configuration

Enable the following in BIOS:
- Intel VT-d or AMD-Vi (IOMMU)
- Above 4G Decoding (for GPUs >4GB VRAM)
- SR-IOV (for MxGPU)

### Kernel Parameters

Add to `/etc/default/grub`:

```bash
# For Intel
GRUB_CMDLINE_LINUX_DEFAULT="intel_iommu=on iommu=pt"

# For AMD
GRUB_CMDLINE_LINUX_DEFAULT="amd_iommu=on iommu=pt"
```

Update GRUB and reboot:

```bash
sudo grub-mkconfig -o /boot/grub/grub.cfg
sudo reboot
```

### VFIO Modules

Ensure VFIO modules are loaded:

```bash
# Add to /etc/modules-load.d/vfio.conf
vfio
vfio_iommu_type1
vfio_pci
vfio_virqfd
```

## PCI Passthrough

### 1. Discover Available GPUs

```bash
# Via CLI
horcrux gpu list

# Via API
curl https://localhost/api/gpu/devices
```

Response:
```json
[
  {
    "pci_address": "0000:01:00.0",
    "vendor_id": "10de",
    "device_id": "1b80",
    "vendor_name": "NVIDIA Corporation",
    "device_name": "GP104 [GeForce GTX 1080]",
    "driver": "nvidia",
    "iommu_group": "1",
    "in_use": false
  }
]
```

### 2. Check IOMMU Status

```bash
# Via API
curl https://localhost/api/gpu/iommu-status
```

Response:
```json
{
  "enabled": true,
  "message": "IOMMU is enabled and ready for GPU passthrough"
}
```

### 3. Bind GPU to VFIO Driver

```bash
# Via API
curl -X POST https://localhost/api/gpu/devices/0000:01:00.0/bind-vfio
```

Any PCI device can be passed through (NICs, HBAs, NVMe, USB controllers, SR-IOV
virtual functions), not only GPUs. **Infrastructure > GPU / PCI Passthrough**
(`/gpu`) lists every PCI device with its class, driver and IOMMU group, shows which
VM uses it, and binds / releases it (`driver_override` + `vfio-pci`, so identical
sibling cards keep their host driver). The page warns when other non-bridge
devices of the IOMMU group are still on a host driver (the group is only passable
when all of them are on vfio-pci). On a VM, **Hardware > Host PCI devices** picks
from the vfio-bound devices and unused mediated devices, or takes an address.

```bash
curl .../api/gpu/pci/status                       # IOMMU / vfio-pci / mdev support
curl .../api/gpu/pci/devices                      # every device, group, blockers, vms
curl -X POST .../api/gpu/pci/devices/0000:41:00.0/bind-vfio
curl -X POST .../api/gpu/pci/devices/0000:41:00.0/unbind-vfio   # 409 while a VM lists it
```

### Migration, save state and HA

A VM with host PCI / mediated devices owns hardware of one host:

- **Live migration is refused** (409, with the reason) for a running VM; stop it and
  migrate offline. The target needs the same device bound to vfio-pci to start it
  (the start check says what is missing).
- **Drain / rebalance** report such a running VM as not movable (its state cannot be
  saved either, so the host shutdown action falls back to a clean shutdown).
- **Save state** is refused for it (`can_save: false` with the reason in
  Infrastructure > Guest Power).
- **HA recovery** only starts it on a node where every device exists and is bound to
  vfio-pci (an mdev UUID only exists on the node that created it); otherwise the
  recovery fails with that reason, is recorded as an HA event and retried on the
  next candidate. Bind the same-address device on the standby nodes (or use
  identical hardware) for HA to work.

### 4. Give the device to a VM

The device goes into the VM's hardware (`hostpci`), while the VM is stopped
or when it is created. A PCI address needs the device bound to `vfio-pci`
(step 3) and an IOMMU group; Horcrux checks both when you save and again when
the VM starts, and says which one is missing.

```bash
curl -X PUT https://localhost/api/vms/vm-100/config \
  -H "Content-Type: application/json" \
  -d '{"hardware": {"hostpci": [
        {"device": "0000:01:00.0", "primary_gpu": true},
        {"device": "0000:01:00.1"}]}}'
```

QEMU gets `-device vfio-pci,host=0000:01:00.0,id=hostpci0,x-vga=on`. Pass the
GPU's audio function (and every other device of its IOMMU group, step 5) too.
At most 8 devices per VM, at most one `primary_gpu`; clones don't inherit
devices (a device belongs to one guest). A VM with passthrough devices can't
be live-migrated.

### 5. Check IOMMU Group Devices

Some GPUs have multiple functions (GPU, Audio, USB) in the same IOMMU group. All devices must be passed through together:

```bash
curl https://localhost/api/gpu/devices/0000:01:00.0/iommu-group
```

Response:
```json
[
  {
    "pci_address": "0000:01:00.0",
    "device_name": "GP104 [GeForce GTX 1080]"
  },
  {
    "pci_address": "0000:01:00.1",
    "device_name": "GP104 High Definition Audio Controller"
  }
]
```

## Gaming VMs (Windows with a whole GPU)

Design and limits: [design/gaming-vm.md](design/gaming-vm.md).

1. Check the host: **Infrastructure > GPU Passthrough > Gaming VM readiness**
   (`GET /api/gpu/pci/gaming-check`). Each GPU gets a verdict: *Ready*,
   *Usable, see notes* (known issues, programs holding it), *Host's only screen*
   (single-GPU passthrough) or *Not usable*. Keep the integrated GPU for the
   host desktop and give the discrete GPU to the VM.
2. Click **New Gaming VM** (Virtual Machines, or the readiness check): pick
   the GPU, size the VM, pick or download the Windows 11 and virtio-win ISOs,
   set the Windows account, list the games you plan to play (blocked ones are
   named before anything is created), *Check plan*, then *Create*. Windows
   installs by itself (about 30-60 minutes) with Secure Boot, TPM 2.0 and VBS;
   the one-time answer disc with your password is deleted once Windows is
   installed. API: `POST /api/vms/gaming` (`dry_run: true` for the plan only).
   Or by hand: create a Windows 11 VM (q35, UEFI with Secure Boot, TPM 2.0,
   virtio disk and network) and on its Hardware page add the GPU with **hand over at start**
   (`hardware.hostpci[].managed: true`). Horcrux moves the GPU and the other
   functions of its IOMMU group (its HDMI audio) to `vfio-pci` when the VM
   starts and gives them back to their host drivers when the VM is shut down,
   also when Windows powers itself off. It refuses, naming the programs, while
   something on the host still uses the GPU.
3. Tuning in the VM's advanced settings:

   ```json
   "adv": {
     "hyperv": true,
     "cpu_pinning": {"vcpus": "auto"},
     "hugepages": {"size_kb": 2048},
     "evdev": [{"path": "/dev/input/by-id/usb-...-event-kbd", "grab_all": true},
               {"path": "/dev/input/by-id/usb-...-event-mouse"}]
   }
   ```

   `auto` pinning uses the performance cores of a hybrid Intel CPU (never
   E-cores) and puts QEMU's own threads on the remaining CPUs. Huge pages are
   set aside at start and given back at stop. Press both Ctrl keys to switch an
   evdev keyboard/mouse between host and guest.
4. Stop a GPU VM with **Shut down** (Windows shuts down cleanly). A hard Stop can
   leave some GPUs (NVIDIA RTX 50 series) unable to reset until the host is
   powered off.

Node settings (`[passthrough]` in `/etc/horcrux/config.toml`, all optional):

```toml
[passthrough]
hyperv_enlightenments = ["hv-relaxed", "hv-vapic", "hv-spinlocks=0x1fff", "hv-vpindex", "hv-runtime",
  "hv-synic", "hv-stimer", "hv-stimer-direct", "hv-reset", "hv-frequencies", "hv-reenlightenment",
  "hv-tlbflush", "hv-ipi", "hv-time"]
hyperv_cpu_model = "host"
handoff_stop_services = ["nvidia-persistenced"]   # stopped during the hand-off, started again after
handoff_refuse_when_held = true
handoff_timeout_secs = 20
hugepages_release_on_stop = true
quirks_files = ["/usr/share/horcrux/gpu-quirks.toml", "/etc/horcrux/gpu-quirks.toml"]
# single-GPU passthrough (allow_display_loss): the desktop is stopped while the VM runs
handoff_display_services = ["display-manager"]
handoff_unbind_consoles = true
handoff_display_release_secs = 15
gaming_compat_files = ["/usr/share/horcrux/gaming-compat.toml", "/etc/horcrux/gaming-compat.toml"]
```

The wizard's own defaults (memory, disk, SMBIOS strings, Windows language and
time zone, download links, ...) are on the wizard page under *Wizard settings*
(`GET/PUT /api/vms/gaming/settings`).

Anti-cheat: Horcrux does not hide the hypervisor. Games whose anti-cheat
refuses VMs (Valorant, League of Legends, Call of Duty, Battlefield 6, ARC
Raiders, BattlEye titles such as Rainbow Six Siege, PUBG and Tarkov) will not run
in the VM unless their publishers allow it; several of them run on the Horcrux
host itself through Steam/Proton. The per-game table is shown in the wizard
(`GET /api/vms/gaming/compat`); add or correct rows in
`/etc/horcrux/gaming-compat.toml`.

## vGPU / mediated devices (NVIDIA vGPU, Intel GVT-g, AMD MxGPU)

These all work through the kernel's mediated device (mdev) framework: the host
driver exposes **types** (profiles) per GPU, you create an mdev of a type, and
a VM uses it like a PCI device. Horcrux reads and writes
`/sys/class/mdev_bus` and `/sys/bus/mdev/devices` directly; the vendor driver
(NVIDIA vGPU manager with its licence, `i915` with `kvmgt`, AMD's GIM) must
already be installed and loaded - Horcrux does not install drivers.

```bash
# what the host can create (parent GPU, type id, name, free instances)
curl https://localhost/api/gpu/mdev/types

# create one (uuid is generated unless you pass "uuid")
curl -X POST https://localhost/api/gpu/mdev/devices \
  -H "Content-Type: application/json" \
  -d '{"parent": "0000:00:02.0", "type": "i915-GVTg_V5_4"}'
# -> {"uuid": "6b1f3a6e-...", "parent": "0000:00:02.0", "mdev_type": "i915-GVTg_V5_4"}

# give it to a VM (hostpci accepts the mdev UUID)
curl -X PUT https://localhost/api/vms/vm-100/config \
  -H "Content-Type: application/json" \
  -d '{"hardware": {"hostpci": [{"device": "6b1f3a6e-5d0b-4b5f-9f61-0123456789ab"}]}}'

# list (shows the VM using each one) and remove
curl https://localhost/api/gpu/mdev/devices
curl -X DELETE https://localhost/api/gpu/mdev/devices/6b1f3a6e-5d0b-4b5f-9f61-0123456789ab
```

QEMU gets `-device vfio-pci,sysfsdev=/sys/bus/mdev/devices/<uuid>,id=hostpciN`.
Creation is refused with a reason when the type or parent doesn't exist (404),
no instance is left (409) or the UUID exists; removal is refused (409) while a
VM lists the device. mdev devices don't survive a host reboot: create them
again before starting the VM (a VM start fails with "mediated device ... does
not exist" otherwise).

Tested: the sysfs handling and the QEMU arguments against fixture trees in CI,
and the HTTP contract (validation, refusals) against a real server. Not tested
in CI: a real vGPU/GVT-g guest, which needs the hardware.

## API Reference

### GPU Device Endpoints
- `GET /api/gpu/devices`, `POST /api/gpu/devices/scan`, `GET /api/gpu/devices/:pci_address`
- `POST /api/gpu/devices/:pci_address/bind-vfio`, `.../unbind-vfio`, `GET .../iommu-group`
- `GET /api/gpu/iommu-status`

### PCI inventory (any device)
- `GET /api/gpu/pci/status`, `GET /api/gpu/pci/devices`
- `POST /api/gpu/pci/devices/:addr/bind-vfio`, `POST .../unbind-vfio`

### Mediated device (vGPU) Endpoints
- `GET /api/gpu/mdev/types`
- `GET /api/gpu/mdev/devices`, `POST /api/gpu/mdev/devices`, `DELETE /api/gpu/mdev/devices/:uuid`

### VM hardware
`PUT /api/vms/:id/config` with `hardware.hostpci: [{"device": "<pci address or mdev uuid>", "primary_gpu": false}]`.

## Troubleshooting

### IOMMU Not Enabled

**Symptom**: `/api/gpu/iommu-status` returns `enabled: false`

**Solution**:
1. Enable VT-d/AMD-Vi in BIOS
2. Add `intel_iommu=on` or `amd_iommu=on` to kernel parameters
3. Reboot

### GPU Not in Separate IOMMU Group

**Symptom**: GPU shares IOMMU group with other devices

**Solution**:
1. Use ACS override patch (not recommended for production)
2. Use a different PCIe slot
3. Check motherboard documentation for isolated slots

### vfio-pci Binding Fails

**Symptom**: Error when binding to vfio-pci

**Solution**:
```bash
# Check if vfio modules are loaded
lsmod | grep vfio

# Load modules
modprobe vfio-pci

# Check for conflicting drivers
dmesg | grep vfio
```

### QEMU Stops a Second After Start: "vfio: DMA mapping failed"

**Symptom**: the start reports success, then the VM is stopped again within
a few seconds; the VM's QEMU log says
`vfio_container_dma_map(..., 0x38..., ...) = -22 (Invalid argument)` and
`qemu: hardware error: vfio: DMA mapping failed, unable to continue`.

**Cause**: VFIO maps all guest RAM into the host IOMMU, including RAM that
sits behind an emulated device's PCI BAR (the console frame ring, an
`adv.ivshmem` region). The firmware puts the 64-bit PCI window at the top of
the guest's physical address space, which with `-cpu host` is as wide as the
host CPU's (e.g. 46 bits), while the host IOMMU may map fewer bits (an Intel
IOMMU with a 42-bit address width maps below 2^41 in first-stage mode).

**Solution**: none needed: Horcrux asks the kernel which IO virtual addresses
VFIO can map for the VM's devices and caps the guest's physical address
width to it (`-cpu host,host-phys-bits-limit=N`, or `phys-bits=N` for a named
CPU model); the start log names the width and where it came from. To set the
width yourself, use `hardware.adv.phys_bits` (32-52) in the VM config.

### Guest Display Not Working

**Symptom**: VM boots but no display output

**Solution**:
1. Use GPU VBIOS ROM file (extract with GPU-Z on Windows)
2. Ensure `primary_gpu: true` is set
3. Add `vendor-reset` module for AMD GPUs:
   ```bash
   modprobe vendor-reset
   ```

### Code 43 Error (NVIDIA)

**Symptom**: NVIDIA driver shows error 43 in guest

**Solution**:
1. Add `hidden=on` to hypervisor (done automatically)
2. Use patched VBIOS
3. Disable hypervisor CPUID reporting:
   ```xml
   <hyperv>
     <vendor_id state='on' value='randomid'/>
   </hyperv>
   <kvm>
     <hidden state='on'/>
   </kvm>
   ```

### vGPU Instance Creation Fails

**Symptom**: Cannot create vGPU instance

**Solution**:
1. Check vGPU manager is installed: `nvidia-smi vgpu`
2. Verify license: `nvidia-smi -q | grep -i license`
3. Check max instances not exceeded
4. Ensure no conflicting vGPU types

## Performance Tips

1. **CPU Pinning**: Pin VM vCPUs to physical cores
2. **NUMA Awareness**: Place VM on same NUMA node as GPU
3. **Hugepages**: Enable 1GB hugepages for GPU memory
4. **PCIe ACS**: Ensure proper PCIe ACS for isolation
5. **IOThreads**: Use dedicated IOThreads for disk I/O

## Security Considerations

1. **IOMMU Isolation**: Ensure proper IOMMU grouping
2. **DMA Attacks**: GPU has DMA access - trust VM guests
3. **vGPU Security**: Each vGPU instance is isolated
4. **Driver Updates**: Keep GPU drivers updated
5. **Reset Issues**: Some GPUs require host reboot after VM shutdown

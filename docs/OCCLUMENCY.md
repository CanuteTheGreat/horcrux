# Occlumency role (headless host), milestone M1

Occlumency is **a role of Horcrux, not a product**: the same image, installer and `emerge` updates, opt-in per host
(honest status in [QUBES-COMPARISON.md](QUBES-COMPARISON.md)). A host that does not
choose it pays nothing and nothing of it is loaded.

**What M1 is, and is not.** M1 is the host side only: a hardened kernel fragment, devices claimed by `vfio-pci` before any host driver
loads, a role option in the installer, `horcrux secure role`, a read-only card in the web UI, boot-environment integration and a nested-KVM
CI gate. The role itself starts **no service VMs** (the domains and the policy engine are other M2 lanes). So a claimed NIC
leaves the host with no network at all unless the owner also sets up the net VM (below); that is why NICs are claimed only when the owner says so
(`accept_network_loss`). The net service VM is a separate opt-in, written in M2 and tested only in nested KVM: [NETVM.md](NETVM.md). The USB and audio
service VMs (M7, an opt-in, nested-KVM-tested, no data path from the USB VM to a domain yet): [OCCLUMENCY-USB-AUDIO.md](OCCLUMENCY-USB-AUDIO.md). The statement
the UI shows next to the role is the honest one: **isolation: KVM, host kernel in TCB**. No independent review has happened.

## Packages (Portage, from the overlay; nothing is hand-copied)

| Package | What |
|---|---|
| `sys-apps/horcrux-occlumency` | claim script (`vfio-claim`), dracut module `90horcrux-vfio` (runs at `pre-udev`, before any NIC/USB/audio driver can load), boot service (OpenRC `horcrux-occlumency` and systemd unit), host sysctl set |
| `sys-kernel/horcrux-occlumency-kconfig` | hardened kernel fragment, merged by dist-kernel from `/etc/kernel/config.d` on the next kernel build, in the NEW boot environment |
| `@horcrux-occlumency` (set) | the two above plus `sys-apps/horcrux-be` |

The kernel fragment is one file (`gentoo/sys-kernel/horcrux-occlumency-kconfig/files/occlumency.config`); `horcrux secure role preflight`
compares the running kernel against the same text. Since M2 CI also builds a kernel with the fragment and boots it with OpenRC and
with systemd; the measured size of that reference kernel is published in [OCCLUMENCY-KERNEL.md](OCCLUMENCY-KERNEL.md) (about 1.05 million
lines of built-in code: the host kernel is in the TCB, not a small one).

## Files and defaults

| File | Meaning |
|---|---|
| `/etc/horcrux/role.toml` | `role = "occlumency"`, `claim = [net, usb, audio]`, `host_owned = [PCI addresses that stay with the host]`, `accept_network_loss`, `lock_modules` (off in M1: it is only safe once service VMs exist) |
| `/etc/horcrux/occlumency/devices.toml`, `devices.list` | the claim list written by `role apply` for THIS machine (the initramfs reads the plain list) |
| `/etc/horcrux/cmdline.d/90-occlumency.cmdline` | strict IOMMU command line, appended by `horcrux-be` to every boot entry |
| `/etc/dracut.conf.d/90-horcrux-vfio.conf` | adds the dracut module |
| `/var/lib/horcrux/convert/<id>/` | state.json + report.json of the change (framework: [CONVERT-FRAMEWORK.md](CONVERT-FRAMEWORK.md)) |

## Commands

```
horcrux secure role status [--json]          role, state (server | pending-apply | awaiting-reboot | active | blocked), claimed devices
horcrux secure role preflight [--json]       read-only go/no-go: IOMMU + interrupt remapping, IOMMU groups per device, TPM, ZFS BE, self-cut risk
horcrux secure role plan                     the dry-run report and exact change list (saved)
horcrux secure role apply --fresh-install [--emerge] [--accept-network-loss] [--claim net,usb,audio] [--host-owned ADDR]
horcrux secure role resume [ID]              after the reboot: verifies the devices are on vfio-pci
horcrux secure role rollback [ID]            until done: files removed, initramfs rebuilt, sshd re-enabled; the pre-role boot environment is kept
```

`apply` takes a pinned boot environment snapshot (`pre-role-<ts>`), writes the claim list, rebuilds the initramfs, disables sshd at
boot and **stops at awaiting-reboot: it never reboots**. It refuses a machine that already has guests (`role.fresh_install`): converting an
installed host with guests is `horcrux secure role migrate` ([MIGRATE-TO-OCCLUMENCY.md](MIGRATE-TO-OCCLUMENCY.md)): **check** (read-only, plain words), **start** (guests adopted in place as labelled domains, default UNTRUSTED), **back**, resumable after a power cut. The host hardening and the hand-over of the host's network card to the network VM (with the tested, self-reverting cut-over) wait for the network VM lane and are **not implemented**; a rolling plan for clusters exists as code (`migrate::cluster`) but no multi-node run has been tested.

At install time the installer's "Security role" page (or `[role] name = "occlumency"` in the answer file) writes only the request;
the first boot runs `horcrux secure role apply --fresh-install --emerge` (network is up then). A NO-GO leaves a normal server and `role status`
says `blocked` with the reasons.

## Proof

* Unit and synthetic-host tests (`crates/horcrux-convert`, `horcrux-cli/tests/role.rs`, `build/live-iso/common/tests/test_installer_role.py`, `test_be_cmdline_d.py`).
* `tools/vmtest/scenarios/occlumency_claim.py` (CI workflow `occlumency-nested.yml`, kvm lane): a nested QEMU guest with an emulated
  Intel IOMMU runs the shipped claim script; asserts the extra NIC is on `vfio-pci`, the management NIC keeps its driver, the preflight run on the
  guest's real sysfs gives the expected verdicts. Real VFIO on real hardware and TPM behaviour are **not** covered by nested CI (design 11.7).
* Nothing has enabled the role on any existing host.
* `tools/vmtest/scenarios/migrate_old_install.py` (workflow `migrate-old-installs.yml`): REAL old published images in a nested VM, guests with data, normal update, `role migrate check|start|back`, QEMU killed at every engine step. Which legs have run is in the run's `result.md` of the lane; the workflow matrix lists what it covers each night.

## Measured boot: TPM-sealed unlock and attestation (M7)

`horcrux secure measured ...` seals a data vault's key to the machine's Secure Boot state (TPM PCR 7), so the vault opens by itself at boot on the same machine and
stays closed after the Secure Boot keys change. A kernel or initramfs update does not move PCR 7. A boot loader or shim that is rewritten on the EFI partition can (measured: shim's `SbatLevel` event); the product prepares for that before the reboot (see the measured-boot page), and a changed Secure Boot key still locks the vault. The attestation page (System, "Measured boot") shows
the TPM's signed PCR quote. Off until the owner runs `horcrux secure measured seal enable`; an update only installs files. Details, limits and what is **not**
implemented (root-on-ZFS passphrase unlock, EK-certified attestation key): [OCCLUMENCY-MEASURED.md](OCCLUMENCY-MEASURED.md); first run on a real machine:
[design/occlumency-measured-hardware-test.md](design/occlumency-measured-hardware-test.md).

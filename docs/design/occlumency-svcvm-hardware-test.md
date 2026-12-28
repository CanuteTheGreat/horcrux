# Service VMs on real hardware (USB VM, audio VM): the first check and the later test (ONE spare machine)

Status: **written, never run.** Nothing in this file has been executed on any machine by the lane that wrote it. The nested-KVM lab (`tools/svcvm/l1-run.py`) proves the
policy, the supervision and the sound routing with *emulated* controllers. It does **not** prove that your real USB controller and sound chip can be handed to a guest on
your board: no real DMA remapping, no real interrupt remapping, no PCIe ACS, no real controller firmware, no real device reset.

Use ONE spare machine that nobody works on, that you can reach without its own USB keyboard (ssh over a NIC the role does not claim, or BMC / KVM-over-IP), and that has
two USB controllers or one controller you can spare. Never the machine you are sitting at, never a production host. Never run any of this on the machine you are
reading it on.

## USB and audio

### Part 1: the first check (read-only, safe)

Only reads. No `modprobe`, no write into `/sys`, no package install, no `horcrux` command that changes anything, no reboot.

```bash
# 1. IOMMU on?
cat /proc/cmdline; dmesg | grep -Ei 'DMAR|IOMMU|AMD-Vi|remapping' | head -40
ls /sys/kernel/iommu_groups | wc -l            # 0 means no IOMMU is active: STOP

# 2. Every USB controller (class 0c03) and every sound function (class 0403 = HDA, 0401 = other audio), with driver and IOMMU group
for d in /sys/bus/pci/devices/*; do
  c=$(cat $d/class)
  case $c in 0x0c03*|0x0401*|0x0403*)
    echo "$(basename $d) class=$c driver=$(basename "$(readlink -f $d/driver 2>/dev/null)") group=$(basename "$(readlink -f $d/iommu_group)") $(lspci -s $(basename $d) | cut -d: -f3-)";; esac
done

# 3. Everything that shares an IOMMU group with each of them (replace GROUP)
ls -l /sys/kernel/iommu_groups/GROUP/devices/

# 4. Which controller is the machine's own keyboard (or the one for the disk passphrase) on?
#    For every input device, follow it up to its USB controller:
for k in /sys/class/input/event*; do
  dev=$(readlink -f $k/device); echo "$(cat $k/device/name 2>/dev/null)  ->  $(echo $dev | grep -o '0000:[0-9a-f:.]*' | tail -1)"
done
lsusb -t                                        # which ports and hubs hang on which controller (bus = controller)
```

Read the result against this table. Continue only when every row is "yes":

| Question | Needed answer |
|---|---|
| IOMMU groups exist (step 1) | yes |
| the controller you want to give away is **not** the one your console keyboard, your passphrase keyboard or your mouse hangs on (step 4) | yes |
| its IOMMU group holds **only** its own functions (xHCI functions of one controller; HDA together with its own HDMI audio function is acceptable ONLY if you also give the GPU's audio away, otherwise a no) | yes |
| the **HDA** function is not in a group with the GPU you use for the console, a storage or network controller, or a PCIe bridge | yes |
| the USB controller and the HDA are **not in the same group** as each other, unless you accept that both go to the same VM (the supervisor refuses to list one function for two VMs) | yes |
| on a board where the chipset's xHCI and HDA sit in the group of the chipset (PCH root), you have no way to isolate them: the answer is "this machine is not a candidate" | n/a |
| `/dev/kvm` exists and the CPU shows `vmx` or `svm` | yes |

Why the keyboard rows matter: the USB VM and the audio VM take their controller away from the host. A keyboard on that controller is **gone** from the host the moment
it is claimed (the nested test proves the host sees no USB device afterwards). The passphrase prompt of the disk (before the host is up) comes from the host's own
kernel or initramfs and needs a keyboard on a controller the role does **not** claim, or a serial/BMC console. If the only keyboard is on the controller you claim,
the machine is not a candidate for this test.

If any row is "no", the result is "not a candidate". That is a useful result. Pick another machine, or a PCIe USB card in its own group.

### Part 2: the later real test (only after Part 1 is all "yes")

Not run. A proposal, in the order it should be tried, each step reversible by `horcrux svcvm stop`, removing `svcvm.toml` and a reboot:

1. `horcrux role` claims the two PCI addresses (`devices.list`), reboot; check from the console that the host has no `/sys/bus/usb/devices` entries for that controller and `/proc/asound/cards` is empty.
2. `horcrux svcvm setup --usb ADDR --audio ADDR`, `horcrux svcvm check-config`, then enable the service.
3. plug a **new** keyboard: it must ask (`horcrux svcvm pending` from ssh). Wait for the timeout: it must be denied. Plug it again, allow it: now it binds in the USB VM
   (the host cannot see that directly: use `horcrux svcvm status`).
4. plug a USB stick: allow it to one domain; revoke; check the audit log (`horcrux svcvm audit`).
5. a domain that is allowed plays a sound file to the audio VM's output; a `red` domain stays silent until unmuted. Check the HDMI audio function stays with the host if it is in another group.
6. `kill -9` the USB VM's QEMU by its pid (`pgrep -x hx-usbvm`, never a bare `pkill -f`): it must come back, the domains keep running.

Expected: every step in the table of `docs/OCCLUMENCY-USB-AUDIO.md`. Record: the IOMMU groups of both controllers (and whether they share one with the console or passphrase
keyboard), whether the controller survived a reset when the VM was restarted (many consumer xHCI and HDA functions do not support function-level reset: then a VM restart
needs a host reboot, and the result is "restart works only as far as the hardware resets").

### Things that must not be done

No ACS override patch; no USB controller or sound chip claimed that the console keyboard, the passphrase keyboard or the only audio path of a machine used by a person
depends on; no test with a microphone attached (capture is refused by design and has not been tested on hardware); no step on a laptop or a machine with data you cannot lose.

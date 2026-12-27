# Net VM on real hardware: the first check and the later test (ONE spare machine)

Status: **written, never run.** Nothing in this file has been executed on any
machine by the lane that wrote it. The nested-KVM lab (`tools/netvm/l1-run.py`)
proves the logic of the supervisor, the nft rules, the update proxy and the
restart path. It does **not** prove that a real NIC can be passed to a guest on
your board: nested KVM with an emulated IOMMU is not real hardware (no real DMA
remapping, no real interrupt remapping, no PCIe ACS, no real NIC firmware, no
real reset behaviour). That gap is what this file is for.

Use ONE spare machine that nobody works on, that has two NICs (one is claimed,
one stays for your ssh session), and a console you can reach (BMC, KVM-over-IP
or a keyboard and screen) in case the network is gone. Never the machine you are
sitting at, never a production host, never one with data you cannot lose.

## Part 1: the first check (read-only, safe)

Everything here only reads. No `modprobe`, no `echo >` into `/sys`, no package
install, no `horcrux role` command, no reboot. Run it as root only because
`dmesg` and some `/sys` files need it. You can run it as a normal user and
accept less output.

```bash
# 1. Is there an IOMMU, and is it on?
cat /proc/cmdline
dmesg | grep -Ei 'DMAR|IOMMU|AMD-Vi|remapping' | head -40
ls /sys/kernel/iommu_groups | wc -l          # 0 means no IOMMU is active: STOP, part 2 is not possible

# 2. Which NICs are there, which driver holds them, which IOMMU group are they in?
lspci -nnk | grep -A3 -Ei 'ethernet|network controller'
for d in /sys/class/net/*; do
  n=$(basename "$d"); [ "$n" = lo ] && continue
  dev=$(readlink -f "$d/device" 2>/dev/null) || continue
  echo "$n  pci=$(basename "$dev")  driver=$(basename "$(readlink -f "$dev/driver" 2>/dev/null)")  group=$(basename "$(readlink -f "$dev/iommu_group" 2>/dev/null)")"
done

# 3. What else shares the group of the NIC you want to give away?
#    (replace 0000:03:00.0 with the NIC's address from step 2)
ls -l /sys/kernel/iommu_groups/*/devices/0000:03:00.0 
ls /sys/kernel/iommu_groups/<group-from-step-2>/devices/
```

Read the result against this table. Only continue when every row is "yes":

| Question | Needed answer |
|---|---|
| step 1 shows DMAR/IOMMU/AMD-Vi enabled and `iommu_groups` is not empty | yes |
| the NIC to claim is **not** the one your ssh session uses | yes |
| its IOMMU group contains only that NIC (and, for a multi-function card, only its own functions) | yes |
| it is not the card that holds the default route | yes |
| `lspci -nnk` shows a driver you can live without (for example `igb`, `e1000e`, `r8169`, `ixgbe`) | yes |
| `/dev/kvm` exists (`ls -l /dev/kvm`) and the CPU shows `vmx` or `svm` in `/proc/cpuinfo` | yes |
| you can reach the console without the network | yes |

If a NIC shares its group with a bridge, a storage controller or another NIC,
**stop**: claiming it would take those with it, or force the ACS override patch,
which this design does not use.

Then, if Horcrux is installed, run `horcrux role preflight` (it checks IOMMU
groups, TPM, ZFS boot environments and the risk of cutting off your own ssh
session) and compare its verdict with the table. A "no-go" from it wins.

Keep the output (save it to a file with `> first-check.txt` on a machine other
than the test one, or copy the text). It is what the later part is compared with.

If any row is "no", the result of the first check is "this machine is not a
candidate", and that is a useful result too. Pick another spare machine.

## Part 2: the later real test (only after Part 1 is all "yes")

This changes the machine: it claims a NIC, boots a net VM and starts a domain.
Do it only on the machine from Part 1, and only when someone can use the
console. Reinstalling the box must be an acceptable outcome.

Preparation (on the machine, with the console open):

0. The machine must be a **fresh install** with no guests of its own: `horcrux role apply`
   refuses otherwise (`--fresh-install` is required; converting an installed host is M3).
1. Install a Horcrux release that contains `horcrux-netvm` and the Occlumency
   kernel fragment (`horcrux role --help` lists `plan`, `apply`, `resume`, `rollback`).
2. Note the NIC's PCI address and its `vendor:device` ids from Part 1.
3. Put the net VM kernel and initramfs where `netvm.toml` says (see
   `docs/NETVM.md`), and write `/etc/horcrux/occlumency/netvm.toml` with one zone.
4. `horcrux netvm check-config` (reads only) must print "ok". Fix what it names.

Steps, each with the evidence to keep. Stop at the first step that does not give
the expected result; do not skip ahead.

| # | Step | Expected result | Evidence |
|---|---|---|---|
| 1 | `horcrux role plan --host-owned <addr of the ssh NIC>` (dry run, changes nothing) | the plan names exactly the NIC from Part 1 | the output |
| 2 | `horcrux role apply --fresh-install --host-owned <addr of the ssh NIC>`, reboot (console open), then `horcrux role resume` | after boot `lspci -nnk -s <addr>` shows `Kernel driver in use: vfio-pci`; `ip -br link` no longer lists that NIC; the other NIC still works | `lspci -nnk -s <addr>`, `ip -br link`, `lsmod \| grep -E 'igb\|e1000e\|r8169\|ixgbe'` empty for that driver |
| 3 | `horcrux netvm status` | `stopped`, no error | output |
| 4 | `horcrux netvm run` (foreground, or the service) | state `running` within 60 s; `ls /run/horcrux/occlumency/netvm.json` exists | `horcrux netvm status`, the status json |
| 5 | start one domain in the zone | the domain gets an address by DHCP from the net VM and reaches the outside | in the domain: `ip -br addr`, `ping -c3 <gateway>`, `curl -sI https://<a site you choose>` |
| 6 | on the host: `ip route`, `ss -tulpn` | no default route through the claimed NIC; the host has no socket on the zone bridge | output |
| 7 | update proxy: `horcrux netvm update fetch` then `horcrux netvm update list` | a bundle appears in `verified/` only when signed by the pinned key | output |
| 8 | hostile restart: `kill -9` the net VM's QEMU (`pgrep -x qemu-system-x86` and read the pid yourself) | the supervisor restarts it after the first backoff (1 s); the domain loses its connection and gets it back; the domain's uptime and the host are untouched | `horcrux netvm status`, `uptime` in the domain, `journalctl -u horcrux-netvm` |
| 9 | stop the net VM (`horcrux netvm stop`), then `dmesg \| tail -50` | no IOMMU fault storm, no NIC hang; start it again and the NIC comes back (this is the real-hardware reset check, which nested KVM cannot test) | `dmesg`, `horcrux netvm status` |
| 10 | revert: `horcrux role rollback` (available until the role change is done), or reinstall; reboot | the NIC is back on its normal driver | `lspci -nnk -s <addr>` |

What a pass would show, and what it still would not:

- A pass of steps 1 to 10 shows that this NIC model on this board can be claimed
  by `vfio-pci`, passed to the net VM, restarted, and returned.
- It does **not** show the same for other boards or other NICs. Each NIC model
  needs its own pass. Some NICs do not reset cleanly (no function-level reset);
  step 9 is the one that finds this.
- It does **not** prove that a hostile net VM cannot attack the host through a
  hardware bug (device firmware, IOMMU errata). The design relies on the IOMMU;
  the IOMMU's own correctness is outside this test.

## Things that must not be done

- Do not run Part 2 on a machine whose only NIC is the one being claimed unless
  the console is available. The role is built to leave the host without
  network in that case.
- Do not run Part 1 or Part 2 on the machines of the people who wrote this
  design, on lab laptops, or on production hosts.
- Do not enable the ACS override or `pci=realloc` flags to make a group fit.
- Do not write the results up as "supported hardware" until a second NIC model
  has passed.

#!/bin/bash
# Runs INSIDE the booted guest (installed by make-rootfs.sh as a service of the init under test). Prints `OCC|key|value` lines on the console, then powers off.
# $1 = the init flavour the service was started by. Nothing here changes the machine except binding the test NIC to vfio-pci with the shipped claim script.
exec 2>&1
say() { echo "OCC|$1|$2"; }
say init-flavour "$1"
say pid1 "$(cat /proc/1/comm)"
say kernel "$(uname -r)"
mount -t securityfs none /sys/kernel/security 2>/dev/null
say lockdown "$(cat /sys/kernel/security/lockdown 2>/dev/null || echo missing)"
if zcat /proc/config.gz > /tmp/running.config 2>/dev/null; then
  if python3 /usr/share/occlumency/check-fragment.py /tmp/running.config /usr/share/occlumency/occlumency.config /usr/share/occlumency/netless.config > /tmp/frag.txt; then say fragment-in-running-kernel ok; else say fragment-in-running-kernel FAIL; cat /tmp/frag.txt; fi
else say fragment-in-running-kernel FAIL-no-proc-config; fi
for p in /dev/mem /proc/kcore /sys/kernel/kexec_loaded /sys/kernel/debug/tracing; do [ -e "$p" ] && say present "$p"; done
say no-devmem-kcore-kexec-debugfs "$([ ! -e /dev/mem ] && [ ! -e /proc/kcore ] && [ ! -e /sys/kernel/kexec_loaded ] && ! grep -q debugfs /proc/filesystems && echo ok || echo FAIL)"
say iommu-groups "$(ls /sys/kernel/iommu_groups 2>/dev/null | wc -l)"
say irq-remapping "$(dmesg | grep -ci 'Interrupt remapping enabled\|DMAR-IR.*Enabled IRQ remapping')"
# every PCI function of class 0x02 (network) : the host has no driver for it; the claim script hands it to vfio-pci
NICS=$(for d in /sys/bus/pci/devices/*; do [ "$(cut -c1-4 "$d/class")" = 0x02 ] && basename "$d"; done)
say nic-functions "$(echo $NICS | wc -w)"
# hardware-backed network devices only: "lo" and the tunnel stub "sit0" have no /device and are not a way out
say netdevs "$(for n in /sys/class/net/*; do [ -e "$n/device" ] && basename "$n"; done | tr '\n' ' ')"
say nic-driver-bound "$(for n in $NICS; do [ -e /sys/bus/pci/devices/$n/driver ] && basename "$(readlink /sys/bus/pci/devices/$n/driver)"; done | tr '\n' ' ')"
printf '%s\n' $NICS > /tmp/devices.list
say claim "$(/usr/local/sbin/vfio-claim /tmp/devices.list 2>&1 | tr '\n' ';')"
say nic-after-claim "$(for n in $NICS; do basename "$(readlink /sys/bus/pci/devices/$n/driver 2>/dev/null)"; done | tr '\n' ' ')"
say netdevs-after-claim "$(for n in /sys/class/net/*; do [ -e "$n/device" ] && basename "$n"; done | tr '\n' ' ')"
say modules-loaded "$(cut -d' ' -f1 /proc/modules | tr '\n' ' ')"
say done "$1"
sync
poweroff

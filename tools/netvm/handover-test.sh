#!/bin/sh
# Tests of gentoo/sys-apps/horcrux-occlumency/files/horcrux-handover on a fake root (no root, no hardware). Each case prints "ok - name" or "FAIL - name".
H=$(cd "$(dirname "$0")/../.." && pwd)/gentoo/sys-apps/horcrux-occlumency/files/horcrux-handover
fail=0
ok() { echo "ok - $1"; }
bad() { echo "FAIL - $1"; fail=1; }
new() { T=$(mktemp -d); export HO_ROOT=$T HO_DRY=1 HO_CMDLINE=$T/cmdline; echo "quiet root=ZFS=rpool/ROOT/a" > $T/cmdline
	mkdir -p $T/etc/horcrux/occlumency $T/sys/bus/pci/devices/0000:00:19.0; echo 0000:00:19.0 > $T/etc/horcrux/occlumency/devices.list; }
st() { HO_NOW=$1 sh $H status; }
# 1 nothing armed: check does nothing at all (also on a machine that never migrated)
new; out=$(HO_NOW=10 sh $H check 2>&1); [ -z "$out" ] && [ "$(st 10)" = none ] && ok "no state: check does nothing" || bad "no state"
# 2 confirmed in time: never goes back, even long after the deadline
new; HO_NOW=1000 sh $H arm 300; HO_NOW=1100 sh $H confirm; out=$(HO_NOW=99999 sh $H check 2>&1); [ -z "$out" ] && [ "$(st 99999)" = confirmed ] && ok "confirmed in time stays" || bad "confirmed"
# 3 nobody confirms (wrong VLAN, no DHCP, network VM down: the owner cannot reach it): the card goes back at the deadline, not before
new; HO_NOW=1000 sh $H arm 300; out=$(HO_NOW=1299 sh $H check 2>&1); [ -z "$out" ] && ok "before the deadline: nothing" || bad "early revert"
out=$(HO_NOW=1300 sh $H check 2>&1); echo "$out" | grep -q "RUN rebind 0000:00:19.0" && echo "$out" | grep -q "RUN mv devices.list" && echo "$out" | grep -q "netvm stop" && [ "$(st 1300)" = "reverted nobody confirmed before the deadline" ] && ok "deadline: card back, claim removed, netvm stopped" || bad "deadline revert: $out"
# 4 a second check after the revert does nothing (idempotent)
out=$(HO_NOW=1400 sh $H check 2>&1); [ -z "$out" ] && ok "revert happens once" || bad "second revert"
# 5 confirming too late is refused and reverts
new; HO_NOW=1000 sh $H arm 100; out=$(HO_NOW=1200 sh $H confirm 2>&1); echo "$out" | grep -q "too late" && [ "$(st 1200 | cut -d' ' -f1)" = reverted ] && ok "late confirm refused" || bad "late confirm: $out"
# 6 power cut in the middle of arming: a half-written temp file is ignored; the old state (none) stays
new; mkdir -p $T/var/lib/horcrux/migrate; echo '{"schema_version": 1, "sta' > $T/var/lib/horcrux/migrate/handover.json.tmp
[ "$(st 10)" = none ] && HO_NOW=1000 sh $H arm 300 && [ "$(st 1000)" = "pending 300" ] && ok "power cut while writing: tmp ignored, arm works" || bad "tmp"
# 7 power cut while pending, machine boots after the deadline: the boot service's check gives the card back before networking
new; HO_NOW=1000 sh $H arm 300; out=$(HO_NOW=5000 sh $H check 2>&1); echo "$out" | grep -q "RUN rebind" && ok "reboot after deadline: card back at boot" || bad "boot revert"
# 8 power cut while pending, machine boots BEFORE the deadline: still pending (the watch service continues), the owner may still confirm
new; HO_NOW=1000 sh $H arm 300; out=$(HO_NOW=1100 sh $H check 2>&1); [ -z "$out" ] && [ "$(st 1100)" = "pending 200" ] && HO_NOW=1150 sh $H confirm && ok "reboot before deadline: still pending, confirm works" || bad "reboot pending"
# 9 boot menu entry (horcrux.handover=off): card back at once, with NO state file and with a confirmed state
new; echo "quiet horcrux.handover=off" > $T/cmdline; out=$(HO_NOW=1 sh $H check 2>&1); echo "$out" | grep -q "RUN rebind" && ok "boot menu entry, no state" || bad "bootmenu nostate"
new; HO_NOW=1000 sh $H arm 300; HO_NOW=1010 sh $H confirm; echo "horcrux.handover=off" > $T/cmdline; out=$(HO_NOW=2000 sh $H check 2>&1); echo "$out" | grep -q "RUN rebind" && [ "$(st 2000 | cut -d' ' -f1)" = reverted ] && ok "boot menu entry after a confirmed hand-over" || bad "bootmenu confirmed"
# 10 deadline under 60 s and double arm are refused
new; HO_NOW=1 sh $H arm 30 2>/dev/null && bad "short deadline" || ok "deadline under 60 s refused"
HO_NOW=1 sh $H arm 100; HO_NOW=1 sh $H arm 100 2>/dev/null && bad "double arm" || ok "double arm refused"
# 10b arming starts the watcher (its unit only runs while something is pending)
new; out=$(HO_NOW=1 sh $H arm 100 2>&1); echo "$out" | grep -Eq "RUN (systemctl start|rc-service horcrux-handover start)" && ok "arm starts the watcher" || bad "arm does not start the watcher: $out"
# 11 REAL sysfs semantics: a fake device dir; revert clears driver_override, unbinds vfio-pci and asks for a re-probe
T=$(mktemp -d); export HO_ROOT=$T; unset HO_DRY; HO_CMDLINE=$T/cmdline; export HO_CMDLINE; echo quiet > $T/cmdline
D=$T/sys/bus/pci/devices/0000:00:19.0; mkdir -p $D $T/sys/bus/pci/drivers/vfio-pci $T/etc/horcrux/occlumency; echo vfio-pci > $D/driver_override; ln -s ../../drivers/vfio-pci $D/driver; touch $T/sys/bus/pci/drivers/vfio-pci/unbind $T/sys/bus/pci/drivers_probe
echo 0000:00:19.0 > $T/etc/horcrux/occlumency/devices.list
HO_NOW=1 sh $H arm 60; HO_NOW=100 sh $H check 2>/dev/null
[ ! -s $D/driver_override ] && grep -q 0000:00:19.0 $T/sys/bus/pci/drivers/vfio-pci/unbind && grep -q 0000:00:19.0 $T/sys/bus/pci/drivers_probe && [ -e $T/etc/horcrux/occlumency/devices.list.reverted ] && [ ! -e $T/etc/horcrux/occlumency/devices.list ] && ok "sysfs: override cleared, unbound, re-probed, claim list moved away" || bad "sysfs semantics"
exit $fail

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
# 12 the whole move (dry): rehearsal first, THEN armed, then the claim, the net VM, the path check, and only then pending with a fresh window
new; export HO_BOOTID=boot1; out=$(HO_NOW=1000 sh $H move 0000:00:19.0 300 20 2>&1)
order=$(echo "$out" | grep -n "RUN" | sed 's/^\([0-9]*\):RUN \([a-z-]*\).*/\2/' | tr '\n' ' ')
echo "$out" | grep -q "RUN horcrux-handover-test eth0 20" && [ "$(st 1000)" = "pending 300" ] && echo "$out" | grep -q "horcrux netvm setup --admin --nic 0000:00:19.0 --vlan 20" && echo "$out" | grep -q "RUN vfio-claim" && echo "$out" | grep -q "RUN ping gateway" && ok "move: rehearsal, claim, net VM, path check, then pending" || bad "move: $out"
HO_NOW=1100 sh $H confirm && [ "$(st 1100)" = confirmed ] && ok "move: confirm from the new path keeps it" || bad "move confirm"
# 12b the rehearsal says no: nothing is touched, state refused with the reason, the claim list does not appear
new; rm $T/etc/horcrux/occlumency/devices.list; out=$(HO_FAIL=rehearsal HO_NOW=1000 sh $H move 0000:00:19.0 300 2>&1); rc=$?
[ $rc = 3 ] && [ "$(st 1000)" = "refused rehearsal: no-dhcp" ] && [ ! -e $T/etc/horcrux/occlumency/devices.list ] && ! echo "$out" | grep -q "vfio-claim\|netvm" && ok "move: rehearsal fails -> refused, nothing touched" || bad "move refused: rc=$rc $out"
HO_NOW=1 sh $H move 0000:00:19.0 300 >/dev/null 2>&1 && [ "$(st 1)" != none ] && ok "move: a refused state does not block a new try" || bad "retry after refusal"
# 12c the net VM does not start / the path does not work from the inside: back at once, not at the deadline
new; out=$(HO_FAIL=netvm HO_NOW=1000 sh $H move 0000:00:19.0 300 2>&1); echo "$out" | grep -q "RUN rebind 0000:00:19.0" && [ "$(st 1010)" = "reverted the network VM did not start" ] && ok "move: net VM down -> card back at once" || bad "netvm down: $out"
new; out=$(HO_FAIL=path HO_NOW=1000 sh $H move 0000:00:19.0 300 2>&1); echo "$out" | grep -q "RUN rebind 0000:00:19.0" && [ "$(st 1010)" = "reverted the new path does not work from the inside" ] && ok "move: no path from the inside -> card back at once" || bad "path down: $out"
# 12d power cut in the middle of the move: the state says "moving" with the old boot id; the boot service's check puts it back at once (no waiting for the deadline)
new; HO_BOOTID=boot1 HO_NOW=1000 sh $H move 0000:00:19.0 300 >/dev/null 2>&1; echo '{"schema_version": 1, "state": "moving", "deadline": 1300, "why": "x", "at": 1000, "boot": "boot1"}' > $T/var/lib/horcrux/migrate/handover.json
out=$(HO_BOOTID=boot1 HO_NOW=1050 sh $H check 2>&1); [ -z "$out" ] && ok "moving, same boot, before the deadline: left alone" || bad "moving same boot: $out"
out=$(HO_BOOTID=boot2 HO_NOW=1050 sh $H check 2>&1); echo "$out" | grep -q "RUN rebind" && [ "$(st 1050)" = "reverted the machine restarted in the middle of the move" ] && ok "power cut in the middle of the move: card back at the next boot, deadline not awaited" || bad "moving after cut: $out"
# 12e a power cut AFTER the move worked (pending) and before the deadline: the owner still has the rest of the window
new; HO_BOOTID=boot1 HO_NOW=1000 sh $H move 0000:00:19.0 300 >/dev/null 2>&1; out=$(HO_BOOTID=boot2 HO_NOW=1100 sh $H check 2>&1); [ -z "$out" ] && [ "$(st 1100)" = "pending 200" ] && ok "pending, power cut: window continues" || bad "pending after cut: $out"
out=$(HO_BOOTID=boot2 HO_NOW=1301 sh $H check 2>&1); echo "$out" | grep -q "RUN rebind" && ok "pending, nobody confirms: back at the deadline" || bad "pending deadline"
# 12f a second move while one is pending, a bad address, a short deadline: refused before anything happens
new; HO_NOW=1000 sh $H move 0000:00:19.0 300 >/dev/null 2>&1; HO_NOW=1001 sh $H move 0000:00:19.0 300 >/dev/null 2>&1 && bad "double move" || ok "move while pending refused"
new; sh $H move eth0 300 >/dev/null 2>&1 && bad "move needs a PCI address" || ok "move: not a PCI address refused"
new; sh $H move 0000:00:19.0 30 >/dev/null 2>&1 && bad "move short deadline" || ok "move: deadline under 60 s refused"
unset HO_BOOTID
# 11 REAL sysfs semantics: a fake device dir; revert clears driver_override, unbinds vfio-pci and asks for a re-probe
T=$(mktemp -d); export HO_ROOT=$T; unset HO_DRY; HO_CMDLINE=$T/cmdline; export HO_CMDLINE; echo quiet > $T/cmdline
D=$T/sys/bus/pci/devices/0000:00:19.0; mkdir -p $D $T/sys/bus/pci/drivers/vfio-pci $T/etc/horcrux/occlumency; echo vfio-pci > $D/driver_override; ln -s ../../drivers/vfio-pci $D/driver; touch $T/sys/bus/pci/drivers/vfio-pci/unbind $T/sys/bus/pci/drivers_probe
echo 0000:00:19.0 > $T/etc/horcrux/occlumency/devices.list
HO_NOW=1 sh $H arm 60; HO_NOW=100 sh $H check 2>/dev/null
[ -z "$(cat $D/driver_override)" ] && grep -q 0000:00:19.0 $T/sys/bus/pci/drivers/vfio-pci/unbind && grep -q 0000:00:19.0 $T/sys/bus/pci/drivers_probe && [ -e $T/etc/horcrux/occlumency/devices.list.reverted ] && [ ! -e $T/etc/horcrux/occlumency/devices.list ] && ok "sysfs: override cleared, unbound, re-probed, claim list moved away" || bad "sysfs semantics"
exit $fail

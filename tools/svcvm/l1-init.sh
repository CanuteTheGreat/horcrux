#!/bin/bash
# PID 1 of the L1 "host" in the nested USB/audio VM test. Everything it learns is printed as `OCC1|key|value` on the serial console; l1-run.py judges.
# The host kernel is the hardened reference kernel: USB host stack modular and NOT loaded, no sound. L0's QEMU gives L1 an emulated xHCI (with a hub, three keyboards
# and a disk behind it) and an Intel HDA codec; this script claims both with vfio-pci, runs the REAL supervisor (`horcrux svcvm run`) which starts the USB VM and the
# audio VM (L2) through the unprivileged launcher, and plays the owner with the real CLI.
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
exec 2>&1
# Two hosts, one script. openrc leg: this script is PID 1 and starts the supervisor itself. systemd leg (hx_init=systemd on the kernel command line): real systemd is PID 1 and runs this script
# from l1-lab.service (make-l1.sh); the supervisor is the PACKAGED unit horcrux-svcvm.service (`systemctl start`), nothing is mounted here.
if [ $$ = 1 ]; then
	mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t devtmpfs dev /dev 2>/dev/null; mkdir -p /dev/pts /run /tmp /sys/fs/cgroup /var/log/horcrux /var/lib/horcrux
	mount -t devpts devpts /dev/pts; mount -t tmpfs tmpfs /run; mount -t tmpfs tmpfs /tmp; mount -t cgroup2 none /sys/fs/cgroup 2>/dev/null
	mount -t securityfs none /sys/kernel/security 2>/dev/null
fi
mkdir -p /var/log/horcrux /var/lib/horcrux
HX_INIT=$(tr ' ' '\n' < /proc/cmdline | sed -n 's/^hx_init=//p'); HX_INIT=${HX_INIT:-openrc}
say() { echo "OCC1|$1|$2"; }
STEP=$(tr ' ' '\n' < /proc/cmdline | sed -n 's/^hx_steps=//p'); STEP=${STEP:-all}
want() { [ "$STEP" = all ] || case ",$STEP," in *",$1,"*) return 0;; *) return 1;; esac; }
# A nested guest kernel on a busy host can miss the timer-interrupt check at boot and panic in setup_IO_APIC ("IO-APIC + timer doesn't work", seen in
# 2 of 32 lab runs: the long-lived domain was dead before the test began). The lab guests skip that check; nothing under test depends on it.
L2K="no_timer_check"
RUN=/run/horcrux/occlumency; LOG=/var/log/horcrux; ST=/var/lib/horcrux/migrate/m7/svcvm
mkdir -p $RUN
wait_for() { local n=$1; shift; while [ $n -gt 0 ]; do "$@" && return 0; sleep 1; n=$((n-1)); done; return 1; }
jq_() { python3 -c "import json,sys; d=json.load(open('$1')); print($2)" 2>/dev/null; }
[ -f /l1-wait-lib.sh ] && . /l1-wait-lib.sh
usbup() { [ -f $RUN/usbvm.up ]; }
audioup() { [ -f $RUN/audiovm.up ]; }
ucon() { cat $LOG/usbvm-console.log 2>/dev/null | tr -d '\r'; }
last_state() { ucon | grep 'OCCU|state|' | tail -1; }
nauth() { last_state | tr ';' '\n' | grep -c 'serial=\(KBD\|DISK\|FAKE\)[A-Z0-9]* auth=1'; }
BAD=/var/lib/hxlab/bad   # not /tmp: the packaged unit has PrivateTmp=yes, the supervisor would not see a lab file there
mkdir -p /var/lib/hxlab
say kernel "$(uname -r)"
say host-init "$HX_INIT"
say lockdown "$(cat /sys/kernel/security/lockdown 2>/dev/null)"
# the host has no USB and no sound: nothing is built in, nothing is loaded, no bus, no card
say host-usb-sound-config "$(zcat /proc/config.gz | grep -c '^CONFIG_USB=y\|^CONFIG_USB_XHCI_HCD=y\|^CONFIG_SND=y\|^CONFIG_SOUND=y\|^CONFIG_SND_HDA_INTEL=y\|^CONFIG_USB_STORAGE=y\|^CONFIG_USB_HID=y')"
say host-modules "$(cut -d' ' -f1 /proc/modules | tr '\n' ' ')"
say host-usb-bus-devices "$(ls /sys/bus/usb/devices 2>/dev/null | wc -l)"
say host-sound-cards "$(cat /proc/asound/cards 2>/dev/null | grep -c '^ *[0-9]')"
say host-dev-snd "$([ -e /dev/snd ] && ls /dev/snd | wc -l || echo 0)"
say host-input-devices "$(for i in /sys/class/input/input*; do [ -e "$i" ] && readlink -f "$i"; done | grep -c usb)"
say host-input-names "$(cat /sys/class/input/input*/name 2>/dev/null | tr '\n' ';')"
XHCI=""; HDA=""
for d in /sys/bus/pci/devices/*; do c=$(cat $d/class); [ "$c" = 0x0c0330 ] && XHCI=$(basename $d); [ "${c:0:6}" = 0x0403 ] && HDA=$(basename $d); done
say xhci "$XHCI"; say hda "$HDA"
say xhci-driver-before "$( [ -e /sys/bus/pci/devices/$XHCI/driver ] && basename $(readlink /sys/bus/pci/devices/$XHCI/driver) || echo none)"
say hda-driver-before "$( [ -e /sys/bus/pci/devices/$HDA/driver ] && basename $(readlink /sys/bus/pci/devices/$HDA/driver) || echo none)"
mkdir -p /etc/horcrux/occlumency
printf '%s\n%s\n' "$XHCI" "$HDA" > /etc/horcrux/occlumency/devices.list
say claim "$(vfio-claim /etc/horcrux/occlumency/devices.list 2>&1 | tr '\n' ';')"
say xhci-driver-after "$(basename $(readlink /sys/bus/pci/devices/$XHCI/driver 2>/dev/null))"
say hda-driver-after "$(basename $(readlink /sys/bus/pci/devices/$HDA/driver 2>/dev/null))"
say iommu-groups "$(ls /sys/kernel/iommu_groups | wc -l)"
say xhci-group-members "$(ls /sys/bus/pci/devices/$XHCI/iommu_group/devices | wc -l)"
chmod 0666 /dev/net/tun 2>/dev/null

# The VMs boot the PACKAGES (what `emerge sys-apps/horcrux-usbvm-image horcrux-audiovm-image` installs in /usr/share/horcrux/{usbvm,audiovm}): the host verifies them
# against the pinned release key at every start and boots its own copy. Only a hostile USB VM is not a package (a package must not contain one): image_source = "files",
# the lab's own hostile initramfs, the PACKAGED USB VM kernel.
PK=/usr/share/horcrux
L2KP=$PK/audiovm/vmlinuz   # the kernel of the lab's domain guests: any of the two (vsock and a console are all a domain needs)
cfg() { # cfg [USB_HOSTILE_MODE]
	local ua="hx_lab=1 loglevel=4 $L2K"; local aa="hx_lab=1 loglevel=4 $L2K"
	local usrc=""
	[ -n "$1" ] && ua="$ua hx_hostile=$1" && usrc="image_source = \"files\"
kernel = \"$PK/usbvm/vmlinuz\"
initrd = \"/opt/l2/initrd-usbvm-hostile.gz\""
	cat > /etc/horcrux/occlumency/svcvm.toml <<EOT
[usb]
enabled = true
devices = ["$XHCI"]
mem_mb = 256
$usrc
append = "$ua"
hang_secs = 20
boot_secs = 90
prompt_timeout_secs = 60
restart = { max_per_hour = 3, backoff_secs = [1, 2, 3] }
[audio]
enabled = true
devices = ["$HDA"]
mem_mb = 256
append = "$aa"
hang_secs = 20
boot_secs = 90
restart = { max_per_hour = 3, backoff_secs = [1, 2, 3] }
EOT
}
cfg_img() { # cfg_img VM(usb|audio) IMAGE_DIR IMAGE_STORE TRUST_KEY: only that VM, from that package directory, with that store and that pinned key
	local dev="$XHCI"; [ "$1" = audio ] && dev="$HDA"
	cat > /etc/horcrux/occlumency/svcvm.toml <<EOT
trust_key = "$4"
[$1]
enabled = true
devices = ["$dev"]
mem_mb = 256
image_dir = "$2"
image_store = "$3"
append = "hx_lab=1 loglevel=4 $L2K"
hang_secs = 20
boot_secs = 90
restart = { max_per_hour = 3, backoff_secs = [1, 2, 3] }
EOT
}
SUP=""
if [ "$HX_INIT" = systemd ]; then
	start_sup() { systemctl reset-failed horcrux-svcvm 2>/dev/null; systemctl start horcrux-svcvm; }
	suplog() { journalctl -u horcrux-svcvm --no-pager 2>&1 | tail -n 200; }
	stop_sup() { journalctl -u horcrux-svcvm --no-pager > $LOG/svcvmd.log 2>&1; systemctl stop horcrux-svcvm 2>/dev/null; }
else
	start_sup() { horcrux svcvm run > $LOG/svcvmd.log 2>&1 & SUP=$!; }
	suplog() { cat $LOG/svcvmd.log; }
	stop_sup() { kill -TERM $SUP 2>/dev/null; wait $SUP 2>/dev/null; }
fi
stop_all() {
	horcrux svcvm stop >/dev/null 2>&1; sleep 2; stop_sup
	for f in usbvm.up audiovm.up usbvm-status.json audiovm-status.json usb-devices.json svcvmd.pid usbvm.pid audiovm.pid; do rm -f "/run/horcrux/occlumency/$f"; done
	for vmn_ in hx-usbvm hx-audiovm; do pkill -x $vmn_ 2>/dev/null; pkill -f "process=$vmn_" 2>/dev/null; done
	sleep 1; : > $LOG/usbvm-console.log; : > $LOG/audiovm-console.log
}
reset_state() { rm -f /var/lib/horcrux/migrate/m7/svcvm/state.json; }

# the domains the host knows (written by the domains side on a real host: the policy lane reads the same file)
cat > $RUN/domains.json <<'EOT'
[{"id":"work1","label":"blue","vsock_cid":1001,"taps":[],"is_netvm":false},{"id":"bad1","label":"red","vsock_cid":1002,"taps":[],"is_netvm":false}]
EOT
cfg ""; horcrux svcvm check-config > /tmp/cc.txt 2>&1; say config-check "$(cat /tmp/cc.txt)"
start_sup
if wait_for 200 usbup; then say usbvm-up yes; else say usbvm-up no; echo '--- diag'; suplog; ls -la $RUN $LOG; tail -20 $LOG/usbvm-qemu.log; tail -30 $LOG/usbvm-console.log; fi
if wait_for 120 audioup; then say audiovm-up yes; else say audiovm-up no; echo '--- diag'; suplog; tail -20 $LOG/audiovm-qemu.log; tail -30 $LOG/audiovm-console.log; fi
# who runs the supervisor (judged as leg.* checks in l1-run.py; the 99 checks of both legs are the same)
say pid1 "$(cat /proc/1/comm)"
if [ "$HX_INIT" = systemd ]; then
	MP=$(systemctl show horcrux-svcvm -p MainPID --value 2>/dev/null)
	say unit "$(systemctl show horcrux-svcvm -p ActiveState -p FragmentPath -p UnitFileState | tr '\n' ' ')"
	say unit-main-pid-cgroup "$(cat /proc/${MP:-0}/cgroup 2>/dev/null | tr '\n' ' ')"
	say unit-main-pid-capbnd "$(sed -n 's/^CapBnd:\s*//p' /proc/${MP:-0}/status 2>/dev/null)"
fi
UQ=$(cat $RUN/usbvm.pid 2>/dev/null); AQ=$(cat $RUN/audiovm.pid 2>/dev/null)
say usbvm-uid "$(ps -o uid= -p $UQ | tr -d ' ')"
say usbvm-seccomp "$(awk '/^Seccomp:/{print $2}' /proc/$UQ/status)"
say usbvm-nonewprivs "$(awk '/^NoNewPrivs:/{print $2}' /proc/$UQ/status)"
say usbvm-capeff "$(awk '/^CapEff:/{print $2}' /proc/$UQ/status)"
say usbvm-vfio-fd "$(ls -l /proc/$UQ/fd 2>/dev/null | grep -c /dev/vfio/)"
say usbvm-cmdline-has-disk-or-net "$(tr '\0' ' ' < /proc/$UQ/cmdline | grep -c -- '-drive\|-hda\|-cdrom\|-netdev')"
say audiovm-uid "$(ps -o uid= -p $AQ | tr -d ' ')"
say audiovm-seccomp "$(awk '/^Seccomp:/{print $2}' /proc/$AQ/status)"
say audiovm-vfio-fd "$(ls -l /proc/$AQ/fd 2>/dev/null | grep -c /dev/vfio/)"
say supervisor-isolated "$(jq_ $RUN/usbvm-status.json "d.get('isolated')")"
say audiovm-console-sound "$(grep 'OCCA|snd' $LOG/audiovm-console.log | tail -1 | tr -d '\r')"
# the VMs run the PACKAGES: the kernel in QEMU's command line is the host's own verified copy of the package's, and the host says which image is active
say usbvm-kernel "$(tr '\0' ' ' < /proc/$UQ/cmdline | grep -o -- '-kernel [^ ]*')"
say audiovm-kernel "$(tr '\0' ' ' < /proc/$AQ/cmdline | grep -o -- '-kernel [^ ]*')"
say usbvm-initrd "$(tr '\0' ' ' < /proc/$UQ/cmdline | grep -o -- '-initrd [^ ]*')"
say usbvm-image-status "$(horcrux svcvm image status usb 2>&1 | tr '\n' '|')"
say audiovm-image-status "$(horcrux svcvm image status audio 2>&1 | tr '\n' '|')"
say usbvm-image-note "$(cat $RUN/usbvm-image.json 2>/dev/null)"
say vm-messages "$(horcrux svcvm status --json | python3 -c "import json,sys;d=json.load(sys.stdin);print(d['usb']['message'],d['audio']['message'])")"
say audiovm-mixer "$(grep 'OCCA|mixer' $LOG/audiovm-console.log | head -8 | tr -d '\r' | tr '\n' ';' | cut -c1-900)"

# long-lived domains: their pid and vsock device are the "untouched" evidence for every hostile case below
for n in w1 u1; do
	qemu-system-x86_64 -name dom-$n -machine q35,accel=kvm -cpu host -m 128 -smp 1 -nodefaults -no-user-config -display none -no-reboot \
		-kernel $L2KP -initrd /opt/l2/initrd-domain.gz -append "console=ttyS0 quiet panic=-1 $L2K hx_hold=1" -serial file:$LOG/dom-$n.log \
		-device vhost-vsock-pci,guest-cid=$([ $n = w1 ] && echo 1401 || echo 1402) -pidfile /run/dom-$n.pid -daemonize
done
DPID_W=$(cat /run/dom-w1.pid); DPID_U=$(cat /run/dom-u1.pid)
# the witnesses must be up before anything is judged by them (a domain that died at its own boot is the lab's fault, and says so)
dom_up() { grep -qa 'OCCD|domain|finished' $LOG/dom-$1.log 2>/dev/null; }
if wait_for 120 dom_up w1 && wait_for 120 dom_up u1; then say domains-booted yes; else say domains-booted "no w1=$(tail -c 300 $LOG/dom-w1.log | tr -d '\r' | tr '\n' '|') u1=$(tail -c 300 $LOG/dom-u1.log | tr -d '\r' | tr '\n' '|')"; fi
domains_same() { [ "$(cat /run/dom-w1.pid)" = "$DPID_W" ] && kill -0 $DPID_W 2>/dev/null && [ "$(cat /run/dom-u1.pid)" = "$DPID_U" ] && kill -0 $DPID_U 2>/dev/null; }

# ------------------------------------------------------------- USB: nothing is bound before the owner answers
if want usb; then
say phase usb
# a fresh start of both VMs: the prompts of the first boot have timed out while the domains were booting (timeout = deny is judged below), so the owner's turn starts with new ones
stop_all; reset_state; cfg ""; start_sup
wait_for 200 usbup; wait_for 120 audioup
wait_for 90 grep -q 'OCCU|state|.*serial=KBDA' $LOG/usbvm-console.log
npending() { local n; n=$(jq_ $RUN/usb-devices.json "len(d.get('pending',[]))"); [ -n "$n" ] && [ "$n" -ge 3 ]; }   # evaluated on every try: the file does not exist until the host has heard the first report
wait_for 60 npending
sleep 3
say usb-seen "$(jq_ $RUN/usb-devices.json "' '.join(x['key'].split(':')[2].split('@')[0]+':'+x['decision'] for x in d['devices'])")"
say usb-before-answer "$(last_state)"
say usb-pending "$(horcrux svcvm pending 2>&1 | tr '\n' '|')"
pid_of() { python3 -c "
import json
d=json.load(open('$RUN/usb-devices.json'))
for x in d['devices']:
    if '$1' in x['key'] and x.get('pending'): print(x['pending']); break" 2>/dev/null; }
PA=$(pid_of KBDA); PB=$(pid_of KBDB); PD=$(pid_of DISK1); PC=$(pid_of KBDC)
say usb-prompts "kbda=$PA kbdb=$PB disk=$PD kbdc=$PC"
# the owner: A yes, B no, the disk to work1 read-only; a keyboard may not be given to a domain, the disk may not be given to the host or to nobody
horcrux svcvm allow $PA --domain work1 > /tmp/r1.txt 2>&1; say refuse-keyboard-to-domain "$? $(tr '\n' ' ' < /tmp/r1.txt | cut -c1-120)"
horcrux svcvm allow $PD --domain host > /tmp/r2.txt 2>&1; say refuse-storage-to-host "$? $(tr '\n' ' ' < /tmp/r2.txt | cut -c1-120)"
horcrux svcvm allow $PD > /tmp/r3.txt 2>&1; say refuse-storage-without-domain "$? $(tr '\n' ' ' < /tmp/r3.txt | cut -c1-120)"
horcrux svcvm allow $PA > /dev/null 2>&1; say allow-kbda "$?"
horcrux svcvm deny $PB > /dev/null 2>&1; say deny-kbdb "$?"
horcrux svcvm allow $PD --domain work1 --read-only > /dev/null 2>&1; say allow-disk-to-work1 "$?"
wait_for 40 bash -c "last=\$(grep 'OCCU|state|' $LOG/usbvm-console.log | tail -1); echo \"\$last\" | grep -q 'serial=DISK1 auth=1'"
sleep 3
say usb-after-answer "$(last_state)"
say usb-devices-doc "$(jq_ $RUN/usb-devices.json "' '.join(x['key'].split(':')[2].split('@')[0]+'='+x['decision']+'/'+str(x['target']) for x in d['devices'])")"
# timeouts: KBDC (behind the hub) was never answered
wait_for 100 bash -c "[ \"\$(python3 -c \"import json;print(len(json.load(open('$RUN/usb-devices.json')).get('pending',[])))\")\" = 0 ]"
sleep 3
say usb-after-timeout "$(last_state)"
say usb-timeout-pending "$(jq_ $RUN/usb-devices.json "len(d['pending'])")"
say usb-timeout-audit "$(grep -c 'prompt-timeout-denied' $ST/audit.jsonl)"
DKEY=$(python3 -c "
import json
d=json.load(open('$RUN/usb-devices.json'))
print([x['key'] for x in d['devices'] if 'DISK1' in x['key']][0])")
horcrux svcvm revoke "$DKEY" > /dev/null 2>&1; say revoke-disk "$?"
wait_for 30 bash -c "last=\$(grep 'OCCU|state|' $LOG/usbvm-console.log | tail -1); echo \"\$last\" | grep -q 'serial=DISK1 auth=0'"
sleep 2
say usb-after-revoke "$(last_state)"
fi

# ------------------------------------------------------------- hostile USB VM and containment
if want contain; then
say phase contain
AQ0=$(cat $RUN/audiovm.pid)
# crash: kill the USB VM's QEMU; the supervisor restarts it; A (approved) is authorized again without asking, B stays denied, KBDC asks again; audio VM untouched
UQ=$(cat $RUN/usbvm.pid); kill -9 $UQ
wait_for 60 bash -c "[ -f $RUN/usbvm.pid ] && [ \"\$(cat $RUN/usbvm.pid)\" != \"$UQ\" ]"
wait_for 120 usbup
wait_for 90 bash -c "last=\$(grep 'OCCU|state|' $LOG/usbvm-console.log | tail -1); echo \"\$last\" | grep -q 'serial=KBDA auth=1'"
sleep 5
say crash-restarted "$([ "$(cat $RUN/usbvm.pid)" != "$UQ" ] && echo yes || echo no)"
say crash-last "$(jq_ $RUN/usbvm-status.json "d.get('last_crash',{}).get('reason','')")"
say crash-state "$(last_state)"
say crash-kbda-remembered "$(last_state | grep -c 'serial=KBDA auth=1')"
say crash-kbdb-still-denied "$(last_state | grep -c 'serial=KBDB auth=0')"
say crash-kbdc-asks-again "$(jq_ $RUN/usb-devices.json "len([p for p in d['pending'] if 'KBDC' in p['key']])")"
say crash-audiovm-untouched "$([ "$(cat $RUN/audiovm.pid)" = "$AQ0" ] && kill -0 $AQ0 && echo yes || echo no)"
say crash-domain-untouched "$(domains_same && echo yes || echo no)"

# lying USB VM
stop_all; reset_state; cfg lie; start_sup
wait_for 150 usbup; wait_for 90 grep -q 'OCCU|state|.*serial=KBDA' $LOG/usbvm-console.log; sleep 8
say lie-state "$(last_state)"
say lie-authorized "$(nauth)"
say lie-pending "$(jq_ $RUN/usb-devices.json "' '.join(sorted(p['kind']+':'+p['key'].split(':')[2].split('@')[0] for p in d['pending']))")"
say lie-fake-keyboards-held "$(jq_ $RUN/usb-devices.json "len([x for x in d['devices'] if 'FAKE' in x['key'] and x['decision']=='hold'])")"
say lie-domain-untouched "$(domains_same && echo yes || echo no)"
say lie-audiovm-untouched "$(kill -0 $(cat $RUN/audiovm.pid) 2>/dev/null && echo yes || echo no)"

# flooding USB VM
stop_all; reset_state; cfg flood; start_sup
wait_for 150 usbup; sleep 20
say flood-bad-reports "$(jq_ $RUN/usb-devices.json "d.get('bad_reports')")"
say flood-last-error "$(jq_ $RUN/usb-devices.json "d.get('last_error')")"
say flood-pending "$(python3 -c "import json;print(len(json.load(open('$ST/state.json'))['pending']))" 2>/dev/null || echo 0)"
say flood-authorized "$(nauth)"
t0=$(date +%s%N); horcrux svcvm status --json > /dev/null; say flood-host-cli-ms "$(( ($(date +%s%N)-t0)/1000000 ))"
say flood-domain-untouched "$(domains_same && echo yes || echo no)"

# hanging USB VM: killed and restarted
stop_all; reset_state; cfg hang; start_sup
wait_for 150 usbup; UQ=$(cat $RUN/usbvm.pid)
wait_for 90 bash -c "[ \"\$(cat $RUN/usbvm.pid 2>/dev/null)\" != \"$UQ\" ]"
say hang-restarted "$([ "$(cat $RUN/usbvm.pid 2>/dev/null)" != "$UQ" ] && echo yes || echo no)"
say hang-last "$(jq_ $RUN/usbvm-status.json "d.get('last_crash',{}).get('reason','')")"
say hang-domain-untouched "$(domains_same && echo yes || echo no)"

fi
# boot-looping USB VM: ends FAILED, stays down; no device for anybody, in no state on the way there; the audio VM and the domains are not touched
if want contain || want loop; then
say phase loop
stop_all; reset_state; cfg crash; start_sup
( for i in $(seq 1 400); do ps -eo args | grep '[q]emu-system.*hx-usbvm' | head -1 > /tmp/qargs.tmp; [ -s /tmp/qargs.tmp ] && { mv /tmp/qargs.tmp /tmp/qargs; break; }; sleep 0.2; done ) &
# Progress, not a clock: the supervisor must move (state or restart counter) at least every boot_secs (90) + the longest pause (3) + a margin.
TL=/tmp/loop-timeline; : > $TL
wait_state $RUN/usbvm-status.json failed 130 $TL > /tmp/loop-wait.out; say loop-wait-rc "$?"
say loop-wait-last "$(cat /tmp/loop-wait.out)"
say loop-timeline "$(tr '\n' ';' < $TL)"
sleep 3
say loop-state "$(jq_ $RUN/usbvm-status.json "d.get('state')")"
say loop-restarts "$(jq_ $RUN/usbvm-status.json "d.get('total_restarts')")"
say loop-up-marker "$([ -f $RUN/usbvm.up ] && echo present || echo absent)"
say loop-devices-doc "$(jq_ $RUN/usb-devices.json "d.get('vm_up')")"
say loop-authorized "$(nauth)"
# Locked in EVERY state, not only at the end: the console log keeps every boot of the USB VM (append), so count over the whole run.
say loop-boots "$(grep -c 'OCCU|boot|' $LOG/usbvm-console.log)"
say loop-boots-not-locked "$(grep 'OCCU|boot|' $LOG/usbvm-console.log | grep -vc 'authorized_default=0')"
say loop-ever-authorized "$(grep 'OCCU|state|' $LOG/usbvm-console.log | grep -c 'auth=1')"
say loop-ever-bound "$(grep 'OCCU|state|' $LOG/usbvm-console.log | grep -c 'bound=[1-9]')"
say loop-qemu-left "$(pgrep -x hx-usbvm | wc -l)"
say loop-qemu-args "$(tr ' ' '\n' < /tmp/qargs 2>/dev/null | grep -a -A1 'chardev\|serial\|sandbox' | tr '\n' ' ' | cut -c1-500)"
say loop-console-seen "$(tr -d '\r' < $LOG/usbvm-console.log | grep -a 'OCCU|boot\|OCCU|hostile' | cut -c1-70 | tr '\n' '|')"
say loop-qemu-log "$(tail -c 300 $LOG/usbvm-qemu.log 2>/dev/null | tr '\n' '|')"
say loop-domain-untouched "$(domains_same && echo yes || echo no)"
# which domain, and why (a domain VM that dies on its own is not the supervisor's doing: its log and the kernel's OOM lines say which)
say loop-domains "w1=$(kill -0 $DPID_W 2>/dev/null && echo up || echo DEAD) u1=$(kill -0 $DPID_U 2>/dev/null && echo up || echo DEAD) oom-lines=$(dmesg 2>/dev/null | grep -ci 'out of memory\|oom-kill') free-mb=$(awk '/MemAvailable/{print int($2/1024)}' /proc/meminfo)"
for n in w1 u1; do kill -0 $(cat /run/dom-$n.pid 2>/dev/null) 2>/dev/null || say loop-domain-$n-log "$(tail -c 400 $LOG/dom-$n.log | tr -d '\r' | tr '\n' '|')"; done
say loop-audiovm-up "$([ -f $RUN/audiovm.up ] && echo yes || echo no)"
fi
if want contain; then
# the way back: a good image and a restart give the devices back (the state was reset above, so the keyboards ask again)
stop_all; cfg ""; start_sup
wait_for 150 usbup; wait_for 60 grep -q 'OCCU|state|.*serial=KBDA' $LOG/usbvm-console.log; sleep 5
say recovery-usbvm-up "$([ -f $RUN/usbvm.up ] && echo yes || echo no)"
say recovery-pending "$(jq_ $RUN/usb-devices.json "len(d['pending'])")"
say recovery-domain-untouched "$(domains_same && echo yes || echo no)"
fi

# ------------------------------------------------------------- the packaged images are checked at every start: a failed check keeps USB locked and sound off
if want image; then
say phase image
flip() { python3 - "$1" <<'P'
import sys
p = sys.argv[1]; b = bytearray(open(p, "rb").read()); b[len(b) // 2] ^= 1; open(p, "wb").write(b)
P
}
badcopy() { rm -rf $BAD/$1; mkdir -p $BAD/$1; cp -r $PK/$2 $BAD/$1/$2; }
img_case() { # img_case NAME VM(usb|audio) IMAGE_DIR IMAGE_STORE TRUST_KEY: the VM must NOT start, and the owner must be told why
	local cn=$1 vm=$2 vmn=${2}vm
	stop_all; reset_state; rm -rf "$4"
	cfg_img $vm "$3" "$4" "$5"; start_sup
	wait_for 60 bash -c "grep -Eq '\"state\": ?\"(backoff|failed)\"' $RUN/$vmn-status.json 2>/dev/null"
	sleep 2
	say img-$cn-state "$(jq_ $RUN/$vmn-status.json "d.get('state')")"
	say img-$cn-up "$([ -f $RUN/$vmn.up ] && echo yes || echo no)"
	say img-$cn-qemu "$(pgrep -x hx-$vmn | wc -l)"
	say img-$cn-driver "$(basename $(readlink /sys/bus/pci/devices/$([ $vm = usb ] && echo $XHCI || echo $HDA)/driver 2>/dev/null))"
	say img-$cn-host-usb "$(ls /sys/bus/usb/devices 2>/dev/null | wc -l)"
	say img-$cn-message "$(horcrux svcvm status --json | python3 -c "import json,sys;d=json.load(sys.stdin);print(d['$vm']['message'])")"
	say img-$cn-cli "$(horcrux svcvm status | grep '^  !' | tr '\n' ' ' | cut -c1-500)"
	say img-$cn-verify "$(horcrux svcvm image verify $vm "$3" --key "$5" 2>&1 | tr '\n' ' ' | cut -c1-300)"
}
badcopy changed usbvm; flip $BAD/changed/usbvm/initrd.img
img_case usb-changed usb $BAD/changed/usbvm $BAD/store1 /usr/share/openpgp-keys/errantsolutions.asc
badcopy kernel usbvm; flip $BAD/kernel/usbvm/vmlinuz
img_case usb-changed-kernel usb $BAD/kernel/usbvm $BAD/store2 /usr/share/openpgp-keys/errantsolutions.asc
badcopy unsigned usbvm; rm -f $BAD/unsigned/usbvm/manifest.json.asc
img_case usb-unsigned usb $BAD/unsigned/usbvm $BAD/store3 /usr/share/openpgp-keys/errantsolutions.asc
img_case usb-wrongkey usb $PK/usbvm $BAD/store4 /opt/l2/other-key.asc
mkdir -p $BAD/store5; echo '{"newest": 99999999999}' > $BAD/store5/state.json   # a host that already accepted a newer image meets this older (replayed) one
stop_all; reset_state; cfg_img usb $PK/usbvm $BAD/store5 /usr/share/openpgp-keys/errantsolutions.asc; start_sup
wait_for 60 bash -c "grep -Eq '\"state\": ?\"(backoff|failed)\"' $RUN/usbvm-status.json 2>/dev/null"; sleep 2
say img-usb-older-up "$([ -f $RUN/usbvm.up ] && echo yes || echo no)"
say img-usb-older-message "$(horcrux svcvm status --json | python3 -c "import json,sys;d=json.load(sys.stdin);print(d['usb']['message'])")"
img_case usb-wrongkind usb $PK/audiovm $BAD/store6 /usr/share/openpgp-keys/errantsolutions.asc
badcopy achanged audiovm; flip $BAD/achanged/audiovm/initrd.img
img_case audio-changed audio $BAD/achanged/audiovm $BAD/store7 /usr/share/openpgp-keys/errantsolutions.asc
# the way back: the real packages and a restart give both VMs back
stop_all; reset_state; cfg ""; start_sup
wait_for 150 usbup; wait_for 120 audioup
say img-restored "usb=$([ -f $RUN/usbvm.up ] && echo yes || echo no) audio=$([ -f $RUN/audiovm.up ] && echo yes || echo no)"
fi

# ------------------------------------------------------------- audio
mkdom() { # mkdom NAME CID KERNEL_ARGS: a domain guest with a vsock device and nothing else
	qemu-system-x86_64 -name dom-$1 -machine q35,accel=kvm -cpu host -m 128 -smp 1 -nodefaults -no-user-config -display none -no-reboot \
		-kernel $L2KP -initrd /opt/l2/initrd-domain.gz -append "console=ttyS0 quiet panic=-1 $L2K $3" \
		-serial file:$LOG/dom-$1.log -device vhost-vsock-pci,guest-cid=$2 -pidfile /run/dom-$1.pid -daemonize
}
if want audio; then
say phase audio
wait_for 120 audioup
if ! usbup; then stop_all; cfg ""; start_sup; wait_for 150 usbup; wait_for 120 audioup; fi
play() { # play NAME CID FREQ SECS EXTRA
	mkdom $1 $2 "hx_tone=$3 hx_secs=$4 $5"; sleep 5; wait_for $(( $4 + 90 )) bash -c "! kill -0 \$(cat /run/dom-$1.pid 2>/dev/null) 2>/dev/null"; }
say audio-rules "$(horcrux svcvm audio list | tr '\n' '|')"
play a1 1001 440 6 "hx_probe=4312"            # work1 (blue): may play; also probes the capture port
play b1 1002 977 6 ""                         # bad1 (red): muted by default: read and discarded at the host
play c1 1099 2711 6 ""                        # a CID the host does not know: refused
sleep 2
say dom-a1 "$(grep -a 'OCCD' $LOG/dom-a1.log | tr -d '\r' | tr '\n' '|')"
say dom-b1 "$(grep -a 'OCCD' $LOG/dom-b1.log | tr -d '\r' | tr '\n' '|')"
say dom-c1 "$(grep -a 'OCCD' $LOG/dom-c1.log | tr -d '\r' | tr '\n' '|')"
say audio-audit "$(grep 'audio-stream-ended' $ST/audit.jsonl | python3 -c "
import sys,json
for l in sys.stdin:
    d=json.loads(l)['detail']; print(d['domain'],'fwd=%d muted=%d played=%s'%(d['forwarded'],d['muted_discarded'],d['played']),end=';')")"
say audio-vm-streams "$(grep 'OCCA|stream' $LOG/audiovm-console.log | tr -d '\r' | tr '\n' ';')"
say refuse-capture-via-cli "$(horcrux svcvm audio set work1 --capture true 2>&1 | tr '\n' ' ' | cut -c1-160)"
# the owner unmutes bad1: now its sound plays (a different tone, so the recording tells the two apart)
horcrux svcvm audio set bad1 --play true > /dev/null 2>&1; say unmute-bad1 "$?"
play b2 1002 1531 6 ""
say dom-b2 "$(grep -a 'OCCD' $LOG/dom-b2.log | tr -d '\r' | tr '\n' '|')"
say audio-vm-streams2 "$(grep 'OCCA|stream' $LOG/audiovm-console.log | tr -d '\r' | tr '\n' ';')"
say audiovm-console-tail "$(tail -12 $LOG/audiovm-console.log | tr -d '\r' | tr '\n' '|' | cut -c1-900)"
horcrux svcvm audio set bad1 --play false > /dev/null 2>&1
# crash of the audio VM: restarted, the USB VM and the long-lived domains untouched
UQ0=$(cat $RUN/usbvm.pid); AQ=$(cat $RUN/audiovm.pid); kill -9 $AQ
wait_for 60 bash -c "[ \"\$(cat $RUN/audiovm.pid 2>/dev/null)\" != \"$AQ\" ]"; wait_for 120 audioup
say audio-crash-restarted "$([ "$(cat $RUN/audiovm.pid)" != "$AQ" ] && echo yes || echo no)"
say audio-crash-usbvm-untouched "$([ "$(cat $RUN/usbvm.pid)" = "$UQ0" ] && echo yes || echo no)"
say audio-crash-domain-untouched "$(domains_same && echo yes || echo no)"
fi
say final-audit-lines "$(wc -l < $ST/audit.jsonl)"
stop_all
# ------------------------------------------------------------- no login: the packaged images booted by hand on a serial line that takes input; what is typed into it must be answered by nothing
# (the supervisor's own console is output only; this shows the IMAGE has no getty and no shell on its console, which is what would matter on any console). A control image with a shell on the
# console is booted the same way and MUST answer: the judge is shown to see an answer.
if want nologin; then
say phase nologin
nl() { # nl NAME CID KERNEL INITRD MARKER [QEMU ARGS]: boot it with the serial line on a pair of FIFOs, type at it, report what came back after what we typed
	local n=$1 f=/run/nl-$1 mark
	rm -f $f.in $f.out $f.log; mkfifo $f.in $f.out
	qemu-system-x86_64 -name nl-$n -machine q35,accel=kvm -cpu host -m 256 -smp 1 -nodefaults -no-user-config -display none -no-reboot \
		-kernel "$3" -initrd "$4" -append "console=ttyS0 panic=-1 loglevel=4 hx_lab=1 $L2K" -serial pipe:$f -device vhost-vsock-pci,guest-cid=$2 ${6:-} -pidfile $f.pid -daemonize
	cat $f.out > $f.log 2>/dev/null & local rd=$!
	if wait_for 150 grep -q "$5" $f.log; then say nologin-$n-up "yes"; else say nologin-$n-up "no: $(tail -c 300 $f.log | tr -d '\r' | tr '\n' '|')"; fi
	sleep 4; say nologin-$n-alive "$(kill -0 $(cat $f.pid 2>/dev/null) 2>/dev/null && echo yes || echo no) exited=$(grep -c 'agent|exited' $f.log)"
	mark=$(wc -c < $f.log)
	# what a person at a terminal would try: Enter, a user name, a command whose ANSWER (7006652) is not in what we type, Ctrl-C, Ctrl-D, Esc
	timeout 8 sh -c "printf '\\r\\nroot\\r\\nid\\r\\necho \$((1234*5678))\\r\\n\\003\\004\\033\\r\\n' > $f.in" &   # bounded: a writer to a FIFO nobody reads would wait for ever
	local wr=$!
	sleep 6
	say nologin-$n-after "$(tail -c +$((mark+1)) $f.log | tr -d '\000' | tr '\r\n' '  ' | cut -c1-600)"
	kill $(cat $f.pid 2>/dev/null) 2>/dev/null; kill $rd $wr 2>/dev/null; rm -f $f.in $f.out
}
nl usb 1301 $PK/usbvm/vmlinuz $PK/usbvm/initrd.img 'OCCU|boot'
nl audio 1302 $PK/audiovm/vmlinuz $PK/audiovm/initrd.img 'OCCA|snd' "-audiodev none,id=nl0 -device intel-hda -device hda-output,audiodev=nl0"   # the audio VM's agent ends without a sound chip
nl control 1303 $PK/usbvm/vmlinuz /opt/l2/initrd-shell-control.gz 'OCCU|boot|control'
fi
say done all
sync
poweroff -f

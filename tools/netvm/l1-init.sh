#!/bin/bash
# PID 1 of the L1 "host" in the nested net VM test. Everything it learns is printed as `OCC1|key|value` on the serial console; the judge (l1-judge.py)
# decides. The host kernel is the hardened reference kernel WITHOUT any NIC driver; the one NIC it sees (a virtio card from L0) is claimed by vfio-pci,
# handed to the net VM through the real supervisor (`horcrux netvm run`), and the domains get their network only through it.
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
exec 2>&1
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t devtmpfs dev /dev 2>/dev/null; mkdir -p /dev/pts /run /tmp /sys/fs/cgroup /var/log/horcrux /var/lib/horcrux
mount -t devpts devpts /dev/pts; mount -t tmpfs tmpfs /run; mount -t tmpfs tmpfs /tmp; mount -t cgroup2 none /sys/fs/cgroup 2>/dev/null
mount -t securityfs none /sys/kernel/security 2>/dev/null
# a kernel message (the TSC refinement, seconds after boot) printed in the middle of a report line made `host-routes` unreadable and failed host-no-route (run 71015): no kernel message on the console
echo 1 > /proc/sys/kernel/printk 2>/dev/null
say() { echo "OCC1|$1|$2"; }
PORT=$(tr ' ' '\n' < /proc/cmdline | sed -n 's/^hx_port=//p')
TLSPORT=$(tr ' ' '\n' < /proc/cmdline | sed -n 's/^hx_tls_port=//p')
STEP=$(tr ' ' '\n' < /proc/cmdline | sed -n 's/^hx_steps=//p'); STEP=${STEP:-all}
want() { [ "$STEP" = all ] || case ",$STEP," in *",$1,"*) return 0;; *) return 1;; esac; }
status_field() { python3 -c "import json,sys; d=json.load(open('/run/horcrux/occlumency/netvm-status.json')); print(d.get('$1',''))" 2>/dev/null; }
wait_for() { # wait_for SECONDS COMMAND...
	local n=$1; shift; while [ $n -gt 0 ]; do "$@" && return 0; sleep 1; n=$((n-1)); done; return 1; }
up() { [ -f /run/horcrux/occlumency/netvm.json ]; }
wait_con() { wait_for $2 grep -aq "$1" /var/log/horcrux/netvm-console.log; }   # the hostile image says what it did on its console; nested boots are slow under load, so wait for the event, not for a clock
state() { status_field state; }
say kernel "$(uname -r)"
say lockdown "$(cat /sys/kernel/security/lockdown 2>/dev/null)"
# hardware-backed network devices only (lo and the tunnel stub sit0 have no /device)
say host-netdevs "$(for n in /sys/class/net/*; do [ -e "$n/device" ] && basename "$n"; done | tr '\n' ' ')"
say host-nic-config "$(zcat /proc/config.gz | grep -c '^CONFIG_ETHERNET=y\|^CONFIG_VIRTIO_NET=y\|^CONFIG_WLAN=y')"
say host-modules "$(wc -l < /proc/modules)"
say host-routes "$(ip route | wc -l)"
say host-listeners "$(ss -H -tuln 2>/dev/null | wc -l)"
NIC=""; for d in /sys/bus/pci/devices/*; do [ "$(cut -c1-4 $d/class)" = 0x02 ] && NIC=$(basename $d); done
say nic "$NIC"
say nic-driver-before "$( [ -e /sys/bus/pci/devices/$NIC/driver ] && basename $(readlink /sys/bus/pci/devices/$NIC/driver) || echo none)"
echo "$NIC" > /tmp/devices.list; mkdir -p /etc/horcrux/occlumency; cp /tmp/devices.list /etc/horcrux/occlumency/devices.list
say claim "$(vfio-claim /tmp/devices.list 2>&1 | tr '\n' ';')"
say nic-driver-after "$(basename $(readlink /sys/bus/pci/devices/$NIC/driver 2>/dev/null))"
say iommu-groups "$(ls /sys/kernel/iommu_groups | wc -l)"

cfg() { # cfg MODE: write netvm.toml for the image (good = the PACKAGED Patronus image, verified by the host | a hostile test image) and the zones
	local app="loglevel=8"
	if [ "$1" = good ]; then
		# the lab's update feed has a self-made certificate: the host hands its (public) certificate to the guest on the command line; the image
		# trusts it as an extra root for its own downloads. The image itself is the package's, byte for byte, checked by the host before it boots.
		app="loglevel=8 hx_feed_ca=$(base64 -w0 /opt/l2/lab-feed.pem)"
		cat > /etc/horcrux/occlumency/netvm.toml <<EOT
[netvm]
enabled = true
nics = ["$NIC"]
zones = ["work", "untrusted"]
mem_mb = 256
kernel = "/opt/l2/guest.bzImage"
image_source = "package"
append = "$app"
hang_secs = 20
boot_secs = 90
restart = { max_per_hour = 3, backoff_secs = [1, 2, 3] }
[update_proxy]
enabled = true
upstream = "https://10.0.2.2:$TLSPORT"
trust_key = "/usr/share/horcrux/keys/release-signing.asc"
spool = "/var/spool/horcrux-update"
EOT
		return
	fi
	app="loglevel=8 hx_hostile=$1"
	cat > /etc/horcrux/occlumency/netvm.toml <<EOT
[netvm]
enabled = true
nics = ["$NIC"]
zones = ["work", "untrusted"]
mem_mb = 256
kernel = "/opt/l2/guest.bzImage"
initrd = "/opt/l2/initrd-netvm-hostile.gz"
append = "$app"
hang_secs = 20
boot_secs = 90
restart = { max_per_hour = 3, backoff_secs = [1, 2, 3] }
[update_proxy]
enabled = true
upstream = "https://10.0.2.2:$TLSPORT"
trust_key = "/usr/share/horcrux/keys/release-signing.asc"
spool = "/var/spool/horcrux-update"
EOT
}
SUP=""
start_sup() { horcrux netvm run > /var/log/horcrux/netvmd.log 2>&1 & SUP=$!; }
stop_all() { horcrux netvm stop >/dev/null 2>&1; sleep 2; kill -TERM $SUP 2>/dev/null; wait $SUP 2>/dev/null; rm -f /run/horcrux/occlumency/netvm*.json /run/horcrux/occlumency/netvmd.pid; pkill -x hx-netvm 2>/dev/null; pkill -f 'process=hx-netvm' 2>/dev/null; sleep 1; }

# Least privilege: /dev/net/tun is root-only (0600) here. QEMU, running as the VM's own uid, opens it to attach to the pre-made tap through the ACL
# that horcrux_vm::isolation puts on that one node for that one account. The lab never makes it world-accessible; the result says what the mode was.
chmod 0600 /dev/net/tun; chown root:root /dev/net/tun
say tun-mode "$(stat -c '%a %U:%G' /dev/net/tun)"
cfg good; horcrux netvm check-config > /tmp/cc.txt 2>&1; say config-check "$(cat /tmp/cc.txt)"
start_sup
sleep 40; say netvm-console-at-40s "$(tail -c 1500 /var/log/horcrux/netvm-console.log 2>&1 | tr '\n' '|')"
if wait_for 150 up; then say netvm-up yes; else say netvm-up no; echo '--- diag'; cat /var/log/horcrux/netvmd.log; cat /run/horcrux/occlumency/netvm-status.json 2>&1; ls -la /run/horcrux/occlumency /var/log/horcrux 2>&1; ps ax | grep -E 'horcrux|qemu' | grep -v grep | cut -c1-300; dmesg | tail -15; tail -20 /var/log/horcrux/netvm-qemu.log 2>/dev/null; tail -30 /var/log/horcrux/netvm-console.log 2>/dev/null; fi
QPID=$(cat /run/horcrux/occlumency/netvm.pid 2>/dev/null)
say netvm-isolated "$(status_field isolated)"
say netvm-uid "$(ps -o uid= -p $QPID | tr -d ' ')"
say netvm-seccomp "$(awk '/^Seccomp:/{print $2}' /proc/$QPID/status)"
say netvm-nonewprivs "$(awk '/^NoNewPrivs:/{print $2}' /proc/$QPID/status)"
say netvm-capeff "$(awk '/^CapEff:/{print $2}' /proc/$QPID/status)"
say netvm-vfio-fd "$(ls -l /proc/$QPID/fd 2>/dev/null | grep -c /dev/vfio/)"
say netvm-cmdline-has-disk "$(tr '\0' ' ' < /proc/$QPID/cmdline | grep -c -- '-drive\|-hda\|-cdrom')"
say zone-bridges "$(ip -o link show type bridge | awk -F': ' '{print $2}' | tr '\n' ' ')"
say bridge-addresses "$(ip -o addr show | grep -c ' hxz-')"
say netvm-json "$(cat /run/horcrux/occlumency/netvm.json)"

# domains: one per zone, benign guests on taps created by this script (the domains lane's own code is not under test here)
mkdom() { # mkdom NAME ZONE MAC
	ip tuntap add dev hxd-$1 mode tap; ip link set hxd-$1 master hxz-$2; ip link set hxd-$1 up
	qemu-system-x86_64 -name dom-$1 -machine q35,accel=kvm -cpu host -m 192 -smp 1 -nodefaults -no-user-config -display none -no-reboot \
		-kernel /opt/l2/guest.bzImage -initrd /opt/l2/initrd-domain.gz -append "console=ttyS0 quiet panic=-1 hx_port=$PORT hx_sniff=6" \
		-serial file:/var/log/horcrux/dom-$1.log -netdev tap,id=n0,ifname=hxd-$1,script=no,downscript=no -device virtio-net-pci,netdev=n0,mac=$3 \
		-pidfile /run/dom-$1.pid -daemonize
}
mkdom w1 work 52:54:00:11:00:01
mkdom u1 untrusted 52:54:00:11:00:02
reach() { grep -q 'OCCD|reach|1' /var/log/horcrux/dom-$1.log; }
reach_after() { # reach_after NAME LINES_BEFORE: a success line AFTER that many lines
	tail -n +$(( $2 + 1 )) /var/log/horcrux/dom-$1.log | grep -q 'OCCD|reach|1'; }
if wait_for 120 reach w1; then say domain-w1-online yes; else say domain-w1-online no; fi
if wait_for 60 reach u1; then say domain-u1-online yes; else say domain-u1-online no; fi
say domain-w1-hello "$(grep 'OCCD|reach|1' /var/log/horcrux/dom-w1.log | tail -1)"
say domain-w1-address "$(grep 'OCCD|address' /var/log/horcrux/dom-w1.log | tail -1)"
say domain-ports-isolated "$(bridge -d -o link show 2>/dev/null | grep -c 'hxd-.*isolated on')"
say netvm-port-isolated "$(bridge -d -o link show 2>/dev/null | grep 'hxn-' | grep -c 'isolated on')"
sleep 3
DPID_W=$(cat /run/dom-w1.pid); DIDX_W=$(cat /sys/class/net/hxd-w1/ifindex); DPID_U=$(cat /run/dom-u1.pid)
say domain-w1-pid "$DPID_W"
nftcount() { nft list counter bridge hx_netvm $1 2>/dev/null | awk '/packets/{print $2}'; }
domain_same() { [ "$(cat /run/dom-w1.pid)" = "$DPID_W" ] && kill -0 $DPID_W 2>/dev/null && [ "$(cat /sys/class/net/hxd-w1/ifindex)" = "$DIDX_W" ] && [ "$(cat /run/dom-u1.pid)" = "$DPID_U" ] && kill -0 $DPID_U 2>/dev/null; }

con() { say "$1-console" "$(tail -c 900 /var/log/horcrux/netvm-console.log 2>&1 | tr -d '\r' | tr '\n' '|')"; }
hostile_round() { # hostile_round MODE
	say "round-$1" start
	stop_all; cfg $1; start_sup
}

if want update; then
say phase update
say update-netvm-pid-before "$(cat /run/horcrux/occlumency/netvm.pid 2>/dev/null)"
# what the live net VM is: the packaged Patronus image (its banner), checked by the host before the boot (the supervisor's own log line)
say image-banner "$(grep -a 'netvm: starting' /var/log/horcrux/netvm-console.log | tail -1 | tr -d '\r')"
say image-firewall "$(grep -a 'netvm: firewall loaded (patronus)' /var/log/horcrux/netvm-console.log | tail -1 | tr -d '\r')"
say image-host-verdict "$(grep 'horcrux-netvm: image .* verified' /var/log/horcrux/netvmd.log | tail -1 | cut -c1-200)"
say image-status "$(horcrux netvm image status 2>&1 | tr '\n' ';' | cut -c1-300)"
# which kernel the live net VM was started with: the package's own (in the host's verified image store) or the lab's
say image-kernel "$(tr '\0' ' ' < /proc/$(cat /run/horcrux/occlumency/netvm.pid 2>/dev/null || echo 0)/cmdline 2>/dev/null | grep -o -e '-kernel [^ ]*' | head -1)"
say image-package-has-kernel "$([ -f /usr/share/horcrux/netvm/vmlinuz ] && echo yes || echo no)"
say image-no-test-initramfs "$([ -e /opt/l2/initrd-netvm.gz ] && echo NO || echo yes)"
# good, then the four refusals (older, changed, wrong key, no signature), each against the SAME live VM with the domain's network watched, then a newer good one
for b in good replay tampered wrongkey nosig newer; do
	if [ -f /opt/bundles/$b.hxub ]; then
		wait_for 60 up
		LB=$(wc -l < /var/log/horcrux/dom-w1.log)
		# the L0 harness serves /opt/bundles content; the net VM fetches it through its uplink and pushes it to the host
		horcrux netvm update fetch --name $b.hxub > /tmp/fetch-$b.txt 2>&1; say "update-$b-rc" "$?"
		say "update-$b-out" "$(tr '\n' ';' < /tmp/fetch-$b.txt | cut -c1-300)"
		# the host's own verdict on this bundle (the net VM's word is worth nothing) and the net VM it came through
		say "update-$b-hostlog" "$(grep 'update bundle from the net VM' /var/log/horcrux/netvmd.log | tail -1 | cut -c1-240)"
		say "update-$b-pid" "$(cat /run/horcrux/occlumency/netvm.pid 2>/dev/null)"
		say "update-$b-state" "$(state)"
		# the network is unharmed: the domain reaches L0 through this very net VM AFTER the bundle, and is the same machine
		if wait_for 45 reach_after w1 $LB; then say "update-$b-domain-reach" yes; else say "update-$b-domain-reach" no; fi
		say "update-$b-domain-same" "$(domain_same && echo yes || echo NO)"
	fi
done
say update-host-log "$(grep 'update bundle' /var/log/horcrux/netvmd.log | cut -c1-160 | tr '\n' ';')"
say spool-verified "$(ls /var/spool/horcrux-update/verified 2>/dev/null | wc -l)"
say spool-incoming "$(ls /var/spool/horcrux-update/incoming 2>/dev/null | wc -l)"
say spool-files "$(find /var/spool/horcrux-update/verified -type f 2>/dev/null | sed 's#.*/verified/##' | sort | tr '\n' ' ')"
say spool-hash "$(cd $(horcrux netvm update path 2>/dev/null) 2>/dev/null && sha256sum pkgs/a.gpkg.tar 2>/dev/null | cut -d' ' -f1)"
fi

if want crash; then
say phase crash
LB=$(wc -l < /var/log/horcrux/dom-w1.log)
hostile_round crash
wait_for 300 grep -q '"total_restarts": [1-9]' /run/horcrux/occlumency/netvm-status.json
con crash
say crash-restarts "$(status_field total_restarts)"
say crash-last "$(python3 -c "import json;print(json.load(open('/run/horcrux/occlumency/netvm-status.json')).get('last_crash'))")"
say crash-netvm-json-while-down "$(up && echo present || echo absent)"
say crash-domain-untouched "$(domain_same && echo yes || echo NO)"
fi

if want hang; then
say phase hang
hostile_round hang
wait_for 300 up; sleep 1
wait_for 120 grep -q 'hung' /run/horcrux/occlumency/netvm-status.json
wait_for 60 grep -q '"total_restarts": [1-9]' /run/horcrux/occlumency/netvm-status.json
say hang-restarted "$(status_field total_restarts)"
say hang-last "$(python3 -c "import json;print(json.load(open('/run/horcrux/occlumency/netvm-status.json')).get('last_crash'))")"
say hang-domain-untouched "$(domain_same && echo yes || echo NO)"
fi

if want frames; then
say phase frames
SBW=$(grep -c OCCD.sniff /var/log/horcrux/dom-w1.log); SBU=$(grep -c OCCD.sniff /var/log/horcrux/dom-u1.log)
hostile_round frames
wait_for 300 up; wait_con 'frames sent' 120; sleep 25
for c in drop_spoofed_mac drop_vlan drop_ethertype drop_to_host; do say "nft-$c" "$(nftcount $c)"; done
grep OCCD.sniff /var/log/horcrux/dom-w1.log | tail -n +$((SBW+1)) | while read l; do say domain-w1-sniff "$l"; done
grep OCCD.sniff /var/log/horcrux/dom-u1.log | tail -n +$((SBU+1)) | while read l; do say domain-u1-sniff "$l"; done
con frames
say frames-nft-dump "$(nft list table bridge hx_netvm 2>&1 | tr '\n\t' '| ')"
say frames-hxn-stats "$(ip -s link show hxn-work 2>&1 | tr '\n' '|')"
say frames-sniff-lines "$(grep -c OCCD.sniff /var/log/horcrux/dom-w1.log)"
say frames-domain-untouched "$(domain_same && echo yes || echo NO)"
fi

if want hostvsock; then
say phase hostvsock
V0=$(ls /var/spool/horcrux-update/verified 2>/dev/null | wc -l)
hostile_round hostvsock
wait_for 300 up; wait_con 'vsock probes done' 120; sleep 5
grep 'OCC2|vsock-probe' /var/log/horcrux/netvm-console.log | tr -d '\r' | while read l; do say netvm-probe "$l"; done
grep -a 'ERR\|OK ' /var/log/horcrux/netvm-console.log | tr -d '\r' | head -5 | while read l; do say netvm-push-verdict "$l"; done
say hostvsock-spool-changed "$([ $(ls /var/spool/horcrux-update/verified 2>/dev/null | wc -l) = $V0 ] && echo no || echo YES)"
say hostvsock-host-listeners "$(ss -H -tuln 2>/dev/null | wc -l)"
say hostvsock-host-vsock "$(ss -H --vsock -l 2>/dev/null | tr -s ' ' | tr '\n' ';')"
say hostvsock-domain-untouched "$(domain_same && echo yes || echo NO)"
fi

if want flood; then
say phase flood
hostile_round flood
wait_for 300 up; wait_con 'flood sent' 120
T0=$(date +%s%N); for i in 1 2 3 4 5 6 7 8 9 10; do sleep 1; done; T1=$(date +%s%N)
say flood-host-10s-took-ms "$(( (T1 - T0) / 1000000 ))"
say flood-status-fresh "$([ $(( $(date +%s) - $(stat -c %Y /run/horcrux/occlumency/netvm-status.json) )) -lt 5 ] && echo yes || echo no)"
say flood-domain-untouched "$(domain_same && echo yes || echo NO)"
say flood-netvm-state "$(state)"
fi

if want loop; then
say phase loop
LB=$(wc -l < /var/log/horcrux/dom-w1.log)
hostile_round reboot
wait_for 300 grep -q '"state": "failed"' /run/horcrux/occlumency/netvm-status.json
say loop-state "$(state)"
say loop-netvm-json "$(up && echo present || echo absent)"
say loop-ports "$(ip -o link show | grep -c ' hxn-')"
say loop-bridges "$(ip -o link show type bridge | grep -c hxz-)"
say loop-domain-untouched "$(domain_same && echo yes || echo NO)"
# fail closed: the domain has no way out, and the host did not start routing for it
sleep 8
say loop-domain-reach-lost "$(tail -n 3 /var/log/horcrux/dom-w1.log | grep -c 'OCCD|reach|0')"
say loop-host-routes "$(ip route | wc -l)"
say loop-host-forwarding "$(cat /proc/sys/net/ipv4/ip_forward)"
# recovery: a good image, operator restart; the same domain QEMU comes back online by itself
stop_all; cfg good; start_sup
wait_for 150 up
LA=$(wc -l < /var/log/horcrux/dom-w1.log)
if wait_for 90 reach_after w1 $LA; then say recovery-domain-online yes; else say recovery-domain-online no; fi
say recovery-domain-untouched "$(domain_same && echo yes || echo NO)"
say recovery-restarts "$(status_field total_restarts)"
fi
say done all
sync
poweroff -f

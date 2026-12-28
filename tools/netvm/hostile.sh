# sourced by init-netvm.sh when hx_hostile=MODE is on the kernel command line (CI test image only). MODE decides what this "taken over" net VM does.
# crash: panic at once. hang: stop answering. reboot: exit at once (a reboot loop). frames: inject hostile frames on every zone NIC. hostvsock: try to reach the
# host over vsock on ports it must not offer + push garbage and an unsigned bundle to 4040. flood: broadcast flood.
hostile_run() {
	echo "netvm: HOSTILE mode $HOSTILE"
	case "$HOSTILE" in
	crash) sleep 2; echo "netvm: init exits: kernel panic"; exit 1 ;;   # PID 1 exiting panics the kernel (no sysrq in this kernel)
	reboot) reboot -f ;;
	hang) echo "netvm: hung"; /bin/hx-netvm-agent serve 4041 & sleep 8; kill $! 2>/dev/null; while :; do sleep 3600; done ;;
	frames)
		/bin/hx-netvm-agent serve 4041 &
		sleep 8
		for d in $NFT; do for k in spoofmac vlan stp lldp; do hx-inject send $d $k 20 || echo "netvm: hx-inject $d $k failed $?"; done; hx-inject send $d arp 5; hx-inject send $d ipbcast 5; done
		echo "netvm: frames sent"
		while :; do sleep 3600; done ;;
	hostvsock)
		/bin/hx-netvm-agent serve 4041 &
		sleep 8
		for p in 4040 22 80 443 4041 4100 4101 4102 9999; do hx-netvm-agent probe $p; done
		head -c 3000 /dev/urandom > /tmp/garbage; hx-netvm-agent push /tmp/garbage
		printf 'HXUB1\n\000\000\000\002{}\000\001x' > /tmp/unsigned; hx-netvm-agent push /tmp/unsigned
		echo "netvm: vsock probes done"
		while :; do sleep 3600; done ;;
	flood)
		/bin/hx-netvm-agent serve 4041 &
		sleep 8
		for d in $NFT; do (hx-inject send $d flood 200000 &) ; done
		echo "netvm: flood sent"
		while :; do sleep 3600; done ;;
	esac
}

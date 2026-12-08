#!/bin/bash
# horcrux-netinstall dracut hook (cmdline stage, sourced by dracut's init from netaddon.cpio; runs BEFORE dmsquash-live parses root=).
#
# The netinstall server only boots this when an agent ARMED this machine. The hook:
#   1. loads the wired NIC drivers (copied from the same image's squashfs, same kernel, signed modules),
#   2. puts the address the firmware/iPXE got by DHCP on the NIC with that MAC (no DHCP client needed, no default route),
#   3. downloads the live squashfs into RAM (/run is tmpfs) and checks its sha256 against the value the server put on the command line,
#   4. fetches the answer file and the machine-profile bundle ONCE over HTTPS (server CA pinned) with the one-time token,
#   5. takes the address off again, so the live system's own network start sees a clean NIC.
# Any failure: a clear NETINSTALL-FAILED line on the console, then power off (nothing has touched a disk at this point).
# Kernel arguments: horcrux.netinstall=https://IP:PORT horcrux.netinstall.token= .ip=A.B.C.D/NN .mac= .edition= .sha256= .size=
#                   .ram_margin_mb=   (and root=live:/run/initramfs/squashfs.img horcrux.answers=/run/netinstall/answer.toml)

ni_say() { echo "NETINSTALL: $*" > /dev/kmsg 2>/dev/null; echo "NETINSTALL: $*" > /dev/console 2>/dev/null; }
ni_fail() {
    echo "NETINSTALL-FAILED $*" > /dev/kmsg 2>/dev/null
    { echo; echo "NETINSTALL-FAILED $*"; echo "Nothing was written to any disk. Powering off in 60 s."; } > /dev/console 2>/dev/null
    ni_down
    rm -f /run/netinstall/answer.toml /run/netinstall/bundle.tar
    sleep 60
    poweroff -f
}
ni_down() { [ -n "${ni_if:-}" ] && { ip addr flush dev "$ni_if" 2>/dev/null; ip link set "$ni_if" down 2>/dev/null; }; }

ni_main() {
    local srv tok ipm mac sum size margin i n f mem need
    srv=$(getarg horcrux.netinstall=) || return 0
    [ -n "$srv" ] || return 0
    tok=$(getarg horcrux.netinstall.token=); ipm=$(getarg horcrux.netinstall.ip=); mac=$(getarg horcrux.netinstall.mac=)
    sum=$(getarg horcrux.netinstall.sha256=); size=$(getarg horcrux.netinstall.size=); margin=$(getarg horcrux.netinstall.ram_margin_mb=)
    case "$srv" in https://*) ;; *) ni_fail "server URL $srv is not https";; esac
    [ -n "$tok" ] && [ -n "$ipm" ] && [ -n "$mac" ] && [ -n "$sum" ] && [ -n "$size" ] || ni_fail "incomplete netinstall kernel arguments"
    mac=$(echo "$mac" | tr 'A-F' 'a-f')

    # RAM: the live system runs from a copy of the squashfs in RAM
    mem=$(awk '/^MemTotal:/ {print int($2/1024)}' /proc/meminfo)
    need=$(( size / 1048576 + ${margin:-1536} ))
    [ "$mem" -ge "$need" ] || ni_fail "this machine has ${mem} MB RAM; a network install of this image needs ${need} MB (use the USB stick)"

    ni_say "Horcrux network install: bringing up the wired NIC $mac"
    for i in xhci_pci ehci_pci uhci_hcd ohci_pci; do modprobe -q "$i" 2>/dev/null; done
    while read -r i; do [ -n "$i" ] && modprobe -q "$i" 2>/dev/null; done < /etc/horcrux-netinstall-modules
    ni_if=""
    for ((n = 0; n < 60; n++)); do
        for f in /sys/class/net/*; do
            [ "$(cat "$f/address" 2>/dev/null)" = "$mac" ] && { ni_if=${f##*/}; break; }
        done
        [ -n "$ni_if" ] && break
        sleep 0.5
    done
    [ -n "$ni_if" ] || ni_fail "no network interface with the MAC address $mac (driver missing, or the NIC was unplugged)"
    ip link set "$ni_if" up || ni_fail "cannot bring $ni_if up"
    ip addr add "$ipm" dev "$ni_if" || ni_fail "cannot set $ipm on $ni_if"
    for ((n = 0; n < 40; n++)); do [ "$(cat /sys/class/net/$ni_if/carrier 2>/dev/null)" = 1 ] && break; sleep 0.5; done

    # no chmod in the initramfs: mkdir -m sets the mode, umask 077 below keeps every secret file 0600
    mkdir -p /run/initramfs
    mkdir -m 0700 -p /run/netinstall
    local host=${srv#https://}; host=${host%%/*}; local plain="http://${host%:*}"
    local http_port; http_port=$(getarg horcrux.netinstall.http_port=); plain="$plain:${http_port:-8080}"
    local ed; ed=$(getarg horcrux.netinstall.edition=)
    ni_say "downloading the live system ($(( size / 1048576 )) MB) from ${plain}"
    for n in 1 2 3; do
        curl -sSf --connect-timeout 10 --retry 3 --retry-delay 2 -C - -o /run/initramfs/squashfs.img "$plain/ni/v1/files/$ed/squashfs.img" && break
        sleep 3
    done
    [ "$(stat -c %s /run/initramfs/squashfs.img 2>/dev/null)" = "$size" ] || ni_fail "the live system download is incomplete"
    ni_say "checking the live system (sha256)"
    [ "$(sha256sum /run/initramfs/squashfs.img | cut -d' ' -f1)" = "$sum" ] || { rm -f /run/initramfs/squashfs.img; ni_fail "the live system download is corrupt (sha256)"; }

    # the one-time token travels in a header read from a file (not in argv); the server hands each file out once and then wipes it
    umask 077
    printf 'header = "Authorization: Bearer %s"\n' "$tok" > /run/netinstall/.hdr
    curl -sSf --connect-timeout 10 --retry 3 --cacert /etc/horcrux-netinstall-ca.pem -K /run/netinstall/.hdr \
        -o /run/netinstall/answer.toml "$srv/ni/v1/answer" || { rm -f /run/netinstall/.hdr; ni_fail "the server did not hand out the answer file (not armed any more, or a wrong machine)"; }
    if ! curl -sSf --connect-timeout 10 --retry 3 --cacert /etc/horcrux-netinstall-ca.pem -K /run/netinstall/.hdr \
        -o /run/netinstall/bundle.tar "$srv/ni/v1/bundle"; then
        rm -f /run/netinstall/bundle.tar      # machines without a profile bundle: the answer file alone
    fi
    rm -f /run/netinstall/.hdr
    ni_down
    ni_say "live system and answer file received: starting the unattended installer"
}

ni_main
unset -f ni_main

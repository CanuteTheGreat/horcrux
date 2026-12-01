#!/bin/sh
# initramfs: wired DHCP (first NIC with a link) + dropbear. Retries until killed by the cleanup hook (a cable plugged in later still works).
. /lib/dracut-lib.sh
wait=$(getarg rd.hx.netwait=)
wait=${wait:-30}
port=$(getarg rd.hx.sshport=)
port=${port:-22}
log() { echo "hx-net: $*"; }
mkdir -p /run/hx
iface=
while :; do
    for n in /sys/class/net/*; do
        i=${n##*/}
        case "$i" in lo | sit* | tun* | tap* | virbr* | docker* | veth* | dummy* | bond* | br*) continue ;; esac
        [ -d "$n/wireless" ] && continue
        [ "$(cat "$n/type" 2> /dev/null)" = 1 ] || continue
        ip link set "$i" up 2> /dev/null
        [ "$(cat "$n/carrier" 2> /dev/null)" = 1 ] || continue
        iface=$i
        break
    done
    if [ -n "$iface" ]; then
        log "link on $iface, DHCP (up to ${wait}s)"
        # dhcpcd applies the lease itself (address + route); -w waits for it; the daemon keeps the lease alive until the cleanup hook stops it
        dhcpcd -4 -L -w -t "$wait" -C resolv.conf "$iface" > /run/hx/dhcpcd.log 2>&1
        if ip -4 addr show dev "$iface" | grep -q 'inet '; then
            echo "$iface" > /run/hx/net.iface
            log "$iface up: $(ip -4 -o addr show dev "$iface" | tr -s ' ' | cut -d' ' -f4)"
            break
        fi
        log "no DHCP lease on $iface, retrying"
        dhcpcd -x "$iface" > /dev/null 2>&1
        iface=
    fi
    sleep 3
done
# -s no password logins, -j/-k no forwarding; host key = the machine's persistent key; the forced command comes from authorized_keys
exec dropbear -F -E -s -j -k -p "$port" -r /etc/dropbear/dropbear_ed25519_host_key -P /run/hx/dropbear.pid

#!/bin/sh
# initramfs: wired DHCP + dropbear. Every wired NIC with a link is tried in turn (a NIC that gets no lease must not starve the others: a dock's second port,
# a virtual NIC, a NIC with no cable behind the link), retried until killed by the cleanup hook (a cable plugged in later still works).
. "${HX_DRACUT_LIB:-/lib/dracut-lib.sh}"
wait=$(getarg rd.hx.netwait=)
wait=${wait:-30}
port=$(getarg rd.hx.sshport=)
port=${port:-22}
sysnet=${HX_SYSNET:-/sys/class/net}
run=${HX_RUN:-/run/hx}
log() { echo "hx-net: $*"; }
mkdir -p "$run"
iface=
tried=" "           # NICs that got no lease in this pass; cleared when every NIC with a link has been tried
while :; do
    iface=
    for n in "$sysnet"/*; do
        i=${n##*/}
        case "$i" in lo | sit* | tun* | tap* | virbr* | docker* | veth* | dummy* | bond* | br*) continue ;; esac
        [ -d "$n/wireless" ] && continue
        [ "$(cat "$n/type" 2> /dev/null)" = 1 ] || continue
        case "$tried" in *" $i "*) continue ;; esac
        ip link set "$i" up 2> /dev/null
        [ "$(cat "$n/carrier" 2> /dev/null)" = 1 ] || continue
        iface=$i
        break
    done
    if [ -n "$iface" ]; then
        log "link on $iface, DHCP (up to ${wait}s)"
        # dhcpcd applies the lease itself (address + route); -w waits for it; the daemon keeps the lease alive until the cleanup hook stops it
        dhcpcd -4 -L -w -t "$wait" -C resolv.conf "$iface" > "$run/dhcpcd.log" 2>&1
        if ip -4 addr show dev "$iface" | grep -q 'inet '; then
            echo "$iface" > "$run/net.iface"
            log "$iface up: $(ip -4 -o addr show dev "$iface" | tr -s ' ' | cut -d' ' -f4)"
            break
        fi
        log "no DHCP lease on $iface, trying the next NIC"
        dhcpcd -x "$iface" > /dev/null 2>&1
        tried="$tried$iface "
        continue
    fi
    tried=" "
    sleep "${HX_NET_RETRY_S:-3}"
done
# -s no password logins, -j/-k no forwarding; host key = the machine's persistent key; the forced command comes from authorized_keys
exec dropbear -F -E -s -j -k -p "$port" -r /etc/dropbear/dropbear_ed25519_host_key -P "$run/dropbear.pid"

#!/bin/sh
# cleanup (just before switch_root): stop the initramfs sshd + DHCP client so nothing of the unlock network lingers; the real system brings its own network up.
hx_net_stop() {
    [ -d /run/hx ] || return 0
    for f in /run/hx/dropbear.pid; do
        [ -s "$f" ] && kill "$(cat "$f")" 2> /dev/null
    done
    # any ssh session/child of the sshd and the background network script
    for d in /proc/[0-9]*; do
        c=$({ tr '\0' ' ' < "$d/cmdline"; } 2> /dev/null)
        case "$c" in
            *dropbear* | *hx-net-up* | *hx-ssh-unlock*) kill "${d#/proc/}" 2> /dev/null ;;
        esac
    done
    if [ -s /run/hx/net.iface ]; then
        i=$(cat /run/hx/net.iface)
        dhcpcd -k "$i" > /dev/null 2>&1 || dhcpcd -x "$i" > /dev/null 2>&1
    fi
    for d in /proc/[0-9]*; do
        c=$({ tr '\0' ' ' < "$d/cmdline"; } 2> /dev/null)
        case "$c" in *dhcpcd*) kill "${d#/proc/}" 2> /dev/null ;; esac
    done
    if [ -s /run/hx/net.iface ]; then
        i=$(cat /run/hx/net.iface)
        ip -4 addr flush dev "$i" 2> /dev/null
        ip link set "$i" down 2> /dev/null
    fi
    rm -f /run/hx/net.iface /run/hx/dropbear.pid /run/hx/net.log /run/hx/dhcpcd.log
}
hx_net_stop

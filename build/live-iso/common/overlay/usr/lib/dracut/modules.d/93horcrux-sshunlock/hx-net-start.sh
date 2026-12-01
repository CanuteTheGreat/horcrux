#!/bin/sh
# pre-trigger: start the network + dropbear in the BACKGROUND (never delays the console prompt). rd.hx.ssh=0 on the kernel command line turns it off;
# rd.hx.debug=1 sends its log to the console.
if [ "$(getarg rd.hx.ssh=)" != "0" ]; then
    mkdir -p /run/hx
    if [ "$(getarg rd.hx.debug=)" = "1" ]; then
        ( /sbin/hx-net-up > /dev/console 2>&1 & )
    else
        ( /sbin/hx-net-up >> /run/hx/net.log 2>&1 & )
    fi
fi

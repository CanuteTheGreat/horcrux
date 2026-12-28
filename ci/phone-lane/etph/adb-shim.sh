#!/bin/sh
# adb stand-in INSIDE the desk container: the client's `adb forward tcp:A tcp:B` becomes a loopback listener that reaches the host's
# relay (172.17.0.1:18888 -> adb forward -> the phone). Started with setsid; the listener is stopped by pid file, never by a pattern.
echo "$*" >> /w/logs/adb-calls.log
RELAY=${ETPH_RELAY:-172.17.0.1:18888}
case "$*" in
  "forward tcp:"*" tcp:"*)
    a=${2#tcp:}
    [ -f /w/logs/fwd-$a.pid ] && kill "$(cat /w/logs/fwd-$a.pid)" 2>/dev/null
    setsid socat TCP-LISTEN:$a,bind=127.0.0.1,fork,reuseaddr,nodelay TCP:${RELAY%:*}:${RELAY#*:},nodelay >/dev/null 2>&1 &
    echo $! > /w/logs/fwd-$a.pid
    sleep 0.3; echo "$a" ;;
  "forward --remove"*)
    a=${3#tcp:}
    [ -f /w/logs/fwd-$a.pid ] && kill "$(cat /w/logs/fwd-$a.pid)" 2>/dev/null ;;
esac
exit 0

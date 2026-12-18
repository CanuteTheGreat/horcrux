#!/bin/sh
# Runs via the guest agent in the disposable Debian mobile-test VM.
set -eu
mkdir -p /run/hxc-mobile /root/Downloads /root/docs
cat > /run/hxc-mobile/xorg.conf <<'CONF'
Section "Device"
    Identifier "Test graphics"
    Driver "dummy"
    VideoRam 262144
EndSection
Section "Monitor"
    Identifier "Test monitor"
    HorizSync 5-250
    VertRefresh 5-250
EndSection
Section "Screen"
    Identifier "Test screen"
    Device "Test graphics"
    Monitor "Test monitor"
    DefaultDepth 24
    SubSection "Display"
        Depth 24
        Virtual 4096 4096
        Modes "1024x768" "800x600"
    EndSubSection
EndSection
CONF
systemctl is-active --quiet hxc-test-display ||
    systemd-run --unit=hxc-test-display /usr/lib/xorg/Xorg :0 -ac -nolisten tcp -noreset -config /run/hxc-mobile/xorg.conf
for i in $(seq 1 20); do
    DISPLAY=:0 xrandr --query >/dev/null 2>&1 && break
    sleep 1
done
export DISPLAY=:0
xrandr -s 1024x768
xsetroot -solid '#245786'
# The guest-tools service discovers graphical sessions from process environments.
systemctl is-active --quiet hxc-test-session ||
    systemd-run --unit=hxc-test-session --setenv=DISPLAY=:0 /bin/sleep infinity
printf 'Horcrux mobile download fixture\n' > /root/docs/mobile.txt

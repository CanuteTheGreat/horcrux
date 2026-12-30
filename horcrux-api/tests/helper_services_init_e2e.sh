#!/bin/bash
# Run only inside the disposable Gentoo init container created by the lab.
set -euo pipefail
test -f /.dockerenv
test ! -e /etc/horcrux
mode=${1:?systemd or openrc}
useradd -U -M horcrux
install -d -m 755 /etc/horcrux/helper /var/log/horcrux
conf=/etc/horcrux/helper
printf '[lab]\nagent="libvirt"\naddress="lab-vm"\n' > "$conf/fence.toml"
chmod 600 "$conf/fence.toml"
if [[ $mode == systemd ]]; then
    cp /deploy/systemd/horcrux-helper.service /etc/systemd/system/
    cat > /etc/systemd/system/corosync.service <<'UNIT'
[Unit]
StartLimitIntervalSec=0
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'echo start >> /run/starts'
UNIT
    systemctl daemon-reload
    helper() { systemctl "$1" horcrux-helper; }
elif [[ $mode == openrc ]]; then
    mkdir -p /run/openrc
    touch /run/openrc/softlevel
    install -m755 /deploy/openrc/horcrux-helper /etc/init.d/horcrux-helper
    cat >/etc/init.d/corosync <<'UNIT'
#!/sbin/openrc-run
start() { echo start >> /run/starts; }
stop() { return 0; }
UNIT
    chmod 755 /etc/init.d/corosync
    helper() { rc-service -D horcrux-helper "$1"; }
else exit 2; fi
remote() {
    for _ in {1..100}; do
        if [[ -S /run/horcrux-helper/helper.sock ]]; then break; fi
        sleep .1
    done
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/service_lab "$@"
}
for install in new upgrade; do
    echo "$mode $install"
    : > /run/starts
    if [[ $install == upgrade ]]; then
        echo 'api_user = "horcrux"' > "$conf/policy.toml"
        helper start
        remote deny
        helper stop
        rm -f /run/horcrux-helper/helper.sock
        test ! -s /run/starts
    else
        cp /deploy/helper/policy.toml "$conf/policy.toml"
    fi
    HORCRUX_HELPER=off /usr/bin/service_lab
    echo 'services = ["corosync"]' >> "$conf/policy.toml"
    helper start
    remote
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    HORCRUX_HELPER=off /usr/bin/service_lab
    test "$(wc -l < /run/starts)" = 3
done

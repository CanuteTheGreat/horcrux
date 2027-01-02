#!/bin/bash
# Run only inside the disposable Gentoo init container created by ci/helper-e2e-all.sh (see helper_services_init_e2e.sh).
# Proves, with the real init system (systemd or OpenRC) and the real helper daemon, for a new and an upgraded install, switch on and off:
#   - without `[nas] roots` the daemon refuses every NAS operation that would touch a path or an include file, and no tool is run;
#   - with a root on the policy: a group and an account are made with the REAL useradd/groupadd/chpasswd (the account joins
#     horcrux-nas, the password reaches chpasswd on stdin only and is in no log), the share directory is handed over with fchown/fchmod,
#     a Samba include file is checked (a FAKE testparm: Samba is not in the stage3 image), installed atomically and included once from
#     smb.conf; the operations that reach outside the NAS (root, wheel, /etc, /var/lib/horcrux, setuid, `root preexec`) are refused;
#   - the switch off (root process) produces the same state with the same tool calls.
# Not real here: testparm, nginx -t, exportfs, proftpd -t (fakes or absent); setfacl only when the image has it.
set -euo pipefail
test -f /.dockerenv
test ! -e /etc/horcrux
mode=${1:?systemd or openrc}
useradd -U -M horcrux
install -d -m 755 /etc/horcrux/helper /var/log/horcrux /run/nas-lab /etc/samba
conf=/etc/horcrux/helper
# fake testparm: it only logs; the real account tools stay real
printf '#!/bin/sh\necho "testparm $*" >> /run/nas-lab/tools.log\nexit 0\n' > /usr/local/bin/testparm
chmod 755 /usr/local/bin/testparm
acl=; command -v setfacl >/dev/null 2>&1 && acl=acl
if [[ $mode == systemd ]]; then
    cp /deploy/systemd/horcrux-helper.service /etc/systemd/system/
    install -D -m644 /deploy/systemd/horcrux-helper-nas.conf /etc/systemd/system/horcrux-helper.service.d/nas.conf
    systemctl daemon-reload
    helper() { systemctl "$1" horcrux-helper; }
elif [[ $mode == openrc ]]; then
    mkdir -p /run/openrc
    touch /run/openrc/softlevel
    install -m755 /deploy/openrc/horcrux-helper /etc/init.d/horcrux-helper
    helper() { rc-service -D horcrux-helper "$1"; }
else exit 2; fi
remote() {
    for _ in {1..100}; do
        if [[ -S /run/horcrux-helper/helper.sock ]]; then break; fi
        sleep .1
    done
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/nas_lab "$@"
}
fresh_share() {
    rm -rf /srv/nas; install -d -m 755 /srv/nas/share/sub
    echo data > /srv/nas/share/sub/file; echo data > /srv/nas/share/top
    rm -f /etc/samba/smb.conf /etc/samba/horcrux.d/nas.conf; : > /run/nas-lab/tools.log
}
state() { # what `up` must have made, checked as root
    getent passwd labuser | grep -q '^labuser:x:10101:10100:'
    getent group nasgrp | grep -q ':10100:'
    getent shadow labuser | cut -d: -f2 | grep -q '^\$'          # a real hash: chpasswd got the password
    local want=750; [[ $acl ]] && want=770   # an ACL entry raises the mask, and with it the group bits
    test "$(stat -c '%U:%G:%a' /srv/nas/share)" = labuser:nasgrp:$want
    test "$(stat -c '%U:%G:%a' /srv/nas/share/sub/file)" = labuser:nasgrp:$want
    test "$(stat -c '%a' /etc/samba/horcrux.d/nas.conf)" = 644
    grep -q 'path = /srv/nas/share' /etc/samba/horcrux.d/nas.conf
    test "$(grep -c '^include = /etc/samba/horcrux.d/nas.conf$' /etc/samba/smb.conf)" = 1
    grep -q '^testparm -s' /run/nas-lab/tools.log
    ! grep -rq 'Lab-Pw-91' /run/nas-lab /var/log/horcrux 2>/dev/null
    if [[ $acl ]]; then getfacl -p /srv/nas/share | grep -q 'user:labuser:rwx'; fi
}
gone() {
    ! getent passwd labuser; ! getent group nasgrp; test ! -e /etc/samba/horcrux.d/nas.conf
}
for install in new upgrade; do
    echo "$mode $install"
    if [[ $install == upgrade ]]; then
        echo 'api_user = "horcrux"' > "$conf/policy.toml"
    else
        cp /deploy/helper/policy.toml "$conf/policy.toml"
    fi
    fresh_share
    helper start
    remote deny
    test ! -s /run/nas-lab/tools.log          # refusals reached no tool
    ! getent passwd labuser
    test ! -e /etc/samba/horcrux.d/nas.conf
    test "$(stat -c '%U' /srv/nas/share)" = root
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    printf '\n[nas]\nroots = ["/srv/nas"]\n' >> "$conf/policy.toml"
    helper start
    remote refusals
    test ! -s /run/nas-lab/tools.log
    ! getent passwd evil
    remote up $acl
    state
    # the account joined horcrux-nas (the helper only touches accounts of that group)
    id -nG labuser | tr ' ' '\n' | grep -qx horcrux-nas
    remote down
    gone
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    groupdel horcrux-nas 2>/dev/null || true
    fresh_share
    # the switch off: the same operations in this root process, the same state
    HORCRUX_HELPER=off /usr/bin/nas_lab up $acl
    state
    HORCRUX_HELPER=off /usr/bin/nas_lab down
    gone
    groupdel horcrux-nas 2>/dev/null || true
done
echo NAS-E2E-OK "$mode"

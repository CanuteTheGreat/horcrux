#!/bin/bash
# Run only inside the disposable Gentoo init container created by ci/helper-e2e-all.sh (see helper_services_init_e2e.sh).
# Proves, with the real init system (systemd or OpenRC) and the real helper daemon, for a new and an upgraded install, switch on and off:
#   - a target the policy manages is created, gets an ACL, a CHAP login and is saved: the tool (a FAKE logging targetcli) sees only the
#     fixed command lines; the CHAP secret reaches it on its standard input and is in no command line;
#   - a target the policy does not list, a secret with a blank, a quota path outside the NAS roots: refused, the tool log stays empty;
#   - a quota step names its one path; the upgraded install (a policy with no iscsi_targets and no nas roots) refuses everything;
#   - the switch off (root process) runs the same command lines with no policy.
# Not real here: LIO and the quota tools (fakes that log their call); the init system, the daemon, the socket, the policy are real.
set -euo pipefail
test -f /.dockerenv
test ! -e /etc/horcrux
mode=${1:?systemd or openrc}
useradd -U -M horcrux
install -d -m 755 /etc/horcrux/helper /var/log/horcrux /run/target-lab /srv/nas/share
conf=/etc/horcrux/helper
log=/run/target-lab/tool.log
for t in targetcli setquota quota repquota quotaon quotacheck; do
    printf '#!/bin/sh\necho "%s $*" >> %s\nif [ $# -eq 0 ]; then cat > /run/target-lab/stdin.txt; fi\nexit 0\n' "$t" "$log" > /usr/local/bin/$t
    chmod 755 /usr/local/bin/$t
done
T=iqn.2024-01.com.horcrux:e2e
if [[ $mode == systemd ]]; then
    cp /deploy/systemd/horcrux-helper.service /etc/systemd/system/
    systemctl daemon-reload
    helper() { systemctl "$1" horcrux-helper; }
elif [[ $mode == openrc ]]; then
    mkdir -p /run/openrc; touch /run/openrc/softlevel
    install -m755 /deploy/openrc/horcrux-helper /etc/init.d/horcrux-helper
    helper() { rc-service -D horcrux-helper "$1"; }
else exit 2; fi
remote() {
    for _ in {1..100}; do [[ -S /run/horcrux-helper/helper.sock ]] && break; sleep .1; done
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/target_lab "$@"
}
tg() { printf '{"op":"nas_target","iqn":"%s","verb":%s}' "$1" "$2"; }
qt() { printf '{"op":"nas_fs_quota","path":"%s","step":%s}' "$1" "$2"; }
for install in new upgrade; do
    echo "$mode $install"
    if [[ $install == upgrade ]]; then
        echo 'api_user = "horcrux"' > "$conf/policy.toml"
    else
        { echo 'iscsi_targets = ["iqn.2024-01.com.horcrux:*"]'; cat /deploy/helper/policy.toml; echo '[nas]'; echo 'roots = ["/srv/nas"]'; } > "$conf/policy.toml"
    fi
    : > "$log"; rm -f /run/target-lab/stdin.txt
    helper start
    if [[ $install == upgrade ]]; then
        remote refused "$(tg $T '{"do":"create"}')"
        remote refused "$(qt /srv/nas/share '{"do":"on"}')"
        [[ ! -s $log ]]
    else
        remote refused "$(tg iqn.2024-01.org.example:other '{"do":"create"}')"
        remote refused "$(tg $T '{"do":"chap","chap":{"user":"bob","secret":"a b"}}')"
        remote refused "$(tg $T '{"do":"lun_remove","lun_id":9}')"    # not made by the helper
        remote refused "$(qt /etc '{"do":"on"}')"
        [[ ! -s $log ]]
        remote ok "$(tg $T '{"do":"create"}')"
        remote ok "$(tg $T '{"do":"acl","initiator":"iqn.1993-08.org.debian:01:abc","add":true}')"
        remote ok "$(tg $T '{"do":"chap","chap":{"user":"bob","secret":"e2esecret12345"}}')"
        remote ok "$(qt /srv/nas/share '{"do":"set","kind":"user","name":"alice","soft_kb":0,"hard_kb":1048576}')"
        grep -q "^targetcli /iscsi create $T\$" "$log"
        grep -q "^targetcli /iscsi/$T/tpg1/acls create iqn.1993-08.org.debian:01:abc\$" "$log"
        grep -q "^targetcli saveconfig\$" "$log"
        grep -q "^setquota -u alice 0 1048576 0 0 /srv/nas/share\$" "$log"
        ! grep -q e2esecret12345 "$log"
        grep -q "set auth userid=bob password=e2esecret12345" /run/target-lab/stdin.txt
    fi
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    # the switch off: this root process runs the same command lines, with no policy
    : > "$log"
    HORCRUX_HELPER=off /usr/bin/target_lab ok "$(tg $T '{"do":"create"}')"
    grep -q "^targetcli /iscsi create $T\$" "$log"
done
echo TARGET-E2E-OK "$mode"

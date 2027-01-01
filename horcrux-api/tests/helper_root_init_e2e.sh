#!/bin/bash
# Run only inside the disposable Gentoo init container created by the lab (see helper_services_init_e2e.sh).
# Proves, with the real init system (systemd or OpenRC) and the real helper daemon: the runtime sensor is started and supervised by the
# helper (a fake Falco stands in for the real one; its JSON lines file is readable by the API account, not writable by it); a container
# bundle is unpacked into a stage the API cannot write, with numeric owners, and a hostile bundle leaves nothing behind; the encrypted
# volume operations refuse everything outside the policy; and with the switch off a root API runs the same operations in its process.
# Not exercised here: cryptsetup/ZFS themselves (the image has no device-mapper); the fake-tool hostile tests cover their arguments.
set -euo pipefail
test -f /.dockerenv
test ! -e /etc/horcrux
mode=${1:?systemd or openrc}
useradd -U -M horcrux
install -d -m 755 /etc/horcrux/helper /var/log/horcrux /usr/share/falco/plugins
: > /usr/share/falco/plugins/libcontainer.so
cat > /usr/bin/falco <<'FAKE'
#!/bin/sh
out=$(sed -n 's/^  filename: "\(.*\)"$/\1/p' "$2")
echo '{"rule":"lab-event","priority":"Warning","output":"lab-event"}' >> "$out"
while :; do sleep 1; done
FAKE
chmod 755 /usr/bin/falco
conf=/etc/horcrux/helper
if [[ $mode == systemd ]]; then
    cp /deploy/systemd/horcrux-helper.service /etc/systemd/system/
    systemctl daemon-reload
    helper() { systemctl "$1" horcrux-helper; }
elif [[ $mode == openrc ]]; then
    mkdir -p /run/openrc /etc/runlevels/default
    touch /run/openrc/softlevel
    install -m755 /deploy/openrc/horcrux-helper /etc/init.d/horcrux-helper
    helper() { rc-service -D horcrux-helper "$1"; }
else exit 2; fi
remote() {
    for _ in {1..100}; do
        if [[ -S /run/horcrux-helper/helper.sock ]]; then break; fi
        sleep .1
    done
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/root_lab "$@"
}
# a live process whose command line holds the sensor's program (the bracket keeps grep from finding itself)
alive() { grep -l '[u]sr/bin/falco' /proc/[0-9]*/cmdline 2>/dev/null | grep -q .; }
as_api() { runuser -u horcrux -- "$@"; }
move=/var/lib/lxc/.horcrux-move
# the check finds what it is meant to find
(exec -a /usr/bin/falco-probe sleep 3) & probe=$!
sleep .3
alive
kill $probe
for install in new upgrade; do
    echo "$mode $install"
    rm -rf "$move" /var/lib/horcrux/security/falco /run/root-lab
    if [[ $install == upgrade ]]; then
        echo 'api_user = "horcrux"' > "$conf/policy.toml"
    else
        cp /deploy/helper/policy.toml "$conf/policy.toml"
    fi
    helper start

    # the sensor
    remote sensor
    ! as_api sh -c ': >> /var/lib/horcrux/security/falco/sensor-output.jsonl'
    ! as_api sh -c 'echo x > /var/lib/horcrux/security/falco/falco.yaml'
    ! alive

    # a bundle with a file of uid 1234 (numeric owner kept) and a hostile one
    src=$(mktemp -d); chmod 755 "$src"; echo hello > "$src/f"; mkdir "$src/d"; echo in > "$src/d/g"
    remote scratch good
    as_api tar -cf "$move/.stage-good/bundle.tar" --owner=1234 --group=1234 --numeric-owner -C "$src" .
    remote extract good ok
    test "$(stat -c %u "$move/good/f")" = 1234
    test "$(cat "$move/good/d/g")" = in
    ! as_api touch "$move/good/new"
    ! as_api rm -f "$move/good/f"
    remote create good
    test -s "$move/.stage-good/out.tar"
    tar -tf "$move/.stage-good/out.tar" | grep -q "f$"
    remote scratch bad
    as_api tar -cPf "$move/.stage-bad/bundle.tar" --transform='s,^.*/f$,/var/tmp/hx-escape,' "$src/f"
    remote extract bad no
    test ! -e "$move/bad"
    test ! -e /var/tmp/hx-escape
    as_api tar -cf "$move/.stage-bad/bundle.tar" --transform='s,^\./f$,../escape,' -C "$src" ./f
    remote extract bad no
    test ! -e "$move/escape"
    test ! -e "$move/bad"

    # encrypted volumes: only refusals and a query, no device-mapper in the image
    remote crypt
    helper stop
    rm -f /run/horcrux-helper/helper.sock
done

# the switch off: this process is root and runs the operations itself
mkdir -p /run/root-lab
src=$(mktemp -d); chmod 755 "$src"; echo hello > "$src/f"
tar -cf /run/root-lab/b.tar -C "$src" .
HORCRUX_HELPER=off /usr/bin/root_lab direct
test "$(cat /run/root-lab/stage/f)" = hello
test -s /run/root-lab/out.tar
echo ROOT-E2E-OK "$mode"

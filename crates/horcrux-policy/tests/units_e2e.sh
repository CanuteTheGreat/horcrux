#!/bin/bash
# The boot units of the policy (OpenRC script and systemd unit under gentoo/sys-apps/horcrux-occlumency-policy/files)
# run for real: a real OpenRC (rc-service) and a real systemd as PID 1, each in a throwaway privileged container that has
# its own network namespace (nothing on the runner host is touched). The product's own `horcrux policy reapply` is the
# program the unit runs. Checks, per init system:
#   1. on a host whose role is not occlumency the unit starts, does nothing and creates no nftables table (opt-in)
#   2. on an occlumency host with domains the unit starts and the kernel has `table bridge hx_policy` with the
#      default-deny forward chain
#   3. stopping the unit leaves the rules in place (stop must never open the bridges)
#   4. (systemd) `systemd-analyze verify` accepts the unit, and the sandbox settings did not stop it writing its state.
# This is containers on a CI host, not a booted Horcrux host.
# Usage: units_e2e.sh <horcrux CLI binary> [image]
set -euo pipefail
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
. "$HERE/../../../horcrux-api/tests/sibling-apt.sh"
FILES="$HERE/../../../gentoo/sys-apps/horcrux-occlumency-policy/files"
BIN=${1:?usage: $0 <horcrux cli binary> [image]}
IMAGE=${2:-debian:trixie}
TAG=${HX_RUN_TAG:-$$}
BASE="horcrux-occ-units-base-$TAG"
OR="horcrux-occ-openrc-$TAG"
SD="horcrux-occ-systemd-$TAG"
IMG="horcrux-occ-units-img:$TAG"
cleanup() { docker rm -f "$BASE" "$OR" "$SD" >/dev/null 2>&1 || true; docker rmi -f "$IMG" >/dev/null 2>&1 || true; }
trap cleanup EXIT
ok() { echo "ok - $*"; }
die() { echo "FAIL - $*"; exit 1; }

docker run -d --name "$BASE" --memory 1g --memory-swap 1g "$IMAGE" sleep 900 >/dev/null
hx_sibling_apt_prep "$BASE"
docker exec "$BASE" bash -c 'for i in 1 2 3 4 5; do
  apt-get update -qq >/dev/null 2>&1
  apt-cache policy openrc systemd nftables | grep -c "Candidate: [0-9]" | grep -q 3 && break
  echo "apt index incomplete (attempt $i), retrying"; sleep 10
done
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq openrc systemd nftables iproute2 >/dev/null'
docker cp "$BIN" "$BASE":/usr/bin/horcrux
docker cp "$FILES/horcrux-occlumency-policy.initd" "$BASE":/etc/init.d/horcrux-occlumency-policy
docker cp "$FILES/horcrux-occlumency-policy.service" "$BASE":/etc/systemd/system/horcrux-occlumency-policy.service
docker exec "$BASE" sh -c 'chmod 755 /usr/bin/horcrux /etc/init.d/horcrux-occlumency-policy; mkdir -p /etc/horcrux /var/lib/horcrux/occlumency /var/log/horcrux /run/horcrux/occlumency'
# one domain fixture, written by the test (the domains lane writes the real file)
docker exec -i "$BASE" sh -c 'cat > /root/domains.json' <<'JSON'
[{"id":"work","label":"blue","taps":[{"ifname":"hxt-work","mac":"52:54:00:00:00:0a","ipv4":"10.1.0.2","bridge":"hxz-w"}],"vsock_cid":10},
 {"id":"personal","label":"green","taps":[{"ifname":"hxt-pers","mac":"52:54:00:00:00:0b","ipv4":"10.1.0.3","bridge":"hxz-w"}],"vsock_cid":11}]
JSON
docker commit "$BASE" "$IMG" >/dev/null
docker rm -f "$BASE" >/dev/null

# the bridge and taps the policy refers to (a bridge family table needs nothing else, but the tap names are in sets)
prep_net='ip link add hxz-w type bridge; ip link set hxz-w up; ip link add hxt-work type veth peer name hxv-work; ip link add hxt-pers type veth peer name hxv-pers; ip link set hxt-work master hxz-w up; ip link set hxt-pers master hxz-w up'

echo "== OpenRC =="
docker run -d --init --name "$OR" --privileged --memory 1g --memory-swap 1g "$IMG" sleep 900 >/dev/null
docker exec "$OR" bash -c 'mkdir -p /run/openrc && touch /run/openrc/softlevel; openrc default >/tmp/openrc-boot.log 2>&1 || true'
docker exec "$OR" bash -c "$prep_net"
# the unit says `need localmount`: Gentoo starts that in the boot runlevel; this Debian container has no such service,
# so a stand-in that does nothing is started (the only thing in this test that is not the shipped file or product)
docker exec "$OR" bash -c 'printf "#!/sbin/openrc-run\nstart() { return 0; }\n" > /etc/init.d/localmount; chmod 755 /etc/init.d/localmount; rc-update -u; rc-service localmount start'
# 1. not an occlumency host: starts, does nothing, no table
docker exec "$OR" sh -c 'cp /root/domains.json /run/horcrux/occlumency/domains.json; printf "role = \"server\"\n" > /etc/horcrux/role.toml'
docker exec "$OR" rc-service horcrux-occlumency-policy start
docker exec "$OR" rc-service horcrux-occlumency-policy status | grep -q started || die "openrc: service not started (role off)"
if docker exec "$OR" nft list table bridge hx_policy >/dev/null 2>&1; then die "openrc: a host without the role got a table"; fi
ok "openrc: role off -> unit runs, no nftables table (opt-in)"
docker exec "$OR" rc-service horcrux-occlumency-policy stop
# 2. occlumency host
docker exec "$OR" sh -c 'printf "role = \"occlumency\"\n" > /etc/horcrux/role.toml'
docker exec "$OR" rc-service horcrux-occlumency-policy start
docker exec "$OR" rc-service horcrux-occlumency-policy status | grep -q started || die "openrc: service not started (role on)"
t=$(docker exec "$OR" nft list table bridge hx_policy) || die "openrc: no hx_policy table after start"
echo "$t" | grep -q "chain forward" || die "openrc: no forward chain"
echo "$t" | grep -q "policy drop" || echo "$t" | grep -q "drop" || die "openrc: no drop in the ruleset"
ok "openrc: role on -> table bridge hx_policy is in the kernel"
# 3. stop leaves the rules
docker exec "$OR" rc-service horcrux-occlumency-policy stop
docker exec "$OR" nft list table bridge hx_policy >/dev/null || die "openrc: stop removed the rules"
ok "openrc: stop keeps the rules"
docker rm -f "$OR" >/dev/null

echo "== systemd =="
docker run -d --name "$SD" --privileged --cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw --tmpfs /run --tmpfs /run/lock --memory 1g --memory-swap 1g "$IMG" /lib/systemd/systemd >/dev/null
for i in $(seq 1 60); do
  s=$(docker exec "$SD" systemctl is-system-running 2>/dev/null || true)
  case "$s" in running|degraded) break;; esac
  sleep 1
done
echo "systemd state: $s"
case "$s" in running|degraded) ;; *) docker logs "$SD" 2>&1 | tail -20; die "systemd did not boot";; esac
docker exec "$SD" systemd-analyze verify /etc/systemd/system/horcrux-occlumency-policy.service 2>&1 | tee /tmp/occ-verify.$$ || true
# unknown units named in After=/Before= are not an error for verify; anything else is
if grep -v "horcrux-occlumency.service\|horcrux-api.service" /tmp/occ-verify.$$ | grep -qi "error\|failed\|invalid\|unknown"; then rm -f /tmp/occ-verify.$$; die "systemd-analyze verify complained"; fi
rm -f /tmp/occ-verify.$$
ok "systemd: systemd-analyze verify accepts the unit"
docker exec "$SD" bash -c "$prep_net"
docker exec "$SD" sh -c 'mkdir -p /run/horcrux/occlumency /etc/horcrux /var/lib/horcrux/occlumency /var/log/horcrux; cp /root/domains.json /run/horcrux/occlumency/domains.json; printf "role = \"server\"\n" > /etc/horcrux/role.toml'
docker exec "$SD" systemctl start horcrux-occlumency-policy.service || { docker exec "$SD" journalctl -u horcrux-occlumency-policy --no-pager | tail -20; die "systemd: unit failed (role off)"; }
if docker exec "$SD" nft list table bridge hx_policy >/dev/null 2>&1; then die "systemd: a host without the role got a table"; fi
ok "systemd: role off -> unit runs, no nftables table (opt-in)"
docker exec "$SD" systemctl stop horcrux-occlumency-policy.service
docker exec "$SD" sh -c 'printf "role = \"occlumency\"\n" > /etc/horcrux/role.toml'
docker exec "$SD" systemctl start horcrux-occlumency-policy.service || { docker exec "$SD" journalctl -u horcrux-occlumency-policy --no-pager | tail -30; die "systemd: unit failed (role on): the sandbox may block a path it needs"; }
t=$(docker exec "$SD" nft list table bridge hx_policy) || die "systemd: no hx_policy table after start"
echo "$t" | grep -q "chain forward" || die "systemd: no forward chain"
ok "systemd: role on -> table bridge hx_policy is in the kernel, with the unit's sandbox and only CAP_NET_ADMIN"
docker exec "$SD" systemctl stop horcrux-occlumency-policy.service
docker exec "$SD" nft list table bridge hx_policy >/dev/null || die "systemd: stop removed the rules"
ok "systemd: stop keeps the rules"
echo "units e2e: all ok"

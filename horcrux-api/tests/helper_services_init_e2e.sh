#!/bin/bash
# Run only inside the disposable Gentoo init container created by the lab.
set -euo pipefail
test -f /.dockerenv
test ! -e /etc/horcrux
mode=${1:?systemd or openrc}
useradd -U -M horcrux
install -d -m 755 /etc/horcrux/helper /var/log/horcrux
conf=/etc/horcrux/helper
printf '[lab]\nagent="libvirt"\naddress="lab-vm"\n[bmc]\nagent="ipmi"\naddress="192.0.2.5"\nuser="admin"\n[pdu]\nagent="snmp"\naddress="192.0.2.6"\noid="1.3.6.1.4.1.318.1.1.4.4.2.1.3.1"\n' > "$conf/fence.toml"
chmod 600 "$conf/fence.toml"
install -d -m 755 "$conf/bmc" "$conf/pdu"
echo 'hunter2' > "$conf/bmc/password"
echo 'defCommunity s3cret' > "$conf/pdu/snmp.conf"
chmod 600 "$conf/bmc/password" "$conf/pdu/snmp.conf"
# fake fence agents: they only log what they were given
for t in virsh ipmitool snmpset snmpget; do
    printf '#!/bin/sh\necho "%s $*" >> /run/fence-log\n[ "%s" = ipmitool ] && echo "Chassis Power is on"\nexit 0\n' "$t" "$t" > "/usr/local/bin/$t"
    chmod 755 "/usr/local/bin/$t"
done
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
# network family: a bridge, fake DHCP/management/rollback tools that log their calls
mkdir -p /run/net-lab
ip link add hxbr0 type bridge
cat > /usr/sbin/dnsmasq <<'TOOL'
#!/bin/bash
echo "$@" >> /run/net-lab/dnsmasq.log
conf="${1#--conf-file=}"
pidfile=$(sed -n 's/^pid-file=//p' "$conf")
cp "$conf" /run/net-lab/dnsmasq.conf
( exec -a dnsmasq sh -c 'echo $$ > "$0"; sleep 600; exit 0' "$pidfile" "$@" ) >/dev/null 2>&1 &
for _ in 1 2 3 4 5 6 7 8 9 10; do [ -s "$pidfile" ] && exit 0; sleep 0.1; done
exit 1
TOOL
for t in /usr/bin/console-menu:mgmt /usr/sbin/horcrux-netguard:guard; do
    printf '#!/bin/sh\necho "$*" >> /run/net-lab/%s.log\ncat > /dev/null\necho "{\\"ok\\": true}"\n' "${t#*:}" > "${t%:*}"
done
chmod 755 /usr/sbin/dnsmasq /usr/bin/console-menu /usr/sbin/horcrux-netguard
lines() { if [[ -s /run/net-lab/$1.log ]]; then wc -l < /run/net-lab/$1.log; else echo 0; fi; }
remote() {
    for _ in {1..100}; do
        if [[ -S /run/horcrux-helper/helper.sock ]]; then break; fi
        sleep .1
    done
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/service_lab "$@"
}
net_checks() {
    # switch on: refusals leave every fake log empty, then the operations run through the daemon
    rm -f /run/net-lab/*.log
    remote netdeny /var/lib/horcrux/dhcp
    test "$(lines dnsmasq)$(lines mgmt)$(lines guard)" = 000
    remote net /var/lib/horcrux/dhcp
    test "$(lines dnsmasq)$(lines mgmt)$(lines guard)" = 112
    grep -q 'dhcp-range=192.0.2.100,192.0.2.150,255.255.255.0,12h' /run/net-lab/dnsmasq.conf
    ! grep -qE 'conf-dir|dhcp-script|^user=' /run/net-lab/dnsmasq.conf
    test ! -e /var/lib/horcrux/dhcp/hxbr0.pid
    # switch off: the same operations in this process, in a directory of its own
    rm -f /run/net-lab/*.log
    HORCRUX_HELPER=off /usr/bin/service_lab net /run/net-lab/dhcp-off
    test "$(lines dnsmasq)$(lines mgmt)$(lines guard)" = 112
}
# stand-ins for the security tools: each records who ran it and with what; the audit drop-in must come from root
sec_tools() {
    install -d -m 755 /usr/local/sbin /etc/audit/rules.d
    for t in auditctl horcrux-be nft sshd journalctl horcrux-update-policy; do
        printf '#!/bin/sh\necho "uid=$(id -u) %s $@" >> /run/sec-calls\n[ "%s" = nft ] && cat >/dev/null\nexit 0\n' "$t" "$t" > /usr/local/sbin/$t
        chmod 755 /usr/local/sbin/$t
    done
}
sec_remote() {
    : > /run/sec-calls
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/sec_lab "$@"
    test "$(grep -vc '^uid=0 ' /run/sec-calls)" = 0
}
sec_checks() {
    # on: the API account asked, root's helper did it; the drop-in is root's and closed to the API account
    sec_remote
    grep -q 'uid=0 auditctl -R ' /run/sec-calls
    grep -q 'uid=0 horcrux-be snapshot lab1' /run/sec-calls
    grep -q 'uid=0 nft -f -' /run/sec-calls
    test "$(stat -c %U /etc/audit/rules.d/50-horcrux.rules)" = root
    ! runuser -u horcrux -- sh -c 'test -w /etc/audit/rules.d'
    sed 's/ -R .*/ -R FILE/' /run/sec-calls > /run/sec-on
    rm -f /etc/audit/rules.d/50-horcrux.rules
    sec_remote deny
    test ! -s /run/sec-calls
}
sec_off() {
    # off: the same operations in the root process, the same tool calls
    : > /run/sec-calls
    HORCRUX_HELPER=off /usr/bin/sec_lab
    sed 's/ -R .*/ -R FILE/' /run/sec-calls > /run/sec-off
    cmp /run/sec-on /run/sec-off
    # no `deny` run here: a root API in the same process is not under the policy, only the helper refuses
    rm -f /etc/audit/rules.d/50-horcrux.rules
}
sec_tools
install -d /usr/local/bin
cat > /usr/local/bin/net <<'NET'
#!/bin/sh
echo "$*" >> /run/net.log
case "$1 $2" in
"ads join") cat >> /run/net.stdin; touch /run/net.joined ;;
"ads testjoin") test -f /run/net.joined ;;
"ads leave") rm -f /run/net.joined ;;
*) exit 2 ;;
esac
NET
chmod 755 /usr/local/bin/net
cat > /usr/local/bin/ktutil <<'KTUTIL'
#!/bin/sh
echo "run $*" >> /run/ktutil.log
E=""
while IFS= read -r l; do
  case "$l" in
    "read_kt "*) f=${l#read_kt }; exec 3< "$f" || exit 1
      while IFS= read -r e <&3; do [ -n "$e" ] && E="$E$e
"; done; exec 3<&- ;;
    "add_entry "*) IFS= read -r pw; echo "$pw" >> /run/ktutil.pw; set -- $l; E="$E$6 $4 $8
" ;;
    "delete_entry "*) n=${l#delete_entry }; i=0; NE=""
      while IFS= read -r e; do [ -n "$e" ] || continue; i=$((i+1)); [ "$i" = "$n" ] || NE="$NE$e
"; done <<EOT
$E
EOT
      E=$NE ;;
    list) echo "slot KVNO Principal"; i=0
      while IFS= read -r e; do [ -n "$e" ] || continue; i=$((i+1)); set -- $e; echo "  $i  $1 $2"; done <<EOT
$E
EOT
      ;;
    "write_kt "*) printf '%s' "$E" > "${l#write_kt }" ;;
    quit) exit 0 ;;
  esac
done
KTUTIL
chmod 755 /usr/local/bin/ktutil
kt_lab() { # a keytab step as the API account (switch on) or as root (switch off)
    if [[ ${kt_remote:-0} = 1 ]]; then runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/directory_lab kt "$@"
    else HORCRUX_HELPER=off /usr/bin/directory_lab kt "$@"; fi
}
kt_checks() { # the keytab is root's 0600 file in a root-only directory; the password reached ktutil's stdin only
    local f=/etc/horcrux/keytabs/lab.keytab
    test "$(stat -c '%a %U' "$f")" = "600 root"
    test "$(( 0$(stat -c '%a' /etc/horcrux/keytabs) & 077 ))" = 0
    test "$(ls -A /etc/horcrux/keytabs)" = lab.keytab
    grep -q 'Kt-Secret-9' /run/ktutil.pw
    ! grep -q 'Kt-Secret' /run/ktutil.log
    ! runuser -u horcrux -- cat "$f" 2>/dev/null
}
kt_round() {
    : > /run/ktutil.log; : > /run/ktutil.pw; rm -rf /etc/horcrux/keytabs
    kt_lab install
    kt_checks
    kt_lab list 1
    kt_lab remove
    kt_lab list 0
    test ! -e /etc/horcrux/keytabs/lab.keytab
    grep -q '^run' /run/ktutil.log
}
remote_dir() {
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/directory_lab "$@"
}
dir_checks() { # the password went to net's stdin only; join, testjoin, leave per successful run
    test "$(wc -l < /run/net.log)" = "$1"
    ! grep -q 'Lab-Secret' /run/net.log
    grep -q 'Lab-Secret-7' /run/net.stdin
    test ! -e /run/net.joined
}
# a fake Docker socket: one marked container, one unmarked, one privileged (marked); every changing request is logged
cat > /usr/local/bin/fake_engine.py <<'PY'
import http.server, json, os, socketserver
C = {"web": ({"horcrux.managed": "1"}, {}), "plain": ({}, {}), "priv": ({"horcrux.managed": "1"}, {"Privileged": True})}
class H(http.server.BaseHTTPRequestHandler):
    def _send(self, code, body=b""):
        self.send_response(code); self.send_header("Content-Length", str(len(body))); self.send_header("Content-Type", "application/json"); self.end_headers(); self.wfile.write(body)
    def do_GET(self):
        p = self.path
        if p == "/version":
            return self._send(200, b'{"Version":"26.0","ApiVersion":"1.45"}')
        if p.startswith("/containers/") and p.endswith("/json"):
            n = p.split("/")[2]
            if n in C:
                return self._send(200, json.dumps({"Id": "ab" * 32, "Name": "/" + n, "State": {"Status": "exited"}, "Config": {"Labels": C[n][0]}, "HostConfig": C[n][1], "Mounts": []}).encode())
        if p.startswith("/images/busybox/json"):
            return self._send(200, b'{"Id":"sha256:aabbccddeeff","RepoTags":["busybox:latest"],"Size":5,"History":["x"],"Config":{"Env":["A=1"]}}')
        if p == "/volumes/data":
            return self._send(200, b'{"Name":"data","Driver":"local","Mountpoint":"/v/data/_data","Options":{"device":"/"},"Labels":{}}')
        self._send(404, b'{"message":"no such container"}')
    def do_POST(self):
        open("/run/engine.log", "a").write("POST " + self.path + "\n")
        self._send(204)
    def address_string(self): return "local"
    def log_message(self, *a): pass
class S(socketserver.UnixStreamServer):
    def get_request(self):
        r, _ = super().get_request(); return r, ("local", 0)
if os.path.exists("/var/run/docker.sock"): os.remove("/var/run/docker.sock")
S("/var/run/docker.sock", H).serve_forever()
PY
python3 /usr/local/bin/fake_engine.py >/dev/null 2>&1 &
for _ in 1 2 3 4 5 6 7 8 9 10; do [ -S /var/run/docker.sock ] && break; sleep 0.3; done
test -S /var/run/docker.sock
# an update of a host that never had a Podman socket: the containers were made by the command line client and live in Podman's own
# storage (here: a state file); the helper has to start the API service itself, on a socket only root reaches, and control them all
mkdir -p /var/lib/fakepodman
cat > /usr/bin/podman <<'PY'
#!/usr/bin/env python3
import http.server, json, os, socketserver, sys
ST = "/var/lib/fakepodman/state.json"
a = sys.argv[1:]
if a[:2] != ["system", "service"]:
    sys.exit(125)
open("/run/podman-starts", "a").write("start\n")
path = a[-1][len("unix://"):]
idle = int(a[a.index("--time") + 1])
def load(): return json.load(open(ST))
def cid(n): return n.encode().hex().ljust(64, "0")
def find(c, x):
    for n in c:
        if x in (n, cid(n)): return n
def save(c): json.dump(c, open(ST, "w"))
class H(http.server.BaseHTTPRequestHandler):
    def _send(self, code, body=b""):
        self.send_response(code); self.send_header("Content-Length", str(len(body))); self.send_header("Content-Type", "application/json"); self.end_headers(); self.wfile.write(body)
    def do_GET(self):
        p = self.path.split("?")[0]
        c = load()
        if p == "/_ping": return self._send(200, b"OK")
        if p == "/version": return self._send(200, b'{"Version":"5.0","ApiVersion":"1.41"}')
        if p == "/containers/json":
            return self._send(200, json.dumps([{"Id": cid(n), "Names": [n], "State": s, "Image": "busybox", "Created": 1, "Labels": {"horcrux.id": n}, "Ports": []} for n, s in c.items()]).encode())
        if p.startswith("/containers/") and p.endswith("/json"):
            n = find(c, p.split("/")[2])
            if n:
                return self._send(200, json.dumps({"Id": cid(n), "Name": "/" + n, "State": {"Status": c[n], "Running": c[n] == "running"}, "Config": {"Labels": {"horcrux.id": n}}, "HostConfig": {}, "Mounts": []}).encode())
        self._send(404, b'{"message":"no such container"}')
    def do_POST(self):
        p = self.path.split("?")[0].split("/")
        c = load()
        n = find(c, p[2]) if len(p) == 4 else None
        if n and p[1] == "containers" and p[3] in ("start", "stop"):
            c[n] = "running" if p[3] == "start" else "exited"; save(c); return self._send(204)
        self._send(404, b'{"message":"no such container"}')
    def log_message(self, *x): pass
class S(socketserver.UnixStreamServer):
    timeout = idle
    def get_request(self):
        r, _ = super().get_request(); return r, ("local", 0)
    def handle_timeout(self): os.unlink(path); sys.exit(0)
s = S(path, H)
while True: s.handle_request()
PY
chmod 755 /usr/bin/podman
podman_seed() { echo '{"old-web": "exited", "old-db": "running"}' > /var/lib/fakepodman/state.json; }
podman_stop_service() {
    [ "$mode" = systemd ] && systemctl stop horcrux-podman-service 2>/dev/null || true
    pkill -f '[p]odman system service' || true
    sleep 1
    rm -f /run/horcrux-podman/podman.sock
}
podman_checks() { # the service is the helper's own, in a root-only directory
    test "$(stat -c %a /run/horcrux-podman)" = 700
    test "$(stat -c %U /run/horcrux-podman)" = root
    test -S /run/horcrux-podman/podman.sock
    test "$(wc -l < /run/podman-starts)" = 1
}
engine_checks() { # $1 = number of changing requests the engine saw in this run
    test "$(wc -l < /run/engine.log)" = "$1"
}
for install in new upgrade; do
    : > /run/engine.log
    : > /run/net.log; : > /run/net.stdin; rm -f /run/net.joined
    echo "$mode $install"
    : > /run/starts
    : > /run/fence-log
    if [[ $install == upgrade ]]; then
        echo 'api_user = "horcrux"' > "$conf/policy.toml"
        helper start
        remote deny
        remote_dir deny
        test ! -s /run/net.log
        : > /run/ktutil.log
        kt_remote=1 kt_lab deny
        test ! -s /run/ktutil.log
        helper stop
        rm -f /run/horcrux-helper/helper.sock
        test ! -s /run/starts
    else
        cp /deploy/helper/policy.toml "$conf/policy.toml"
    fi
    HORCRUX_HELPER=off /usr/bin/service_lab
    test "$(wc -l < /run/fence-log)" = 3
    HORCRUX_HELPER=off /usr/bin/directory_lab
    dir_checks 3
    kt_remote=0 kt_round
    HORCRUX_HELPER=off /usr/bin/engine_lab e2e
    engine_checks 3
    : > /run/engine.log
    test ! -e /run/podman/podman.sock
    podman_seed; : > /run/podman-starts
    HORCRUX_HELPER=off /usr/bin/engine_lab podman-upgrade
    podman_checks
    podman_stop_service
    echo 'services = ["corosync"]' >> "$conf/policy.toml"
    echo 'interface_addresses = ["hxbr0 192.0.2.1/24"]' >> "$conf/policy.toml"
    echo 'directory_domains = ["corp.example.com"]' >> "$conf/policy.toml"
    helper start
    remote
    net_checks
    test "$(wc -l < /run/fence-log)" = 6
    # refusals reach no tool: a group-readable credential, an unlisted node
    chmod 640 "$conf/bmc/password"
    remote fence_refused ipmi bmc
    chmod 600 "$conf/bmc/password"
    chmod 644 "$conf/pdu/snmp.conf"
    remote fence_refused snmp pdu
    chmod 600 "$conf/pdu/snmp.conf"
    test "$(wc -l < /run/fence-log)" = 6
    if grep -q -e hunter2 -e s3cret /run/fence-log; then exit 1; fi
    grep -q -- '-f /etc/horcrux/helper/bmc/password' /run/fence-log
    sec_checks
    # the directory join through the running daemon (it was asked after the daemon had been stopped: refused as "failed", not as run)
    remote_dir
    dir_checks 6
    # keytabs through the daemon: a realm the policy does not list is refused before ktutil runs, then the real round
    : > /run/ktutil.log
    kt_remote=1 kt_lab foreign
    test ! -s /run/ktutil.log
    kt_remote=1 kt_round
    # engine calls through the daemon: the marked container starts, the unmarked and the privileged one are refused and reach no request
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/engine_lab e2e
    engine_checks 1
    : > /run/engine.log
    podman_seed; : > /run/podman-starts
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/engine_lab podman-upgrade
    podman_checks
    podman_stop_service
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    HORCRUX_HELPER=off /usr/bin/service_lab
    sec_off
    HORCRUX_HELPER=off /usr/bin/directory_lab
    dir_checks 9
    test "$(wc -l < /run/starts)" = 3
    test "$(wc -l < /run/fence-log)" = 9
done

#!/bin/sh
# Proves `rc-service rustinion restart|stop` ends an agent that ignores SIGTERM (the frozen wx-commerce agent), on real OpenRC
# (gentoo/stage3:amd64-openrc): docker run --rm -v "$PWD:/t" gentoo/stage3:amd64-openrc sh /t/gentoo/ci/rustinion-initd-stop-test.sh /t/gentoo/app-admin/rustinion-agent/files/rustinion.initd
# Expected: after restart agents=1, after stop agents=0 (the old init script left 2 and 2).
set -u
mkdir -p /run/openrc /etc/rustinion; touch /run/openrc/softlevel
cp "$1" /etc/init.d/rustinion; chmod +x /etc/init.d/rustinion
# a stand-in agent that, like the frozen one, ignores SIGTERM
cat > /usr/bin/rustinion <<'X'
#!/bin/sh
trap '' TERM
while :; do sleep 1; done
X
chmod +x /usr/bin/rustinion
# no network service to wait for in the container
sed -i 's/^\tneed net$/\t:/; s/^\tafter net-online$/\t:/' /etc/init.d/rustinion
count() { pgrep -fc '^/bin/sh /usr/bin/rustinion daemon' ; }
rc-service rustinion start >/dev/null 2>&1; sleep 2
echo "after start:   agents=$(count) ($(pgrep -f '^/bin/sh /usr/bin/rustinion daemon' | tr '\n' ' '))"
T=$(date +%s)
rc-service rustinion restart >/tmp/restart.out 2>&1; sleep 2
echo "after restart: agents=$(count) ($(pgrep -f '^/bin/sh /usr/bin/rustinion daemon' | tr '\n' ' ')) took $(( $(date +%s) - T ))s"
T=$(date +%s)
rc-service rustinion stop >/tmp/stop.out 2>&1; sleep 1
echo "after stop:    agents=$(count) took $(( $(date +%s) - T ))s"
cat /tmp/restart.out /tmp/stop.out | tail -6

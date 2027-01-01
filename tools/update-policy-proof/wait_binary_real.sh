#!/usr/bin/env bash
# Real Portage, nothing built: horcrux-wait-binary holds back an update whose binary is missing (a plan with a compile of an UPDATE), the plain plan then shows
# nothing to do, the hold ends after WAIT_BINARY_DAYS, never holds a GLSA fix, and a hand-started update lifts it.
# Runs INSIDE a container with a Portage tree (patronus-ci-base): bash wait_binary_real.sh /path/to/horcrux-wait-binary
set -u
tool=${1:?path to horcrux-wait-binary}
fail=0
ok()  { echo "ok   $*"; }
bad() { echo "FAIL $*"; fail=1; }
install -m 755 "$tool" /usr/sbin/horcrux-wait-binary
export HX_WB_REPOS=hxwb
R=/var/db/repos/hxwb
mkdir -p $R/profiles $R/metadata $R/app-misc/hxwbtest /etc/portage/repos.conf /var/lib/portage /etc/portage/package.mask
echo hxwb > $R/profiles/repo_name
printf 'masters = gentoo\nthin-manifests = true\n' > $R/metadata/layout.conf
printf '[hxwb]\nlocation = %s\n' $R > /etc/portage/repos.conf/hxwb.conf
for v in 1.0 1.1; do
cat > $R/app-misc/hxwbtest/hxwbtest-$v.ebuild <<'EB'
EAPI=8
DESCRIPTION="wait-binary proof"
SLOT="0"
KEYWORDS="amd64"
S="${WORKDIR}"
# a stub that COMPILES: horcrux-wait-binary holds only an update with a compile phase (2026-12-31: a file-only ebuild is not held, there is nothing to wait for)
src_compile() { :; }
src_install() { dodir /usr/share/hxwbtest; }
EB
done
rm -f /var/db/pkg/app-misc/hxwbtest-* 2>/dev/null
FEATURES="-sandbox -usersandbox -ipc-sandbox -network-sandbox -pid-sandbox" emerge -1q --nodeps =app-misc/hxwbtest-1.0::hxwb >/tmp/inst.log 2>&1 || { tail -5 /tmp/inst.log; bad "could not install the stub 1.0"; exit 1; }
grep -qx app-misc/hxwbtest /var/lib/portage/world || echo app-misc/hxwbtest >> /var/lib/portage/world
plan() { emerge -pv --color=n --nospinner -uUND @world 2>&1 | grep -E '^\[ebuild|^\[binary' | grep hxwbtest; }
rm -f /etc/portage/package.mask/horcrux-wait-binary /var/lib/horcrux-autoupdate/wait-binary.json
p=$(plan); echo "plain plan: $p"
case "$p" in *"hxwbtest-1.1"*) ok "without the tool the plan COMPILES the update (no binary exists for it)";; *) bad "expected a compile of hxwbtest-1.1 in the plan";; esac
out=$(horcrux-wait-binary apply); echo "$out"
case "$out" in *"1 update waits for its ready-made package"*) ok "says one update waits";; *) bad "no 'waits' message";; esac
p=$(plan); [ -z "$p" ] && ok "the plan after the hold plans nothing (the installed 1.0 stays)" || bad "still planned after the hold: $p"
grep -x "=app-misc/hxwbtest-1.1" /etc/portage/package.mask/horcrux-wait-binary >/dev/null && ok "mask = the exact version only" || bad "mask line missing"
horcrux-wait-binary status --json | grep -q '"app-misc/hxwbtest"' 2>/dev/null; st=$(horcrux-wait-binary status --json); case "$st" in *'"cp": "app-misc/hxwbtest"'*) ok "status names the package";; *) bad "status: $st";; esac
# after WAIT_BINARY_DAYS it is compiled like before
python3 - <<'PY'
import json
f="/var/lib/horcrux-autoupdate/wait-binary.json"; d=json.load(open(f))
for k in d["seen"]: d["seen"][k]-=4*86400
json.dump(d,open(f,"w"))
PY
horcrux-wait-binary apply >/dev/null; p=$(plan)
case "$p" in *"hxwbtest-1.1"*) ok "after 4 days (limit 3) the update is released and planned as a compile";; *) bad "not released after the limit: $p";; esac
[ ! -e /etc/portage/package.mask/horcrux-wait-binary ] && ok "mask file gone" || bad "mask file stays"
# a security fix is never held
rm -f /var/lib/horcrux-autoupdate/wait-binary.json
G=/var/db/repos/gentoo/metadata/glsa; mkdir -p $G
printf '<glsa id="209912-01"><affected><package name="app-misc/hxwbtest" auto="yes" arch="*"><unaffected range="ge">1.1</unaffected><vulnerable range="lt">1.1</vulnerable></package></affected></glsa>' > $G/glsa-209912-01.xml
out=$(horcrux-wait-binary apply); echo "$out"
p=$(plan); case "$p" in *"hxwbtest-1.1"*) ok "a GLSA fix is not held";; *) bad "security fix was held: $p";; esac
rm -f $G/glsa-209912-01.xml /var/lib/horcrux-autoupdate/wait-binary.json
# a hand-started update lifts the hold
horcrux-wait-binary apply >/dev/null; horcrux-wait-binary apply --manual >/dev/null; p=$(plan)
case "$p" in *"hxwbtest-1.1"*) ok "a manual update lifts the hold";; *) bad "manual did not lift: $p";; esac
horcrux-wait-binary release >/dev/null
[ $fail = 0 ] && echo "PASS wait-binary-real" || echo "FAIL wait-binary-real"
exit $fail

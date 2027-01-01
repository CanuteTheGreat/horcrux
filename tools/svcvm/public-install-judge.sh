#!/bin/bash
# public-install-judge.sh INIT OUTDIR RELEASE_KEY.asc -- run as root ON an installed Horcrux host (OpenRC or systemd) after
#   emerge --getbinpkg --usepkgonly sys-apps/horcrux-svcvm          (the command of docs/OCCLUMENCY-QUICKSTART.md, from the PUBLIC binhost and the PUBLIC overlay the host is configured with)
# and JUDGES what that installed: the packages are the newest of the host's binhost lane, the overlay carries the installed supervisor version, the key the host pins is the RELEASE key
# (three-way: RELEASE_KEY = keys/release-signing.asc of the repo, the key the site publishes, and what sec-keys/openpgp-keys-errantsolutions installed), both image manifests verify
# against that key ALONE (fresh keyring) and every file matches its manifest. Writes OUTDIR/result.json; exit 0 = all passed. Driven by tools/vmtest/scenarios/occlumency_public_install.py.
set -uo pipefail
INIT=${1:?openrc or systemd}; OUT=${2:?outdir}; RELKEY=${3:?release key}; BASE=https://binhost.errant.solutions; mkdir -p $OUT
CK=$OUT/checks.tsv; : > $CK
chk() { # chk NAME 0|1 DETAIL   (1 = failed)
	printf '%s\t%s\t%s\n' "$1" "$2" "$(echo "$3" | tr '\t\n' '  ' | cut -c1-300)" >> $CK; [ "$2" = 0 ] && echo "PASS $1" || echo "FAIL $1 [$3]"; }
finish() { python3 - "$INIT" "$OUT" <<'PY'
import json, os, sys
init, out = sys.argv[1:3]
rows = [l.rstrip("\n").split("\t") for l in open(out + "/checks.tsv")]
cs = [{"name": r[0], "ok": r[1] == "0", "detail": r[2] if len(r) > 2 else ""} for r in rows]
ver = dict(l.split("=", 1) for l in open(out + "/versions.env").read().splitlines() if "=" in l) if os.path.exists(out + "/versions.env") else {}
json.dump({"init": init, "ok": bool(cs) and all(c["ok"] for c in cs), "checks": cs, "versions": ver}, open(out + "/result.json", "w"), indent=1)
print("RESULT", "PASS" if cs and all(c["ok"] for c in cs) else "FAIL", f"({sum(c['ok'] for c in cs)}/{len(cs)})", "init=" + init)
sys.exit(0 if cs and all(c["ok"] for c in cs) else 1)
PY
}
# the host is configured the way a user's is: this lane of the public binhost, the public overlay
grep -q "sync-uri = $BASE/amd64/$INIT\$" /etc/portage/binrepos.conf/*.conf 2>/dev/null; chk "host.binhost-is-the-public-$INIT-lane" $? "$(grep -h sync-uri /etc/portage/binrepos.conf/*.conf 2>/dev/null | head -3)"
grep -rq 'sync-uri = https://github.com/CanuteTheGreat/horcrux-overlay.git' /etc/portage/repos.conf 2>/dev/null; chk "host.overlay-is-the-public-horcrux-overlay" $? "$(grep -rh 'sync-uri' /etc/portage/repos.conf 2>/dev/null | head -3)"
OV=$(portageq get_repo_path / horcrux 2>/dev/null || echo /var/db/repos/horcrux)
# what is installed, and is it the newest of the lane
: > $OUT/versions.env
# download-allow: the point of this check is to read the public binhost index as a user does; nothing of it is run, it is only compared with what Portage installed
idx=$(curl -fsS --retry 3 $BASE/amd64/$INIT/Packages)
newest() { echo "$idx" | python3 -c '
import re,sys
pn=sys.argv[1]
def key(v): return [(0,int(x)) if x.isdigit() else (1,x) for x in re.findall(r"\d+|[a-z]+",v)]
vs=[l[5:].strip()[len(pn)+1:] for l in sys.stdin if l.startswith("CPV: "+pn+"-") and re.match(r"\d", l[5:].strip()[len(pn)+1:])]
print(sorted(vs,key=key)[-1] if vs else "")' "$1"; }
for p in sys-apps/horcrux-svcvm sys-apps/horcrux-usbvm-image sys-apps/horcrux-audiovm-image sec-keys/openpgp-keys-errantsolutions; do
	have=$(qlist -Iv "$p" | head -1 | sed "s#^$p-##"); new=$(newest "$p"); echo "${p##*/}=$have" >> $OUT/versions.env
	[ -n "$have" ] && [ "$have" = "$new" ]; chk "install.${p##*/}-is-the-newest-of-the-$INIT-lane" $? "installed=$have lane=$new"
done
svc=$(qlist -Iv sys-apps/horcrux-svcvm | head -1 | sed 's#^sys-apps/##')
[ -f "$OV/sys-apps/horcrux-svcvm/$svc.ebuild" ]; chk "overlay.has-the-ebuild-of-the-installed-supervisor-package" $? "$svc in $OV"
# init scripts of the package for THIS init, nothing enabled
if [ "$INIT" = systemd ]; then
	[ -f /usr/lib/systemd/system/horcrux-svcvm.service ] && [ ! -e /etc/systemd/system/multi-user.target.wants/horcrux-svcvm.service ]; chk "install.unit-installed-and-not-enabled" $? ""
else
	[ -x /etc/init.d/horcrux-svcvm ] && ! ls /etc/runlevels/*/horcrux-svcvm >/dev/null 2>&1; chk "install.init-script-installed-and-not-enabled" $? ""
fi
# the key: the release key, three ways
KEY=/usr/share/openpgp-keys/errantsolutions.asc
fp() { gpg --batch --with-colons --show-keys "$1" 2>/dev/null | awk -F: '/^fpr/{print $10; exit}'; }
# download-allow: the point of this check is to fetch the site key as a user does; nothing of it is run or trusted, gpg compares its fingerprint with the repo and installed keys right after
REL=$(fp "$RELKEY"); curl -fsS --retry 3 -o /tmp/site.asc https://errant.solutions/signing-key.asc; SITE=$(fp /tmp/site.asc); HAVE=$(fp $KEY)
[ -n "$REL" ] && [ "$REL" = "$HAVE" ] && [ "$REL" = "$SITE" ]; chk "key.pinned-key-is-the-release-key-repo-site-and-package-agree" $? "repo=$REL site=$SITE installed=$HAVE"
qfile -C $KEY | grep -q 'sec-keys/openpgp-keys-errantsolutions'; chk "key.the-pinned-key-file-belongs-to-the-package" $? "$(qfile -C $KEY)"
# both manifests verify with that key ALONE (a fresh keyring), and every file is what the manifest says
G=$(mktemp -d); chmod 700 $G; GNUPGHOME=$G gpg --batch --quiet --import $KEY 2>/dev/null
for vm in usbvm audiovm; do
	d=/usr/share/horcrux/$vm
	st=$(GNUPGHOME=$G gpg --batch --status-fd 1 --verify $d/manifest.json.asc $d/manifest.json 2>/dev/null)
	echo "$st" | grep -q "^\[GNUPG:\] GOODSIG" && echo "$st" | grep -q "^\[GNUPG:\] VALIDSIG .* $REL\$"; chk "key.$vm-manifest-signed-by-the-release-key" $? "$(echo "$st" | grep -E 'GOODSIG|VALIDSIG|BADSIG|NO_PUBKEY' | head -2)"
	python3 - $d $vm <<'PY'
import hashlib, json, os, sys
d, vm = sys.argv[1:3]
m = json.load(open(os.path.join(d, "manifest.json")))
bad = [f["name"] for f in m["files"] if hashlib.sha256(open(os.path.join(d, f["name"]), "rb").read()).hexdigest() != f["sha256"] or os.path.getsize(os.path.join(d, f["name"])) != f["size"]]
names = {f["name"] for f in m["files"]}
if m.get("kind") != vm + "-image" or bad or not {"initrd.img", "vmlinuz"} <= names:
    print("kind", m.get("kind"), "bad", bad, "files", sorted(names)); sys.exit(1)
PY
	chk "install.$vm-files-are-what-the-signed-manifest-lists" $? "kind and sha256 of initrd.img and vmlinuz"
done
# the host's own check, when the installed horcrux has it (it is a dependency package, possibly older than this command)
if horcrux svcvm image verify --help >/dev/null 2>&1; then
	for w in usb:usbvm audio:audiovm; do out=$(horcrux svcvm image verify ${w%%:*} /usr/share/horcrux/${w##*:} --key $KEY 2>&1); echo "$out" | grep -q '^ok '; chk "host-check.horcrux-svcvm-image-verify-${w%%:*}" $? "$out"; done
else
	echo "horcrux_cli=$(horcrux --version 2>&1 | head -1) without svcvm image verify" >> $OUT/versions.env
fi
finish

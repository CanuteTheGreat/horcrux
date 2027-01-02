#!/usr/bin/env bash
# Plan only, no VM, no build: what does a plain update of an installed system of this PUBLISHED image compile on the machine?
#
#   ci/image-plan-only.sh IMAGE.iso LABEL [MAX_SOURCE_BUILDS=0]
#
# Unpacks the image's root file system (LiveOS/squashfs.img: the very tree the installer copies to the disk, with the Portage database, the stripped
# /usr/include and the image's make.conf), enters it in a container and runs what the owner runs: `emaint sync -a` (with the sync hooks of that image),
# then `emerge -pvuUND --with-bdeps=y @world`. Every `[ebuild` line of ::gentoo (not our own ::horcrux ebuilds) is a package that is COMPILED on the
# owner's machine, because the binhost does not carry that version or USE set. On the gnome-light/XFCE images that is where an update dies
# (2026-12-27: sys-auth/polkit-128-r1 "Can't find expat.h": the image strips /usr/include; the binary was missing, the compile had no header).
# Exit 1 when more than MAX_SOURCE_BUILDS packages would be compiled, or the plan does not resolve. The raw plan goes to $OUT (default ./plan-out).
set -euo pipefail
iso=${1:?usage: image-plan-only.sh IMAGE.iso LABEL [MAX_SOURCE_BUILDS]}
label=${2:?label}
max=${3:-0}
out=${OUT:-$PWD/plan-out}
mkdir -p "$out"
cname="image-plan-$label-$$"
trap 'docker rm -fv "$cname" >/dev/null 2>&1 || true' EXIT
# one container, files go in and out with docker cp (a CI job container cannot bind-mount its own paths into a sibling container)
docker create --name "$cname" --cap-add SYS_ADMIN --security-opt apparmor=unconfined debian:stable-slim sleep 7200 >/dev/null
docker start "$cname" >/dev/null

echo "== unpack the root file system of $iso"
docker cp "$iso" "$cname":/image.iso
docker exec "$cname" bash -c '
	set -e
	apt-get update -qq >/dev/null; apt-get install -y -qq xorriso squashfs-tools >/dev/null 2>&1
	xorriso -osirrox on -indev /image.iso -extract /LiveOS/squashfs.img /squashfs.img >/dev/null 2>&1
	rm -f /image.iso
	unsquashfs -no-progress -d /r /squashfs.img >/dev/null
	rm -f /squashfs.img
	test -d /r/var/db/pkg'

echo "== sync and plan inside it"
cat > "$out/plan.sh" <<'EOS'
set -u
# the image's sync hooks (horcrux-restore-dev: an hour of binary merges) are left out here: this job measures what the BINHOST lacks, not what the hooks repair
for d in /etc/portage/postsync.d /etc/portage/repo.postsync.d; do [ -d "$d" ] && mv "$d" "$d.off"; done
# the mirror sync is the one external step: run 22889 (2027-01-01) had the gentoo sync end rc=1 after 7 min and the half-synced tree left /etc/portage/make.profile
# invalid, so the plan could not resolve. Retry the sync (the next one completes the tree); a persistent failure still shows in sync.log and the plan fails as before.
echo "== emaint sync -a"; for try in 1 2 3; do emaint sync -a > /tmp/sync.log 2>&1; rc=$?; echo "sync try $try rc=$rc"; [ $rc -eq 0 ] && break; sleep 30; done; tail -5 /tmp/sync.log
# horcrux-autoupdate does this before @world (CONFIG_FIRST, CONFIG_PKGS): the packages that carry the Portage configuration are updated alone first, so an OLD image's
# make.conf / binrepos.conf are already the current ones when the world is resolved (x11-wm/mutter and sys-fs/zfs were planned as compiles only because the
# published image still had its old --usepkg-exclude / getbinpkg-exclude entries). Same list, same options; the outcome is printed, never fatal (as in the updater).
echo "== config first"; timeout 1800 emerge --ask=n --color=n --quiet-build=y --binpkg-respect-user-patches=n --oneshot --update sys-apps/horcrux-repo-config sys-apps/horcrux-core sys-apps/horcrux-autoupdate > /tmp/config-first.log 2>&1; echo "config-first rc=$?"; tail -5 /tmp/config-first.log
echo "== plan"; emerge -pvuUND --with-bdeps=y --color=n --binpkg-respect-user-patches=n @world > /tmp/plan.txt 2>&1; echo "plan rc=$?"
# the same plan as a tree: which installed package pulls in a package that has no binary (plan-classify.py prints the parents next to every RED line)
emerge -pvuUND --with-bdeps=y --tree --color=n --binpkg-respect-user-patches=n @world > /tmp/plan-tree.txt 2>&1; echo "plan-tree rc=$?"
# What an installed machine really does after a sync: repo.postsync.d/65-horcrux-wait-binary holds an UPDATE whose binary is not published yet (the installed version stays), then the
# updater plans again. The same tool, on the same image, then the same plan: a compile that is in plan.txt but not here WAITS (no compile); what is still here is compiled on the machine.
echo "== hold (horcrux-wait-binary apply, as the sync hook does)"
if command -v horcrux-wait-binary >/dev/null 2>&1; then
	horcrux-wait-binary apply > /tmp/wait-binary.log 2>&1; echo "wait-binary rc=$?"; tail -8 /tmp/wait-binary.log
	horcrux-wait-binary status --json > /tmp/wait-binary.json 2>&1 || true
	emerge -pvuUND --with-bdeps=y --color=n --binpkg-respect-user-patches=n @world > /tmp/plan-held.txt 2>&1; echo "plan-held rc=$?"
else
	echo "this image has no horcrux-wait-binary: plan-held = plan"; cp /tmp/plan.txt /tmp/plan-held.txt
fi
# A package whose ebuild only copies files (sys-kernel/linux-firmware: no compile phase, no build eclass; the binhost never publishes its binary, bindist) is an
# `[ebuild` line but compiles nothing. The updater's own rule (horcrux-wait-binary compiles()) decides, on this image's tree: the list goes to the classifier.
python3 - <<'PY' > /tmp/no-compile.txt 2>/dev/null || true
import importlib.machinery, importlib.util, re
l = importlib.machinery.SourceFileLoader("hwb", "/usr/sbin/horcrux-wait-binary")
m = importlib.util.module_from_spec(importlib.util.spec_from_loader("hwb", l)); l.exec_module(m)
for ln in open("/tmp/plan-held.txt", errors="replace"):
    x = m.LINE.match(ln)
    if x and x.group(3) == "gentoo":
        cp, ver = m.split_cpv(x.group(2))
        if not m.compiles(cp, ver, "gentoo"):
            print(x.group(2))
PY
echo "no-compile: $(wc -l < /tmp/no-compile.txt) packages"
EOS
docker cp "$out/plan.sh" "$cname":/r/plan.sh
docker exec "$cname" bash -c 'cp /etc/resolv.conf /r/etc/resolv.conf; mount -t proc proc /r/proc; mount --rbind /dev /r/dev; mount -t tmpfs tmpfs /r/run; chroot /r /bin/bash /plan.sh' | tee "$out/$label.log"
docker cp "$cname":/r/tmp/plan.txt "$out/$label.plan.txt"
docker cp "$cname":/r/tmp/sync.log "$out/$label.sync.log" || true
docker cp "$cname":/r/tmp/config-first.log "$out/$label.config-first.log" || true
docker cp "$cname":/r/tmp/plan-held.txt "$out/$label.plan-held.txt" || true
docker cp "$cname":/r/tmp/plan-tree.txt "$out/$label.plan-tree.txt" || true
docker cp "$cname":/r/tmp/no-compile.txt "$out/$label.no-compile.txt" || true
docker cp "$cname":/r/tmp/wait-binary.log "$out/$label.wait-binary.log" || true
docker cp "$cname":/r/tmp/wait-binary.json "$out/$label.wait-binary.json" || true

# PROOF on the published image that the wait works (tools/update-policy-proof/wait_binary_real.sh): with this image's own Portage and its installed horcrux-wait-binary, an update whose binary
# does not exist is planned as a compile, the hold makes the plan empty (the installed version stays), the limit releases it, a GLSA fix is never held, a hand-started update lifts it.
# A throw-away stub package in a local repository; runs after the plan files are out, so it cannot change them. PLAN_PROVE_WAIT=0 skips it.
if [ "${PLAN_PROVE_WAIT:-1}" = 1 ]; then
	docker cp "$(dirname "$0")/../tools/update-policy-proof/wait_binary_real.sh" "$cname":/r/wbr.sh
	docker exec "$cname" bash -c 'chroot /r /bin/bash -c "test -x /usr/sbin/horcrux-wait-binary && cp /usr/sbin/horcrux-wait-binary /tmp/hwb-image && bash /wbr.sh /tmp/hwb-image"' | tee "$out/$label.wait-proof.log" || true
	grep -q "^PASS wait-binary-real" "$out/$label.wait-proof.log" || { echo "FAIL $label: the wait-for-binary proof on the image did not pass (see $label.wait-proof.log)"; exit 1; }
	echo "PROOF $label: an installed system of this image waits for a missing binary and does not compile it"
fi

plan="$out/$label.plan.txt"
if grep -q "^\[ebuild\|^\[binary" "$plan"; then :; else echo "FAIL $label: the plan did not resolve"; tail -20 "$plan"; exit 1; fi
if grep -q "Problems have been detected\|masked or don't exist\|^!!! " "$plan"; then echo "FAIL $label: the plan reports a problem"; grep -n "^!!! \|Problems" "$plan" | head; exit 1; fi
nb=$(grep -c "^\[binary" "$plan" || true)
# `-bin` packages are an ebuild that unpacks a vendor tarball (rust-bin, firefox-bin): downloaded, not compiled
src=$(grep "^\[ebuild" "$plan" | grep -v "::horcrux" | grep -Ev '^\[ebuild[^]]*\] +[a-z0-9-]+/[A-Za-z0-9_+.-]*-bin-[0-9]' || true)
ours=$(grep "^\[ebuild" "$plan" | grep "::horcrux" | wc -l)
ns=0; [ -n "$src" ] && ns=$(printf '%s\n' "$src" | wc -l)
echo "RESULT $label: $nb binary, $ns compiled from ::gentoo (limit $max), $ours of our own ::horcrux ebuilds"
[ "$ns" -gt 0 ] && printf '%s\n' "$src" | cut -c1-150
# the shared plain-update check (vendored from the binhost repo, scripts/plain-update-check.py): every compile of ::gentoo must be named in ci/plain-update-allow.txt with a reason and a date
if [ "$max" -eq 0 ] && [ -s "$out/$label.plan-held.txt" ] && grep -q "^\[ebuild\|^\[binary" "$out/$label.plan-held.txt"; then
	# "waits for a binary, younger than N hours" (green) vs "nobody builds this" (red): ci/plan-classify.py. The journal is the binhost's own tree-change log (read-only data).
	# download-allow: moving journal of our own binhost (read only, parsed as JSON, never executed); a pinned sum cannot exist for a file that changes every 15 minutes
	curl -fsSL --retry 3 -o "$out/journal.json" https://binhost.errant.solutions/watch/journal.json || echo '{"entries": []}' > "$out/journal.json"
	python3 "$(dirname "$0")/plan-classify.py" --plan "$plan" --plan-held "$out/$label.plan-held.txt" --journal "$out/journal.json" --tree "$out/$label.plan-tree.txt" --no-compile "$out/$label.no-compile.txt" --max-hours "${PLAN_WAIT_MAX_HOURS:-24}" \
		|| { echo "FAIL $label: a compile on the owner's machine, or a package nobody builds (see RED lines)"; exit 1; }
	echo "PASS $label"; exit 0
elif [ "$max" -eq 0 ]; then
	python3 "$(dirname "$0")/plain-update-check.py" "$plan" --ignore-repo horcrux --ignore-bin || { echo "FAIL $label: a source build the allow list does not name"; exit 1; }
fi
if [ "$ns" -gt "$max" ]; then echo "FAIL $label: $ns packages would be compiled on the owner's machine"; exit 1; fi
echo "PASS $label"

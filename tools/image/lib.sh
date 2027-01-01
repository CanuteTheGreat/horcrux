#!/bin/bash
# tools/image/lib.sh: what the three VM image builds share (net VM: tools/netvm/patronus-image/build.sh; USB VM and audio VM: tools/svcvm/package-image/build.sh).
# SOURCED inside a gentoo/stage3 container (amd64 openrc). An image is made from PUBLISHED binary packages of the ctg binhost (nothing is compiled except our own
# few-hundred-line C agents, with the stage3's gcc), unpacked into an initramfs together with the libraries the programs need, plus the VM's own kernel; the manifest
# lists the files (size, sha256) and every package whose file went in (what is inside, by version). It does NOT sign: the workflow signs the manifest with the release
# key's process (build/live-iso/common/sign-artifacts.sh) and the host verifies it again (crates/horcrux-netvm/src/image.rs).
#
# usage:  . tools/image/lib.sh;  hx_begin OUTDIR VERSION KIND;  hx_binhost;  hx_install PKG...;  hx_copybin prog...;  hx_applets a b c;  hx_pack
set -euo pipefail
BASE=${BUCKET_URL:-https://binhost.errant.solutions}
FPR=F41778D81FA05031383586B7F177C8887D2509D9

hx_begin() { # OUTDIR VERSION KIND
	OUT=$(mkdir -p "${1:?outdir}" && cd "$1" && pwd); VER=${2:?version}; KIND=${3:?manifest kind}
	T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
	R=$T/rootfs; mkdir -p "$R"/{bin,sbin,usr/bin,usr/sbin,proc,sys,dev,tmp,run,etc,lib64}
	: > "$T/copied"; : > "$T/wanted"
}
hx_binhost() { # the binhost setup script and key come from the binhost itself; the key is checked against the fingerprint pinned here before portage trusts it
	curl -fsS --retry 3 -o "$T/setup.sh" "$BASE/ctg-binhost-setup.sh"; curl -fsS --retry 3 -o "$T/key.asc" "$BASE/ctg-binhost.asc"
	local got; got=$(gpg --batch --with-colons --show-keys "$T/key.asc" | awk -F: '/^fpr/{print $10; exit}')
	[ "$got" = "$FPR" ] || { echo "binhost key is $got, expected $FPR" >&2; exit 1; }
	sh "$T/setup.sh" --arch amd64 --init openrc; sh "$T/setup.sh" --key-only "$T/key.asc"
	emerge-webrsync -q >/dev/null 2>&1 || emerge --sync -q >/dev/null 2>&1 || true
}
hx_install() { # binary packages only
	echo "$@" >> "$T/wanted"
	emerge --getbinpkg --usepkgonly --autounmask-continue --noreplace --quiet "$@"
}
hx_buildtool() { emerge --getbinpkg --autounmask-continue --noreplace --quiet "$@"; }   # build-time tools only, never in the image
hx_copylibs() { # the libraries of a binary: at their own path AND flat in /lib64 (the image has no ld.so.cache or ld.so.conf, so a library that lives in e.g. /usr/lib/gcc/... is found only there)
	local l
	for l in $(ldd "$1" | awk '/=>/{print $3} /ld-linux/{print $1}' | sort -u); do
		mkdir -p "$R$(dirname "$l")"; cp -L "$l" "$R$l"; echo "$l" >> "$T/copied"
		case "$l" in /lib64/*|/lib/*) ;; *) ln -sf "$l" "$R/lib64/$(basename "$l")" ;; esac
	done
}
hx_copybin() { # program -> /bin with its libraries (dlopen'd NSS and friends are not needed: no name service, no users)
	local b p
	for b in "$@"; do
		p=$(command -v "$b") || { echo "missing $b" >&2; exit 1; }
		cp -L "$p" "$R/bin/$(basename "$p")"; echo "$p" >> "$T/copied"; hx_copylibs "$p"
	done
}
hx_ownbin() { # a binary of OURS compiled from a file of this repo (gcc of the stage3): hx_ownbin NAME SOURCE.c
	gcc -O2 -o "$R/bin/$1" "$2"; hx_copylibs "$R/bin/$1"
}
hx_applets() { # busybox with exactly the applets the VM's init script uses
	local a
	cp -L /bin/busybox "$R/bin/busybox"; echo /bin/busybox >> "$T/copied"
	for a in "$@"; do ln -sf busybox "$R/bin/$a"; done
	hx_copylibs /bin/busybox
}
hx_busybox_config() { # hx_busybox_config SRCDIR APPLET...: the default configuration with EVERY applet switched off except these (+ static). Sub-options of a wanted applet keep their defaults (readlink -f,
	# the ash builtins echo/test/read ...); the sub-options of an applet that is off go with it. (allnoconfig would also turn every sub-option off, and `readlink -f` would stop working.)
	# `sh` is the ash shell: it brings the applet name `ash` (the same program); nothing else comes with it. Fails when a wanted applet did not take.
	local d=$1 a u; shift
	( cd "$d"; make defconfig >/dev/null 2>&1
	  # every applet's own symbol: the //applet: comment of each source file names it (IF_<SYMBOL>(APPLET(<name>, ...)), sometimes nested in IF_MODPROBE_SMALL(...): the first IF_ is the applet's symbol)
	  for u in $(grep -rhoE '^//applet:IF_[A-Z0-9_]+\(' --include=*.c . | sed -E 's#//applet:IF_([A-Z0-9_]+).*#\1#' | sort -u); do
	  	[ "$u" = BUSYBOX ] || sed -i "s/^CONFIG_$u=y/# CONFIG_$u is not set/" .config   # the `busybox` applet itself stays: it is what `busybox --list` is
	  done
	  sed -i 's/^# CONFIG_STATIC is not set/CONFIG_STATIC=y/' .config
	  for a in "$@"; do
	  	case $a in sh|ash) u=ASH;; *) u=$(echo "$a" | tr a-z A-Z | tr - _);; esac
	  	sed -i "s/^# CONFIG_$u is not set/CONFIG_$u=y/" .config
	  done
	  make oldconfig < <(yes "") >/dev/null 2>&1   # not `yes | make`: under pipefail the SIGPIPE of yes (141) fails the build
	  for a in "$@"; do
	  	case $a in sh|ash) u=ASH;; *) u=$(echo "$a" | tr a-z A-Z | tr - _);; esac
	  	grep -q "^CONFIG_$u=y" .config || { echo "busybox: applet $a is not in the configuration (CONFIG_$u)" >&2; return 1; }
	  done
	  grep -q '^CONFIG_STATIC=y' .config || { echo "busybox: CONFIG_STATIC did not take" >&2; return 1; } )
}
hx_busybox_only() { # hx_busybox_only APPLET...: a busybox with ONLY these applets compiled in, built from the Gentoo source distfile (Manifest-verified by Portage). The stage3's busybox has ~400 applets
	# (getty, login, wget, nc ...): `busybox getty` works even when nothing links it. Here `busybox --list` is exactly the applets linked below, and the build fails otherwise.
	local a tb d want got cpv
	emerge --fetchonly --oneshot --usepkg=n --getbinpkg=n --quiet sys-apps/busybox >/dev/null
	cpv=$(portageq best_visible / sys-apps/busybox)     # e.g. sys-apps/busybox-1.37.0-r1: the version Portage fetched the source of
	tb=$(portageq envvar DISTDIR)/busybox-$(echo "$cpv" | sed -E 's#^sys-apps/busybox-##; s#-r[0-9]+$##').tar.bz2
	[ -s "$tb" ] || { echo "busybox: no source file $tb after the fetch of $cpv" >&2; exit 1; }
	d=$T/bbsrc; mkdir -p "$d"; tar xf "$tb" -C "$d" --strip-components=1
	hx_busybox_config "$d" "$@"
	( cd "$d"; make -j"$(nproc)" busybox >/dev/null )
	want=$(printf '%s\n' "$@" $(case " $* " in *" sh "*) echo ash;; esac) | sort -u | tr '\n' ' '); got=$("$d/busybox" --list | sort -u | tr '\n' ' ')
	[ "$want" = "$got" ] || { echo "busybox --list is not the wanted applets: wanted [$want] got [$got]" >&2; exit 1; }
	[[ $(file -L "$d/busybox") == *"statically linked"* ]] || { echo "busybox is not static" >&2; exit 1; }
	cp "$d/busybox" "$R/bin/busybox"; echo "$cpv" >> "$T/pkgs-extra"
	for a in "$@"; do ln -sf busybox "$R/bin/$a"; done
}
hx_pack() { # hx_pack: initrd.img (+ vmlinuz from $HX_KERNEL) + manifest.json, in $OUT
	echo "$VER" > "$R/etc/hx-image-version"
	hx_buildtool app-arch/cpio >/dev/null
	local f
	# what went in, by package version (signed with the manifest): the requested packages and the owner of every file copied from the system
	{ for f in $(cat "$T/wanted"); do qlist -ICv "$f"; done
	  { sort -u "$T/copied" | xargs qfile -C -v -- 2>/dev/null | awk '{print $1}'; } || true
	  cat "$T/pkgs-extra" 2>/dev/null || true; } | sort -u > "$OUT/packages.txt"
	( cd "$R" && find . | cpio -o -H newc --quiet | gzip -9 ) > "$OUT/initrd.img"
	# the VM's OWN kernel (HX_KERNEL = the bzImage the workflow built from the VM's kernel profile in tools/kernel): it travels in the signed manifest next to the
	# initramfs, so a host boots exactly the kernel the image was made for and needs no kernel of its own for the VM
	if [ -n "${HX_KERNEL:-}" ]; then cp "$HX_KERNEL" "$OUT/vmlinuz"; chmod 644 "$OUT/vmlinuz"; fi
	python3 - "$OUT" "$VER" "$KIND" <<'PY'
import hashlib, json, sys, time, os
out, ver, kind = sys.argv[1:4]
def ent(n):
    b = open(os.path.join(out, n), "rb").read()
    return {"name": n, "size": len(b), "sha256": hashlib.sha256(b).hexdigest()}
pk = [l.strip() for l in open(os.path.join(out, "packages.txt")) if l.strip()]
m = {"version": 1, "kind": kind, "created": int(os.environ.get("HX_CREATED", time.time())), "packages": pk,
     "files": [ent("initrd.img")] + ([ent("vmlinuz")] if os.path.exists(os.path.join(out, "vmlinuz")) else [])}
open(os.path.join(out, "manifest.json"), "w").write(json.dumps(m, separators=(",", ":")))
print(kind, ver, [f["name"] + " " + str(f["size"]) for f in m["files"]], len(pk), "packages")
PY
	mv "$OUT/packages.txt" "$T/packages.txt"
	echo "built $OUT ($(du -h "$OUT/initrd.img" | cut -f1) initramfs$([ -f "$OUT/vmlinuz" ] && echo ", $(du -h "$OUT/vmlinuz" | cut -f1) kernel"))"
}

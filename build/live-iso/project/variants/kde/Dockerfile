# syntax=docker/dockerfile:1.4
# Horcrux kde variant (name = <product>-<DE>-<init>, see docs/ISO-INSTALL.md "Image names"): the finished server rootfs (BASE) + KDE Plasma 6 (Wayland session by default,
# X11 session as fallback) with SDDM + the daily-use tools. OpenRC (elogind) and systemd (systemd-logind), both first-class. Binpkgs from the official binhost and the home
# binhost wherever the USE flags match (539 of 558 packages of the plan); the rest compiles (BuildKit cache mounts keep it). No Qt WebEngine, no other browser than Firefox.
ARG BASE
FROM ${BASE}
ARG ARCH=x86_64
ARG INIT=openrc
ARG BINPKG_ID=binpkgs-${ARCH}
ARG VARIANT=kde

RUN --mount=type=cache,id=distfiles-${ARCH},target=/var/cache/distfiles,sharing=locked \
    unset ARCH; emerge-webrsync -q || emerge --sync -q

COPY project/variants/kde/portage/ /etc/portage/
COPY project/variants/kde/packages.txt /tmp/packages-desktop.txt

# profile with the Plasma defaults for the image's init (OpenRC: desktop/plasma + elogind; systemd: desktop/plasma/systemd), one emerge of the long-lived package set.
# Lines `openrc? atom` / `systemd? atom` in packages.txt are for that init only.
RUN --mount=type=cache,id=${BINPKG_ID},target=/var/cache/binpkgs,sharing=locked \
    --mount=type=cache,id=distfiles-${ARCH},target=/var/cache/distfiles,sharing=locked \
    set -e; unset ARCH; \
    case "${INIT}" in systemd) rm -f /etc/portage/package.use/init-openrc; eselect profile set default/linux/amd64/23.0/desktop/plasma/systemd ;; \
      *) rm -f /etc/portage/package.use/init-systemd; eselect profile set default/linux/amd64/23.0/desktop/plasma ;; esac; \
    export FEATURES="-ccache"; \
    pk=$(sed -E -e 's/#.*//' -e "/^(openrc|systemd)\? /{/^${INIT}\? /!d; s/^${INIT}\? //}" /tmp/packages-desktop.txt | tr '\n' ' '); \
    dbg() { for f in $(ls -t /var/tmp/portage/*/*/temp/build.log 2>/dev/null | head -2); do echo "=== $f"; grep -n -E "FAILED:|error:|Killed|signal|internal compiler|No space" "$f" | tail -12; done; \
      for m in $(ls -t /var/tmp/portage/*/*/work/*/*/meson-logs/meson-log.txt /var/tmp/portage/*/*/work/*/meson-logs/meson-log.txt 2>/dev/null | head -1); do echo "=== $m"; grep -n -E "ERROR|WARNING: Dependency|not found|Run-time dependency .* NO|Program .* NO" "$m" | tail -25; done; \
      for f in $(ls -t /var/tmp/portage/*/*/temp/build.log 2>/dev/null | head -1); do tail -25 "$f"; done; }; \
    emerge --update --newuse $pk || { rc=$?; echo "== desktop emerge failed (rc=$rc)"; dbg; \
      echo "== retrying once with MAKEOPTS=-j2"; \
      MAKEOPTS=-j2 emerge --resume || { echo "== resume failed too"; dbg; exit $rc; }; }

# The Horcrux overlay is copied only now so editing it does not invalidate the long layer above. The [horcrux] repos.conf entry is package-owned
# (sys-apps/horcrux-repo-config, a dependency of the core): placed once from the package file so this emerge can see the overlay.
COPY --from=hxfull / /var/db/repos/horcrux/
RUN set -e; unset ARCH; export FEATURES="-ccache"; \
    install -D -m644 /var/db/repos/horcrux/sys-apps/horcrux-repo-config/files/horcrux.conf /etc/portage/repos.conf/horcrux.conf; \
    emerge --update --newuse --usepkg=n --getbinpkg=n --select app-misc/horcrux-kde-defaults app-emulation/horcrux-console-bin; \
    test -x /usr/bin/horcrux-console && test -s /usr/share/applications/horcrux-console.desktop && ls /usr/share/icons/hicolor/*/apps/horcrux-console.* >/dev/null || { echo "GATE FAILED: Horcrux Console client (binary, menu entry or icon) missing"; exit 1; }; \
    # GATE: the os-release names this edition (sys-apps/horcrux-release[kde]; the core layer built the Server one)
    grep -qx "VARIANT_ID=kde" /usr/lib/os-release || { echo "GATE: os-release is not the KDE edition:"; cat /usr/lib/os-release; qlist -Iv sys-apps/horcrux-release; exit 1; }; if grep -iE "^PRETTY_NAME=.*(live|installer)" /usr/lib/os-release; then exit 1; fi; \
    # GATE: SDDM + the Plasma sessions: Wayland (the default) and X11 (the fallback), the greeter's compositor, the wallet PAM module
    for f in /usr/bin/sddm /usr/bin/sddm-greeter-qt6 /usr/bin/kwin_wayland /usr/bin/startplasma-wayland /usr/bin/startplasma-x11 /usr/bin/plasmashell /usr/bin/NetworkManager /usr/bin/firefox-bin /usr/bin/konsole /usr/bin/dolphin; do test -e "$f" || { echo "GATE: $f missing"; exit 1; }; done; \
    for f in /usr/share/wayland-sessions/plasma.desktop /usr/share/xsessions/plasmax11.desktop /usr/libexec/pam_kwallet_init; do test -e "$f" || { echo "GATE: $f missing (Wayland default session + X11 fallback session + wallet helper)"; exit 1; }; done; \
    test -e /lib64/security/pam_kwallet5.so -o -e /usr/lib64/security/pam_kwallet5.so -o -e /lib/security/pam_kwallet5.so || { echo "GATE: pam_kwallet5.so missing"; exit 1; }; \
    grep -qx 'DisplayServer=wayland' /etc/sddm.conf.d/01gentoo.conf || { echo "GATE: SDDM does not greet on Wayland (sddm-gentoo-config[kwin])"; cat /etc/sddm.conf.d/01gentoo.conf; exit 1; }; \
    # GATE: wallet login-unlock PAM stack (sddm + sddm-autologin), package-owned fix applied
    /usr/libexec/horcrux-kwallet-pam check && qfile -q /usr/libexec/horcrux-kwallet-pam /usr/bin/horcrux-kwallet-status /etc/sddm.conf.d/50-horcrux.conf; \
    # GATE: no SDDM autologin ships; the greeter never runs as root (it is the sddm user's)
    /usr/bin/python3 -c "import sys; sys.path.insert(0,'/usr/lib/live-installer'); from liveinst import autologin; a=autologin.audit('/'); print(a); sys.exit(1 if a else 0)" || { echo "GATE: the image ships a display-manager autologin"; exit 1; }; \
    # GATE: Firefox is the browser; no other browser comes with the edition
    if qlist -I www-client/falkon www-client/chromium www-client/brave-bin www-client/google-chrome www-client/vivaldi kde-apps/konqueror | grep . || qlist -IC | grep -x 'www-client/firefox'; then echo "GATE: a browser other than Firefox (firefox-bin) is installed"; exit 1; fi; \
    # GATE: init-specific display-manager wiring
    if [ "${INIT}" = systemd ]; then test -f /usr/lib/systemd/system/sddm.service; if qlist -I sys-auth/elogind | grep .; then echo "GATE: elogind on a systemd image"; exit 1; fi; \
    else test -x /etc/init.d/display-manager && qfile -q /etc/init.d/display-manager || { echo "no /etc/init.d/display-manager: gui-libs/display-manager-init missing"; exit 1; }; qlist -I sys-auth/elogind | grep .; fi; \
    test -x /usr/sbin/sddm -o -x /usr/bin/sddm; \
    qfile -q /etc/portage/repos.conf/horcrux.conf || { echo "GATE: config files not package-owned"; exit 1; }; \
    # the shipped tree is a git checkout (snapshot of this build"s overlay) so `emaint sync -r horcrux` fast-forwards it to the published overlay
    cd /var/db/repos/horcrux; git init -q -b main; git add -A; { git diff --cached --quiet || git -c user.name=horcrux-image -c user.email=image@horcrux.invalid commit -q -m "image snapshot (kde edition)"; }; \
    git remote get-url origin >/dev/null 2>&1 || git remote add origin "$(sed -n "s/^sync-uri *= *//p" /etc/portage/repos.conf/horcrux.conf)"; git rev-parse --short HEAD; \
    git config branch.main.remote origin; git config branch.main.merge refs/heads/main; git update-ref refs/remotes/origin/main HEAD; git rev-parse --abbrev-ref "@{upstream}" | grep -qx origin/main

COPY project/variants/kde/overlay/ /

COPY common/vdb-prune.py /tmp/vdb-prune.py
COPY project/public-forbidden.txt /tmp/public-forbidden.txt

# the Desktop image marks itself (the installer offers the desktop profile only when this exists); slim down again
# Size: the ISO must stay below the 2 GiB release-asset limit. Firmware for hardware that is not in an x86 laptop/desktop
# (Snapdragon SoCs, server/SmartNICs) is ~900 MB of the uncompressed image; the server image keeps it.
# KEEP_DEV=1 (build.sh passes the environment variable; private machine images such as owner-ws that compile kernel modules, NVIDIA userland and apps on top of this
# layer and have no 2 GiB limit): headers, static libs and the LLVM tools stay. Without it every later source build dies on a missing header
# (2026-11-10: gui-libs/egl-gbm, `EGL/egl.h: No such file or directory`, libglvnd's headers were stripped here).
ARG KEEP_DEV=
RUN set -e; chmod 644 /usr/share/horcrux/desktop/*; \
    # GATE: a public desktop edition carries no personal / machine-specific package (project/public-forbidden.txt)
    for p in $(grep -v '^#' /tmp/public-forbidden.txt); do if qlist -I "$p" | grep .; then echo "PERSONAL/MACHINE PACKAGE $p IN A PUBLIC IMAGE"; exit 1; fi; done; rm -f /tmp/public-forbidden.txt; \
    # GATE: the desktop edition sits on the core (every shared fix lives there, not in the GNOME package)
    qlist -I sys-apps/horcrux-core net-misc/horcrux-time net-misc/horcrux-chrony-nm sys-apps/horcrux-firstboot sys-apps/horcrux-backup | wc -l | grep -qx 5; \
    # GATE: NetworkManager's Wi-Fi backend is wpa_supplicant (iwd roam aborts popped "Activation of network connection failed"): package-owned config, wpa_supplicant\
    # installed with its D-Bus activation file (no service needed), NetworkManager built without the iwd backend (current NetworkManager has no wpa_supplicant USE flag: wpa_supplicant is what is used when iwd is off). Same on OpenRC and systemd images.\
    c=/etc/NetworkManager/conf.d/20-horcrux-wifi.conf; U=$(cat /var/db/pkg/net-misc/networkmanager-*/USE); \
    { grep -qx 'wifi.backend=wpa_supplicant' $c && grep -qx 'wifi.powersave=2' $c && qfile -q $c && qlist -I net-wireless/wpa_supplicant net-misc/horcrux-nm-wifi | wc -l | grep -qx 2 \
      && test -e /usr/share/dbus-1/system-services/fi.w1.wpa_supplicant1.service && ! echo " $U " | grep -q ' iwd ' && ! qlist -I net-wireless/iwd | grep -q .; } \
      || { echo "GATE FAILED: NetworkManager Wi-Fi backend is not wpa_supplicant-only"; echo "  diag: conf=$(cat $c 2>&1 | tr '\n' ' ') owner=$(qfile -q $c 2>&1) wpa+nmwifi=$(qlist -I net-wireless/wpa_supplicant net-misc/horcrux-nm-wifi 2>&1 | tr '\n' ' ') dbus=$(ls /usr/share/dbus-1/system-services/ | grep -i wpa | tr '\n' ' ') nmUSE=[$U] iwd=$(qlist -I net-wireless/iwd 2>&1 | tr '\n' ' ')"; exit 1; }; \
    # build-only toolchains the source rebuilds (gsd patches, horcrux-gnome-defaults) can leave behind: depclean removes them only when nothing
    # in @world/runtime deps needs them (rust-bin alone is ~1 GB uncompressed); never fails the build. KDE: the source builds of mesa/qt pull a second LLVM slot,
    # clang, mesa_clc, spirv-llvm-translator, libclc and the docbook stylesheets in as BUILD dependencies (~400 MB uncompressed); mesa's runtime libLLVM stays
    D=$(qlist -IC dev-lang/rust-bin dev-lang/go dev-util/rustup app-eselect/eselect-rust llvm-core/llvm llvm-core/clang llvm-core/clang-common llvm-core/lld llvm-runtimes/compiler-rt llvm-runtimes/compiler-rt-sanitizers llvm-runtimes/clang-runtime llvm-runtimes/libclc dev-util/mesa_clc dev-util/spirv-llvm-translator app-text/docbook-xml-dtd app-text/docbook-xsl-stylesheets app-text/docbook-xsl-ns-stylesheets app-text/opensp | sort -u | tr '\n' ' '); \
    : > /tmp/depclean-tools.log; [ -z "$D" ] || emerge --depclean --with-bdeps=n $D > /tmp/depclean-tools.log 2>&1 || true; tail -8 /tmp/depclean-tools.log; rm -f /tmp/depclean-tools.log; \
    cd /usr/lib/firmware && rm -rf qcom netronome mellanox mrvl qed dpaa2 liquidio cavium cxgb4 bnx2x bnx2; cd /; \
    # English-only message catalogs + emoji dictionaries (~530 MB uncompressed): the image has to fit below 2 GiB
    find /usr/share/locale -mindepth 1 -maxdepth 1 ! -name 'en*' ! -name locale.alias -exec rm -rf {} + ; \
    find /usr/share/ibus/dicts -type f ! -name 'emoji-en*' ! -name 'emoji-ascii*' -delete 2>/dev/null || true; \
    # GNOME help pages for other languages
    find /usr/share/help /usr/share/gnome/help -mindepth 1 -maxdepth 1 ! -name C ! -name 'en*' -exec rm -rf {} + 2>/dev/null || true; \
    # development leftovers of the desktop emerge (~1 GB uncompressed): static libs (libclamav_rust.a 330 MB, QmlDom 218, qpdf 108, LLVM ...),\
    # headers, and the clang/LLVM tools (mesa's llvmpipe/radeonsi only load libLLVM.so, which stays)\
    # KEEP the toolchain's own development files (glibc + kernel headers + the libraries kernel-module builds link: elfutils, openssl, zlib, zstd, xz, ncurses;\
    # glib + elogind + openrc because gnome-base/gnome-session-openrc::horcrux is a source package and its updates compile on the installed system):\
    # stripping them left every installed system unable to compile anything (gringotts, 2026-11-03: `C compiler cannot create executables`, missing\
    # libc_nonshared.a/stdio.h), which also breaks the zfs module rebuild on every kernel update. ~100 MB; the rest of the headers/static libs go.\
    if [ -z "$KEEP_DEV" ]; then \
    qlist -e sys-libs/glibc sys-kernel/linux-headers dev-libs/glib sys-auth/elogind sys-apps/openrc dev-libs/elfutils dev-libs/openssl sys-libs/zlib app-arch/zstd app-arch/xz-utils sys-libs/ncurses sys-libs/libxcrypt | grep -E '^/usr/(include|lib64?)/' | sort -u > /tmp/devkeep.lst; \
    test "$(wc -l < /tmp/devkeep.lst)" -gt 500; \
    find /usr/lib /usr/lib64 -xdev -name '*.a' -type f ! -path '/usr/lib/gcc/*' 2>/dev/null | grep -vxFf /tmp/devkeep.lst | xargs -r rm -f; \
    find /usr/include -xdev \( -type f -o -type l \) 2>/dev/null | grep -vxFf /tmp/devkeep.lst | xargs -r rm -f; find /usr/include -xdev -depth -type d -empty -delete 2>/dev/null || true; \
    rm -rf /usr/lib/llvm/*/include /usr/lib/llvm/*/bin /usr/lib/clang 2>/dev/null || true; \
    rm -f /tmp/devkeep.lst; else echo 'KEEP_DEV: development files kept'; test -f /usr/include/EGL/egl.h; fi; \
    # gate: the toolchain still builds a C program that needs libc_nonshared.a and the kernel headers\
    printf '#include <stdio.h>\n#include <linux/types.h>\nint main(void){puts("ok");return 0;}\n' > /tmp/t.c && gcc /tmp/t.c -o /tmp/t && /tmp/t && rm -f /tmp/t /tmp/t.c /tmp/devkeep.lst; \
    echo "desktop" > /etc/live-iso-variant; echo "kde" >> /etc/live-iso-variant; \
    # binary packages of the horcrux-kde-defaults emerge (--usepkg=n + FEATURES=buildpkg write them into THIS layer, there is no cache mount on that RUN):\
    # 369 MB of xz archives (fonts) that the ISO would carry as dead weight\
    rm -rf /var/cache/binpkgs/* 2>/dev/null || true; \
    # size strip of the public editions (private KEEP_DEV images have no 2 GiB limit and keep everything). Each item is listed in vdb-prune.py group `desktop-size`,\
    # re-emerging the package brings it back: (1) NVIDIA GSP firmware (102 MB compressed; it only serves nouveau, and this image's mesa is built VIDEO_CARDS=intel),\
    # (2) the Condensed/SemiBold/Extra* variants of Noto (exactly what media-fonts/noto[-extra] leaves out; every script stays covered),\
    # (3) the Thin/Light/ExtraLight/DemiLight/SemiBold/Black weights of Noto CJK (Regular, Medium and Bold of Sans and Serif stay: CJK text renders)\
    if [ -z "$KEEP_DEV" ]; then \
    rm -rf /usr/lib/firmware/nvidia; \
    find /usr/share/fonts/noto -maxdepth 1 -type f \( -name 'Noto*Condensed*.tt[fc]' -o -name 'Noto*SemiBold*.tt[fc]' -o -name 'Noto*Extra*.tt[fc]' \) -delete; \
    rm -f /usr/share/fonts/noto-cjk/Noto*CJK-Thin.ttc /usr/share/fonts/noto-cjk/Noto*CJK-Light.ttc /usr/share/fonts/noto-cjk/Noto*CJK-ExtraLight.ttc /usr/share/fonts/noto-cjk/Noto*CJK-DemiLight.ttc /usr/share/fonts/noto-cjk/Noto*CJK-SemiBold.ttc /usr/share/fonts/noto-cjk/Noto*CJK-Black.ttc; \
    # (4) KDE only (vdb-prune group kde-size): Noto Serif CJK and Sans CJK Medium; Sans Regular + Bold stay so CJK text still renders (the ISO has to fit 2 GiB on both inits)\
    rm -f /usr/share/fonts/noto-cjk/NotoSerifCJK-*.ttc /usr/share/fonts/noto-cjk/NotoSansCJK-Medium.ttc; \
    fc-cache -f >/dev/null 2>&1 || true; \
    fi; \
    rm -rf /var/db/repos/gentoo/* /var/cache/distfiles/* /var/cache/binhost /usr/share/doc /usr/share/gtk-doc /var/tmp/portage /var/log/emerge* 2>/dev/null || true; \
    find / -xdev -name '*.pyc' -path '*/__pycache__/*' -delete 2>/dev/null || true; \
    # Portage's records match what was stripped on purpose (the reviewed list in common/vdb-prune.py); anything else missing fails the package-contents gate
    g=core,dev,desktop-size,kde-size; [ -z "$KEEP_DEV" ] || g=core; python3 /tmp/vdb-prune.py --groups $g && rm -f /tmp/vdb-prune.py

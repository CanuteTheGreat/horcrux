# syntax=docker/dockerfile:1.4
# Horcrux gnome-light variant (was `desktop`; name = <product>-<DE>-<init>, see docs/ISO-INSTALL.md "Image names"): the finished server rootfs (BASE) + GNOME on Wayland (OpenRC/elogind) + the daily-use tools.
# Binpkgs from the official binhost wherever the USE flags match; the rest compiles (BuildKit cache mounts keep it).
ARG BASE
FROM ${BASE}
ARG ARCH=x86_64
# init system of the image + the per-arch-and-init binary package cache (build.sh passes both; see common/Dockerfile.rootfs)
ARG INIT=openrc
ARG BINPKG_ID=binpkgs-${ARCH}
ARG VARIANT=gnome-light

RUN --mount=type=cache,id=distfiles-${ARCH},target=/var/cache/distfiles,sharing=locked \
    unset ARCH; emerge-webrsync -q || emerge --sync -q

COPY project/variants/gnome-light/portage/ /etc/portage/
COPY project/variants/gnome-light/repo/ /var/db/repos/horcrux-gnome-light/
COPY project/variants/gnome-light/packages.txt /tmp/packages-desktop.txt

# profile with the GNOME defaults for the image's init (OpenRC: desktop/gnome + elogind; systemd: desktop/gnome/systemd, upstream gnome-session),
# one emerge (the owner's apps are NOT here: machine layers). Lines `openrc? atom` / `systemd? atom` in packages.txt are for that init only.
RUN --mount=type=cache,id=${BINPKG_ID},target=/var/cache/binpkgs,sharing=locked \
    --mount=type=cache,id=distfiles-${ARCH},target=/var/cache/distfiles,sharing=locked \
    set -e; unset ARCH; \
    case "${INIT}" in systemd) rm -f /etc/portage/package.use/init-openrc; eselect profile set default/linux/amd64/23.0/desktop/gnome/systemd ;; \
      *) rm -f /etc/portage/package.use/init-systemd; eselect profile set default/linux/amd64/23.0/desktop/gnome; \
         install -Dm644 /var/db/repos/horcrux/gnome-extra/horcrux-gnome-defaults/files/horcrux-gnome.conf /etc/portage/binrepos.conf/horcrux-gnome.conf ;; esac; \
    export FEATURES="-ccache"; \
    pk=$(sed -E -e 's/#.*//' -e "/^(openrc|systemd)\? /{/^${INIT}\? /!d; s/^${INIT}\? //}" /tmp/packages-desktop.txt | tr '\n' ' '); \
    # Reconcile the inherited server and installer dependencies under the final profile before stripping headers.
    # Up to 3 tries: portage's async binpkg fetch can crash on a flaky binhost transfer ('Task was destroyed but it is pending' / 'Event loop is closed', nightly 14922
    # died 206s in); completed packages are kept, so a retry resumes. The last try uses MAKEOPTS=-j2 (intermittent compile failures, e.g. mutter ninja). Real failures still fail.
    for t in 1 2 3; do \
      emerge --update --newuse --deep --with-bdeps=y @world $pk && break; rc=$?; \
      echo "== desktop emerge failed (rc=$rc, try $t/3): failing build logs (BuildKit truncates the real compiler error)"; \
      for f in $(ls -t /var/tmp/portage/*/*/temp/build.log 2>/dev/null | head -3); do echo "=== $f"; grep -n -E 'FAILED:|error:|Killed|signal|internal compiler|No space' "$f" | tail -15; tail -30 "$f"; done; free -m | head -2; \
      [ "$t" = 3 ] && exit "$rc"; [ "$t" = 2 ] && export MAKEOPTS=-j2; sleep 30; \
    done

# Mutter's ScreenCast frame limiter (patch in /etc/portage/patches/x11-wm/mutter, copied above with the rest of portage/; --usepkg-exclude in make.conf made the
# desktop emerge build mutter from source): remote desktop / screen sharing delivered 30-40 fps at a 60 Hz display. Fail the build when the patch was not applied.
RUN set -e; strings /usr/lib64/libmutter-*.so.0 | grep -q 'too early (nearest interval boundary)' || { echo 'mutter ScreenCast frame limiter patch not applied (binary package used?)'; exit 1; }

# GNOME system-wide defaults (every GNOME install gets them through @world): AppIndicator tray icons enabled in a packaged system dconf db. The Horcrux
# overlay is copied only now so editing it does not invalidate the long layers above.
COPY --from=hxfull / /var/db/repos/horcrux/
# the [horcrux] repos.conf entry is package-owned (sys-apps/horcrux-repo-config, a dependency of horcrux-gnome-defaults: git sync from the overlay's own Forgejo repo,
# auto-sync yes); it is placed once from the package's own file so this emerge can see the overlay, and the package then owns it
RUN set -e; unset ARCH; export FEATURES="-ccache"; \
    install -D -m644 /var/db/repos/horcrux/sys-apps/horcrux-repo-config/files/horcrux.conf /etc/portage/repos.conf/horcrux.conf; \
    emerge --update --newuse --usepkg=n --getbinpkg=n --select gnome-extra/horcrux-gnome-defaults app-emulation/horcrux-console-bin; \
    test -x /usr/bin/horcrux-console && test -s /usr/share/applications/horcrux-console.desktop && ls /usr/share/icons/hicolor/*/apps/horcrux-console.* >/dev/null || { echo "GATE FAILED: Horcrux Console client (binary, menu entry or icon) missing"; exit 1; }; \
    # GNOME under OpenRC = gnome-base/gnome-session-openrc-50.0::horcrux (pulled by horcrux-gnome-defaults; its patches used to be /etc/portage/patches in this image):\
    # gsd meta services without a supervisor, gsd audio after PipeWire, gnome-shell on the user bus, and session-scoped user services (a GNOME logout stops the\
    # session's services even while an ssh login of the user keeps the OpenRC user runlevel alive; no gnome-shell respawn into a closed session)\
    # systemd image: upstream gnome-session (systemd user units, systemd-logind) as on any systemd distribution; gnome-session-openrc must not be there
    if [ "${INIT}" = systemd ]; then qlist -I gnome-base/gnome-session; ! qlist -I gnome-base/gnome-session-openrc; ! qlist -I sys-auth/elogind; \
      test -f /usr/lib/systemd/user/gnome-session@.target || test -f /usr/lib/systemd/user/gnome-session-wayland@.target; \
    else \
    qlist -IRv gnome-base/gnome-session-openrc | grep -q '::horcrux'; test ! -e /etc/portage/patches/gnome-base/gnome-session-openrc; \
    # GATE: OpenRC's display-manager service (gui-libs/display-manager-init) must exist, or the installed desktop has nothing to start GDM (it came with xorg-server until GNOME 50 stopped pulling that)\
    test -x /etc/init.d/display-manager && qfile -q /etc/init.d/display-manager || { echo 'no /etc/init.d/display-manager: gui-libs/display-manager-init missing'; exit 1; }; \
    if grep -q supervise-daemon /etc/user/init.d/gnome-settings-daemon-wayland /etc/user/init.d/gnome-settings-daemon-x11; then echo 'gsd supervisor patch not applied'; exit 1; fi; \
    grep -q 'want pipewire-pulse wireplumber' /etc/user/init.d/gsd || { echo 'gsd audio ordering patch not applied'; exit 1; }; \
    grep -q 'keep the shell there' /etc/user/init.d/gnome-shell || { echo 'gnome-shell user-bus patch not applied'; exit 1; }; \
    test -x /usr/libexec/gnome-session-openrc-helper && grep -q 'command_args="guard /usr/bin/gnome-shell' /etc/user/init.d/gnome-shell || { echo 'session-scoping patch not applied'; exit 1; }; \
    fi; \
    test -s /etc/dconf/db/local && test -f /etc/dconf/profile/user && qfile -q /etc/dconf/db/local && qfile -q /etc/portage/repos.conf/horcrux.conf; \
    # GATE: the os-release names this edition (sys-apps/horcrux-release[gnome-light]; the core layer built the Server one)
    grep -qx 'VARIANT_ID=gnome' /usr/lib/os-release; ! grep -iE '^PRETTY_NAME=.*(live|installer)' /usr/lib/os-release; \
    # keyring PAM: one pam_gnome_keyring set (gdm-password), session after elogind; postinst of horcrux-gnome-defaults-1-r2 fixes pambase's duplicate. Fails the build on a stale base.
    /usr/libexec/horcrux-keyring-pam check && qfile -q /usr/libexec/horcrux-keyring-pam /usr/bin/horcrux-keyring-status; \
    # the shipped tree is a git checkout (snapshot of this build's overlay) so `emaint sync -r horcrux` fast-forwards it to the published overlay (sync-depth 1 = fetch + reset)\
    cd /var/db/repos/horcrux; git init -q -b main; git add -A; { git diff --cached --quiet || git -c user.name=horcrux-image -c user.email=image@horcrux.invalid commit -q -m "image snapshot (desktop edition)"; }; \
    git remote get-url origin >/dev/null 2>&1 || git remote add origin "$(sed -n 's/^sync-uri *= *//p' /etc/portage/repos.conf/horcrux.conf)"; git rev-parse --short HEAD; \
    git config branch.main.remote origin; git config branch.main.merge refs/heads/main; git update-ref refs/remotes/origin/main HEAD; git rev-parse --abbrev-ref '@{upstream}' | grep -qx origin/main

COPY project/variants/gnome-light/overlay/ /

COPY common/vdb-prune.py /tmp/vdb-prune.py
COPY project/variants/gnome-light/prune-buildonly.py /tmp/prune-buildonly.py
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
    # in @world/runtime deps needs them (rust-bin alone is ~1 GB uncompressed); never fails the build
    emerge --depclean --with-bdeps=n dev-lang/rust-bin dev-lang/go dev-util/rustup app-eselect/eselect-rust > /tmp/depclean-tools.log 2>&1 || true; tail -8 /tmp/depclean-tools.log; rm -f /tmp/depclean-tools.log; \
    # mesa is built from source here, so its BUILD-only LLVM stack stays behind (the older LLVM slot with clang, SPIRV-LLVM-Translator and mesa_clc: ~265 MB of libLLVM +
    # clang in the 2026-12-18 image, 0 needed at runtime: mesa links the newest slot). Same rule as above: depclean removes one only when nothing in @world/runtime deps needs it,
    # and an installed system's `emerge -uUND --with-bdeps=y @world` brings them back when a source build needs them. (A first attempt that depcleaned EVERY package the
    # desktop emerge added also removed media-fonts/noto: runtime-needed through a path depclean does not see; never do that.) Never fails the build.
    emerge --depclean --with-bdeps=n dev-util/mesa_clc dev-util/spirv-llvm-translator llvm-core/clang llvm-core/llvm media-libs/libclc > /tmp/depclean-llvm.log 2>&1 || true; tail -25 /tmp/depclean-llvm.log; rm -f /tmp/depclean-llvm.log; \
    # The depclean above leaves llvm 21/23, clang, compiler-rt, openmp, libclc, mesa_clc, spirv-llvm-translator, cargo-c and cmake behind (2026-12-23: ~190 MB of ISO, the
    # gnome-light ISO was 2232571904 B, over GitHub's 2 GiB asset limit, nightly 323124/323131). Portage counts the build-time dependencies of the source-built packages as
    # needed. prune-buildonly.py decides from the installed database only (run-time dependencies of every other installed package, slot-aware) and unmerges what nothing
    # runs: mesa links libLLVM.so.22 (llvm:22 stays) + libSPIRV-Tools (spirv-tools stays). An installed system's `emerge -uUND --with-bdeps=y @world` brings any of them back
    # when a source build needs it. The DocBook/SGML documentation toolchain (/usr/share/sgml alone is ~74 MB; 2026-12-24 the systemd image missed the 2100 MB budget by a hair, run 16545)
    # is the same kind of build-only leftover; it is listed too, and stays wherever an installed package needs it at run time. A failed unmerge only warns: the size guard at the end of this layer decides.\
    if [ -z "$KEEP_DEV" ]; then \
    python3 /tmp/prune-buildonly.py --cat llvm-core --cat llvm-runtimes --pkg dev-util/mesa_clc --pkg dev-util/spirv-llvm-translator --pkg dev-util/cargo-c --pkg dev-build/cmake \
      --pkg app-text/docbook-xml-dtd --pkg app-text/docbook-xsl-stylesheets --pkg app-text/docbook-xsl-ns-stylesheets --pkg app-text/docbook-sgml-dtd \
      --pkg app-text/docbook-dsssl-stylesheets --pkg app-text/sgml-common --pkg app-text/build-docbook-catalog --pkg dev-perl/SGMLSpm --pkg dev-build/gtk-doc-am --pkg app-text/scdoc \
      --keep llvm-core/llvm:22 --keep llvm-core/llvm-common --ignore-deps-of llvm-core/llvm:22 --apply; \
    # GATE: the GPU stack still resolves all its libraries (a wrongly removed LLVM/SPIR-V library shows up here, not in a QEMU test hours later)\
    ls /usr/lib64/libgallium-*.so >/dev/null; for l in /usr/lib64/libgallium-*.so; do if ldd "$l" | grep 'not found'; then echo "GATE FAILED: $l lost a library to prune-buildonly"; exit 1; fi; done; ls /usr/lib/llvm/22/lib64/libLLVM.so.22* >/dev/null; \
    fi; rm -f /tmp/prune-buildonly.py; \
    test -d /usr/share/fonts/noto && test -d /usr/share/fonts/noto-cjk; \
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
    echo "desktop" > /etc/live-iso-variant; echo "gnome-light" >> /etc/live-iso-variant; \
    # binary packages of the horcrux-gnome-defaults emerge (--usepkg=n + FEATURES=buildpkg write them into THIS layer, there is no cache mount on that RUN):\
    # 369 MB of xz archives (fonts) that the ISO would carry as dead weight\
    rm -rf /var/cache/binpkgs/* 2>/dev/null || true; \
    # size strip of the public editions (private KEEP_DEV images have no 2 GiB limit and keep everything). Each item is listed in vdb-prune.py group `desktop-size`,\
    # re-emerging the package brings it back: (1) NVIDIA GSP firmware (102 MB compressed; it only serves nouveau, and this image's mesa is built VIDEO_CARDS=intel),\
    # (2) the Condensed/SemiBold/Extra* variants of Noto (exactly what media-fonts/noto[-extra] leaves out; every script stays covered),\
    # (3) the Thin/Light/ExtraLight/DemiLight/SemiBold/Black weights of Noto CJK (Regular, Medium and Bold of Sans and Serif stay: CJK text renders)\
    if [ -z "$KEEP_DEV" ]; then \
    rm -rf /usr/lib/firmware/nvidia; \
    # (5) GObject-Introspection source files (.gir XML, 124 MB; only g-ir-scanner/vala builds read them, the typelibs the GNOME apps load stay in /usr/lib*/girepository-1.0)\
    rm -rf /usr/share/gir-1.0; \
    find /usr/share/fonts/noto -maxdepth 1 -type f \( -name 'Noto*Condensed*.tt[fc]' -o -name 'Noto*SemiBold*.tt[fc]' -o -name 'Noto*Extra*.tt[fc]' \) -delete; \
    rm -f /usr/share/fonts/noto-cjk/Noto*CJK-Thin.ttc /usr/share/fonts/noto-cjk/Noto*CJK-Light.ttc /usr/share/fonts/noto-cjk/Noto*CJK-ExtraLight.ttc /usr/share/fonts/noto-cjk/Noto*CJK-DemiLight.ttc /usr/share/fonts/noto-cjk/Noto*CJK-SemiBold.ttc /usr/share/fonts/noto-cjk/Noto*CJK-Black.ttc; \
    # (4) as on the KDE edition (vdb-prune group kde-size): Noto Serif CJK and Sans CJK Medium (~95 MB of fonts that barely compress); Sans Regular + Bold stay so CJK text still renders.\
    # With the 2.28 GB ISO of run 15349 (2 GiB limit) the gnome-light image has no headroom left for them\
    rm -f /usr/share/fonts/noto-cjk/NotoSerifCJK-*.ttc /usr/share/fonts/noto-cjk/NotoSansCJK-Medium.ttc; \
    test -f /usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc && test -f /usr/share/fonts/noto-cjk/NotoSansCJK-Bold.ttc; \
    fc-cache -f >/dev/null 2>&1 || true; \
    fi; \
    rm -rf /var/db/repos/gentoo/* /var/cache/distfiles/* /var/cache/binhost /usr/share/doc /usr/share/gtk-doc /var/tmp/portage /var/log/emerge* 2>/dev/null || true; \
    find / -xdev -name '*.pyc' -path '*/__pycache__/*' -delete 2>/dev/null || true; \
    # Portage's records match what was stripped on purpose (the reviewed list in common/vdb-prune.py); anything else missing fails the package-contents gate
    g=core,dev,desktop-size,kde-size; [ -z "$KEEP_DEV" ] || g=core; python3 /tmp/vdb-prune.py --groups $g && rm -f /tmp/vdb-prune.py

# Size guard (project/variants/gnome-light/size-budget): the earliest point the image size is knowable is here, so a growth that would push the ISO over GitHub's
# 2 GiB asset limit fails now with the biggest directories and packages, not after the kernel/zfs work, the assembly and the QEMU matrix. Private KEEP_DEV images have no limit.
COPY project/variants/gnome-light/size-guard.py project/variants/gnome-light/size-budget /tmp/
ARG KEEP_DEV=
RUN set -e; if [ -z "$KEEP_DEV" ]; then python3 /tmp/size-guard.py /tmp/size-budget /; else echo 'KEEP_DEV: no size guard'; fi; rm -f /tmp/size-guard.py /tmp/size-budget

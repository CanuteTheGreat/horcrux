# GUI kiosk smoke: the graphical installer's stack exactly as the image gets it (stage3 + official and CTG binhost, the gui package list with
# the image's USE, the local cage ebuild), then the installer started under cage with a headless wlroots backend. No image build, no VM.
# Why (Horcrux nightly 67544): a cage binary built against a wlroots WITH xwayland could not start on the image's wlroots (symbol lookup
# error); every graphical install showed a black screen, and the image tests were the first place to see it (a day after the change).
# Run by ci/gui-kiosk-smoke.sh (build context: build/live-iso).
ARG STAGE3_TAG=amd64-systemd
FROM gentoo/stage3:${STAGE3_TAG}
ARG ARCH=x86_64
ARG INIT=systemd
ARG TREE_DATE=unset
RUN echo "package tree of ${TREE_DATE}"
RUN (emerge --sync -q gentoo || emerge-webrsync -q) && getuto >/dev/null 2>&1; true
COPY common/arch/${ARCH}.binrepos.conf /etc/portage/binrepos.conf/gentoo.conf
COPY common/arch/${ARCH}.make.conf /etc/portage/make.conf.arch
COPY common/arch/${ARCH}.accept_keywords /etc/portage/package.accept_keywords/arch
COPY common/portage/ /etc/portage/
RUN case "${ARCH}" in x86_64) A=amd64;; aarch64) A=arm64;; esac; \
    curl -fsSL --retry 3 https://binhost.errant.solutions/ctg-binhost-setup.sh | sh -s -- --arch "$A" --init "${INIT}"
COPY project/portage/ /etc/portage/
COPY --chmod=a+rX common/portage-local/ /var/db/repos/live-local/
COPY common/portage-gui/package.use /etc/portage/package.use/gui
COPY common/packages-gui.txt /tmp/packages-gui.txt
COPY common/pkglist.sh /usr/local/sbin/live-pkglist
# binary packages only: a package that would be compiled here is not what the image gets from the binhost, and the check must stay fast
RUN set -e; mkdir -p /etc/portage/repos.conf; \
    printf '[live-local]\nlocation = /var/db/repos/live-local\nauto-sync = no\n' > /etc/portage/repos.conf/live-local.conf; \
    (cd /var/db/repos/live-local/gui-wm/cage && ebuild cage-0.3.1-r1.ebuild manifest); \
    emerge --update --newuse --changed-use --deep --with-bdeps=n --usepkg --getbinpkg --rebuilt-binaries=n @world; \
    INIT=${INIT} emerge --oneshot --getbinpkg --usepkg $(INIT=${INIT} live-pkglist /tmp/packages-gui.txt)
COPY common/overlay/usr/ /usr/
COPY project/overlay/etc/live-installer/ /etc/live-installer/
COPY common/gui-smoke/smoke.sh /usr/local/bin/gui-smoke
RUN echo horcrux-live > /etc/live-iso-label; chmod 755 /usr/local/bin/gui-smoke
CMD ["/usr/local/bin/gui-smoke"]

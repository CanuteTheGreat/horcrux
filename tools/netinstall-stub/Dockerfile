# syntax=docker/dockerfile:1.4
# Horcrux netinstall boot stub toolbox (Gentoo-first, like the live-ISO tools image): gcc/binutils/perl from the stage3 build
# iPXE; shim (Fedora, Microsoft-signed), sbsigntools, mtools, dosfstools, syslinux assemble + sign the stub image.
# Pinned: a dated stage3 and a dated Portage snapshot, so the toolchain (and the shim binary) is the same on every rebuild.
ARG STAGE3=gentoo/stage3:amd64-openrc-20261207
FROM ${STAGE3}
ARG PORTAGE_DATE=20261207
COPY build/live-iso/common/arch/x86_64.binrepos.conf /etc/portage/binrepos.conf/gentoo.conf
COPY build/live-iso/common/portage/make.conf /etc/portage/make.conf
RUN echo 'GRUB_PLATFORMS="efi-64 pc"' > /etc/portage/make.conf.arch && echo 'sys-boot/syslinux -custom-cflags' > /etc/portage/package.use/stub
RUN --mount=type=cache,id=binpkgs-x86_64,target=/var/cache/binpkgs,sharing=locked \
    --mount=type=cache,id=distfiles-x86_64,target=/var/cache/distfiles,sharing=locked \
    emerge-webrsync -q --revert=${PORTAGE_DATE} && getuto >/dev/null 2>&1; \
    emerge --oneshot sys-boot/shim app-crypt/sbsigntools sys-fs/mtools sys-fs/dosfstools sys-boot/syslinux dev-vcs/git && \
    ls /usr/share/shim /usr/share/syslinux/mbr.bin /usr/share/syslinux/ldlinux.c32 && \
    rm -rf /var/db/repos/gentoo
# the stub sources last (cheap layer): build-ipxe.sh / mk-stub-image.sh run from /opt/hx-stub, with the project certificate
COPY tools/netinstall-stub/ /opt/hx-stub/tools/netinstall-stub/
COPY build/live-iso/common/boot/secureboot/signing.crt /opt/hx-stub/build/live-iso/common/boot/secureboot/signing.crt
RUN git config --system --add safe.directory '*'

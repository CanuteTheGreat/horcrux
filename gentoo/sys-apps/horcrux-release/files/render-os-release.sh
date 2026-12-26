#!/bin/bash
# Prints the Horcrux /usr/lib/os-release (os-release(5)) on stdout.
#   render-os-release.sh <PV> <edition: server|gnome-light|xfce|kde>
# VARIANT/VARIANT_ID are the edition only; machine/host names never appear.
# PV is the package version: X.Y.Z (a release), X.Y.Z_pre<YYYYMMDDHHMM> (a daily; the stamp = the build id, it moves with every horcrux-bin bump)
# or the old 0.1.0_p<YYYYMMDDHHMM>. HORCRUX_CHANNEL says release or daily.
# This is the INSTALLED system's file: it never says live/installer (the live session marks itself at boot, see live-os-release).
set -eu
pv=${1:?PV}; edition=${2:?edition}
ver=${pv%%_*}; build=""; channel=release
case "$pv" in
	# new scheme (docs/VERSIONING.md): X.Y.Z_pre<stamp> is a DAILY build of the release X.Y.Z that is coming (Cargo says X.Y.Z-dev)
	*_pre[0-9]*) build=${pv##*_pre}; build=${build%%-*}; ver=$ver-dev; channel=daily ;;
	# old scheme: 0.1.0_p<stamp>
	*_p[0-9]*) build=${pv##*_p}; build=${build%%-*}; channel=daily ;;
esac
short=$(echo "${ver%%-*}" | cut -d. -f1,2)
case "$edition" in
	server) elabel="Server"; vid=server ;;
	gnome-light) elabel="GNOME"; vid=gnome ;;  # "light" is an internal build-variant name, not user-facing
	xfce) elabel="XFCE"; vid=xfce ;;
	kde) elabel="KDE"; vid=kde ;;
	*) echo "unknown edition: $edition" >&2; exit 2 ;;
esac
vlabel=$elabel; detail=$elabel
cat <<OSR
NAME="Horcrux"
ID=horcrux
ID_LIKE=gentoo
PRETTY_NAME="Horcrux $short ($detail)"
VERSION="$ver"
VERSION_ID=$ver
${build:+BUILD_ID=$build
}HORCRUX_CHANNEL=$channel
VARIANT="$vlabel"
VARIANT_ID=$vid
ANSI_COLOR="0;35"
LOGO=horcrux-logo
HOME_URL="https://horcrux.errant.solutions/"
DOCUMENTATION_URL="https://horcrux.errant.solutions/docs/"
SUPPORT_URL="https://github.com/CanuteTheGreat/horcrux/issues"
BUG_REPORT_URL="https://github.com/CanuteTheGreat/horcrux/issues"
OSR

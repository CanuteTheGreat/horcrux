# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

DESCRIPTION="Hardware video decode (VA-API) driver for the GPUs this desktop has: Intel iHD or i965 by generation"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64 arm64"

# Desktop editions only (headless servers carry no libva/libdrm: the server image gate lists them as display stack). The flags come from VIDEO_CARDS,
# which sys-apps/horcrux-gpu sets from the hardware; `intel-legacy` is set by it too (GPU older than Broadwell).
#   Intel Broadwell and newer  media-libs/libva-intel-media-driver (iHD, LICENSE MIT BSD no-source-code: in @BINARY-REDISTRIBUTABLE, the default ACCEPT_LICENSE)
#   Intel before Broadwell     media-libs/libva-intel-driver (i965)
#   NVIDIA, proprietary driver media-libs/nvidia-vaapi-driver (NVDEC; ~amd64, keyword from horcrux-repo-config). Decode works headless on the NVIDIA render node
#                              (vainfo --display drm lists the profiles; ffmpeg -hwaccel vaapi decodes a clip). A hybrid laptop keeps using the Intel driver for the
#                              Intel render node: libva chooses the driver by the device an application opens.
#   AMD                        mesa's own VA-API (radeonsi) needs media-libs/mesa[vaapi]. NOT enabled here: the binary host builds mesa without it, and the flag would
#                              make every AMD machine (and every desktop image) compile mesa. horcrux-gpu check says so on AMD machines; add `media-libs/mesa vaapi`
#                              to package.use once the binary host builds that mesa.
IUSE="intel-legacy video_cards_intel video_cards_nvidia"

RDEPEND="
	sys-apps/horcrux-gpu
	media-libs/libva
	amd64? (
		video_cards_intel? (
			intel-legacy? ( media-libs/libva-intel-driver )
			!intel-legacy? ( media-libs/libva-intel-media-driver )
		)
		video_cards_nvidia? ( media-libs/nvidia-vaapi-driver )
	)
"

src_install() {
	dodir /usr/share/horcrux
	echo "horcrux-video-accel ${PVR}" > "${ED}"/usr/share/horcrux/video-accel-release || die
}

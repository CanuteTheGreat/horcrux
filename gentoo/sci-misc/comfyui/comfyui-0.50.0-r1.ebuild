# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

PYTHON_COMPAT=( python3_13 )

inherit python-single-r1 systemd

DESCRIPTION="ComfyUI node-based diffusion UI/server (private venv with PyTorch cu130 wheels) (listens on COMFYUI_LISTEN, default 127.0.0.1)"
HOMEPAGE="https://github.com/Comfy-Org/ComfyUI"
SRC_URI="https://github.com/Comfy-Org/ComfyUI/archive/refs/tags/v${PV}.tar.gz -> ComfyUI-${PV}.tar.gz"
S="${WORKDIR}/ComfyUI-${PV}"

LICENSE="GPL-3"
SLOT="0"
KEYWORDS="~amd64"
# the venv is filled from PyPI + download.pytorch.org at build time (the binary package is what the laptop installs)
RESTRICT="network-sandbox mirror strip"
REQUIRED_USE="${PYTHON_REQUIRED_USE}"

RDEPEND="
	${PYTHON_DEPS}
	acct-user/comfyui
	acct-group/comfyui
	x11-drivers/nvidia-drivers
	net-misc/curl
	media-video/ffmpeg
"
BDEPEND="${PYTHON_DEPS} dev-python/pip app-misc/pax-utils"

QA_PREBUILT="usr/lib/comfyui/*"
QA_FLAGS_IGNORED="usr/lib/comfyui/.*"

# Sonames of ELF files in the venv that Portage resolves outside the venv, with the package that supplies them. Anything else
# a venv file needs and no venv file provides fails the build (see comfyui_check_needed). Add a line only with a reason.
COMFYUI_ALLOWED_NEEDED=(
	# glibc / toolchain runtime: @system, always installed
	ld-linux-x86-64.so.2 libc.so.6 libm.so.6 libdl.so.2 libpthread.so.0 librt.so.1 libutil.so.1 libmvec.so.1
	libgcc_s.so.1 libstdc++.so.6
	libquadmath.so.0      # sys-devel/gcc runtime, wanted by torch/lib/libgfortran.so.5; stable soname
	libpython3.13.so.1.0  # the venv python (--copies) is linked to dev-lang/python (PYTHON_DEPS)
	libcuda.so.1          # NVIDIA driver (x11-drivers/nvidia-drivers in RDEPEND); torch dlopens it lazily too
)

# Multi-machine start-up plugins and optional back ends from the wheels. A single machine never loads them: libnvshmem_host
# only dlopens plugins it finds and carries on without them (libtorch_nvshmem, libnvshmem_host and nvshmem_bootstrap_uid stay).
# They link system MPI/PMIx/OpenSHMEM/UCX/libfabric/rdma-core/ROCm libraries that this package does not depend on; Portage then
# preserved the old library when openmpi dropped liboshmem and offered a rebuild of this package for ever (same files again).
# A file is only removed when it really has a needed library that nothing provides.
COMFYUI_OPTIONAL_PLUGINS=(
	'nvidia/nvshmem/lib/nvshmem_bootstrap_*.so*'
	'nvidia/nvshmem/lib/nvshmem_transport_*.so*'
	'nvidia/cu13/lib/libcufile_rdma.so*'   # GPUDirect Storage over RDMA (cuFile falls back to POSIX I/O)
	'comfy_kitchen/backends/hip/*.so'      # AMD back end: needs ROCm (libamdhip64), this package is NVIDIA only
	'torch/_nccl_ep.cpython-*.so'          # expert-parallel (multi-GPU/machine) extension; its libnccl_ep.so.0 is not in the wheel, so it never loaded;
	                                       # torch.distributed._token_switch treats the ImportError as "unavailable"
)

# $1 = tree. Prints "<file>|<soname>" for each needed soname that no ELF file in the tree provides and the allow list lacks.
comfyui_unresolved() {
	local tree=$1 provided
	provided=$(scanelf -qBRF '%F|%S' "${tree}" | awk -F'|' '{n=split($1,a,"/"); print a[n]; if ($2!="") print $2}' | sort -u)
	scanelf -qBRF '%F|%n' "${tree}" | awk -F'|' -v prov="${provided}" -v allow=" ${COMFYUI_ALLOWED_NEEDED[*]} " '
		BEGIN { n=split(prov, p, "\n"); for (i=1;i<=n;i++) have[p[i]]=1 }
		{ m=split($2, need, ","); for (i=1;i<=m;i++) if (need[i]!="" && !(need[i] in have) && index(allow, " " need[i] " ")==0) print $1 "|" need[i] }'
}

comfyui_prune_optional_plugins() {
	local venv=$1 sp pat f bad
	sp=$(echo "${venv}"/lib/python3*/site-packages)
	bad=$(comfyui_unresolved "${venv}" | cut -d'|' -f1 | sort -u)
	for pat in "${COMFYUI_OPTIONAL_PLUGINS[@]}"; do
		for f in ${sp}/${pat}; do
			[[ -e ${f} ]] || continue
			if grep -qxF "${f}" <<<"${bad}"; then
				einfo "removing optional plugin that needs system libraries: ${f#"${sp}"/}"
				rm -f "${f}" || die
			fi
		done
	done
}

# Fails when a venv file needs a library that neither the venv nor the allow list provides. Such a file makes Portage track a
# system library for this package that RDEPEND does not cover: a soname bump there leaves a preserved copy and a rebuild
# that cannot clear it (the rebuilt package bundles the same file).
comfyui_check_needed() {
	local out
	out=$(comfyui_unresolved "$1")
	if [[ -n ${out} ]]; then
		eerror "files in the venv need libraries that are not in the venv, not in RDEPEND and not allowed:"
		eerror "$(sed 's|^[^|]*/site-packages/|  |; s/|/ needs /' <<<"${out}" | sort -u)"
		eerror "remove the plugin in comfyui_prune_optional_plugins (a single machine does not use it) or allow it with a reason"
		die "venv needs system libraries outside RDEPEND"
	fi
}

src_compile() { :; }

src_install() {
	local app=/usr/lib/comfyui/app venv=/usr/lib/comfyui/venv
	insinto "${app}"
	doins -r .
	# user data lives in rpool/comfyui (COMFYUI_DATA); the package only owns code + venv
	${EPYTHON} -m venv --copies "${ED}${venv}" || die "venv"
	"${ED}${venv}/bin/python" -m pip install --no-cache-dir --upgrade pip || die "pip"
	"${ED}${venv}/bin/python" -m pip install --no-cache-dir \
		--extra-index-url https://download.pytorch.org/whl/cu130 \
		torch torchvision torchaudio -r requirements.txt || die "pip install (torch cu130 + ComfyUI requirements)"
	comfyui_prune_optional_plugins "${ED}${venv}"
	# nothing in the venv may point into the build image
	find "${ED}${venv}" -type f \( -name '*.pyc' -o -name 'RECORD' \) -delete
	grep -rIl "${ED}" "${ED}${venv}/bin" 2>/dev/null | while read -r f; do sed -i "s|${ED}||g" "$f"; done
	sed -i "s|${ED}||g" "${ED}${venv}/pyvenv.cfg" 2>/dev/null || true
	fperms 0755 "${app}/main.py"

	comfyui_check_needed "${ED}/usr/lib/comfyui"

	newinitd "${FILESDIR}/comfyui.initd" comfyui
	newconfd "${FILESDIR}/comfyui.confd" comfyui
	systemd_dounit "${FILESDIR}/comfyui.service"
	insinto /etc/comfyui
	doins "${FILESDIR}/extra_model_paths.yaml"
	dosbin "${FILESDIR}/comfyui-fetch-models"
	exeinto /usr/libexec
	doexe "${FILESDIR}/comfyui-launch"
}

pkg_postinst() {
	elog "ComfyUI listens on 127.0.0.1:8188 unless /etc/conf.d/comfyui(.local) sets COMFYUI_LISTEN: rc-update add comfyui default"
	elog "Models: comfyui-fetch-models (manifest /usr/share/comfyui/models-manifest.tsv from sci-misc/comfyui-models-manifest or owner-ws-tools)"
}

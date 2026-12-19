#!/bin/bash
# dracut module horcrux-vfio: claim the role's devices (vfio-claim) before udev loads host drivers.

check() {
    # included only when the role wrote a claim list (and dracut.conf.d adds the module explicitly)
    [[ -s /etc/horcrux/occlumency/devices.list ]] || return 255
    return 0
}

depends() {
    return 0
}

installkernel() {
    instmods vfio vfio_pci vfio_pci_core vfio_iommu_type1 vfio_virqfd
}

install() {
    inst_multiple modprobe basename readlink
    inst_script /usr/libexec/horcrux-occlumency/vfio-claim /usr/libexec/horcrux-occlumency/vfio-claim
    inst_simple /etc/horcrux/occlumency/devices.list
    inst_hook pre-udev 10 "$moddir/vfio-hook.sh"
}

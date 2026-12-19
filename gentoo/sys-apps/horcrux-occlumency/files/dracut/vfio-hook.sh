#!/bin/sh
# dracut pre-udev hook (sourced): no host driver has loaded yet, so a NIC/USB/audio controller listed in devices.list never gets one.
/usr/libexec/horcrux-occlumency/vfio-claim /etc/horcrux/occlumency/devices.list || warn "horcrux-occlumency: not every claimed device is on vfio-pci"

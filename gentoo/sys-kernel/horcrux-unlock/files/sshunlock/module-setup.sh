#!/usr/bin/env bash
# horcrux-sshunlock: OPT-IN remote unlock of an encrypted Horcrux machine. A small dropbear in the initramfs, reachable on the wired network, lets an
# AUTHORIZED KEY HOLDER supply the disk passphrase over ssh to the SAME pending prompt (horcrux-unlock swap prompt, stock ZFS prompt, stock LUKS prompt).
# The passphrase is still required: nothing is cached on the machine (no key file, no wrapped secret); the console prompt is never blocked.
# Added by /etc/dracut.conf.d/93-horcrux-sshunlock.conf (written by the installer or `horcrux-unlock ssh-enable`); absent = nothing of this is in the initramfs.
check() { return 255; }
depends() { echo base; }
installkernel() {
    # USB NICs are hot-plugged at the prompt on one-port machines (madammalkins: the port held the install stick): udev loads these by modalias
    # whenever the adapter appears, and hx-net-up keeps looking for a NIC until the disk is unlocked
    # wired NICs seen on Horcrux machines (Intel I219/I210/I225, Realtek, Broadcom, USB Ethernet docks/dongles) + the USB stack a USB NIC needs
    instmods e1000e e1000 igb igc ixgbe r8169 r8152 tg3 bnx2 atlantic ax88179_178a asix ax88179 cdc_ncm cdc_ether cdc_eem usbnet r8153_ecm smsc95xx lan78xx mii rndis_host cdc_subset \
        xhci_pci xhci_hcd xhci_pci_renesas ehci_pci ehci_hcd uhci_hcd ohci_pci usbcore usb_common virtio_net || :
}
install() {
    local d=/etc/horcrux/unlock
    inst_multiple dropbear ip dhcpcd stty cryptsetup zfs zpool tr cat sleep kill grep cut sed
    # the waiting-for-network banner in a big console font (optional: the banner works without it)
    inst_multiple -o setfont
    local f
    for f in ter-v32b ter-132b latarcyrheb-sun32; do
        for p in /usr/share/consolefonts/$f.psf.gz /usr/share/consolefonts/$f.psfu.gz /usr/share/kbd/consolefonts/$f.psf.gz /usr/share/kbd/consolefonts/$f.psfu.gz; do
            [ -f "$p" ] && { inst_simple "$p" /usr/share/consolefonts/hx-big.psf.gz; break 2; }
        done
    done
    inst_libdir_file 'libnss_files*'
    if [ ! -s "$d/dropbear_ed25519_host_key" ] || [ ! -s "$d/authorized_keys" ]; then
        dwarn "horcrux-sshunlock: $d/dropbear_ed25519_host_key or $d/authorized_keys missing: the ssh unlock is NOT built in"
        return 1
    fi
    inst_simple "$d/dropbear_ed25519_host_key" /etc/dropbear/dropbear_ed25519_host_key
    # authorized keys: ONLY those, every one tied to the forced command (no shell, no forwarding)
    local ak="$initdir/root/.ssh/authorized_keys" line n=0
    mkdir -p "$initdir/root/.ssh"
    chmod 700 "$initdir/root" "$initdir/root/.ssh"
    : > "$ak"
    while IFS= read -r line || [ -n "$line" ]; do
        case "$line" in "" | "#"*) continue ;; esac
        printf 'command="/sbin/hx-ssh-unlock",no-port-forwarding,no-agent-forwarding,no-X11-forwarding %s\n' "$line" >> "$ak"
        n=$((n + 1))
    done < "$d/authorized_keys"
    chmod 600 "$ak"
    [ "$n" -gt 0 ] || { dwarn "horcrux-sshunlock: no authorized key"; return 1; }
    # account database for dropbear (root, login shell /bin/sh; no password hash: password logins are disabled anyway)
    printf 'root:x:0:0:root:/root:/bin/sh\n' >> "$initdir/etc/passwd"
    printf 'root:x:0:\n' >> "$initdir/etc/group"
    printf '/bin/sh\n' >> "$initdir/etc/shells"
    printf 'passwd: files\ngroup: files\nhosts: files\n' > "$initdir/etc/nsswitch.conf"
    inst_script "$moddir/hx-net-up.sh" /sbin/hx-net-up
    inst_script "$moddir/hx-ssh-unlock.sh" /sbin/hx-ssh-unlock
    inst_hook pre-trigger 35 "$moddir/hx-net-start.sh"
    inst_hook cleanup 05 "$moddir/hx-net-stop.sh"
}

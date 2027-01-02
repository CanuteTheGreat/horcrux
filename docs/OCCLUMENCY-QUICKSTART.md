# Occlumency from the published image to working domains (the whole path, in order)

This page is the one place that lists the steps in the order you do them. Each step links to the page that explains it. Every command line in a
`sh step` block below is parsed against the real `horcrux` command line by a test (`cargo test -p horcrux-cli docs_quickstart`), so a renamed or removed
option fails the build instead of leaving this page wrong. The lane `occlumency-whole-path.yml` (weekly, and on demand) walks these same steps in nested
virtual machines on both init systems. **Not shown by any of it:** real hardware, real DMA isolation (an emulated IOMMU isolates nothing real),
an independent review. Read [QUBES-COMPARISON.md](QUBES-COMPARISON.md) first if you are choosing between this and Qubes OS.

## 0. What the machine needs

* x86_64 with an IOMMU **and interrupt remapping** (VT-d or AMD-Vi), turned on in the firmware. `horcrux role preflight` (step 3) says whether it is.
* A **second** network card for the net VM, a USB controller and a sound chip that are **not** the ones you log in with: the role hands them to service
  VMs, and the host loses them. Keep the card, the keyboard and the disk you need to get back in on the host (`--host-owned`).
* ZFS on root (the install's default): the way back to the state before the role is a boot environment.

## 1. Install the newest published image

Follow [ISO-INSTALL.md](ISO-INSTALL.md). Pick the server image for your init system (OpenRC or systemd). Log in as the administrator.

## 2. Update with the normal update, from binary packages

```sh step
emaint sync -a
horcrux updates set --track daily --updates all
horcrux updates check
emerge --getbinpkg --oneshot --update $(qlist -IC | grep -E '^(sys-apps|net-misc|app-emulation)/horcrux-|^sec-keys/openpgp-keys-errantsolutions$')
emerge --getbinpkg --usepkgonly --verbose --update --deep --newuse @world
```

The two `horcrux updates` commands allow the new manager: an installed system follows the Stable track and updates only inside its series, and 0.1 to 0.2 is a new series, so Portage is not offered the new `horcrux` until you allow it once (see [UPDATE-POLICY.md](UPDATE-POLICY.md)).

Nothing is compiled on your machine: Gentoo packages come as binaries (a package the binhost does not have yet is skipped and stays as it is), and the Horcrux packages come from the Horcrux overlay as scripts and a prebuilt tarball, which Portage unpacks. The first command updates the Horcrux packages by name: they come from the Horcrux overlay as scripts and a prebuilt tarball (the manager, `app-emulation/horcrux-bin`), they are not on the binhost, and `@world` alone would keep the installed manager. They also bring the Portage settings the role needs. The second command is the Gentoo part of the system, as binaries only.

**Do this update first, before step 3.** An installation older than this guide carries an older `horcrux` program that does not know `horcrux netvm` and whose `horcrux role apply --emerge` stops with a Portage error about a package set it cannot resolve. The update above brings the current program as an ordinary package; you do not need a new image. Check it with `horcrux netvm --help` (it must print the sub-commands) before you continue. If `horcrux role apply` already failed that way, run the two commands above, look at `horcrux role status` to see where it stopped, and apply again.

## 3. Turn the IOMMU on in the kernel, then switch the role on (a fresh install only; an installed host with guests uses [MIGRATE-TO-OCCLUMENCY.md](MIGRATE-TO-OCCLUMENCY.md))

The firmware setting is not enough: the **running kernel** must have the IOMMU on, or `horcrux role preflight` says `NO-GO` (`iommu.enabled`) and `apply` refuses. On Intel add
`intel_iommu=on iommu.strict=1` to the kernel command line (AMD: `amd_iommu=force_isolation`), regenerate the boot menu and reboot:

```sh
sed -i 's|^CMDLINE="\(.*\)"|CMDLINE="\1 intel_iommu=on iommu.strict=1"|' /etc/horcrux/be.conf
horcrux-be grubcfg
reboot
```

After the reboot, ask the machine and read the answer. A `Warn` (no TPM, no Secure Boot) is fine; a `Block` is not:

```sh step
horcrux role preflight
horcrux role plan
horcrux role apply --fresh-install --emerge --claim net,usb,audio --accept-network-loss --host-owned 0000:00:03.0
```

`apply` installs the role packages, writes the claim list for **this** machine, rebuilds the initramfs and **stops without rebooting**. See
[OCCLUMENCY.md](OCCLUMENCY.md). Replace the PCI address with the card you keep on the host to reach it (`lspci -nn`): `--accept-network-loss` says that every other card
leaves the host, and without it the network cards are **not** claimed. The role also turns sshd off at boot: you reach the host on its console. Reboot, then:

```sh step
horcrux role resume
horcrux role status
```

`status` must say `active` and list the claimed devices on `vfio-pci`.

## 4. The net VM

```sh step
emerge --getbinpkg --usepkgonly sys-apps/horcrux-netvm sys-apps/horcrux-netvm-image
horcrux netvm setup --nic 0000:00:04.0 --zone work --zone personal --update-proxy
horcrux netvm image adopt
```

Then turn the service on: OpenRC `rc-update add horcrux-netvm default && rc-service horcrux-netvm start`, systemd `systemctl enable --now horcrux-netvm`.

```sh step
horcrux netvm status
horcrux netvm image status
```

The host checks the image's signature against the key pinned on the host before it boots it. See [NETVM.md](NETVM.md).

## 5. The USB VM and the audio VM

```sh step
emerge --getbinpkg --usepkgonly sys-apps/horcrux-svcvm sys-apps/horcrux-usbvm-image sys-apps/horcrux-audiovm-image
horcrux svcvm image adopt usb
horcrux svcvm image adopt audio
horcrux svcvm setup --usb 0000:00:05.0 --audio 0000:00:06.0
```

Then turn the service on: OpenRC `rc-update add horcrux-svcvm default && rc-service horcrux-svcvm start`, systemd `systemctl enable --now horcrux-svcvm`.

```sh step
horcrux svcvm status
horcrux svcvm pending
```

A new keyboard asks you first; a disk goes to one domain only. See [OCCLUMENCY-USB-AUDIO.md](OCCLUMENCY-USB-AUDIO.md).

## 6. Domains from a template

A template is a disk image (qcow2 or raw) with your guest OS; no template is published. `tools/domains-real/build-template.sh desktop v1 OUT.qcow2` in the repository builds a working one (Debian 13 cloud image with XFCE and LightDM, and the home-volume mount done). [DOMAINS.md](DOMAINS.md) says how the guest has to mount its home volume (the second disk).

```sh step
horcrux domain template add desktop /var/lib/horcrux/templates/desktop.qcow2
horcrux domain new work1 --class work --template desktop --zone work
horcrux domain new personal1 --class personal --template desktop --zone personal
horcrux domain new vault1 --class vault --template desktop
horcrux domain new scratch --class disposable --template desktop --zone work
horcrux domain list
horcrux domain start work1
```

A vault has no network device. A disposable domain is deleted, with everything it had, when it stops.

## 7. Policy between the domains

Install the policy package (`emerge --getbinpkg --usepkgonly sys-apps/horcrux-occlumency-policy`), then write `/etc/horcrux/occlumency/policy.toml` as shown in [OCCLUMENCY-POLICY.md](OCCLUMENCY-POLICY.md). Nothing is allowed that the file does not name.

```sh step
horcrux policy check /etc/horcrux/occlumency/policy.toml
horcrux policy preview /etc/horcrux/occlumency/policy.toml
horcrux policy apply /etc/horcrux/occlumency/policy.toml
horcrux policy explain work1 personal1
horcrux policy audit -n 20
```

## 8. Frames

Open a domain's console in the web UI (or the native viewer): the label text, the colour name and the frame are drawn by the host, outside the guest's
picture. Clipboard and files go only through the policy and a question the host draws. See [OCCLUMENCY-FRAMES.md](OCCLUMENCY-FRAMES.md).

## 9. Encrypt a domain's home

```sh step
horcrux domain home-encryption work1
horcrux domain stop work1
horcrux domain encrypt-home work1 --mode host-key --i-understand-losing-the-key-loses-the-data
horcrux domain start work1
```

Without the key the data is gone: keep your own copy of it ([DOMAINS.md](DOMAINS.md), "Home encryption").

## 10. Reboot, then update again

Reboot. The role, the net VM, the USB and audio VMs and the domains come back by themselves (a disposable domain does not exist any more). Then:

```sh step
emaint sync -a
emerge --getbinpkg --oneshot --update $(qlist -IC | grep -E '^(sys-apps|net-misc|app-emulation)/horcrux-|^sec-keys/openpgp-keys-errantsolutions$')
emerge --getbinpkg --usepkgonly --verbose --update --deep --newuse @world
```

An update alone never switches anything on or off and never stops a running service VM.

## 11. Back out

`horcrux role rollback` (until the role is done) or the boot environment `pre-role-<time>` in the boot menu. See [OCCLUMENCY.md](OCCLUMENCY.md).

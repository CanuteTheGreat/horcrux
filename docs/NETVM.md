# The net VM (Occlumency M2, lane "netvm")

Opt-in. A host without `/etc/horcrux/occlumency/netvm.toml` does not run any of this: the
service is inert (`ConditionPathExists` / `[ -f ]` guard), no nft table is
loaded, no bridge is created, the API area answers 424.

## What it is

A small service VM that owns the uplink NIC (passed through with `vfio-pci`)
and gives the domains their network. It has no disk (immutable kernel and
initramfs, RAM only), no login, no secrets. A restart is a fresh machine.

```
 uplink NIC --vfio--> [ net VM ] --hxn-<zone> tap--> bridge hxz-<zone> --> domain NICs
                         |  vsock CID 10
                         +-- 4040 update bundles --> host (checks signature)
                         +-- 4041 ping / fetch   <-- host (supervisor)
```

* One virtio NIC per zone, each on its own tap and its own host bridge
  (`hxz-<zone>`, no IP address, IPv6 off). The host has no address on a zone
  bridge and no route out.
* The host has no network driver for the claimed NIC and no default route
  through it. It gets updates only through the update proxy.
* No `vhost-net` (the net VM's virtio-net is served by QEMU in userspace).

## Who starts it

`horcrux-netvmd` (`horcrux secure netvm run`, OpenRC service or systemd unit
`horcrux-netvm`) is a small supervisor. It starts the VM through the existing
per-guest isolation (`horcrux_vm::vm::isolation`: own uid, ACLs, `-sandbox on`,
empty capabilities) and **fails closed**: if it cannot launch unprivileged and
`allow_unisolated = false` (the default) it does not start the VM.

Restart policy: back-off 1, 2, 5, 15, 30 s; more than `max_per_hour` (6)
restarts in an hour puts it in `failed` and it stays down until
`horcrux secure netvm restart`. A hang (no answer to the vsock ping for `hang_secs`
once it has answered, or for `boot_secs` (default 120) while it is still booting)
counts as a crash. After a supervisor restart a running QEMU is adopted, not
killed. Restarting the net VM never touches a domain: domains are separate
QEMU processes; only their link goes down and comes back.

## Containment of a hostile net VM

The net VM is treated as hostile. What stands between it and the rest:

| Surface | Control |
|---|---|
| its QEMU process | unprivileged uid, seccomp (`-sandbox on`), no caps, ACLs only on its own files |
| DMA from the NIC | IOMMU group of the card, `vfio-pci` |
| frames into the host | nft `bridge hx_netvm`: `to_host` chain drops anything addressed to the host (`drop_to_host` counter) |
| spoofed frames towards domains | `from_netvm` chain: only the MAC assigned to that port, no VLAN tags, only ARP/IPv4/IPv6 (counters `drop_spoofed_mac`, `drop_vlan`, `drop_ethertype`) |
| domain to domain across zones | each zone is its own bridge; domain ports are `isolated` so domains in one zone only talk to the net VM port; the policy lane's `bridge hx_policy` is the zone policy |
| vsock | the host listener on 4040 checks that the peer CID is 10 and bounds every read |
| update bundles | verified before parsing (see below) |

## The update proxy

The net VM downloads update bundles (it is the only one with a network) and
pushes them to the host over vsock port 4040. Wire format:
`HXUB1\n | u32be manifest_len (<= 1 MiB) | manifest JSON | u16be sig_len (<= 4096) | OpenPGP detached signature | raw files`.

The host (`horcrux_netvm::bundle`) verifies the signature over the manifest
**before** parsing it, with a small in-crate OpenPGP v4 EdDSA/Ed25519
verifier (SHA-256, SHA-384 or SHA-512 digests; gpg signs with SHA-512 by default) (`pgp.rs`, `ring`) against the key pinned in the package
(`keys/release-signing.asc`, fingerprint
`5439354939B9C0552A68E9BBE323A6A3AC0A6506`). It then checks caps, file names,
and replay (`created` must grow, `state.json`), streams each file into
`incoming/` while hashing, renames atomically into `verified/` and prunes to
`keep`. `horcrux secure netvm update list|path|fetch` and `/api/occlumency/netvm/update`
expose it.

Why not `gpgv`: the net VM is hostile, and the attacker-controlled OpenPGP
packet parser is the part to keep small. The verifier accepts exactly one
signature kind (v4, EdDSA, binary document) and refuses everything else, including SHA-1.

## The net VM image is a package

The image the net VM boots is built from Patronus' published packages (`net-firewall/patronus`, `nftables`, `dnsmasq`, `iproute2`, `curl`,
`busybox`: binary packages from the ctg binhost, nothing compiled) by `tools/netvm/patronus-image/build.sh`. Patronus renders and loads the router's
firewall and NAT in the VM (`patronus-cli apply --phase firewall`, one WAN, one LAN per zone); the glue that starts it is
`tools/netvm/patronus-image/init.sh`, plus a zone guard table of the VM's own (zones never talk to each other).

It reaches a host like everything else: workflow `occlumency-images.yml` (one workflow for the net VM, the USB VM and the audio VM: the same scripts, `tools/image/lib.sh` and `ci/*image*`) builds it, signs its manifest where it is built with the release
key's process (`build/live-iso/common/sign-artifacts.sh`; the key is a Forgejo secret read only by a main push), publishes the archive
`horcrux-netvm-image-<ver>.tar` to the `daily` release (repo variable `NETVM_IMAGE_CUT=publish`). The binhost lane cuts the ebuild of
`sys-apps/horcrux-netvm-image` from the newest published archive (`scripts/cut-image-package.sh` in the binhost repo, with this repo's
`ci/bump-image.sh`: digests computed from the archive, unsigned archives refused) and builds the package; a host installs it with a plain `emerge`.
No ebuild is pushed to this repo, so nothing needs a bot with write access to main.
**A fix in a package of the image reaches it by itself:** the image is built from the NEWEST published version of Patronus, nftables, dnsmasq, iproute2, curl and
busybox, and nothing in this repo changes when Patronus publishes, so the workflow also runs every 6 hours as a cheap check and rebuilds and republishes when
`ci/image-stale.py` finds a package in the published image with a newer published version. A host then gets it with its next `emerge --update`; the
net VM boots the new image at its next start (`horcrux netvm restart`), after the host verified it. The package installs `initrd.img`, `vmlinuz` (the net VM's own kernel, built by the image workflow from `tools/kernel/guest.config`, the configuration that carries what Patronus' ruleset needs), `manifest.json` and `manifest.json.asc` in `/usr/share/horcrux/netvm`. The manifest signs the kernel like the initramfs: a changed kernel is refused with `changed: file vmlinuz: sha256 ...`, and a host needs no kernel of its own for the net VM.

**The host checks it again** (`crates/horcrux-netvm/src/image.rs`), with the key pinned on the host (`update_proxy.trust_key`, which may hold two keys
during a key change; remove the old one afterwards): signature present and valid over the manifest bytes, then the manifest, then every file's
size and SHA-256, then its age (`created` may not be older than the newest image this host accepted). Only a verified image is copied (and checked
again after the copy) into the host's own store `/var/lib/horcrux/occlumency/netvm/images/<created>/`, and the supervisor verifies the active one
again at every start. With `image_source = "package"` in `netvm.toml` that is what boots; `horcrux secure netvm image status|adopt|rollback` shows it,
adopts a newly installed one, and goes back to the previous one (kept; the image rolled back from is not taken again until a newer one exists).

A refusal says why: `missing signature`, `signature: ...`, `older: ... replay or downgrade`, `changed: file initrd.img: sha256 ... is not the signed ...`.
`ci/image-refusals.sh` runs these on the real signed image of every build, and then accepts the good image again.

**Key change.** The trust file holds the old and the new public key for a while (the package that carries it is replaced by an update signed with
the old key), images are signed with the new key, then the old key is removed. Tested in `image.rs` (`a_key_change_is_a_pinned_set`).

**The lab boots this very package** (`occlumency-kernel.yml`, job `netvm`): `tools/netvm/fetch-packaged-image.sh` installs `sys-apps/horcrux-netvm-image`
from the binhost with a normal `emerge --getbinpkg` in a throw-away stage3, the nested host (L1) gets it in `/usr/share/horcrux/netvm` with `image_source = "package"`,
the host verifies it (release key) and boots it, and on that live net VM `tools/netvm/l1-run.py` checks that a good update bundle is accepted, then an older, a
changed, a wrong-key and an unsigned bundle are each refused with the host's real reason while the VM keeps running and a domain still reaches the outside through
it, then a good newer bundle is accepted. The only test image left in the lab is the deliberately hostile net VM.

**Not shown:** real hardware, real DMA isolation (nested KVM with an emulated IOMMU). The package's own kernel booting the net VM is shown by the lab step `boots_packaged_image.own-kernel`, which runs only when the installed package has a `vmlinuz`; until a package with one is on the binhost the lab boots its own small guest kernel (`tools/kernel/guest.config`).

## Privileges (read by `ci/privgate.py`)

Each entry in `PRIVILEGES.md` states its reason. The systemd unit's
`CapabilityBoundingSet` is `CAP_NET_ADMIN` (bridges, taps, nft tables, chown of
a tap), `CAP_SETUID`/`CAP_SETGID`/`CAP_SETPCAP` (the launcher drops QEMU to the
VM's own account), `CAP_FOWNER`/`CAP_DAC_OVERRIDE` (ACLs on exactly the files
the command line names), `CAP_SYS_RESOURCE`, `CAP_KILL`. No `CAP_SYS_MODULE`,
no mount, no ptrace. The VM itself runs with none. The reason for each is in
the comment block of `horcrux-netvm.service`.

## What the tests prove, and what they do not

Proven in CI (nested KVM: L0 runner, L1 = the hardened kernel, L2 = net VM and
domains): the host kernel has no driver for the claimed NIC; domains reach the
outside only through the net VM; a crashing, hanging, rebooting-in-a-loop,
frame-injecting, host-vsock-probing or flooding net VM does not reach the host
or a domain, and a restart gives the network back with the domains' uptime
untouched; a bundle with a wrong key, a tampered file or a replayed manifest is
refused.

Not proven: anything about real hardware. Nested KVM with an emulated IOMMU
has no real DMA remapping, no interrupt remapping, no ACS, no NIC firmware and
no real device reset. `docs/design/occlumency-netvm-hardware-test.md` says what
a real check on one spare machine would be; it has not been run.

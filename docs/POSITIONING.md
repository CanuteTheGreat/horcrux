<!-- Generated from site/positioning.json by site/positioning.py. Edit the JSON, then run: python3 site/positioning.py --write -->
# Horcrux: security first, and how it compares with Qubes OS

**A security-first hypervisor and HCI operating system.**

Horcrux is a Gentoo-based hypervisor and hyperconverged (HCI) operating system with a web UI. Security is its first priority, and it is still a practical Proxmox VE alternative for virtual machines, containers, storage and clusters. Our goal is to compete with Qubes OS on isolation between security domains; that work is on the roadmap and is not built yet.

## What we mean by security first

Everything under "Today" below exists in the current daily builds and is covered by the source or tests named in docs/POSITIONING.md. Everything under "Goal" is not built. Horcrux is pre-1.0 and has had no independent security review.

1. **Signed, verifiable releases** (Today). Every published ISO, package and checksum file has a detached OpenPGP signature, and every image has a CycloneDX SBOM. Only images that passed the QEMU boot and install tests are published.
2. **Protected boot and encrypted disks** (Today). UEFI Secure Boot works on x86_64 with a one-time key enrollment (shim, then our signed GRUB, kernel and modules); arm64 is not proven yet. Installs can use encrypted ZFS or XFS on LUKS2, the disk passphrase is kept separate from the login password, root is locked and there is no autologin.
3. **A management plane that starts closed** (Today). There is no built-in admin and no default password. Login is by PAM, LDAP, Active Directory or OpenID Connect, with TOTP and passkeys. Every API route has an RBAC rule (a test fails otherwise), HTTPS is the default and the API keeps a per-request access log.
4. **Hardening and detection in the product** (Today). A CIS-derived hardening baseline with apply, revert and daily drift alerts; a check of the host against Gentoo security advisories; vulnerability scanning of container images and containers; intrusion detection (Linux audit) and file integrity (AIDE) findings. These are early features and several need optional packages.
5. **Isolation between security domains** (Goal, not built). A planned secure host role (working name Occlumency): a hardened minimal host, drivers and services moved into their own VMs, one VM per security domain, a policy engine for what may cross between domains, and a secure desktop edition. None of this is built and the design study is still in progress. Today guests are isolated by KVM and LXC as shipped by Gentoo, and QEMU sandboxing is a known open gap.

## How we compare with Qubes OS

Qubes OS is a security-focused desktop operating system that runs each part of your digital life in its own Xen virtual machine. It has been developed for over a decade. Competing with it is a goal of Horcrux, not something Horcrux does today.

| Area | Qubes OS today | Horcrux today | Horcrux goal |
|---|---|---|---|
| Main purpose | A single-user security desktop. | A server and HCI hypervisor OS, with an optional desktop edition. | Add a secure desktop edition for people who want the Qubes style of working. |
| Hypervisor and trusted base | The Xen hypervisor runs below a privileged administration VM, and is far smaller than a full Linux kernel. | KVM. The Linux host kernel is the hypervisor's core and part of the trusted base, and it is much larger than Xen. | Harden and shrink the host and move drivers and services into VMs. We do not claim this matches a Xen design until it is built and reviewed. |
| Unit of isolation | Per-purpose VMs (qubes) created from templates, plus disposable VMs. | VMs and containers you create. There is no domain model. | One VM per security domain. |
| Drivers and services | Network and USB controllers run in their own service VMs. | Drivers run in the host. PCI passthrough to a guest is available as an explicit opt-in. | Driver and service VMs. |
| Desktop isolation | A secure GUI layer keeps windows from different VMs apart and labels their trust level. | None. Guests are reached through the web UI and the Horcrux Console. | A secure GUI, not yet designed in detail. |
| Rules between domains | A policy decides which VM may use which service of another VM. | RBAC for administrators and nftables rules between guests. There is no inter-domain policy engine. | A policy engine. |
| Maturity and review | In use for years, with public security bulletins, a documented threat model and a hardware compatibility list. | Pre-1.0, a small project, daily builds, a self-written threat model, no independent review, few real machines tested. | An independent review is a 1.0 criterion. |
| Servers and clusters | Not its focus. | Clustering, live migration, HA, ZFS and Ceph storage, an API and a Terraform provider, tested nightly in QEMU. | Keep, and keep security first. |

**Where Qubes OS is ahead.** Qubes OS is ahead of Horcrux today on everything about isolation: its domain model, service VMs, secure GUI and disposable VMs are built and have years of real use and scrutiny. A reader who needs compartmentalization now should use Qubes OS.

**Where Horcrux differs.** Horcrux differs today in being a server platform first: it manages fleets of VMs and containers, clusters, live migration, shared storage and unattended installs, on KVM, with OpenRC or systemd.

*Qubes OS is a trademark of its owners. Horcrux is an independent project and is not affiliated with, endorsed by or sponsored by the Qubes OS Project. The name is used only to say which project we compare ourselves with.*

## Where each claim is true

| Pillar | Status | Where to check it |
|---|---|---|
| Signed, verifiable releases | Today | SECURITY.md (Verifying downloads); docs/THREAT-MODEL.md T12; the download table on the site |
| Protected boot and encrypted disks | Today | docs/SECURE-BOOT.md; docs/ISO-INSTALL.md (Secure Boot, file system and core rules); build/live-iso/common/secureboot-test.py |
| A management plane that starts closed | Today | docs/THREAT-MODEL.md T1 to T6; docs/ACCESS_CONTROL.md; every_registered_route_is_mapped test |
| Hardening and detection in the product | Today | docs/SECURITY-SUITE.md; horcrux-api/src/api/security/ |
| Isolation between security domains | Goal, not built | docs/ROADMAP.md (security-first track); docs/THREAT-MODEL.md T9 |

Horcrux stays a server-first operating system: the headless server image is the product and the desktop is an optional edition. See the [Proxmox VE parity review](design/proxmox-9.3-parity.md) for the server side, and the [threat model](THREAT-MODEL.md) for what is and is not protected.

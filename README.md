<p align="center">
  <img src="branding/horcrux-logo-official.png" alt="Horcrux" width="260">
</p>

# Horcrux

<!-- positioning:lead:begin -->
> **A security-first hypervisor and HCI operating system.**
>
> Horcrux is a Gentoo-based hypervisor and hyperconverged (HCI) operating system with a web UI. Security is its first priority, and it is still a practical Proxmox VE alternative for virtual machines, containers, storage and clusters. Our goal is to compete with Qubes OS on isolation between security domains; that work is on the roadmap and is not built yet.
<!-- positioning:lead:end -->

> **Status: in active development (v0.1.x).** Not yet suitable for production use.
> APIs, config and on-disk formats can still change between releases. Try it on test hardware.

[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](https://www.gnu.org/licenses/gpl-3.0)
[![Built with Rust](https://img.shields.io/badge/Built%20with-Rust-orange.svg)](https://www.rust-lang.org/)
[![Platform: Gentoo](https://img.shields.io/badge/Platform-Gentoo-purple.svg)](https://www.gentoo.org/)

**Website and docs: [horcrux.errant.solutions](https://horcrux.errant.solutions)**

**Support the project:** Horcrux is free and stays free. If it saves you time, you can leave a one-time tip, a monthly sponsorship or a crypto donation at [errant.solutions/support/horcrux](https://errant.solutions/support/horcrux/), or sponsor on [GitHub Sponsors](https://github.com/sponsors/CanuteTheGreat).

**[Documentation](docs/)** | **[Roadmap to 1.0](docs/ROADMAP.md)** | **[API reference](docs/API_DOCS.md)** | **[Installation](docs/INSTALLATION.md)** | **[Docker guide](docs/DOCKER.md)**

**[Updates, supported versions and rollback](docs/UPDATE-POLICY.md)** | **[Privacy](docs/PRIVACY.md)** | **[Third-party licenses](THIRD-PARTY-LICENSES.txt)** | **[Changelog](CHANGELOG.md)**

<!-- positioning:security:begin -->
## Security first

Everything under "Today" below exists in the current daily builds and is covered by the source or tests named in docs/POSITIONING.md. Everything under "Goal" is not built. Horcrux is pre-1.0 and has had no independent security review.

1. **Signed, verifiable releases** (Today). Every published ISO, package and checksum file has a detached OpenPGP signature, and every image has a CycloneDX SBOM. Only images that passed the QEMU boot and install tests are published.
2. **Protected boot and encrypted disks** (Today). UEFI Secure Boot works on x86_64 with a one-time key enrollment (shim, then our signed GRUB, kernel and modules); arm64 is not proven yet. Installs can use encrypted ZFS or XFS on LUKS2, the disk passphrase is kept separate from the login password, root is locked and there is no autologin.
3. **A management plane that starts closed** (Today). There is no built-in admin and no default password. Login is by PAM, LDAP, Active Directory or OpenID Connect, with TOTP and passkeys. Every API route has an RBAC rule (a test fails otherwise), HTTPS is the default and the API keeps a per-request access log.
4. **Hardening and detection in the product** (Today). A CIS-derived hardening baseline with apply, revert and daily drift alerts; a check of the host against Gentoo security advisories; vulnerability scanning of container images and containers; intrusion detection (Linux audit) and file integrity (AIDE) findings. These are early features and several need optional packages.
5. **Isolation between security domains** (Goal, not built). A planned secure host role (working name Occlumency): a hardened minimal host, drivers and services moved into their own VMs, one VM per security domain, a policy engine for what may cross between domains, and a secure desktop edition. None of this is built and the design study is still in progress. Today guests are isolated by KVM and LXC as shipped by Gentoo, and QEMU sandboxing is a known open gap.

How we compare with Qubes OS, what it does better today and the trademark note: [docs/POSITIONING.md](docs/POSITIONING.md). Threat model: [docs/THREAT-MODEL.md](docs/THREAT-MODEL.md).
<!-- positioning:security:end -->

## What is Horcrux?

Horcrux is a **server-first operating system**: a Gentoo-based hypervisor you install from an ISO (x86_64 and aarch64) and manage through the web UI, the API, the CLI or SSH.
The server image has no desktop and needs no display: it installs over a serial console or SSH with an answer file, and the web UI comes up on the standard HTTPS port 443. A **desktop is an optional
edition** (GNOME today) layered on the same core, for laptops and workstations that run VMs; it adds the desktop and nothing else (see [Layers](docs/ISO-INSTALL.md#layers)).

| image | what it is |
|---|---|
| `horcrux-server-openrc-daily-x86_64.iso`, `horcrux-server-openrc-daily-aarch64.iso` | the headless server (the product) |
| `horcrux-gnome-light-openrc-daily-x86_64.iso` | server core + GNOME (optional desktop edition) |
| `horcrux-xfce-openrc-daily-x86_64.iso` | server core + XFCE (optional desktop edition for small machines, OpenRC only) |

Image names are `<product>-<desktop environment or "server">-<init system>-<channel>-<arch>.iso` ([details](docs/ISO-INSTALL.md#image-names)).


Horcrux is a web-managed virtualization platform that aims at Proxmox VE-style
functionality (VMs, containers, storage, clustering, firewall, backups, RBAC) on
Gentoo, with a Rust API server, a Rust/WASM web UI, a CLI and a Terraform provider.
It differs from Proxmox in a few deliberate ways:

- **More backends:** QEMU/KVM, Incus and LXD for VMs; Incus (preferred), LXD, LXC, Docker and Podman for containers. Incus is the preferred system-container/VM runtime; LXD stays supported as the secondary.
- **Kubernetes management:** connect or provision k3s/kubeadm clusters, workloads, Helm.
- **Mixed-architecture clusters:** x86_64, aarch64 and riscv64 nodes in one cluster.
- **Gentoo-native:** ebuilds and USE flags select which features get built.
- **Rust throughout**, including the web UI (Leptos/WASM).

Yearly **support plans for businesses** (best-effort email support, no SLA) are available: [errant.solutions/support/horcrux/#plans](https://errant.solutions/support/horcrux/#plans). A paid stable update channel is **planned after a stable 1.0** (the free channel stays complete). Design: [docs/stable-channel.md](docs/stable-channel.md).

## Current status

What is covered by automated tests in the project's CI today:

- **Build and lint:** formatting, clippy, release builds across feature sets, and a USE-flag feature build matrix.
- **Unit and integration tests** run against a live `horcrux-api` server.
- **Against real services, not mocks:** OpenLDAP, Dex (OIDC), PAM and an ACME test CA for auth realms and certificates; real nftables for firewall and SDN policy enforcement; real CNI plugins; real tap/VLAN/PXE VM networking; nested LXC and Incus containers; a k3s cluster with a local chart repository for Helm; the Docker daemon for container tests.
- **Web UI:** built to WASM and exercised by browser end-to-end tests.
- **Gentoo:** the container image builds through Portage, and the ebuild installs across a USE-flag matrix.
- **Security audit** (`cargo audit`) runs on every change.

Known gaps and caveats:

- **riscv64 / aarch64** release binaries are cross-compiled, but there is no physical RISC-V hardware in the test setup. Reports from real riscv64 boards are welcome.
- The `Hypervisor` HA fencing agent type is a stub (see `horcrux-api/src/ha/fencing.rs`); the IPMI, iLO/DRAC, SSH, libvirt, watchdog and SNMP-PDU agents are implemented.
- The mobile UI's Storage and Network pages are placeholders ("coming soon").
- Several status/summary documents in the repo root are historical session notes and may overstate completeness; treat this README, `docs/` and the CI results as the source of truth. See also the [stable 1.0 roadmap and checklist](docs/ROADMAP.md), the older [ROADMAP.md](ROADMAP.md) and [MISSING_FEATURES.md](MISSING_FEATURES.md).
- No third-party security review has been done.

## Features

### Virtualization and containers

- **Hypervisors:** QEMU/KVM, Incus (preferred), LXD.
- **Container runtimes:** LXC, Incus (preferred system containers), LXD, Podman (preferred OCI runtime, the default for containers and stacks) and Docker (secondary). Override per request with `runtime=docker`, or host-wide with `HORCRUX_OCI_RUNTIME=docker`.
- **Templates:** full and linked clones, cloud-init.
- **Console access:** VNC (noVNC in the browser via a WebSocket proxy; QEMU listens on 127.0.0.1 with a per-start password), SPICE, serial console, headless VMs.

### Kubernetes

- Connect clusters via kubeconfig or provision k3s/kubeadm clusters.
- Pods, Deployments, StatefulSets, DaemonSets, Jobs/CronJobs, Services, Ingress, NetworkPolicies, ConfigMaps/Secrets, PVCs, StorageClasses.
- Helm install/upgrade/rollback and repository management; metrics, events, logs, exec over WebSocket.

See [docs/KUBERNETES.md](docs/KUBERNETES.md).

### Storage

ZFS, Ceph RBD, LVM, directory (qcow2) and iSCSI backends.

### Clustering and HA

- Corosync/Pacemaker clustering with quorum checks.
- HA framework with affinity rules and fencing agents.
- Live migration of running QEMU VMs (disk mirror + QEMU migration, no shared storage required), or offline migration with a verified copy; cancel rolls back. See [docs/MIGRATION.md](docs/MIGRATION.md).

### Security

- **Realms** (`user@realm`): local, PAM, LDAP (plain/StartTLS/LDAPS), Active Directory, OpenID Connect (PKCE, state, nonce), and API keys.
- **Second factors:** TOTP, WebAuthn security keys/passkeys, recovery codes; enforceable per user, realm or globally.
- **RBAC:** Proxmox-style privileges checked on every API route, built-in and custom roles, path ACLs with propagation.
- **HTTPS by default** on the standard port 443 (HTTP on 80 only redirects; extra ports are optional and configurable, docs/WEB-LISTENERS.md) using a node-local CA (or your own certificate, or ACME/Let's Encrypt with renewal). Plain HTTP is redirected.
- **Firewall:** nftables-based, datacenter/node/per-guest rules, security groups, IPv4 and IPv6.

See [docs/ACCESS_CONTROL.md](docs/ACCESS_CONTROL.md).

### Operations

- **Backup and restore:** full/incremental/differential, vzdump-compatible format, scheduled jobs, gzip/zstd/lz4.
- **Monitoring and alerting:** node and container metrics (/proc, cgroups v1/v2), live dashboard over WebSocket, thresholds, notification channels, alert history.
- **Web UI:** Rust/WASM dashboard, VM management, alerts, consoles.
- **CLI** (`horcrux`), **mobile UI** (`horcrux-mobile`) and a **Terraform provider** (`terraform-provider-horcrux`: `horcrux_vm`, `horcrux_container`, `horcrux_storage_pool`, `horcrux_firewall_rule`).

## Installation

### Prerequisites

- Gentoo Linux (recommended); other Linux distributions may work but are not the target.
- CPU with VT-x/AMD-V for KVM; 8+ GB RAM and 50+ GB disk are a sensible minimum for guests.
- Rust 1.82 or later to build from source.

### From source (installer script)

```bash
git clone https://github.com/CanuteTheGreat/horcrux.git
cd horcrux
sudo ./deploy/install.sh
```

The script checks requirements, creates the `horcrux` user and groups, builds from
source, installs binaries and the web UI, configures services and initializes the
database. Then open `https://localhost`.

There is no `admin` account and no default password: log in to the web UI and API with a
system user (PAM) in the `horcrux-admin` or `wheel` group - see [docs/WEB-LOGIN-PAM.md](docs/WEB-LOGIN-PAM.md). Self-registration is off. Scripts must use
`https://` and trust the node CA from `/api/tls/ca.pem` (or the CLI's `--ca-cert`).
Details: [docs/ACCESS_CONTROL.md](docs/ACCESS_CONTROL.md). The full guide is
[docs/INSTALLATION.md](docs/INSTALLATION.md).

### Docker (development)

The Docker path builds through the project's own Gentoo/Portage overlay (`gentoo/`),
so USE flags still apply. It is a development/CI convenience, not a separate
deployment target.

```bash
git clone https://github.com/CanuteTheGreat/horcrux.git
cd horcrux
docker-compose up -d

curl -k https://localhost/api/tls/ca.pem -o horcrux-ca.pem
curl --cacert horcrux-ca.pem https://localhost/api/health
```

See [docs/DOCKER.md](docs/DOCKER.md).

### Gentoo ebuild

```bash
sudo mkdir -p /var/db/repos/local/app-emulation/horcrux
sudo cp deploy/gentoo/horcrux-0.1.0.ebuild /var/db/repos/local/app-emulation/horcrux/
cd /var/db/repos/local/app-emulation/horcrux
sudo ebuild horcrux-0.1.0.ebuild manifest
sudo USE="qemu lxc podman" emerge -av app-emulation/horcrux
sudo systemctl enable --now horcrux-api
```

A live `horcrux-9999.ebuild` is also in `deploy/gentoo/`.

### USE flags

| Flag | Description | Default |
|------|-------------|---------|
| `qemu` | QEMU/KVM virtualization | on |
| `lxc` | LXC containers | on |
| `podman` | Podman integration (preferred OCI runtime) | on |
| `docker` | Docker integration (secondary) | on |
| `cluster` | Clustering and HA (`/ha/*` pages, node list, create/join, failover) | on |
| `backup` | Backup compression | on |
| `gpu` | GPU passthrough | off |

## Configuration

Edit `/etc/horcrux/config.toml` (example in `deploy/config.toml.example`):

```toml
[server]
host = "0.0.0.0"
port = 443
workers = 4

[storage]
default_pool = "local"

[clustering]
node_name = "node1"
cluster_name = "production"

[auth]
session_timeout = 7200  # 2 hours
```

## Using it

### API

The server publishes an OpenAPI spec and Swagger UI on your own node at
`/api/openapi.yaml` and `/api/docs` once it is running. The spec is also in the
repo at [docs/openapi.yaml](docs/openapi.yaml); guides are
[docs/API_DOCS.md](docs/API_DOCS.md) and [docs/API.md](docs/API.md).

```bash
TOKEN=$(curl -s --cacert horcrux-ca.pem -X POST https://localhost/api/auth/login \
  -H "Content-Type: application/json" \
  -d '{"username": "alice", "password": "<your admin password>"}' | jq -r .ticket)

curl --cacert horcrux-ca.pem -H "Authorization: Bearer $TOKEN" https://localhost/api/vms
```

### CLI

```bash
horcrux vm list
horcrux vm create --name myvm --memory 2048 --cpus 2 --disk 20
horcrux vm start vm-100
horcrux snapshot create vm-100 --name "before-upgrade" --include-memory
horcrux clone create vm-100 --name clone1 --full --start
horcrux completions bash > /etc/bash_completion.d/horcrux
```

See [docs/CLI.md](docs/CLI.md).

## Testing

```bash
./test-runner.sh        # everything
cargo test --lib        # unit tests
cargo test --test integration_tests
```

Many integration tests need real services (nftables, LXC, Incus, k3s, LDAP...) and
are meant to run in CI; the unit tests run anywhere.

## Architecture

```
┌─────────────────────────────────────────────┐
│           Web UI (Leptos/WASM)              │
└───────────────────┬─────────────────────────┘
                    │ REST API / WebSocket
┌───────────────────┴─────────────────────────┐
│         Horcrux API Server (Axum)           │
│  VM │ Container │ Storage │ Cluster │ Auth  │
│ Backup │ Monitor │ Alerts │ Firewall │ SDN  │
└───────────────────┬─────────────────────────┘
┌───────────────────┴─────────────────────────┐
│        Hypervisors & Storage Backends       │
│  QEMU │ Incus │ LXD │ Docker │ Podman       │
│  ZFS │ Ceph │ LVM │ iSCSI │ Directory       │
└─────────────────────────────────────────────┘
```

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup target add wasm32-unknown-unknown
cargo install trunk
cargo run                                   # API server
cd horcrux-api/horcrux-ui && trunk serve    # UI
```

## License

GPL-3.0. See [LICENSE](LICENSE). The licenses of the third-party Rust crates in a build are in
[THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt) (generated by `ci/third-party-licenses.py`, checked by CI together with a
`cargo deny` license policy, [deny.toml](deny.toml)); the web UI shows it under About & Licenses, offline.

## Acknowledgments

Inspired by Proxmox VE. Built with [Axum](https://github.com/tokio-rs/axum),
[Leptos](https://github.com/leptos-rs/leptos), [Tokio](https://tokio.rs/) and [Serde](https://serde.rs/).

## Support

- [Documentation](docs/)
- [Updates, supported versions and the security-fix window](docs/UPDATE-POLICY.md)
- [Privacy: what Horcrux sends off the machine](docs/PRIVACY.md)
- [Issue tracker](https://github.com/CanuteTheGreat/horcrux/issues)
- [Discussions](https://github.com/CanuteTheGreat/horcrux/discussions)

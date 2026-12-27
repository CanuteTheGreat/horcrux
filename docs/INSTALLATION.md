# Horcrux Installation Guide

> **This page is the developer path (build from source).** The product ships as an ISO with OpenRC and systemd both supported; for a normal install use [ISO-INSTALL.md](ISO-INSTALL.md). Only QEMU/VM installs are tested; real hardware has not been tested. The requirements and the build time below were not re-measured for the current release.

> **Live/installer ISO:** a bootable x86_64 ISO (UEFI + BIOS, USB-writable, installer included) is built daily - see [ISO-INSTALL.md](ISO-INSTALL.md) for the download URL, writing it to USB and Secure Boot status.


## Table of Contents

- [System Requirements](#system-requirements)
- [Quick Install (Automated)](#quick-install-automated)
- [Manual Installation](#manual-installation)
- [Gentoo Ebuild Installation](#gentoo-ebuild-installation)
- [Post-Installation Setup](#post-installation-setup)
- [Configuration](#configuration)
- [Troubleshooting](#troubleshooting)

## System Requirements

### Minimum Requirements

- **OS**: Gentoo Linux (recommended) or any modern Linux distribution
- **CPU**: 4 cores (x86_64 with VT-x/AMD-V support for KVM)
- **RAM**: 8 GB
- **Disk**: 50 GB free space
- **Rust**: 1.82.0 or later

### Recommended Requirements

- **OS**: Gentoo Linux
- **CPU**: 8+ cores with VT-x/AMD-V
- **RAM**: 16+ GB
- **Disk**: 500+ GB (SSD recommended)
- **Network**: 1 Gbps

### Software Dependencies

**Required:**
- Rust 1.82.0+ (install from https://rustup.rs)
- SQLite 3
- OpenSSL
- an init system: systemd or OpenRC (service files for both are in `deploy/`)

**Optional (for full features):**
- QEMU/KVM (for virtual machines)
- LXC (for containers)
- Podman (preferred) or Docker (for container support)
- Open vSwitch (for advanced networking)
- ZFS, Ceph, or LVM (for advanced storage)

## Quick Install (Automated)

The easiest way to install Horcrux on Gentoo:

```bash
# Clone the repository
git clone https://github.com/CanuteTheGreat/horcrux.git
cd horcrux

# Run the installation script
sudo ./deploy/install.sh
```

This script will:
1. Check system requirements
2. Create horcrux user and group
3. Build Horcrux from source
4. Install binaries and Web UI
5. Configure systemd services
6. Initialize the database
7. Generate shell completions

Installation time depends on your system (building from source takes the longest).

## Manual Installation

### Step 1: Install Dependencies

**Gentoo:**
```bash
# Install Rust
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source $HOME/.cargo/env

# Install system dependencies (libvirt and PAM are linked by the default
# qemu and pam features)
emerge -av dev-db/sqlite dev-libs/openssl sys-apps/systemd app-emulation/libvirt sys-libs/pam

# Optional: Install virtualization tools
emerge -av app-emulation/qemu app-containers/lxc
```

**Other Distributions:**
```bash
# Ubuntu/Debian
apt-get install build-essential libsqlite3-dev libssl-dev pkg-config libvirt-dev libpam0g-dev

# Fedora/RHEL
dnf install gcc sqlite-devel openssl-devel pkgconfig libvirt-devel pam-devel
```

**Prebuilt binaries:** each `v*` release has tarballs for x86_64, aarch64
and riscv64 (`*-linux-gnu`: `horcrux-api` server + `horcrux` CLI, built with
all features; they need the distribution's libvirt and PAM libraries, e.g.
`libvirt0 libpam0g` on Debian/Ubuntu) and static `*-linux-musl` tarballs that
contain only the `horcrux` CLI (the server links glibc's libvirt and libpam,
which a static musl binary can't).

### Step 2: Build Horcrux

```bash
# Clone repository
git clone https://github.com/CanuteTheGreat/horcrux.git
cd horcrux

# Build release binaries
cargo build --release -p horcrux-api
cargo build --release -p horcrux-cli

# Build Web UI (requires trunk)
cargo install trunk
cd horcrux-api/horcrux-ui
trunk build --release
cd ../..
```

### Step 3: Create User and Directories

```bash
# Create horcrux user
sudo groupadd -r horcrux
sudo useradd -r -g horcrux -d /var/lib/horcrux -s /bin/bash horcrux

# Add to required groups
sudo usermod -a -G kvm,libvirt,docker horcrux

# Create directories
sudo mkdir -p /opt/horcrux
sudo mkdir -p /etc/horcrux
sudo mkdir -p /var/lib/horcrux/{vms,snapshots,backups,templates,cloudinit}
sudo mkdir -p /var/log/horcrux

# Set ownership
sudo chown -R horcrux:horcrux /var/lib/horcrux
sudo chown -R horcrux:horcrux /var/log/horcrux
```

### Step 4: Install Binaries

```bash
# Install binaries
sudo cp target/release/horcrux-api /usr/bin/
sudo cp target/release/horcrux /usr/bin/
sudo chmod 755 /usr/bin/horcrux*

# Install Web UI
sudo cp -r horcrux-api/horcrux-ui/dist /opt/horcrux/
```

### Step 5: Install Configuration

```bash
# Copy the startup configuration (optional: the built-in defaults apply without it)
sudo install -m 640 horcrux-api/config.example.toml /etc/horcrux/config.toml

# No secret goes in this file: the API creates its signing secret in /var/lib/horcrux on first start
```

### Step 6: Initialize Database

```bash
# Create database
sudo -u horcrux sqlite3 /var/lib/horcrux/horcrux.db < deploy/scripts/init-db.sql

# Set permissions
sudo chmod 640 /var/lib/horcrux/horcrux.db
sudo chown horcrux:horcrux /var/lib/horcrux/horcrux.db
```

### Step 7: Install Systemd Services

```bash
# Copy service files
sudo cp deploy/systemd/*.service /etc/systemd/system/

# Reload systemd
sudo systemctl daemon-reload

# Enable services
sudo systemctl enable horcrux-api.service
sudo systemctl enable horcrux-metrics.service

# Start services
sudo systemctl start horcrux-api.service
```

### Step 8: Install Shell Completions

```bash
# Bash
sudo horcrux completions bash > /etc/bash_completion.d/horcrux

# Zsh
sudo mkdir -p /usr/share/zsh/site-functions
sudo horcrux completions zsh > /usr/share/zsh/site-functions/_horcrux

# Fish
sudo mkdir -p /usr/share/fish/completions
sudo horcrux completions fish > /usr/share/fish/completions/horcrux.fish
```

## Gentoo Ebuild Installation

> **Prebuilt packages:** set up the signed binhost first so nothing prebuilt is compiled: see [BINHOST.md](BINHOST.md) (https://binhost.errant.solutions/).

### Add to Local Overlay

```bash
# Create local overlay if it doesn't exist
sudo mkdir -p /var/db/repos/local/app-emulation/horcrux

# Copy ebuild
sudo cp deploy/gentoo/horcrux-0.1.0.ebuild /var/db/repos/local/app-emulation/horcrux/

# Generate manifest
cd /var/db/repos/local/app-emulation/horcrux
sudo ebuild horcrux-0.1.0.ebuild manifest
```

### Install via Portage

```bash
# Install with USE flags
sudo emerge -av app-emulation/horcrux

# Or with specific features
sudo USE="qemu lxc podman cluster" emerge -av app-emulation/horcrux
```

### USE Flags

| USE Flag | Description | Default |
|----------|-------------|---------|
| `qemu` | Enable QEMU/KVM support | Yes |
| `lxc` | Enable LXC container support | Yes |
| `podman` | Enable Podman support (preferred OCI runtime) | Yes |
| `docker` | Enable Docker support (secondary) | No |
| `cluster` | Enable clustering features | No |
| `backup` | Enable backup features | No |
| `gpu` | Enable GPU passthrough | No |

## Post-Installation Setup

### 1. Verify Installation

```bash
# Check service status
sudo systemctl status horcrux-api

# View logs
sudo journalctl -u horcrux-api -f

# Check version
horcrux --version
```

### 2. Access Web UI

Open your browser and navigate to:
```
https://localhost
```

You should see the Horcrux dashboard.

### 3. Logging in

There is no `admin` account and no generated password: Horcrux signs in the
**system users** of the host through PAM. Log in with a Linux user that is in
the `horcrux-admin` or `wheel` group (the installer creates the user you
typed during installation in both). Add more with
`useradd -m -G horcrux-admin alice && passwd alice`. In a cluster every node
checks its own users, so create the user on each node (or use SSSD/LDAP).
Details, roles by group and migration: [WEB-LOGIN-PAM.md](WEB-LOGIN-PAM.md).

Self-registration is off. Give further system users access by group, or grant roles on paths (see
[ACCESS_CONTROL.md](ACCESS_CONTROL.md)).

The API and UI are served over HTTPS from a node-local CA. Download it once
and trust it in your browser / tools:

```bash
curl -k https://localhost/api/tls/ca.pem -o horcrux-ca.pem
```

### 4. Login

```bash
# Login via CLI
horcrux auth login

# Or via API
curl --cacert horcrux-ca.pem -X POST https://localhost/api/auth/login \
  -H "Content-Type: application/json" \
  -d '{
    "username": "admin",
    "password": "<admin password>"
  }'
```

### 5. Verify KVM Support

```bash
# Check if KVM is available
ls -la /dev/kvm

# Check if user is in kvm group
groups horcrux | grep kvm

# Test QEMU
horcrux vm list
```

## Configuration

### Main Configuration File

Edit `/etc/horcrux/config.toml`. It holds startup settings only (listen port, data directories, database URL, TLS paths, log
files); every key is optional and `horcrux-api/config.example.toml` lists them all with their built-in values:

```toml
[server]
port = 443
http_redirect_port = 80
# extra_https_ports = [8006]   # optional: a historical port for existing API clients / cluster peers

[database]
url = "sqlite:///var/lib/horcrux/horcrux.db"
```

Run-time settings (logins, limits, logging level and so on) are not in the file; change them in the web UI or through the API.
A key in the file that the program does not read is ignored and named once in the log.

### Environment Variables

You can override config with environment variables:

```bash
export HORCRUX_CONFIG=/etc/horcrux/config.toml
export HORCRUX_DATABASE_URL=sqlite:///var/lib/horcrux/horcrux.db
export RUST_LOG=debug
```

### Firewall Configuration

```bash
# Allow HTTP/HTTPS
sudo iptables -A INPUT -p tcp --dport 443 -j ACCEPT
sudo iptables -A INPUT -p tcp --dport 80 -j ACCEPT   # HTTP: redirects to HTTPS only

# Allow Prometheus metrics
sudo iptables -A INPUT -p tcp --dport 9090 -j ACCEPT

# Save rules
sudo iptables-save > /etc/iptables/rules.v4
```

## Troubleshooting

### Service Won't Start

```bash
# Check logs
sudo journalctl -u horcrux-api -n 100

# Check configuration
horcrux config check

# Test manually
sudo -u horcrux /usr/bin/horcrux-api
```

### Permission Errors

```bash
# Fix ownership
sudo chown -R horcrux:horcrux /var/lib/horcrux
sudo chown -R horcrux:horcrux /var/log/horcrux

# Check group memberships
groups horcrux

# Add to kvm group
sudo usermod -a -G kvm horcrux
```

### Database Issues

```bash
# Verify database
sudo -u horcrux sqlite3 /var/lib/horcrux/horcrux.db ".schema"

# Rebuild database
sudo -u horcrux sqlite3 /var/lib/horcrux/horcrux.db < deploy/scripts/init-db.sql
```

### Web UI Not Loading

```bash
# Check if dist directory exists
ls -la /opt/horcrux/dist

# Rebuild UI
cd horcrux-api/horcrux-ui
trunk build --release

# Copy to install location
sudo cp -r dist /opt/horcrux/
```

### KVM Not Available

```bash
# Load KVM module
sudo modprobe kvm
sudo modprobe kvm_intel  # or kvm_amd

# Make permanent
echo "kvm" | sudo tee -a /etc/modules-load.d/kvm.conf
echo "kvm_intel" | sudo tee -a /etc/modules-load.d/kvm.conf

# Check CPU support
egrep -c '(vmx|svm)' /proc/cpuinfo
```

### Port Already in Use

```bash
# Check what's using ports 443 / 80 (or the ports you configured in Settings > Web listeners)
sudo netstat -tlnp | grep -E ':(443|80) '
sudo lsof -i :443

# Change port in config
sudo vim /etc/horcrux/config.toml
# [server]
# port = 8007

# Restart service
sudo systemctl restart horcrux-api
```

## Upgrading

### Manual Upgrade

```bash
# Stop services
sudo systemctl stop horcrux-api

# Backup database
sudo -u horcrux cp /var/lib/horcrux/horcrux.db /var/lib/horcrux/horcrux.db.backup

# Pull latest code
cd horcrux
git pull

# Rebuild
cargo build --release -p horcrux-api
cargo build --release -p horcrux-cli

# Install new binaries
sudo cp target/release/horcrux-api /usr/bin/
sudo cp target/release/horcrux /usr/bin/

# Restart services
sudo systemctl start horcrux-api
```

### Ebuild Upgrade

```bash
# Update overlay
cd /var/db/repos/local
git pull

# Upgrade
sudo emerge -uav app-emulation/horcrux
```

## Uninstallation

```bash
# Stop services
sudo systemctl stop horcrux-api horcrux-metrics
sudo systemctl disable horcrux-api horcrux-metrics

# Remove binaries
sudo rm /usr/bin/horcrux*

# Remove services
sudo rm /etc/systemd/system/horcrux*.service
sudo systemctl daemon-reload

# Remove data (WARNING: This deletes all VMs and data!)
sudo rm -rf /var/lib/horcrux
sudo rm -rf /var/log/horcrux
sudo rm -rf /etc/horcrux
sudo rm -rf /opt/horcrux

# Remove user
sudo userdel horcrux
sudo groupdel horcrux
```

## Next Steps

After installation:

1. **Read the documentation**: Check `/usr/share/doc/horcrux/` or `docs/` directory
2. **Create VMs**: See [CLI.md](CLI.md) for commands
3. **Configure networking**: See [NEW_FEATURES.md](NEW_FEATURES.md) for SDN setup
4. **Setup monitoring**: See [REALTIME_FEATURES.md](REALTIME_FEATURES.md) for monitoring
5. **Configure backups**: Setup automated backup policies
6. **Join the community**: Report issues, contribute, get support

## Getting Help

- **Documentation**: `/usr/share/doc/horcrux/` or `docs/` directory
- **Logs**: `journalctl -u horcrux-api -f`
- **CLI Help**: `horcrux --help`
- **API Docs**: https://localhost/api/docs
- **Issues**: https://github.com/CanuteTheGreat/horcrux/issues

---

**Made with ❤️ for the Gentoo community**

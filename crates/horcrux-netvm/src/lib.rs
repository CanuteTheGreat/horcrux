//! Occlumency net service VM (design section 3, docs/NETVM.md).
//!
//! The host owns no network card: every NIC is claimed by vfio-pci at boot (M1) and handed to ONE small service VM, the net VM, which
//! routes for the domains over software bridges. This crate is everything on the HOST side of that:
//!
//! * [`zones`]: one bridge per network zone, no address and no route on the host side, the net VM's ports.
//! * [`nft`]: the two nftables tables that keep a hostile net VM away from the host.
//! * [`supervisor`]: the restart policy (a pure state machine) and the runner that starts the net VM through the existing unprivileged,
//!   seccomp-confined QEMU launcher (`horcrux_vm::vm::isolation`), never as root.
//! * [`qemu`]: the net VM's QEMU command line.
//! * [`bundle`] + [`pgp`]: the update proxy. The net VM fetches binary packages (it is the only thing with a route to the internet) and uploads them
//!   over vsock; the HOST checks an OpenPGP signature over a manifest with a key pinned on the host and every file's SHA-256, before anything
//!   reaches the package spool. The net VM is untrusted transport.
//!
//! Nothing in here runs unless `/etc/horcrux/occlumency/netvm.toml` exists and says `enabled = true`.

pub mod bundle;
pub mod config;
pub mod image;
pub mod nft;
pub mod pgp;
pub mod qemu;
#[cfg(feature = "supervisor")]
pub mod real;
pub mod status;
pub mod supervisor;
pub mod vsock;
pub mod zones;

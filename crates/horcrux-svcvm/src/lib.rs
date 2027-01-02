//! Occlumency USB and audio service VMs (design section 3, docs/OCCLUMENCY-USB-AUDIO.md).
//!
//! The host runs no USB or sound driver: the USB controller and the HDA function are claimed by vfio-pci at boot (M1, `devices.list`) and handed to
//! two small service VMs. Everything in this crate is the HOST side of that and treats both VMs as untrusted:
//!
//! * [`usb`]: the device policy. A keyboard or pointer that was never seen is HELD until the owner approves it; storage goes only to the domain the
//!   owner chose, never to two at once; everything else is denied. The decision is the host's; the USB VM only reports and executes.
//! * [`proto`]: what the USB VM may say over vsock 4300 (size caps, field validation) and what the host may ask.
//! * [`audio`]: per-domain play/capture policy and the rules of the relay (one stream per domain, identity = the vsock CID the host gave the domain).
//! * [`store`]: the versioned state (`schema_version`) with an audit log, kept where a boot-environment rollback cannot lose it.
//! * [`qemu`] + [`config`]: the two VMs' command lines and `/etc/horcrux/occlumency/svcvm.toml`.
//! * [`real`] (feature `supervisor`): the daemon. It reuses the net VM crate's restart state machine ([`horcrux_netvm::supervisor::Loop`]).
//!
//! Nothing here runs unless `svcvm.toml` exists and enables a VM: a normal update installs files and changes nothing.

pub mod audio;
pub mod config;
pub mod forward;
pub mod fwdio;
pub mod fwdrun;
pub mod mic;
pub mod ops;
pub mod proto;
pub mod qemu;
#[cfg(feature = "supervisor")]
pub mod real;
pub mod relay;
pub mod store;
pub mod usb;

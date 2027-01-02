//! Host-side core of the Occlumency desktop (docs/design/occlumency-desktop.md).
//!
//! Everything here is pure: bytes in, decisions and pixels out. The process that owns the sockets, the
//! Wayland connection and the sandbox comes in a later slice and only calls this. The guest is hostile:
//! every length is capped before any allocation, and nothing the guest sends can reach a border pixel.
#![forbid(unsafe_code)]

pub mod compose;
pub mod limits;
pub mod proto;
pub mod title;

//! Occlumency inter-domain policy (docs/design/occlumency-and-patronus-vm.md section 6, without the Tor gateway).
//!
//! `parse` a declarative file, `compile` it against the host's domain list into nftables rules + a service table + a vsock
//! allow-list, `Store::apply` it atomically (the old policy stays when the new one is wrong), `Broker` decides the services
//! between domains, `AuditLog` records every decision. Nothing here runs unless the Occlumency role or a domain exists.
pub mod audit;
pub mod broker;
pub mod compile;
pub mod desktop;
pub mod devices;
pub mod diff;
pub mod model;
pub mod parse;
pub mod paths;
pub mod store;

pub use compile::{compile, Compiled};
pub use model::*;
pub use parse::parse;

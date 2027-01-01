//! horcrux-helper: the small root helper behind an unprivileged horcrux-api.
//!
//! See docs/HORCRUX-PRIVILEGES.md. Modules: `proto` (typed, bounded wire format, fuzzed), `policy` (root-owned allow list),
//! `paths` (path checks), `ops` (the named operations), `server` (socket, caller check), `client` (what the API uses).
pub mod client;
pub mod nas_policy;
pub mod ops;
pub mod paths;
pub mod policy;
pub mod proto;
pub mod server;

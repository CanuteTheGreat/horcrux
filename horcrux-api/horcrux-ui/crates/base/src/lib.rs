//! Web UI, bottom layer: the API client (`api`), shared components and helpers. No page lives here, so every other
//! UI crate depends on this one and this one on none of them. horcrux-ui re-exports these modules under their old paths.
pub mod api;
pub mod components;
pub mod features;
pub mod poll;
pub mod titles;
pub mod utils;
pub mod webauthn;
pub mod websocket;

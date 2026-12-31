//! Web UI, classic pages (the `pages` module). Depends on horcrux-ui-base only; the old `crate::api::..`, `crate::components::..` paths
//! keep working through the re-exports below, so the page code did not change when it moved here.
#![allow(unused_variables)]

pub use horcrux_ui_base::{api, components, features, poll, titles, utils, webauthn, websocket};
pub mod pages;

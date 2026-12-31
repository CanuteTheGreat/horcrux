//! Web UI, the v2 world (the `ui2` module). Depends on horcrux-ui-base and horcrux-ui-pages; the old `crate::pages::..` and
//! `crate::api::..` paths keep working through the re-exports below.
#![allow(unused_variables)]

pub use horcrux_ui_base::{api, components, features, poll, titles, utils, webauthn, websocket};
pub use horcrux_ui_pages::pages;
pub mod ui2;

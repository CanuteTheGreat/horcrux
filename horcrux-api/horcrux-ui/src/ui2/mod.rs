//! Horcrux UI v2: the redesign (mockup approved Dec 22 2026). Built on the shared design kit `ui-kit/kit.css`.
//!
//! * `world`: the `ui_v2` switch; the classic UI is untouched when it is off.
//! * `routes`: the route table, one line per lane; `links`: where the shell sends people (classic pages until a lane ports them).
//! * `live`: ONE shared poll that every component reads; `history`: stored series from the node.
//! * `components`: the kit in Leptos; `pages`: one directory per lane; `app`: the root.
pub mod actions;
pub mod app;
pub mod clock;
pub mod components;
pub mod fmt;
pub mod history;
pub mod icons;
pub mod keys;
pub mod links;
pub mod live;
pub mod pages;
pub mod prefs;
pub mod routes;
pub mod tasks;
pub mod theme;
pub mod ui;
pub mod world;

pub use app::App2;

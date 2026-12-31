//! Lane B: guests. The list of VMs and containers, the guest page (Summary, Hardware, Snapshots, Backup, Firewall, Options,
//! Tasks) and the global snapshot, clone, template and replication pages. Everything here reads the shared live store
//! (`use_live`) for the numbers that move, and the API for what a tab adds. Nothing is invented: a figure the API does not
//! give is not drawn.

pub mod backup;
pub mod common;
pub mod detail;
pub mod firewall;
pub mod globals;
pub mod hardware;
pub mod list;
pub mod options;
pub mod sandbox;
pub mod snapshots;
pub mod summary;
pub mod tasks;

use super::super::routes::Route;
use detail::Tab;
use leptos::*;

pub static ROUTES: &[Route] = &[
    Route::new("/vms", "Guests", || {
        view! { <list::GuestList/> }.into_view()
    }),
    Route::new("/vms/:id", "Guest", || {
        view! { <detail::GuestPage tab=Tab::Summary/> }.into_view()
    }),
    Route::new("/vms/:id/hardware", "Hardware", || {
        view! { <detail::GuestPage tab=Tab::Hardware/> }.into_view()
    }),
    Route::new("/vms/:id/snapshots", "Snapshots", || {
        view! { <detail::GuestPage tab=Tab::Snapshots/> }.into_view()
    }),
    Route::new("/vms/:id/backup", "Backup", || {
        view! { <detail::GuestPage tab=Tab::Backup/> }.into_view()
    }),
    Route::new("/vms/:id/firewall", "Firewall", || {
        view! { <detail::GuestPage tab=Tab::Firewall/> }.into_view()
    }),
    Route::new("/vms/:id/options", "Options", || {
        view! { <detail::GuestPage tab=Tab::Options/> }.into_view()
    }),
    Route::new("/vms/:id/tasks", "Tasks", || {
        view! { <detail::GuestPage tab=Tab::Tasks/> }.into_view()
    }),
    Route::new("/snapshots", "Snapshots", || {
        view! { <globals::AllSnapshots/> }.into_view()
    }),
    Route::new("/clones", "Clones", || {
        view! { <globals::Clones/> }.into_view()
    }),
    Route::new("/templates", "Templates", || {
        view! { <globals::Templates/> }.into_view()
    }),
    Route::new("/replication", "Replication", || {
        view! { <globals::Replication/> }.into_view()
    }),
];

//! Lane G. Run-time settings: the few values a person really changes (sign-in groups, root login, guest exec), kept in
//! the database with a default, a check, who changed them and when, and a way back. API: `/api/system/settings`.
//! Add further lane G pages as files here and routes to ROUTES; nothing outside this directory changes.
//!
//! `update_policy.rs` was written by horcrux-update-policy-20261223 before lane G started: System > Updates (the track and the
//! update policy, kept in the database, `/api/system/updates`). It is one file with one route; lane G takes it over like any
//! other page of this directory. The settings page links to it.

use super::super::routes::Route;
use leptos::*;

mod page;
mod update_policy;

pub static ROUTES: &[Route] = &[
    Route::new("/system/settings", "Settings", page::view),
    Route::new("/system/updates", "Updates", || {
        view! { <update_policy::UpdatePolicyPage/> }.into_view()
    }),
];

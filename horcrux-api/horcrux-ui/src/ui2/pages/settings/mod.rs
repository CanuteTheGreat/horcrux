//! Lane G. Owned by the lane that builds these pages (see lanes.md in the foundation run); the foundation only creates
//! this empty table. Add your routes to ROUTES, your pages as files in this directory, and nothing else outside it
//! except the single function in `ui2/links.rs` that points the shell at your first page.
//!
//! `update_policy.rs` was written by horcrux-update-policy-20261223 before lane G started: System > Updates (the track and the update
//! policy). It is one file with one route; lane G takes it over like any other page of this directory.

use super::super::routes::Route;
use leptos::*;

mod update_policy;

pub static ROUTES: &[Route] = &[Route::new("/system/updates", "Updates", || {
    view! { <update_policy::UpdatePolicyPage/> }.into_view()
})];

//! Lane A: overview, sign-in, error and empty pages, the component gallery.
pub mod gallery;
pub mod login;
pub mod overview;
pub mod status;

use super::super::routes::Route;
use leptos::*;

pub static ROUTES: &[Route] = &[
    Route::new("/", "Overview", || {
        view! { <overview::Overview/> }.into_view()
    }),
    Route::bare("/login", "Sign in", || {
        view! { <login::Login/> }.into_view()
    }),
    Route::new("/ui2/components", "Interface components", || {
        view! { <gallery::Gallery/> }.into_view()
    }),
    Route::new("/ui2/error", "This node does not answer", || {
        view! { <status::NodeAway/> }.into_view()
    }),
    Route::new("/ui2/empty", "Empty state", || {
        view! { <status::EmptyDemo/> }.into_view()
    }),
];

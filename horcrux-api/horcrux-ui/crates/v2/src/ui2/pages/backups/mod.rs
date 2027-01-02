//! Lane F: backups and updates. Pages: the backup overview (`/backup`), jobs, retention, verify, snapshots (with their
//! schedules and quotas), and Updates (`/system/packages`, which keeps its rail slot).

use super::super::routes::Route;
use leptos::*;

pub mod add;
pub mod common;
pub mod jobs;
pub mod offsite;
pub mod overview;
pub mod retention;
pub mod snapshots;
pub mod targets;
pub mod updates;
pub mod verify;

pub static ROUTES: &[Route] = &[
    Route::new("/backup", "Backups", || {
        view! { <overview::Overview/> }.into_view()
    }),
    Route::new("/backup/jobs", "Backup jobs", || {
        view! { <jobs::JobsPage/> }.into_view()
    }),
    Route::new("/backup/retention", "Backup retention", || {
        view! { <retention::Retention/> }.into_view()
    }),
    Route::new("/backup/verify", "Verify backups", || {
        view! { <verify::Verify/> }.into_view()
    }),
    Route::new("/backup/offsite", "Offsite copies", || {
        view! { <offsite::Offsite/> }.into_view()
    }),
    Route::new("/backup/snapshots", "Snapshots", || {
        view! { <snapshots::Snapshots/> }.into_view()
    }),
    Route::new("/system/packages", "Updates", || {
        view! { <updates::Updates/> }.into_view()
    }),
];

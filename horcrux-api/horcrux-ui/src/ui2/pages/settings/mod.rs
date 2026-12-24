//! Lane G. Run-time settings: the few values a person really changes (sign-in groups, root login, guest exec), kept in
//! the database with a default, a check, who changed them and when, and a way back. API: `/api/system/settings`.
//! Add further lane G pages as files here and routes to ROUTES; nothing outside this directory changes.

use super::super::routes::Route;

mod page;

pub static ROUTES: &[Route] = &[Route::new("/system/settings", "Settings", page::view)];

//! Lane G. Owned by the lane that builds these pages (see lanes.md in the foundation run); the foundation only creates
//! this empty table. Add your routes to ROUTES, your pages as files in this directory, and nothing else outside it
//! except the single function in `ui2/links.rs` that points the shell at your first page.

use super::super::routes::Route;

pub static ROUTES: &[Route] = &[];

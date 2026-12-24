//! Lane D: Storage. Pools (with their volumes and contents), disks and health, ISOs and images, shares / SAN / Ceph,
//! and resource pools. Every figure comes from the node's API; where the node cannot say something nothing is drawn.

mod ceph;
mod common;
mod disks;
mod isos;
mod pools;
mod rpools;
mod san;

use super::super::routes::Route;
use leptos::*;

pub static ROUTES: &[Route] = &[
    Route::new("/storage", "Storage", || {
        view! { <pools::PoolsPage/> }.into_view()
    }),
    Route::new("/storage/content", "Storage contents", || {
        view! { <pools::PoolsPage/> }.into_view()
    }),
    Route::new("/storage/disks", "Disks and health", || {
        view! { <disks::DisksPage/> }.into_view()
    }),
    Route::new("/storage/smart", "Disks and health", || {
        view! { <disks::DisksPage/> }.into_view()
    }),
    Route::new("/storage/isos", "ISOs and images", || {
        view! { <isos::IsosPage/> }.into_view()
    }),
    Route::new("/storage/san", "SAN", || {
        view! { <san::SanPage/> }.into_view()
    }),
    Route::new("/storage/san/new", "Add SAN storage", || {
        view! { <san::SanWizard/> }.into_view()
    }),
    Route::new("/storage/ceph", "Ceph", || {
        view! { <ceph::CephPage/> }.into_view()
    }),
    Route::new("/pools", "Resource pools", || {
        view! { <rpools::ResourcePoolsPage/> }.into_view()
    }),
];

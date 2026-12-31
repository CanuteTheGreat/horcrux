//! Lane C: the full-screen consoles, containers (list, detail with logs, terminal and console), the container runtime
//! pages (images, volumes, networks, stacks, events) and the create pages for VMs, gaming VMs and containers.
//! Routes are listed once, here. Nothing in this directory touches the classic world's console or websocket code;
//! WebSocket paths and the noVNC / Horcrux Console pages are the same as before.

use super::super::routes::Route;
use leptos::IntoView;

#[allow(clippy::module_inception)]
mod console;
mod containers;
mod create_ct;
mod create_vm;
mod gaming;
mod runtime;
mod shared;

pub static ROUTES: &[Route] = &[
    Route::bare("/vms/:id/console", "Console", || {
        leptos::view! { <console::VmConsolePage/> }.into_view()
    }),
    Route::bare("/containers/:id/console", "Console", || {
        leptos::view! { <console::CtConsolePage/> }.into_view()
    }),
    Route::new("/containers", "Containers", || {
        leptos::view! { <containers::ContainersPage/> }.into_view()
    }),
    Route::new("/containers/create", "Create a container", || {
        leptos::view! { <create_ct::CreateContainerPage/> }.into_view()
    }),
    Route::new("/containers/images", "Images", || {
        leptos::view! { <runtime::ImagesPage/> }.into_view()
    }),
    Route::new("/containers/volumes", "Volumes", || {
        leptos::view! { <runtime::VolumesPage/> }.into_view()
    }),
    Route::new("/containers/networks", "Container networks", || {
        leptos::view! { <runtime::NetworksPage/> }.into_view()
    }),
    Route::new("/containers/stacks", "Stacks", || {
        leptos::view! { <runtime::StacksPage/> }.into_view()
    }),
    Route::new("/containers/events", "Container events", || {
        leptos::view! { <runtime::EventsPage/> }.into_view()
    }),
    Route::new("/containers/:id", "Container", || {
        leptos::view! { <containers::ContainerPage tab="summary"/> }.into_view()
    }),
    Route::new("/containers/:id/logs", "Container logs", || {
        leptos::view! { <containers::ContainerPage tab="logs"/> }.into_view()
    }),
    Route::new("/containers/:id/exec", "Container terminal", || {
        leptos::view! { <containers::ContainerPage tab="terminal"/> }.into_view()
    }),
    Route::new("/vms/create", "Create a virtual machine", || {
        leptos::view! { <create_vm::CreateVmPage/> }.into_view()
    }),
    Route::new("/vms/gaming/new", "New gaming VM", || {
        leptos::view! { <gaming::GamingVmPage/> }.into_view()
    }),
];

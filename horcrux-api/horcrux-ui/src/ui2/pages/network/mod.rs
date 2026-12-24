//! Lane E: Network. One page per job an admin does here: bridges and VLANs, the firewall, DHCP and DNS, the management
//! address (with the pending bar and automatic roll-back), SDN, and container networks. Every figure comes from the node.
//! Host-network edits are staged, shown in the shared `PendingBar`, applied with a server-side revert timer and kept or
//! rolled back in the shared `RollbackDialog`.

pub mod bridges;
pub mod cni;
pub mod dhcp;
pub mod firewall;
pub mod management;
pub mod netapi;
pub mod sdn;
pub mod shared;

use super::super::routes::Route;
use leptos::*;

pub static ROUTES: &[Route] = &[
    Route::new("/network", "Network", || {
        view! { <bridges::Bridges/> }.into_view()
    }),
    Route::new("/network/bridges", "Bridges and VLANs", || {
        view! { <bridges::Bridges/> }.into_view()
    }),
    Route::new("/network/firewall-objects", "Firewall", || {
        view! { <firewall::Firewall/> }.into_view()
    }),
    Route::new("/network/management", "Management link", || {
        view! { <management::Management/> }.into_view()
    }),
    Route::new("/network/dhcp", "DHCP and DNS", || {
        view! { <dhcp::Dhcp/> }.into_view()
    }),
    Route::new("/network/sdn", "SDN", || view! { <sdn::Sdn/> }.into_view()),
    Route::new("/network/containers", "Container networks", || {
        view! { <cni::ContainerNets/> }.into_view()
    }),
];

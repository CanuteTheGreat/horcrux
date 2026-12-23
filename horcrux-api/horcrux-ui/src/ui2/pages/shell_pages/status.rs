//! Error and empty pages of the shell. `/ui2/error` is what a page shows when its data cannot be loaded; the shell shows the
//! same component inline. `/ui2/empty` is the empty-state pattern with its next action.

use super::super::super::components::{EmptyState, ErrorState, PageHead};
use super::super::super::{links, live::use_live};
use leptos::*;

#[component]
pub fn NodeAway() -> impl IntoView {
    let live = use_live();
    view! {
        <div class="page">
            <ErrorState title="This node does not answer"
                what="The browser could not reach the node, so nothing on this page is current."
                why="The node may be restarting, the network between you and it may be down, or the management address changed."
                next="Wait a minute and try again. If it stays down, open the node's console or check its power and cable."
                detail="GET /api/nodes/memory: Failed to fetch">
                <button class="btn pri" type="button" on:click=move |_| live.refresh()>"Try again"</button>
                <a class="btn" href="/">"Back to overview"</a>
            </ErrorState>
        </div>
    }
}

#[component]
pub fn EmptyDemo() -> impl IntoView {
    view! {
        <div class="page">
            <PageHead title="Empty state" sub="what a list shows when there is nothing in it yet".to_string()/>
            <EmptyState icon="vm" title="No virtual machines yet" text="A virtual machine is a whole computer that runs inside this node. Create one from an installer image, or import one from another system.">
                <a class="btn pri" href=links::create_vm() rel="external">"Create a virtual machine"</a>
                <a class="btn" href="/vms/import-libvirt" rel="external">"Import"</a>
            </EmptyState>
        </div>
    }
}

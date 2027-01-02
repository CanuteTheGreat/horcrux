//! The "add an offsite target" request, kept apart from the page so the create form (encryption and recovery key
//! options) is its own web control set in the feature inventory.

use crate::api::backup::{
    add_backup_target, list_backup_targets, update_backup_target, Target, TargetInput,
};
use crate::api::ApiError;
use leptos::*;

pub async fn add_target(input: &TargetInput) -> Result<Target, ApiError> {
    add_backup_target(input).await
}

pub async fn update_target(id: &str, input: &TargetInput) -> Result<Target, ApiError> {
    update_backup_target(id, input).await
}

pub async fn list_targets() -> Result<Vec<Target>, ApiError> {
    list_backup_targets().await
}

/// The three retention inputs of the target form (keep newest N, keep N days, object lock days, nightly verify sample). Empty = rule off.
#[component]
pub fn RetentionFields(
    keep_last: RwSignal<String>,
    keep_days: RwSignal<String>,
    lock_days: RwSignal<String>,
    sample_mb: RwSignal<String>,
) -> impl IntoView {
    let field = |id: &'static str, label: &'static str, ph: &'static str, sig: RwSignal<String>| {
        view! {
            <label for=id>{label}</label>
            <input id=id class="in" type="text" value="" placeholder=ph data-testid=id autocomplete="off"
                prop:value=move || sig.get() on:input=move |e| sig.set(event_target_value(&e))/>
        }
    };
    view! {
        {field("t-keep-last", "Keep the newest N backups", "empty = rule off (both empty = keep everything)", keep_last)}
        {field("t-keep-days", "Keep backups for N days", "empty = rule off; the newest backup is always kept", keep_days)}
        {field("t-lock-days", "Object lock: retain each object N days", "empty = off; the bucket needs object lock", lock_days)}
        <label for="t-sample">"Nightly verify: MiB to download and hash"</label>
        <input id="t-sample" class="in" type="text" value="256" placeholder="256; 0 = cheap check only" data-testid="t-sample" autocomplete="off"
            prop:value=move || sample_mb.get() on:input=move |e| sample_mb.set(event_target_value(&e))/>
    }
}

//! The "add an offsite target" request, kept apart from the page so the create form (encryption and recovery key
//! options) is its own web control set in the feature inventory.

use crate::api::backup::{
    add_backup_target, list_backup_targets, update_backup_target, Target, TargetInput,
};
use crate::api::ApiError;

pub async fn add_target(input: &TargetInput) -> Result<Target, ApiError> {
    add_backup_target(input).await
}

pub async fn update_target(id: &str, input: &TargetInput) -> Result<Target, ApiError> {
    update_backup_target(id, input).await
}

pub async fn list_targets() -> Result<Vec<Target>, ApiError> {
    list_backup_targets().await
}

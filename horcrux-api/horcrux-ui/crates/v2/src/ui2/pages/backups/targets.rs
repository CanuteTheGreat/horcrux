//! Requests on the offsite target collection (list, add, forget), kept apart from the page so the feature inventory
//! lists them as their own web controls next to the pull sources on the same page.

use crate::api::backup::{
    add_backup_target, delete_backup_target, list_backup_targets, Target, TargetInput,
};
use crate::api::ApiError;

pub async fn add_target(input: &TargetInput) -> Result<Target, ApiError> {
    add_backup_target(input).await
}

pub async fn list_targets() -> Result<Vec<Target>, ApiError> {
    list_backup_targets().await
}

pub async fn delete_target(id: &str) -> Result<(), ApiError> {
    delete_backup_target(id).await
}

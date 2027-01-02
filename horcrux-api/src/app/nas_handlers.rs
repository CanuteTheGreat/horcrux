//! NAS HTTP handlers (USE=nas), moved out of app/mod.rs.

use super::*;
#[cfg(any(feature = "ldap-server", feature = "ad", feature = "kerberos"))]
use crate::api::probes::{unprivileged_probe, Probe};
use crate::nas::auth::{AuthManager, NasGroup, NasUser};
use crate::nas::monitoring::{collect_metrics, get_nas_health};
#[cfg(feature = "iscsi-target")]
use crate::nas::services::iscsi::IscsiTargetManager;

use crate::nas::services::{get_service_status, manage_service, NasService, ServiceAction};
#[cfg(feature = "nfs-server")]
use crate::nas::shares::nfs::NfsServerManager;
#[cfg(feature = "smb")]
use crate::nas::shares::smb::SmbManager;
use crate::nas::storage::StorageManager;
use axum::extract::{Path, State};
use axum::Json;

// Health and metrics
pub async fn nas_health(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    match get_nas_health().await {
        Ok(health) => Ok(Json(serde_json::to_value(health).unwrap_or_default())),
        Err(e) => Err(ApiError::Internal(format!(
            "Failed to get NAS health: {}",
            e
        ))),
    }
}

pub async fn nas_metrics(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    match collect_metrics().await {
        Ok(metrics) => Ok(Json(serde_json::to_value(metrics).unwrap_or_default())),
        Err(e) => Err(ApiError::Internal(format!(
            "Failed to collect metrics: {}",
            e
        ))),
    }
}

// Share handlers
// Note: NasManager uses in-memory storage. In production, shares should be persisted to database.
// The actual protocol configurations (smb.conf, exports, etc.) are persisted by the protocol managers.
pub async fn nas_list_shares(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    // Query database for shares
    let shares = sqlx::query_as::<_, (String, String, String, String, bool, Option<String>, i64)>(
        "SELECT id, name, path, owner_user, enabled, description, created_at FROM nas_shares ORDER BY name"
    )
    .fetch_all(state.database.pool())
    .await
    .map_err(|e| ApiError::Internal(format!("Database error: {}", e)))?;

    let json_shares: Vec<serde_json::Value> = shares
        .iter()
        .map(|(id, name, path, owner, enabled, desc, created)| {
            serde_json::json!({
                "id": id,
                "name": name,
                "path": path,
                "owner_user": owner,
                "enabled": enabled,
                "description": desc,
                "created_at": created,
            })
        })
        .collect();
    Ok(Json(json_shares))
}
pub async fn nas_create_share(
    State(state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::BadRequest("Missing 'name' field".to_string()))?;
    let path = body
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::BadRequest("Missing 'path' field".to_string()))?;
    let description = body.get("description").and_then(|v| v.as_str());
    let owner = body
        .get("owner_user")
        .and_then(|v| v.as_str())
        .unwrap_or("root");

    let id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp();

    // Create directory if it doesn't exist
    if !std::path::Path::new(path).exists() {
        tokio::fs::create_dir_all(path)
            .await
            .map_err(|e| ApiError::Internal(format!("Failed to create share directory: {}", e)))?;
    }

    // Insert into database
    sqlx::query(
        "INSERT INTO nas_shares (id, name, path, owner_user, enabled, description, created_at, updated_at) VALUES (?, ?, ?, ?, 1, ?, ?, ?)"
    )
    .bind(&id)
    .bind(name)
    .bind(path)
    .bind(owner)
    .bind(description)
    .bind(now)
    .bind(now)
    .execute(state.database.pool())
    .await
    .map_err(|e| ApiError::Internal(format!("Failed to create share: {}", e)))?;

    Ok(Json(serde_json::json!({
        "id": id,
        "name": name,
        "path": path,
        "owner_user": owner,
        "enabled": true,
        "description": description,
        "created_at": now,
    })))
}
pub async fn nas_get_share(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let share = sqlx::query_as::<_, (String, String, String, String, bool, Option<String>, i64)>(
        "SELECT id, name, path, owner_user, enabled, description, created_at FROM nas_shares WHERE id = ? OR name = ?"
    )
    .bind(&id)
    .bind(&id)
    .fetch_optional(state.database.pool())
    .await
    .map_err(|e| ApiError::Internal(format!("Database error: {}", e)))?;

    match share {
        Some((id, name, path, owner, enabled, desc, created)) => Ok(Json(serde_json::json!({
            "id": id,
            "name": name,
            "path": path,
            "owner_user": owner,
            "enabled": enabled,
            "description": desc,
            "created_at": created,
        }))),
        None => Err(ApiError::NotFound("Share not found".to_string())),
    }
}
pub async fn nas_update_share(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let now = chrono::Utc::now().timestamp();

    // Get existing share
    let existing =
        sqlx::query_as::<_, (String,)>("SELECT id FROM nas_shares WHERE id = ? OR name = ?")
            .bind(&id)
            .bind(&id)
            .fetch_optional(state.database.pool())
            .await
            .map_err(|e| ApiError::Internal(format!("Database error: {}", e)))?;

    if existing.is_none() {
        return Err(ApiError::NotFound("Share not found".to_string()));
    }

    // Update fields that are present in body
    if let Some(name) = body.get("name").and_then(|v| v.as_str()) {
        sqlx::query("UPDATE nas_shares SET name = ?, updated_at = ? WHERE id = ?")
            .bind(name)
            .bind(now)
            .bind(&id)
            .execute(state.database.pool())
            .await
            .map_err(|e| ApiError::Internal(format!("Failed to update share: {}", e)))?;
    }
    if let Some(desc) = body.get("description").and_then(|v| v.as_str()) {
        sqlx::query("UPDATE nas_shares SET description = ?, updated_at = ? WHERE id = ?")
            .bind(desc)
            .bind(now)
            .bind(&id)
            .execute(state.database.pool())
            .await
            .map_err(|e| ApiError::Internal(format!("Failed to update share: {}", e)))?;
    }

    // Return updated share
    nas_get_share(State(state), Path(id)).await
}
pub async fn nas_delete_share(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    let result = sqlx::query("DELETE FROM nas_shares WHERE id = ? OR name = ?")
        .bind(&id)
        .bind(&id)
        .execute(state.database.pool())
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to delete share: {}", e)))?;

    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("Share not found".to_string()));
    }
    Ok(())
}
pub async fn nas_enable_share(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    let now = chrono::Utc::now().timestamp();
    let result =
        sqlx::query("UPDATE nas_shares SET enabled = 1, updated_at = ? WHERE id = ? OR name = ?")
            .bind(now)
            .bind(&id)
            .bind(&id)
            .execute(state.database.pool())
            .await
            .map_err(|e| ApiError::Internal(format!("Failed to enable share: {}", e)))?;

    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("Share not found".to_string()));
    }
    Ok(())
}
pub async fn nas_disable_share(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    let now = chrono::Utc::now().timestamp();
    let result =
        sqlx::query("UPDATE nas_shares SET enabled = 0, updated_at = ? WHERE id = ? OR name = ?")
            .bind(now)
            .bind(&id)
            .bind(&id)
            .execute(state.database.pool())
            .await
            .map_err(|e| ApiError::Internal(format!("Failed to disable share: {}", e)))?;

    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("Share not found".to_string()));
    }
    Ok(())
}

// User handlers
pub async fn nas_list_users(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let manager = AuthManager::new();
    match manager.list_system_users().await {
        Ok(users) => {
            let json_users: Vec<serde_json::Value> = users
                .iter()
                .map(|u| serde_json::to_value(u).unwrap_or_default())
                .collect();
            Ok(Json(json_users))
        }
        Err(e) => Err(ApiError::Internal(format!("Failed to list users: {}", e))),
    }
}
pub async fn nas_create_user(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let username = body
        .get("username")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::BadRequest("Missing 'username' field".to_string()))?;
    let manager = AuthManager::new();
    let uid = manager
        .next_uid()
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to get next UID: {}", e)))?;
    let primary_group = body
        .get("primary_group")
        .and_then(|v| v.as_str())
        .unwrap_or("users");
    let user = NasUser::new(
        uuid::Uuid::new_v4().to_string(),
        username.to_string(),
        uid,
        primary_group.to_string(),
    );
    manager
        .create_system_user(&user)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to create user: {}", e)))?;

    // Set password if provided
    if let Some(password) = body.get("password").and_then(|v| v.as_str()) {
        manager
            .set_password(&user, password)
            .await
            .map_err(|e| ApiError::Internal(format!("Failed to set password: {}", e)))?;
    }

    Ok(Json(serde_json::to_value(&user).unwrap_or_default()))
}
pub async fn nas_get_user(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let manager = AuthManager::new();
    match manager.get_system_user(&id).await {
        Ok(user) => Ok(Json(serde_json::to_value(user).unwrap_or_default())),
        Err(_) => Err(ApiError::NotFound("User not found".to_string())),
    }
}
pub async fn nas_update_user(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let manager = AuthManager::new();
    let existing = manager
        .get_system_user(&id)
        .await
        .map_err(|_| ApiError::NotFound("User not found".to_string()))?;

    let shell = body
        .get("shell")
        .and_then(|v| v.as_str())
        .unwrap_or(&existing.shell)
        .to_string();
    let home = body
        .get("home")
        .and_then(|v| v.as_str())
        .unwrap_or(&existing.home)
        .to_string();
    let full_name = body
        .get("full_name")
        .and_then(|v| v.as_str())
        .unwrap_or(&existing.full_name)
        .to_string();

    // Get group name from GID
    let primary_group = manager
        .get_system_group_by_gid(existing.gid)
        .await
        .map(|g| g.name)
        .unwrap_or_else(|_| format!("{}", existing.gid));

    let mut user = NasUser::new(
        id.clone(),
        existing.username.clone(),
        existing.uid,
        primary_group,
    );
    user.shell = Some(shell);
    user.home_directory = Some(home);
    user.full_name = Some(full_name);

    manager
        .update_system_user(&user)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to update user: {}", e)))?;

    Ok(Json(serde_json::to_value(&user).unwrap_or_default()))
}
pub async fn nas_delete_user(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    let manager = AuthManager::new();
    let user_info = manager
        .get_system_user(&id)
        .await
        .map_err(|_| ApiError::NotFound("User not found".to_string()))?;

    // Get group name from GID
    let primary_group = manager
        .get_system_group_by_gid(user_info.gid)
        .await
        .map(|g| g.name)
        .unwrap_or_else(|_| format!("{}", user_info.gid));

    let user = NasUser::new(id, user_info.username, user_info.uid, primary_group);
    manager
        .delete_system_user(&user)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to delete user: {}", e)))
}
pub async fn nas_set_user_password(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<(), ApiError> {
    let password = body
        .get("password")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::BadRequest("Missing 'password' field".to_string()))?;
    let manager = AuthManager::new();
    let user_info = manager
        .get_system_user(&id)
        .await
        .map_err(|_| ApiError::NotFound("User not found".to_string()))?;

    // Get group name from GID
    let primary_group = manager
        .get_system_group_by_gid(user_info.gid)
        .await
        .map(|g| g.name)
        .unwrap_or_else(|_| format!("{}", user_info.gid));

    let user = NasUser::new(id, user_info.username, user_info.uid, primary_group);
    manager
        .set_password(&user, password)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to set password: {}", e)))
}
pub async fn nas_enable_user(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    let manager = AuthManager::new();
    manager.get_system_user(&id).await.map_err(|_| {
        ApiError::NotFound(format!(
            "There is no user {id} on this node. Reload the user list and pick one that exists."
        ))
    })?;
    manager
        .enable_user(&id)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to enable user: {}", e)))
}
pub async fn nas_disable_user(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    let manager = AuthManager::new();
    manager.get_system_user(&id).await.map_err(|_| {
        ApiError::NotFound(format!(
            "There is no user {id} on this node. Reload the user list and pick one that exists."
        ))
    })?;
    manager
        .disable_user(&id)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to disable user: {}", e)))
}

// Group handlers
pub async fn nas_list_groups(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let manager = AuthManager::new();
    match manager.list_system_groups().await {
        Ok(groups) => {
            let json_groups: Vec<serde_json::Value> = groups
                .iter()
                .map(|g| serde_json::to_value(g).unwrap_or_default())
                .collect();
            Ok(Json(json_groups))
        }
        Err(e) => Err(ApiError::Internal(format!("Failed to list groups: {}", e))),
    }
}
pub async fn nas_create_group(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::BadRequest("Missing 'name' field".to_string()))?;
    let manager = AuthManager::new();
    let gid = manager
        .next_gid()
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to get next GID: {}", e)))?;
    let group = NasGroup::new(uuid::Uuid::new_v4().to_string(), name.to_string(), gid);
    manager
        .create_system_group(&group)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to create group: {}", e)))?;
    Ok(Json(serde_json::to_value(&group).unwrap_or_default()))
}
pub async fn nas_get_group(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let manager = AuthManager::new();
    match manager.get_system_group(&id).await {
        Ok(group) => Ok(Json(serde_json::to_value(group).unwrap_or_default())),
        Err(_) => Err(ApiError::NotFound("Group not found".to_string())),
    }
}
pub async fn nas_update_group(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(_body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    AuthManager::new()
        .get_system_group(&id)
        .await
        .map_err(|_| {
            ApiError::NotFound(format!(
            "There is no group {id} on this node. Reload the group list and pick one that exists."
        ))
        })?;
    // A group has only a name, a number and its members; the name and number are
    // referenced by file ownership, so they are not edited in place.
    Err(ApiError::BadRequest(
        "A group's name and number can't be changed. Add or remove its members instead, or create a new group and delete this one."
            .to_string(),
    ))
}
pub async fn nas_delete_group(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    let manager = AuthManager::new();
    let group_info = manager
        .get_system_group(&id)
        .await
        .map_err(|_| ApiError::NotFound("Group not found".to_string()))?;

    let group = NasGroup::new(id, group_info.name, group_info.gid);
    manager
        .delete_system_group(&group)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to delete group: {}", e)))
}
pub async fn nas_get_group_members(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let manager = AuthManager::new();
    let group_info = manager
        .get_system_group(&id)
        .await
        .map_err(|_| ApiError::NotFound("Group not found".to_string()))?;
    let members: Vec<serde_json::Value> = group_info
        .members
        .iter()
        .map(|m| serde_json::json!({"username": m}))
        .collect();
    Ok(Json(members))
}
pub async fn nas_add_group_member(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<(), ApiError> {
    let username = body
        .get("username")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::BadRequest("Missing 'username' field".to_string()))?;
    let manager = AuthManager::new();
    manager
        .add_user_to_group(username, &id)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to add user to group: {}", e)))
}
pub async fn nas_remove_group_member(
    State(_state): State<Arc<AppState>>,
    Path((group_id, user_id)): Path<(String, String)>,
) -> Result<(), ApiError> {
    let manager = AuthManager::new();
    let group = manager.get_system_group(&group_id).await.map_err(|_| {
        ApiError::NotFound(format!(
            "There is no group {group_id} on this node. Reload the group list and pick one that exists."
        ))
    })?;
    if !group.members.iter().any(|m| m == &user_id) {
        return Err(ApiError::NotFound(format!(
            "{user_id} is not a member of {group_id}. Reload the member list."
        )));
    }
    manager
        .remove_user_from_group(&user_id, &group_id)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to remove user from group: {}", e)))
}

// Pool handlers
#[cfg(feature = "nas-zfs")]
pub async fn nas_list_pools(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    crate::api::unavailable::zfs()?;
    let manager = StorageManager::new();
    match manager.list_zfs_pools().await {
        Ok(pools) => {
            let json_pools: Vec<serde_json::Value> = pools
                .iter()
                .map(|p| serde_json::to_value(p).unwrap_or_default())
                .collect();
            Ok(Json(json_pools))
        }
        Err(e) => Err(ApiError::Internal(format!("Failed to list pools: {}", e))),
    }
}
#[cfg(not(feature = "nas-zfs"))]
pub async fn nas_list_pools(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    Ok(Json(vec![]))
}
#[cfg(feature = "nas-zfs")]
pub async fn nas_create_pool(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use crate::nas::storage::RaidLevel;
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::BadRequest("Missing 'name' field".to_string()))?;
    let devices: Vec<String> = body
        .get("devices")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let raid_str = body
        .get("raid_level")
        .and_then(|v| v.as_str())
        .unwrap_or("stripe");
    let raid_level = match raid_str.to_lowercase().as_str() {
        "mirror" => RaidLevel::Mirror,
        "raidz1" | "raidz" => RaidLevel::RaidZ,
        "raidz2" => RaidLevel::RaidZ2,
        "raidz3" => RaidLevel::RaidZ3,
        _ => RaidLevel::Raid0,
    };
    let manager = StorageManager::new();
    match manager.create_zfs_pool(name, raid_level, &devices).await {
        Ok(pool) => Ok(Json(serde_json::to_value(pool).unwrap_or_default())),
        Err(e) => Err(ApiError::Internal(format!("Failed to create pool: {}", e))),
    }
}
#[cfg(not(feature = "nas-zfs"))]
pub async fn nas_create_pool(
    State(_state): State<Arc<AppState>>,
    Json(_body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Err(ApiError::Internal("ZFS feature not enabled".to_string()))
}
#[cfg(feature = "nas-zfs")]
pub async fn nas_get_pool(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    crate::api::unavailable::zfs()?;
    let manager = StorageManager::new();
    match manager.list_zfs_pools().await {
        Ok(pools) => {
            if let Some(pool) = pools.iter().find(|p| p.name == id || p.id == id) {
                Ok(Json(serde_json::to_value(pool).unwrap_or_default()))
            } else {
                Err(ApiError::NotFound("Pool not found".to_string()))
            }
        }
        Err(e) => Err(ApiError::Internal(format!("Failed to get pool: {}", e))),
    }
}
#[cfg(not(feature = "nas-zfs"))]
pub async fn nas_get_pool(
    State(_state): State<Arc<AppState>>,
    Path(_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Err(ApiError::NotFound("Pool not found".to_string()))
}
#[cfg(feature = "nas-zfs")]
pub async fn nas_delete_pool(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    crate::api::unavailable::zfs()?;
    let manager = StorageManager::new();
    manager
        .destroy_zfs_pool(&id)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to delete pool: {}", e)))
}
#[cfg(not(feature = "nas-zfs"))]
pub async fn nas_delete_pool(
    State(_state): State<Arc<AppState>>,
    Path(_id): Path<String>,
) -> Result<(), ApiError> {
    Err(ApiError::Internal("ZFS feature not enabled".to_string()))
}
#[cfg(feature = "nas-zfs")]
pub async fn nas_scrub_pool(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    crate::api::unavailable::zfs()?;
    let manager = StorageManager::new();
    manager
        .scrub_pool(&id)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to scrub pool: {}", e)))?;
    Ok(Json(
        serde_json::json!({"status": "scrub started", "pool": id}),
    ))
}
#[cfg(not(feature = "nas-zfs"))]
pub async fn nas_scrub_pool(
    State(_state): State<Arc<AppState>>,
    Path(_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Err(ApiError::Internal("ZFS feature not enabled".to_string()))
}
#[cfg(feature = "nas-zfs")]
pub async fn nas_get_pool_status(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    crate::api::unavailable::zfs()?;
    let manager = StorageManager::new();
    match manager.list_zfs_pools().await {
        Ok(pools) => {
            if let Some(pool) = pools.iter().find(|p| p.name == id || p.id == id) {
                Ok(Json(serde_json::json!({
                    "name": pool.name,
                    "health": format!("{:?}", pool.health),
                    "capacity": pool.total_bytes,
                    "used": pool.used_bytes,
                    "available": pool.available_bytes,
                })))
            } else {
                Err(ApiError::NotFound("Pool not found".to_string()))
            }
        }
        Err(e) => Err(ApiError::Internal(format!(
            "Failed to get pool status: {}",
            e
        ))),
    }
}
#[cfg(not(feature = "nas-zfs"))]
pub async fn nas_get_pool_status(
    State(_state): State<Arc<AppState>>,
    Path(_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Err(ApiError::Internal("ZFS feature not enabled".to_string()))
}

// Dataset handlers
pub async fn nas_list_datasets(
    State(_state): State<Arc<AppState>>,
    Path(pool_id): Path<String>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    crate::api::unavailable::zfs()?;
    let manager = StorageManager::new();
    match manager.list_datasets(&pool_id).await {
        Ok(datasets) => {
            let json_datasets: Vec<serde_json::Value> = datasets
                .iter()
                .map(|d| serde_json::to_value(d).unwrap_or_default())
                .collect();
            Ok(Json(json_datasets))
        }
        Err(e) => Err(ApiError::Internal(format!(
            "Failed to list datasets: {}",
            e
        ))),
    }
}
pub async fn nas_create_dataset(
    State(_state): State<Arc<AppState>>,
    Path(pool_id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::BadRequest("Missing 'name' field".to_string()))?;
    let manager = StorageManager::new();
    match manager.create_dataset(&pool_id, name).await {
        Ok(dataset) => Ok(Json(serde_json::to_value(dataset).unwrap_or_default())),
        Err(e) => Err(ApiError::Internal(format!(
            "Failed to create dataset: {}",
            e
        ))),
    }
}
pub async fn nas_get_dataset(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    crate::api::unavailable::zfs()?;
    // Extract pool from dataset name (pool/dataset format)
    let pool = id.split('/').next().unwrap_or(&id);
    let manager = StorageManager::new();
    match manager.list_datasets(pool).await {
        Ok(datasets) => {
            if let Some(dataset) = datasets.iter().find(|d| d.name == id || d.id == id) {
                Ok(Json(serde_json::to_value(dataset).unwrap_or_default()))
            } else {
                Err(ApiError::NotFound("Dataset not found".to_string()))
            }
        }
        Err(e) => Err(ApiError::Internal(format!("Failed to get dataset: {}", e))),
    }
}
pub async fn nas_update_dataset(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use crate::nas::storage::datasets;

    // Body is a flat map of ZFS property -> value, e.g. {"quota": "10G", "compression": "lz4"}
    let properties = body.as_object().ok_or_else(|| {
        ApiError::BadRequest("Expected a JSON object mapping property names to values".to_string())
    })?;

    if properties.is_empty() {
        return Err(ApiError::BadRequest(
            "No properties provided to update".to_string(),
        ));
    }

    for (property, value) in properties {
        let value_str = match value {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) => n.to_string(),
            serde_json::Value::Bool(b) => b.to_string(),
            _ => {
                return Err(ApiError::BadRequest(format!(
                    "Property '{}' must be a string, number, or boolean",
                    property
                )))
            }
        };
        datasets::set_property(&id, property, &value_str)
            .await
            .map_err(|e| {
                ApiError::Internal(format!(
                    "Failed to set property '{}' on dataset '{}': {}",
                    property, id, e
                ))
            })?;
    }

    Ok(Json(serde_json::json!({
        "dataset": id,
        "updated_properties": properties.keys().collect::<Vec<_>>(),
    })))
}
pub async fn nas_delete_dataset(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    crate::api::unavailable::zfs()?;
    use crate::nas::storage::datasets;
    datasets::destroy_dataset(&id)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to delete dataset: {}", e)))
}
pub async fn nas_set_dataset_quota(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<(), ApiError> {
    use crate::nas::storage::datasets;
    let quota_bytes = body
        .get("quota_bytes")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| ApiError::BadRequest("Missing 'quota_bytes' field".to_string()))?;
    datasets::set_quota(&id, quota_bytes)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to set quota: {}", e)))
}

// Snapshot handlers
pub async fn nas_list_snapshots(
    State(_state): State<Arc<AppState>>,
    Path(dataset_id): Path<String>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let manager = StorageManager::new();
    match manager.list_snapshots(&dataset_id).await {
        Ok(snapshots) => {
            let json_snapshots: Vec<serde_json::Value> = snapshots
                .iter()
                .map(|s| serde_json::to_value(s).unwrap_or_default())
                .collect();
            Ok(Json(json_snapshots))
        }
        Err(e) => Err(ApiError::Internal(format!(
            "Failed to list snapshots: {}",
            e
        ))),
    }
}
pub async fn nas_create_snapshot(
    State(_state): State<Arc<AppState>>,
    Path(dataset_id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::BadRequest("Missing 'name' field".to_string()))?;
    let manager = StorageManager::new();
    match manager.create_snapshot(&dataset_id, name).await {
        Ok(snapshot) => Ok(Json(serde_json::to_value(snapshot).unwrap_or_default())),
        Err(e) => Err(ApiError::Internal(format!(
            "Failed to create snapshot: {}",
            e
        ))),
    }
}
pub async fn nas_get_snapshot(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // Snapshot format: dataset@snapname
    let parts: Vec<&str> = id.split('@').collect();
    if parts.len() != 2 {
        return Err(ApiError::BadRequest(
            "Invalid snapshot format, expected 'dataset@snapshot'".to_string(),
        ));
    }
    let manager = StorageManager::new();
    match manager.list_snapshots(parts[0]).await {
        Ok(snapshots) => {
            if let Some(snap) = snapshots.iter().find(|s| s.name == id) {
                Ok(Json(serde_json::to_value(snap).unwrap_or_default()))
            } else {
                Err(ApiError::NotFound("Snapshot not found".to_string()))
            }
        }
        Err(e) => Err(ApiError::Internal(format!("Failed to get snapshot: {}", e))),
    }
}
pub async fn nas_delete_snapshot(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    crate::api::unavailable::zfs()?;
    use crate::nas::storage::snapshots;
    snapshots::delete_snapshot(&id)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to delete snapshot: {}", e)))
}
pub async fn nas_rollback_snapshot(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    crate::api::unavailable::zfs()?;
    use crate::nas::storage::snapshots;
    snapshots::rollback_snapshot(&id)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to rollback snapshot: {}", e)))?;
    Ok(Json(
        serde_json::json!({"status": "rolled back", "snapshot": id}),
    ))
}
pub async fn nas_clone_snapshot(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use crate::nas::storage::snapshots;
    let target = body
        .get("target")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::BadRequest("Missing 'target' field".to_string()))?;
    snapshots::clone_snapshot(&id, target)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to clone snapshot: {}", e)))?;
    Ok(Json(
        serde_json::json!({"status": "cloned", "source": id, "target": target}),
    ))
}

// Service handlers
pub async fn nas_list_services(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let mut services = Vec::new();
    for service in NasService::all() {
        if let Ok(status) = get_service_status(&service).await {
            services.push(serde_json::json!({
                "name": format!("{:?}", service),
                "running": status.running,
                "enabled": status.enabled,
                "last_error": status.last_error,
            }));
        }
    }
    Ok(Json(services))
}
pub async fn nas_get_service_status(
    State(_state): State<Arc<AppState>>,
    Path(service): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let nas_service = parse_service_name(&service)?;
    match get_service_status(&nas_service).await {
        Ok(status) => Ok(Json(serde_json::to_value(status).unwrap_or_default())),
        Err(e) => Err(ApiError::Internal(format!(
            "Failed to get service status: {}",
            e
        ))),
    }
}
pub async fn nas_start_service(
    State(_state): State<Arc<AppState>>,
    Path(service): Path<String>,
) -> Result<(), ApiError> {
    let nas_service = parse_service_name(&service)?;
    manage_service(&nas_service, ServiceAction::Start)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to start service: {}", e)))
}
pub async fn nas_stop_service(
    State(_state): State<Arc<AppState>>,
    Path(service): Path<String>,
) -> Result<(), ApiError> {
    let nas_service = parse_service_name(&service)?;
    manage_service(&nas_service, ServiceAction::Stop)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to stop service: {}", e)))
}
pub async fn nas_restart_service(
    State(_state): State<Arc<AppState>>,
    Path(service): Path<String>,
) -> Result<(), ApiError> {
    let nas_service = parse_service_name(&service)?;
    manage_service(&nas_service, ServiceAction::Restart)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to restart service: {}", e)))
}

fn parse_service_name(name: &str) -> Result<NasService, ApiError> {
    match name.to_lowercase().as_str() {
        "smb" | "samba" | "smbd" => Ok(NasService::Smbd),
        "nmbd" => Ok(NasService::Nmbd),
        "winbind" | "winbindd" => Ok(NasService::Winbindd),
        "nfs" | "nfsd" | "nfs-server" => Ok(NasService::NfsServer),
        "rpcbind" => Ok(NasService::Rpcbind),
        "mountd" => Ok(NasService::Mountd),
        "afp" | "netatalk" => Ok(NasService::Netatalk),
        "ftp" | "proftpd" => Ok(NasService::Proftpd),
        "ssh" | "sshd" | "sftp" => Ok(NasService::Sshd),
        "rsync" | "rsyncd" => Ok(NasService::Rsyncd),
        "minio" | "s3" => Err(ApiError::BadRequest(
            "The S3 gateway is managed on NAS > S3 Gateway (POST /api/nas/s3/start, /api/nas/s3/stop)"
                .to_string(),
        )),
        "target" | "tgt" | "tgtd" | "iscsi" => Ok(NasService::Target),
        _ => Err(ApiError::BadRequest(format!("Unknown service: {}", name))),
    }
}

// SMB handlers
pub async fn nas_get_smb_config(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Ok(Json(serde_json::json!({
        "config_path": "/etc/samba/smb.conf",
        "workgroup": "WORKGROUP",
    })))
}
#[cfg(feature = "smb")]
pub async fn nas_update_smb_config(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    crate::api::unavailable::tool("smbcontrol", "net-fs/samba")?;
    use crate::nas::shares::smb::SmbGlobalConfig;
    use std::collections::HashMap;

    let config = SmbGlobalConfig {
        workgroup: body
            .get("workgroup")
            .and_then(|v| v.as_str())
            .unwrap_or("WORKGROUP")
            .to_string(),
        server_string: body
            .get("server_string")
            .and_then(|v| v.as_str())
            .unwrap_or("Horcrux NAS")
            .to_string(),
        netbios_name: body
            .get("netbios_name")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        security: body
            .get("security")
            .and_then(|v| v.as_str())
            .unwrap_or("user")
            .to_string(),
        map_to_guest: body
            .get("map_to_guest")
            .and_then(|v| v.as_str())
            .unwrap_or("Bad User")
            .to_string(),
        log_level: body.get("log_level").and_then(|v| v.as_u64()).unwrap_or(1) as u8,
        fruit_enabled: body
            .get("fruit_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        spotlight_enabled: body
            .get("spotlight_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        min_protocol: body
            .get("min_protocol")
            .and_then(|v| v.as_str())
            .unwrap_or("SMB2")
            .to_string(),
        max_protocol: body
            .get("max_protocol")
            .and_then(|v| v.as_str())
            .unwrap_or("SMB3")
            .to_string(),
        local_master: body
            .get("local_master")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        domain_master: body
            .get("domain_master")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        wins_support: body
            .get("wins_support")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        extra_parameters: body
            .get("extra_parameters")
            .and_then(|v| v.as_object())
            .map(|obj| {
                obj.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_else(HashMap::new),
    };

    let mut manager = SmbManager::new();
    manager.set_global_config(config.clone());

    // Regenerate and reload config
    manager
        .reload()
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to reload SMB config: {}", e)))?;

    Ok(Json(serde_json::to_value(&config).unwrap_or_default()))
}
#[cfg(not(feature = "smb"))]
pub async fn nas_update_smb_config(
    State(_state): State<Arc<AppState>>,
    Json(_body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Err(ApiError::Internal("SMB feature not enabled".to_string()))
}
#[cfg(feature = "smb")]
pub async fn nas_list_smb_connections(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    crate::api::unavailable::tool("smbstatus", "net-fs/samba")?;
    let manager = SmbManager::new();
    match manager.get_connections().await {
        Ok(connections) => {
            let json_conns: Vec<serde_json::Value> = connections
                .iter()
                .map(|c| serde_json::to_value(c).unwrap_or_default())
                .collect();
            Ok(Json(json_conns))
        }
        Err(e) => Err(ApiError::Internal(format!(
            "Failed to get SMB connections: {}",
            e
        ))),
    }
}
#[cfg(not(feature = "smb"))]
pub async fn nas_list_smb_connections(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    Ok(Json(vec![]))
}
#[cfg(feature = "smb")]
pub async fn nas_disconnect_smb(
    State(_state): State<Arc<AppState>>,
    Path(conn_id): Path<String>,
) -> Result<(), ApiError> {
    // conn_id is the PID of the smbd process
    let pid: u32 = conn_id
        .parse()
        .map_err(|_| ApiError::BadRequest("Invalid connection ID (expected PID)".to_string()))?;

    let manager = SmbManager::new();
    manager
        .disconnect_session(pid)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to disconnect: {}", e)))
}
#[cfg(not(feature = "smb"))]
pub async fn nas_disconnect_smb(
    State(_state): State<Arc<AppState>>,
    Path(_conn_id): Path<String>,
) -> Result<(), ApiError> {
    Err(ApiError::Internal("SMB feature not enabled".to_string()))
}

// NFS handlers
pub async fn nas_get_nfs_config(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "nfs-server")]
    {
        let manager = NfsServerManager::new();
        match manager.get_stats().await {
            Ok(stats) => Ok(Json(serde_json::json!({
                "exports_path": "/etc/exports",
                "stats": serde_json::to_value(stats).unwrap_or_default(),
            }))),
            Err(_) => Ok(Json(serde_json::json!({
                "exports_path": "/etc/exports",
                "stats": null,
            }))),
        }
    }
    #[cfg(not(feature = "nfs-server"))]
    {
        Ok(Json(serde_json::json!({"enabled": false})))
    }
}
pub async fn nas_update_nfs_config(
    State(_state): State<Arc<AppState>>,
    Json(_body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "nfs-server")]
    crate::api::unavailable::tool("exportfs", "net-fs/nfs-utils")?;
    #[cfg(feature = "nfs-server")]
    {
        let manager = NfsServerManager::new();
        manager
            .refresh_exports()
            .await
            .map_err(|e| ApiError::Internal(format!("Failed to refresh exports: {}", e)))?;
        Ok(Json(serde_json::json!({"status": "updated"})))
    }
    #[cfg(not(feature = "nfs-server"))]
    {
        Err(ApiError::Internal(
            "NFS server feature not enabled".to_string(),
        ))
    }
}
pub async fn nas_list_nfs_clients(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    #[cfg(feature = "nfs-server")]
    {
        let manager = NfsServerManager::new();
        match manager.get_clients().await {
            Ok(clients) => {
                let json_clients: Vec<serde_json::Value> = clients
                    .iter()
                    .map(|c| serde_json::to_value(c).unwrap_or_default())
                    .collect();
                Ok(Json(json_clients))
            }
            Err(e) => Err(ApiError::Internal(format!(
                "Failed to list NFS clients: {}",
                e
            ))),
        }
    }
    #[cfg(not(feature = "nfs-server"))]
    {
        Ok(Json(vec![]))
    }
}

// iSCSI handlers
#[cfg(feature = "iscsi-target")]
pub async fn nas_list_iscsi_targets(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    crate::api::unavailable::iscsi_target()?;
    let manager = IscsiTargetManager::new();
    match manager.list_targets().await {
        Ok(targets) => {
            let json_targets: Vec<serde_json::Value> = targets
                .iter()
                .map(|t| serde_json::to_value(t).unwrap_or_default())
                .collect();
            Ok(Json(json_targets))
        }
        Err(e) => Err(ApiError::Internal(format!(
            "Failed to list iSCSI targets: {}",
            e
        ))),
    }
}
#[cfg(not(feature = "iscsi-target"))]
pub async fn nas_list_iscsi_targets(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    Ok(Json(vec![]))
}
#[cfg(feature = "iscsi-target")]
pub async fn nas_create_iscsi_target(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use crate::nas::services::iscsi::{IscsiAcl, IscsiLun, IscsiTarget, LunType};

    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::BadRequest("Missing 'name' field".to_string()))?;
    let alias = body
        .get("alias")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    crate::api::unavailable::iscsi_target()?;
    // Generate IQN from name
    let iqn = IscsiTargetManager::generate_iqn(name);
    IscsiTargetManager::validate_iqn(&iqn).map_err(|e| {
        ApiError::BadRequest(format!(
            "This name makes an invalid target name: {e}. Use letters, digits and dashes."
        ))
    })?;
    if IscsiTargetManager::new().get_target(&iqn).await.is_ok() {
        return Err(ApiError::Conflict(format!(
            "A target named {iqn} already exists. Pick another name, or delete that one first."
        )));
    }

    // Parse LUNs if provided
    let luns: Vec<IscsiLun> = if let Some(luns_arr) = body.get("luns").and_then(|v| v.as_array()) {
        luns_arr
            .iter()
            .filter_map(|l| {
                let path = l.get("path")?.as_str()?;
                let lun_id = l.get("lun_id").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let size_bytes = l.get("size_bytes").and_then(|v| v.as_u64()).unwrap_or(0);
                let read_only = l
                    .get("read_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let lun_type_str = l.get("type").and_then(|v| v.as_str()).unwrap_or("block");
                let lun_type = if lun_type_str == "file" {
                    LunType::File
                } else {
                    LunType::Block
                };
                Some(IscsiLun {
                    lun_id,
                    path: path.to_string(),
                    lun_type,
                    size_bytes,
                    read_only,
                    ..Default::default()
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    // Parse ACLs if provided
    let acls: Vec<IscsiAcl> = if let Some(acls_arr) = body.get("acls").and_then(|v| v.as_array()) {
        acls_arr
            .iter()
            .filter_map(|a| {
                let initiator_iqn = a.get("initiator_iqn")?.as_str()?;
                let allowed = a.get("allowed").and_then(|v| v.as_bool()).unwrap_or(true);
                Some(IscsiAcl {
                    initiator_iqn: initiator_iqn.to_string(),
                    allowed,
                    ..Default::default()
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    let target = IscsiTarget {
        iqn: iqn.clone(),
        alias,
        enabled: true,
        luns,
        acls,
        chap: None,
        created_at: chrono::Utc::now().timestamp(),
        ..Default::default()
    };

    let manager = IscsiTargetManager::new();
    manager
        .create_target(&target)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to create target: {}", e)))?;

    Ok(Json(serde_json::to_value(&target).unwrap_or_default()))
}
#[cfg(not(feature = "iscsi-target"))]
pub async fn nas_create_iscsi_target(
    State(_state): State<Arc<AppState>>,
    Json(_body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Err(iscsi_feature_off())
}
#[cfg(feature = "iscsi-target")]
pub async fn nas_get_iscsi_target(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let manager = IscsiTargetManager::new();
    match manager.get_target(&id).await {
        Ok(target) => Ok(Json(serde_json::to_value(target).unwrap_or_default())),
        Err(_) => Err(ApiError::NotFound("Target not found".to_string())),
    }
}
#[cfg(not(feature = "iscsi-target"))]
pub async fn nas_get_iscsi_target(
    State(_state): State<Arc<AppState>>,
    Path(_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Err(ApiError::NotFound("Target not found".to_string()))
}
#[cfg(feature = "iscsi-target")]
pub async fn nas_update_iscsi_target(
    State(_state): State<Arc<AppState>>,
    Path(iqn): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use crate::nas::services::iscsi::{ChapAuth, IscsiAcl, IscsiLun, IscsiTarget, LunType};

    let manager = IscsiTargetManager::new();

    // Verify target exists
    manager
        .get_target(&iqn)
        .await
        .map_err(|_| ApiError::NotFound("Target not found".to_string()))?;

    let alias = body
        .get("alias")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    // Parse LUNs if provided
    let luns: Vec<IscsiLun> = if let Some(luns_arr) = body.get("luns").and_then(|v| v.as_array()) {
        luns_arr
            .iter()
            .filter_map(|l| {
                let path = l.get("path")?.as_str()?;
                let lun_id = l.get("lun_id").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let size_bytes = l.get("size_bytes").and_then(|v| v.as_u64()).unwrap_or(0);
                let read_only = l
                    .get("read_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let lun_type_str = l.get("type").and_then(|v| v.as_str()).unwrap_or("block");
                let lun_type = if lun_type_str == "file" {
                    LunType::File
                } else {
                    LunType::Block
                };
                Some(IscsiLun {
                    lun_id,
                    path: path.to_string(),
                    lun_type,
                    size_bytes,
                    read_only,
                    ..Default::default()
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    // Parse ACLs if provided
    let acls: Vec<IscsiAcl> = if let Some(acls_arr) = body.get("acls").and_then(|v| v.as_array()) {
        acls_arr
            .iter()
            .filter_map(|a| {
                let initiator_iqn = a.get("initiator_iqn")?.as_str()?;
                let allowed = a.get("allowed").and_then(|v| v.as_bool()).unwrap_or(true);
                Some(IscsiAcl {
                    initiator_iqn: initiator_iqn.to_string(),
                    allowed,
                    ..Default::default()
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    // Parse CHAP if provided
    let chap: Option<ChapAuth> = if let Some(chap_obj) = body.get("chap") {
        let username = chap_obj.get("username").and_then(|v| v.as_str());
        let password = chap_obj.get("password").and_then(|v| v.as_str());
        match (username, password) {
            (Some(username), Some(password)) => Some(ChapAuth {
                username: username.to_string(),
                password: password.to_string(),
            }),
            _ => None,
        }
    } else {
        None
    };

    // Delete and recreate target (update by replacement)
    manager
        .delete_target(&iqn)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to delete target: {}", e)))?;

    let target = IscsiTarget {
        iqn: iqn.clone(),
        alias,
        enabled: true,
        luns,
        acls,
        chap,
        created_at: chrono::Utc::now().timestamp(),
        ..Default::default()
    };

    manager
        .create_target(&target)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to recreate target: {}", e)))?;

    Ok(Json(serde_json::to_value(&target).unwrap_or_default()))
}
#[cfg(not(feature = "iscsi-target"))]
pub async fn nas_update_iscsi_target(
    State(_state): State<Arc<AppState>>,
    Path(_id): Path<String>,
    Json(_body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Err(iscsi_feature_off())
}
#[cfg(feature = "iscsi-target")]
pub async fn nas_delete_iscsi_target(
    State(_state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    crate::api::unavailable::iscsi_target()?;
    let manager = IscsiTargetManager::new();
    iscsi_target_or_404(&manager, &id).await?;
    manager
        .delete_target(&id)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to delete target: {}", e)))
}
#[cfg(not(feature = "iscsi-target"))]
pub async fn nas_delete_iscsi_target(
    State(_state): State<Arc<AppState>>,
    Path(_id): Path<String>,
) -> Result<(), ApiError> {
    Err(iscsi_feature_off())
}
/// The node was built without the iSCSI target feature: 424 with what to do, not a 500.
#[cfg(not(feature = "iscsi-target"))]
fn iscsi_feature_off() -> ApiError {
    ApiError::NotAvailable {
        reason: "iscsi-feature-off",
        message: "This Horcrux build has no iSCSI target support.".into(),
        hint: "Install the Horcrux package built with the iscsi-target feature, then reload."
            .into(),
    }
}

/// The target with this IQN, or a 404 that says what to do.
#[cfg(feature = "iscsi-target")]
async fn iscsi_target_or_404(
    manager: &IscsiTargetManager,
    iqn: &str,
) -> Result<crate::nas::services::iscsi::IscsiTargetInfo, ApiError> {
    match manager.get_target(iqn).await {
        Ok(t) => Ok(t),
        Err(horcrux_common::Error::NotFound(_)) => Err(ApiError::NotFound(format!(
            "There is no iSCSI target {iqn}. Reload the list and pick one that exists."
        ))),
        Err(e) => Err(ApiError::Internal(format!(
            "Failed to read target {iqn}: {e}"
        ))),
    }
}

#[cfg(feature = "iscsi-target")]
pub async fn nas_list_iscsi_luns(
    State(_state): State<Arc<AppState>>,
    Path(target_id): Path<String>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    crate::api::unavailable::iscsi_target()?;
    let manager = IscsiTargetManager::new();
    let target = iscsi_target_or_404(&manager, &target_id).await?;
    Ok(Json(
        target
            .luns
            .iter()
            .map(|l| serde_json::to_value(l).unwrap_or_default())
            .collect(),
    ))
}
#[cfg(not(feature = "iscsi-target"))]
pub async fn nas_list_iscsi_luns(
    State(_state): State<Arc<AppState>>,
    Path(_target_id): Path<String>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    Ok(Json(vec![]))
}
#[cfg(feature = "iscsi-target")]
pub async fn nas_create_iscsi_lun(
    State(_state): State<Arc<AppState>>,
    Path(target_iqn): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use crate::nas::services::iscsi::{IscsiLun, LunType};

    crate::api::unavailable::iscsi_target()?;
    let path = body
        .get("path")
        .and_then(|v| v.as_str())
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| {
            ApiError::BadRequest(
                "Say what the LUN is stored on: send 'path' (a file or a block device)."
                    .to_string(),
            )
        })?;
    let lun_id = body.get("lun_id").and_then(|v| v.as_u64()).ok_or_else(|| {
        ApiError::BadRequest(
            "Give the LUN a number: send 'lun_id' (1 is the first free one).".to_string(),
        )
    })?;
    let lun_id = u32::try_from(lun_id).map_err(|_| {
        ApiError::BadRequest("'lun_id' is too large; use a small number such as 1.".to_string())
    })?;
    if lun_id == 0 {
        return Err(ApiError::BadRequest(
            "LUN 0 belongs to the target itself (its controller). Use 1 or higher.".to_string(),
        ));
    }
    if !std::path::Path::new(path).exists() {
        return Err(ApiError::BadRequest(format!(
            "The backing path {path} does not exist on this node. Create the file or volume first, then add the LUN."
        )));
    }
    let size_bytes = body.get("size_bytes").and_then(|v| v.as_u64()).unwrap_or(0);
    let read_only = body
        .get("read_only")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let lun_type_str = body.get("type").and_then(|v| v.as_str()).unwrap_or("block");
    let lun_type = if lun_type_str == "file" {
        LunType::File
    } else {
        LunType::Block
    };

    let manager = IscsiTargetManager::new();
    let target = iscsi_target_or_404(&manager, &target_iqn).await?;
    if target.luns.iter().any(|l| l.lun_id == lun_id) {
        return Err(ApiError::Conflict(format!(
            "Target {target_iqn} already has a LUN {lun_id}. Pick another number or remove that LUN first."
        )));
    }

    let lun = IscsiLun {
        lun_id,
        path: path.to_string(),
        lun_type,
        size_bytes,
        read_only,
        ..Default::default()
    };

    manager
        .add_lun(&target_iqn, &lun)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to add LUN: {}", e)))?;

    Ok(Json(serde_json::to_value(&lun).unwrap_or_default()))
}
#[cfg(not(feature = "iscsi-target"))]
pub async fn nas_create_iscsi_lun(
    State(_state): State<Arc<AppState>>,
    Path(_target_id): Path<String>,
    Json(_body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Err(iscsi_feature_off())
}
/// `DELETE /api/nas/iscsi/targets/:target_id/luns/:lun_id`
#[cfg(feature = "iscsi-target")]
pub async fn nas_delete_iscsi_lun(
    State(_state): State<Arc<AppState>>,
    Path((target_iqn, lun_id)): Path<(String, u32)>,
) -> Result<(), ApiError> {
    crate::api::unavailable::iscsi_target()?;
    let manager = IscsiTargetManager::new();
    let target = iscsi_target_or_404(&manager, &target_iqn).await?;
    if !target.luns.iter().any(|l| l.lun_id == lun_id) {
        return Err(ApiError::NotFound(format!(
            "Target {target_iqn} has no LUN {lun_id}. Reload the list to see its current LUNs."
        )));
    }
    manager
        .remove_lun(&target_iqn, lun_id)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to remove LUN: {}", e)))
}
#[cfg(not(feature = "iscsi-target"))]
pub async fn nas_delete_iscsi_lun(
    State(_state): State<Arc<AppState>>,
    Path((_target_id, _lun_id)): Path<(String, u32)>,
) -> Result<(), ApiError> {
    Err(iscsi_feature_off())
}
#[cfg(feature = "iscsi-target")]
pub async fn nas_list_iscsi_acls(
    State(_state): State<Arc<AppState>>,
    Path(target_id): Path<String>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    crate::api::unavailable::iscsi_target()?;
    let manager = IscsiTargetManager::new();
    let target = iscsi_target_or_404(&manager, &target_id).await?;
    Ok(Json(
        target
            .acls
            .iter()
            .map(|a| {
                serde_json::json!({
                    "target_iqn": target_id,
                    "initiator_pattern": a,
                    "allowed": true,
                })
            })
            .collect(),
    ))
}
#[cfg(not(feature = "iscsi-target"))]
pub async fn nas_list_iscsi_acls(
    State(_state): State<Arc<AppState>>,
    Path(_target_id): Path<String>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    Ok(Json(vec![]))
}
#[cfg(feature = "iscsi-target")]
pub async fn nas_create_iscsi_acl(
    State(_state): State<Arc<AppState>>,
    Path(target_iqn): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    crate::api::unavailable::iscsi_target()?;
    let initiator_pattern = body
        .get("initiator_pattern")
        .and_then(|v| v.as_str())
        .or_else(|| body.get("initiator_address").and_then(|v| v.as_str()))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            ApiError::BadRequest(
                "Say which initiator may connect: send 'initiator_pattern' (its IQN, an address, or ALL)."
                    .to_string(),
            )
        })?;

    let manager = IscsiTargetManager::new();
    let target = iscsi_target_or_404(&manager, &target_iqn).await?;
    if target.acls.iter().any(|a| a == initiator_pattern) {
        return Err(ApiError::Conflict(format!(
            "{initiator_pattern} is already allowed on {target_iqn}."
        )));
    }
    manager
        .set_acl(&target_iqn, initiator_pattern)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to set ACL: {}", e)))?;

    Ok(Json(serde_json::json!({
        "target_iqn": target_iqn,
        "initiator_pattern": initiator_pattern,
        "allowed": true,
    })))
}
#[cfg(not(feature = "iscsi-target"))]
pub async fn nas_create_iscsi_acl(
    State(_state): State<Arc<AppState>>,
    Path(_target_id): Path<String>,
    Json(_body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Err(iscsi_feature_off())
}
/// `DELETE /api/nas/iscsi/targets/:target_id/acls/:initiator` (`/` in an
/// initiator address such as 10.0.0.0/24 is sent as %2F)
#[cfg(feature = "iscsi-target")]
pub async fn nas_delete_iscsi_acl(
    State(_state): State<Arc<AppState>>,
    Path((target_iqn, initiator)): Path<(String, String)>,
) -> Result<(), ApiError> {
    crate::api::unavailable::iscsi_target()?;
    let manager = IscsiTargetManager::new();
    let target = iscsi_target_or_404(&manager, &target_iqn).await?;
    if !target.acls.iter().any(|a| a == &initiator) {
        return Err(ApiError::NotFound(format!(
            "{initiator} is not in the access list of {target_iqn}. Reload the list to see who is allowed."
        )));
    }
    manager
        .remove_acl(&target_iqn, &initiator)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to remove ACL: {}", e)))
}
#[cfg(not(feature = "iscsi-target"))]
pub async fn nas_delete_iscsi_acl(
    State(_state): State<Arc<AppState>>,
    Path((_target_id, _initiator)): Path<(String, String)>,
) -> Result<(), ApiError> {
    Err(iscsi_feature_off())
}

// Directory/Auth handlers
pub async fn nas_get_directory_config(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // Return configuration status for directory services
    Ok(Json(serde_json::json!({
        "ldap": {
            "enabled": cfg!(feature = "ldap-server"),
            "configured": false,
        },
        "active_directory": {
            "enabled": cfg!(feature = "ad"),
            "joined": false,
        },
        "kerberos": {
            "enabled": cfg!(feature = "kerberos"),
            "configured": false,
        }
    })))
}
pub async fn nas_update_directory_config(
    State(_state): State<Arc<AppState>>,
    Json(_body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // Directory configuration requires specific features
    #[cfg(any(feature = "ldap-server", feature = "ad"))]
    {
        // Would store config in database/file
        Ok(Json(serde_json::json!({"status": "updated"})))
    }
    #[cfg(not(any(feature = "ldap-server", feature = "ad")))]
    {
        Err(ApiError::Internal(
            "No directory service features enabled".to_string(),
        ))
    }
}
/// Turn the `server` / `port` of a "test LDAP connection" request into the
/// URI handed to `ldapsearch -H`. Accepts a bare host (`dc1`), `host:port`,
/// an IPv6 literal (bare or `[...]`), or a full `ldap://` / `ldaps://` URI;
/// an explicit port in `server` wins over the `port` field. Anything that
/// would make a different URI than the one the admin typed (path, query,
/// userinfo, whitespace) is rejected instead of silently passed through.
#[cfg(any(feature = "ldap-server", test))]
fn ldap_probe_uri(server: &str, port: Option<u64>) -> Result<String, String> {
    let server = server.trim();
    let (scheme, rest) = if let Some(r) = server.strip_prefix("ldaps://") {
        ("ldaps", r)
    } else if let Some(r) = server.strip_prefix("ldap://") {
        ("ldap", r)
    } else {
        ("ldap", server)
    };
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() {
        return Err("'server' is empty".into());
    }
    if rest
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || "/?#@,%\\".contains(c))
    {
        return Err(format!("'server' is not a host name or address: {rest:?}"));
    }
    let parse_port = |p: &str| -> Result<u16, String> {
        p.parse::<u16>()
            .ok()
            .filter(|p| *p != 0)
            .ok_or_else(|| format!("invalid port {p:?}"))
    };
    let (host, explicit_port) = if let Some(inner) = rest.strip_prefix('[') {
        // [v6] or [v6]:port
        let (addr, after) = inner
            .split_once(']')
            .ok_or_else(|| "unterminated '[' in 'server'".to_string())?;
        let port = match after {
            "" => None,
            a => Some(parse_port(
                a.strip_prefix(':')
                    .ok_or_else(|| format!("unexpected {a:?} after ']'"))?,
            )?),
        };
        (format!("[{addr}]"), port)
    } else if rest.matches(':').count() > 1 {
        (format!("[{rest}]"), None) // bare IPv6 literal
    } else if let Some((h, p)) = rest.split_once(':') {
        (h.to_string(), Some(parse_port(p)?))
    } else {
        (rest.to_string(), None)
    };
    if host.is_empty() || host == "[]" {
        return Err("'server' has no host".into());
    }
    let port = match (explicit_port, port) {
        (Some(p), _) => p,
        (None, Some(p)) => u16::try_from(p)
            .ok()
            .filter(|p| *p != 0)
            .ok_or_else(|| format!("invalid port {p}"))?,
        (None, None) if scheme == "ldaps" => 636,
        (None, None) => 389,
    };
    Ok(format!("{scheme}://{host}:{port}"))
}

pub async fn nas_test_ldap_connection(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "ldap-server")]
    {
        let server = body
            .get("server")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::BadRequest("Missing 'server' field".to_string()))?;
        // The port used to be read and then ignored: every test went to 389.
        let uri = ldap_probe_uri(server, body.get("port").and_then(|v| v.as_u64()))
            .map_err(ApiError::BadRequest)?;
        // ldapsearch's network timeout is infinite by default, so a
        // black-holed address held the HTTP request open forever.
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            unprivileged_probe(Probe::Ldap(&uri)),
        )
        .await;
        match output {
            Ok(Ok(out)) if out.status.success() => Ok(Json(serde_json::json!({
                "success": true, "uri": uri, "message": "Connection successful"
            }))),
            Ok(Ok(out)) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let detail = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                Ok(Json(serde_json::json!({
                    "success": false, "uri": uri,
                    "message": format!("Connection failed: {}", detail.trim())
                })))
            }
            Ok(Err(e)) => Ok(Json(serde_json::json!({
                "success": false, "uri": uri,
                "message": format!("Connection failed: could not run ldapsearch: {e}")
            }))),
            Err(_) => Ok(Json(serde_json::json!({
                "success": false, "uri": uri,
                "message": "Connection failed: timed out after 10s"
            }))),
        }
    }
    #[cfg(not(feature = "ldap-server"))]
    {
        let _ = body;
        Err(ApiError::Internal(
            "LDAP server feature not enabled".to_string(),
        ))
    }
}
/// One directory operation through the helper backend (in-process with the switch off, the daemon with it on).
#[cfg(feature = "ad")]
async fn directory_call(
    op: horcrux_helper::proto::Op,
    what: &str,
) -> Result<serde_json::Value, ApiError> {
    use horcrux_helper::proto::Code;
    match tokio::task::spawn_blocking(move || horcrux_helper::client::backend().call(op)).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) if e.code == Code::Refused => Err(ApiError::BadRequest(e.message)),
        Ok(Err(e)) => Err(ApiError::Internal(format!(
            "Failed to {what} domain: {}",
            e.message
        ))),
        Err(e) => Err(ApiError::Internal(format!("Failed to {what} domain: {e}"))),
    }
}
pub async fn nas_join_active_directory(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "ad")]
    {
        let domain = body
            .get("domain")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::BadRequest("Missing 'domain' field".to_string()))?;
        let admin_user = body
            .get("admin_user")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::BadRequest("Missing 'admin_user' field".to_string()))?;
        let password = body
            .get("password")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::BadRequest("Missing 'password' field".to_string()))?;
        // AD join: a typed helper operation (`net ads join`, the password on its standard input)
        use horcrux_helper::proto::{DirectoryDomain, DirectoryPassword, DirectoryUser, Op};
        let bad = |e: horcrux_helper::proto::ProtoError| ApiError::BadRequest(e.to_string());
        let op = Op::DirectoryJoin {
            domain: DirectoryDomain::new(domain).map_err(bad)?,
            admin_user: DirectoryUser::new(admin_user).map_err(bad)?,
            password: DirectoryPassword::new(password).map_err(bad)?,
            computer_ou: None,
            no_dns_updates: false,
        };
        let out = directory_call(op, "join").await?;
        if out["ok"] == true {
            Ok(Json(serde_json::json!({"success": true, "domain": domain})))
        } else {
            Err(ApiError::Internal(format!(
                "Failed to join domain: {}",
                out["stderr"].as_str().unwrap_or_default()
            )))
        }
    }
    #[cfg(not(feature = "ad"))]
    {
        let _ = body;
        Err(ApiError::Internal(
            "Active Directory integration not enabled".to_string(),
        ))
    }
}
pub async fn nas_leave_active_directory(
    State(_state): State<Arc<AppState>>,
) -> Result<(), ApiError> {
    #[cfg(feature = "ad")]
    crate::api::unavailable::tool("net", "net-fs/samba")?;
    #[cfg(feature = "ad")]
    {
        let out = directory_call(horcrux_helper::proto::Op::DirectoryLeave {}, "leave").await?;
        if out["ok"] == true {
            Ok(())
        } else {
            Err(ApiError::Internal(format!(
                "Failed to leave domain: {}",
                out["stderr"].as_str().unwrap_or_default()
            )))
        }
    }
    #[cfg(not(feature = "ad"))]
    {
        Err(ApiError::Internal(
            "Active Directory integration not enabled".to_string(),
        ))
    }
}
pub async fn nas_get_ad_status(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "ad")]
    {
        let output = unprivileged_probe(Probe::AdTest).await;
        match output {
            Ok(out) if out.status.success() => {
                // Get domain info
                let info_output = unprivileged_probe(Probe::AdInfo).await;
                let domain = info_output
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                    .unwrap_or_default();
                Ok(Json(serde_json::json!({
                    "joined": true,
                    "domain_info": domain,
                })))
            }
            _ => Ok(Json(serde_json::json!({"joined": false}))),
        }
    }
    #[cfg(not(feature = "ad"))]
    {
        Ok(Json(serde_json::json!({"joined": false, "enabled": false})))
    }
}

// ==========================================================================
// LDAP handlers
// ==========================================================================

pub async fn nas_get_ldap_status(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "ldap-server")]
    {
        Ok(Json(serde_json::json!({
            "enabled": true,
            "configured": false, // Would check actual config
            "server": null,
            "base_dn": null,
            "connection_status": "not_configured"
        })))
    }
    #[cfg(not(feature = "ldap-server"))]
    {
        Ok(Json(serde_json::json!({
            "enabled": false,
            "configured": false
        })))
    }
}

pub async fn nas_configure_ldap(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "ldap-server")]
    {
        let _uri = body
            .get("uri")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::BadRequest("Missing 'uri' field".to_string()))?;
        let _base_dn = body
            .get("base_dn")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::BadRequest("Missing 'base_dn' field".to_string()))?;
        // Would store LDAP configuration
        Ok(Json(serde_json::json!({"status": "configured"})))
    }
    #[cfg(not(feature = "ldap-server"))]
    {
        let _ = body;
        Err(ApiError::Internal("LDAP feature not enabled".to_string()))
    }
}

pub async fn nas_sync_ldap(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "ldap-server")]
    {
        // Would trigger LDAP sync
        Ok(Json(serde_json::json!({
            "status": "sync_started",
            "users_synced": 0,
            "groups_synced": 0
        })))
    }
    #[cfg(not(feature = "ldap-server"))]
    {
        Err(ApiError::Internal("LDAP feature not enabled".to_string()))
    }
}

pub async fn nas_search_ldap_users(
    State(_state): State<Arc<AppState>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    #[cfg(feature = "ldap-server")]
    {
        let _filter = params.get("filter").cloned().unwrap_or_default();
        // Would search LDAP for users
        Ok(Json(vec![]))
    }
    #[cfg(not(feature = "ldap-server"))]
    {
        let _ = params;
        Err(ApiError::Internal("LDAP feature not enabled".to_string()))
    }
}

pub async fn nas_search_ldap_groups(
    State(_state): State<Arc<AppState>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    #[cfg(feature = "ldap-server")]
    {
        let _filter = params.get("filter").cloned().unwrap_or_default();
        // Would search LDAP for groups
        Ok(Json(vec![]))
    }
    #[cfg(not(feature = "ldap-server"))]
    {
        let _ = params;
        Err(ApiError::Internal("LDAP feature not enabled".to_string()))
    }
}

// ==========================================================================
// Kerberos handlers
// ==========================================================================

pub async fn nas_get_kerberos_status(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "kerberos")]
    {
        let output = unprivileged_probe(Probe::Tickets).await;
        let has_tickets = output.map(|o| o.status.success()).unwrap_or(false);
        Ok(Json(serde_json::json!({
            "enabled": true,
            "configured": false, // Would check krb5.conf
            "has_valid_tickets": has_tickets
        })))
    }
    #[cfg(not(feature = "kerberos"))]
    {
        Ok(Json(serde_json::json!({
            "enabled": false,
            "configured": false
        })))
    }
}

pub async fn nas_configure_kerberos(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "kerberos")]
    {
        let _realm = body
            .get("realm")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::BadRequest("Missing 'realm' field".to_string()))?;
        let _kdc = body
            .get("kdc")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::BadRequest("Missing 'kdc' field".to_string()))?;
        // Would write /etc/krb5.conf
        Ok(Json(serde_json::json!({"status": "configured"})))
    }
    #[cfg(not(feature = "kerberos"))]
    {
        let _ = body;
        Err(ApiError::Internal(
            "Kerberos feature not enabled".to_string(),
        ))
    }
}

pub async fn nas_kerberos_kinit(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "kerberos")]
    {
        use tokio::process::Command;
        let principal = body
            .get("principal")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::BadRequest("Missing 'principal' field".to_string()))?;
        let keytab = body.get("keytab").and_then(|v| v.as_str());

        let output = if let Some(kt) = keytab {
            Command::new("kinit")
                .args(["-k", "-t", kt, principal])
                .output()
                .await
        } else {
            // Interactive kinit not supported via API
            return Err(ApiError::BadRequest(
                "Keytab required for non-interactive kinit".to_string(),
            ));
        };

        match output {
            Ok(out) if out.status.success() => Ok(Json(
                serde_json::json!({"status": "success", "principal": principal}),
            )),
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                Err(ApiError::Internal(format!("kinit failed: {}", stderr)))
            }
            Err(e) => Err(ApiError::Internal(format!("Failed to run kinit: {}", e))),
        }
    }
    #[cfg(not(feature = "kerberos"))]
    {
        let _ = body;
        Err(ApiError::Internal(
            "Kerberos feature not enabled".to_string(),
        ))
    }
}

pub async fn nas_kerberos_klist(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "kerberos")]
    {
        let output = unprivileged_probe(Probe::Tickets).await;
        match output {
            Ok(out) if out.status.success() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                Ok(Json(serde_json::json!({
                    "has_tickets": true,
                    "output": stdout
                })))
            }
            _ => Ok(Json(serde_json::json!({"has_tickets": false}))),
        }
    }
    #[cfg(not(feature = "kerberos"))]
    {
        Err(ApiError::Internal(
            "Kerberos feature not enabled".to_string(),
        ))
    }
}

pub async fn nas_kerberos_kdestroy(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "kerberos")]
    {
        // the API user's own ticket cache file, removed here (what kdestroy does for a FILE cache); klist names the cache when
        // neither $KRB5CCNAME nor the default file tells
        let listed = match unprivileged_probe(Probe::Tickets).await {
            Ok(out) => Some(String::from_utf8_lossy(&out.stdout).into_owned()),
            Err(_) => None,
        };
        let uid = nix::unistd::geteuid().as_raw();
        let env = std::env::var("KRB5CCNAME").ok();
        match ticket_cache_file(env.as_deref(), listed.as_deref(), uid)
            .map_err(TicketCacheError::Other)
            .and_then(|f| destroy_ticket_cache(&f, uid))
        {
            Ok(()) => Ok(Json(serde_json::json!({"status": "destroyed"}))),
            // nothing to destroy is the caller's state, not a failure of the server
            Err(TicketCacheError::Missing(p)) => Err(ApiError::NotFound(format!(
                "No credentials cache found ({p})"
            ))),
            Err(TicketCacheError::Other(e)) => {
                Err(ApiError::Internal(format!("kdestroy failed: {e}")))
            }
        }
    }
    #[cfg(not(feature = "kerberos"))]
    {
        Err(ApiError::Internal(
            "Kerberos feature not enabled".to_string(),
        ))
    }
}

/// The file of the API user's Kerberos ticket cache: `$KRB5CCNAME` (`FILE:path` or a bare path), else the cache `klist` names,
/// else `/tmp/krb5cc_UID`. Other cache types (KEYRING, KCM, DIR, MEMORY) are not files: they are refused, not guessed.
#[cfg(any(feature = "kerberos", test))]
fn ticket_cache_file(
    env: Option<&str>,
    klist: Option<&str>,
    uid: u32,
) -> Result<std::path::PathBuf, String> {
    let from_name = |name: &str| -> Result<std::path::PathBuf, String> {
        let name = name.trim();
        let path = match name.strip_prefix("FILE:") {
            Some(p) => p,
            None if name.starts_with(|c: char| c.is_ascii_uppercase())
                && name.split(':').next().is_some_and(|t| {
                    name.contains(':') && t.chars().all(|c| c.is_ascii_uppercase())
                }) =>
            {
                return Err(format!(
                    "the ticket cache {name} is not a file; destroy it with kdestroy"
                ))
            }
            None => name,
        };
        if !path.starts_with('/') || path.contains('\0') {
            return Err(format!(
                "the ticket cache {name:?} is not an absolute file name"
            ));
        }
        Ok(path.into())
    };
    if let Some(n) = env.filter(|n| !n.trim().is_empty()) {
        return from_name(n);
    }
    let named = klist.and_then(|t| {
        t.lines()
            .find_map(|l| l.trim().strip_prefix("Ticket cache:").map(str::to_owned))
    });
    match named {
        Some(n) => from_name(&n),
        None => Ok(format!("/tmp/krb5cc_{uid}").into()),
    }
}

/// Overwrite with zeros, then unlink, as kdestroy does for a FILE cache. Only a regular file of this user, never through a symlink.
#[cfg(any(feature = "kerberos", test))]
#[derive(Debug, PartialEq)]
enum TicketCacheError {
    /// The cache file does not exist (the path).
    Missing(String),
    Other(String),
}

#[cfg(any(feature = "kerberos", test))]
fn destroy_ticket_cache(path: &std::path::Path, uid: u32) -> Result<(), TicketCacheError> {
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let md = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(TicketCacheError::Missing(path.display().to_string()))
        }
        Err(e) => return Err(TicketCacheError::Other(format!("{}: {e}", path.display()))),
    };
    if !md.is_file() || md.uid() != uid {
        return Err(TicketCacheError::Other(format!(
            "{} is not a ticket cache file of this user",
            path.display()
        )));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path)
    {
        let zeros = [0u8; 4096];
        let mut left = md.len();
        while left > 0 {
            let n = left.min(zeros.len() as u64) as usize;
            if f.write_all(&zeros[..n]).is_err() {
                break;
            }
            left -= n as u64;
        }
        let _ = f.sync_all();
    }
    std::fs::remove_file(path)
        .map_err(|e| TicketCacheError::Other(format!("{}: {e}", path.display())))
}

pub async fn nas_list_kerberos_keytabs(
    State(_state): State<Arc<AppState>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "kerberos")]
    crate::api::unavailable::tool("klist", "app-crypt/mit-krb5")?;
    #[cfg(feature = "kerberos")]
    {
        let keytab = params
            .get("keytab")
            .cloned()
            .unwrap_or_else(|| "/etc/krb5.keytab".to_string());
        let output = unprivileged_probe(Probe::Keytab(&keytab)).await;
        match output {
            Ok(out) if out.status.success() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                Ok(Json(serde_json::json!({
                    "keytab": keytab,
                    "entries": stdout
                })))
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                Err(ApiError::Internal(format!("klist -k failed: {}", stderr)))
            }
            Err(e) => Err(ApiError::Internal(format!("Failed to run klist: {}", e))),
        }
    }
    #[cfg(not(feature = "kerberos"))]
    {
        let _ = params;
        Err(ApiError::Internal(
            "Kerberos feature not enabled".to_string(),
        ))
    }
}

pub async fn nas_create_kerberos_keytab(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "kerberos")]
    {
        let _principal = body
            .get("principal")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::BadRequest("Missing 'principal' field".to_string()))?;
        let _keytab = body
            .get("keytab")
            .and_then(|v| v.as_str())
            .unwrap_or("/etc/krb5.keytab");
        // Would use ktutil to create keytab entry
        Ok(Json(serde_json::json!({"status": "created"})))
    }
    #[cfg(not(feature = "kerberos"))]
    {
        let _ = body;
        Err(ApiError::Internal(
            "Kerberos feature not enabled".to_string(),
        ))
    }
}

// ==========================================================================
// Additional Active Directory handlers
// ==========================================================================

pub async fn nas_list_ad_users(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    #[cfg(feature = "ad")]
    {
        let output = unprivileged_probe(Probe::Users).await;
        match output {
            Ok(out) if out.status.success() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let users: Vec<serde_json::Value> = stdout
                    .lines()
                    .map(|u| serde_json::json!({"username": u}))
                    .collect();
                Ok(Json(users))
            }
            _ => Ok(Json(vec![])),
        }
    }
    #[cfg(not(feature = "ad"))]
    {
        Err(ApiError::Internal(
            "Active Directory feature not enabled".to_string(),
        ))
    }
}

pub async fn nas_list_ad_groups(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    #[cfg(feature = "ad")]
    {
        let output = unprivileged_probe(Probe::Groups).await;
        match output {
            Ok(out) if out.status.success() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let groups: Vec<serde_json::Value> = stdout
                    .lines()
                    .map(|g| serde_json::json!({"groupname": g}))
                    .collect();
                Ok(Json(groups))
            }
            _ => Ok(Json(vec![])),
        }
    }
    #[cfg(not(feature = "ad"))]
    {
        Err(ApiError::Internal(
            "Active Directory feature not enabled".to_string(),
        ))
    }
}

pub async fn nas_get_user_ad_groups(
    State(_state): State<Arc<AppState>>,
    Path(username): Path<String>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    #[cfg(feature = "ad")]
    {
        let output = unprivileged_probe(Probe::Identity(&username)).await;
        match output {
            Ok(out) if out.status.success() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                Ok(Json(vec![serde_json::json!({
                    "username": username,
                    "groups_info": stdout
                })]))
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                Err(ApiError::NotFound(format!("User not found: {}", stderr)))
            }
            Err(e) => Err(ApiError::Internal(format!(
                "Failed to get user groups: {}",
                e
            ))),
        }
    }
    #[cfg(not(feature = "ad"))]
    {
        let _ = username;
        Err(ApiError::Internal(
            "Active Directory feature not enabled".to_string(),
        ))
    }
}

pub async fn nas_test_ad_trust(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "ad")]
    {
        let output = unprivileged_probe(Probe::Trust).await;
        match output {
            Ok(out) if out.status.success() => Ok(Json(serde_json::json!({"trust_valid": true}))),
            _ => Ok(Json(serde_json::json!({"trust_valid": false}))),
        }
    }
    #[cfg(not(feature = "ad"))]
    {
        Err(ApiError::Internal(
            "Active Directory feature not enabled".to_string(),
        ))
    }
}

pub async fn nas_ping_ad_dc(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "ad")]
    {
        let output = unprivileged_probe(Probe::Ping).await;
        match output {
            Ok(out) if out.status.success() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                Ok(Json(serde_json::json!({
                    "dc_reachable": true,
                    "response": stdout
                })))
            }
            _ => Ok(Json(serde_json::json!({"dc_reachable": false}))),
        }
    }
    #[cfg(not(feature = "ad"))]
    {
        Err(ApiError::Internal(
            "Active Directory feature not enabled".to_string(),
        ))
    }
}

pub async fn nas_verify_ad_prereqs(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "ad")]
    {
        let domain = body
            .get("domain")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::BadRequest("Missing 'domain' field".to_string()))?;

        // Check DNS resolution
        let dns_check = unprivileged_probe(Probe::Dns(domain)).await;
        let dns_ok = dns_check.map(|o| o.status.success()).unwrap_or(false);

        // Check if required packages are installed
        let samba_check = unprivileged_probe(Probe::SambaInstalled).await;
        let samba_ok = samba_check.map(|o| o.status.success()).unwrap_or(false);

        Ok(Json(serde_json::json!({
            "domain": domain,
            "dns_resolution": dns_ok,
            "samba_installed": samba_ok,
            "ready": dns_ok && samba_ok
        })))
    }
    #[cfg(not(feature = "ad"))]
    {
        let _ = body;
        Err(ApiError::Internal(
            "Active Directory feature not enabled".to_string(),
        ))
    }
}

// ==========================================================================
// FTP handlers
// ==========================================================================

pub async fn nas_get_ftp_config(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "ftp")]
    {
        use crate::nas::shares::ftp::FtpManager;
        let manager = FtpManager::new();
        Ok(Json(serde_json::json!({
            "enabled": true,
            "config_path": "/etc/proftpd/proftpd.conf",
            "config": serde_json::to_value(manager.config()).unwrap_or_default(),
        })))
    }
    #[cfg(not(feature = "ftp"))]
    {
        Ok(Json(serde_json::json!({"enabled": false})))
    }
}

#[cfg(feature = "ftp")]
pub async fn nas_update_ftp_config(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use crate::nas::shares::ftp::{FtpGlobalConfig, FtpManager};
    use std::collections::HashMap;

    let config = FtpGlobalConfig {
        server_name: body
            .get("server_name")
            .and_then(|v| v.as_str())
            .unwrap_or("Horcrux FTP Server")
            .to_string(),
        port: body.get("port").and_then(|v| v.as_u64()).unwrap_or(21) as u16,
        passive_port_range: body
            .get("passive_port_range")
            .and_then(|v| v.as_str())
            .map(|s| {
                let parts: Vec<&str> = s.split('-').collect();
                if parts.len() == 2 {
                    (
                        parts[0].parse().unwrap_or(49152),
                        parts[1].parse().unwrap_or(65534),
                    )
                } else {
                    (49152, 65534)
                }
            })
            .unwrap_or((49152, 65534)),
        max_clients: body
            .get("max_clients")
            .and_then(|v| v.as_u64())
            .unwrap_or(100) as u32,
        max_clients_per_host: body
            .get("max_clients_per_host")
            .and_then(|v| v.as_u64())
            .unwrap_or(10) as u32,
        timeout_idle: body
            .get("timeout_idle")
            .and_then(|v| v.as_u64())
            .unwrap_or(600) as u32,
        timeout_login: body
            .get("timeout_login")
            .and_then(|v| v.as_u64())
            .unwrap_or(300) as u32,
        timeout_no_transfer: body
            .get("timeout_no_transfer")
            .and_then(|v| v.as_u64())
            .unwrap_or(900) as u32,
        allow_anonymous: body
            .get("allow_anonymous")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        anonymous_root: body
            .get("anonymous_root")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        tls_enabled: body
            .get("tls_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        tls_cert_file: body
            .get("tls_cert_file")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        tls_key_file: body
            .get("tls_key_file")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        tls_required: body
            .get("tls_required")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        chroot_local_users: body
            .get("chroot_local_users")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        require_valid_shell: body
            .get("require_valid_shell")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        use_sendfile: body
            .get("use_sendfile")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        extra_parameters: body
            .get("extra_parameters")
            .and_then(|v| v.as_object())
            .map(|obj| {
                obj.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_else(HashMap::new),
    };

    let mut manager = FtpManager::new();
    manager.set_global_config(config.clone());
    manager
        .reload()
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to reload FTP config: {}", e)))?;

    Ok(Json(serde_json::to_value(&config).unwrap_or_default()))
}

#[cfg(not(feature = "ftp"))]
pub async fn nas_update_ftp_config(
    State(_state): State<Arc<AppState>>,
    Json(_body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Err(ApiError::Internal("FTP feature not enabled".to_string()))
}

#[cfg(feature = "ftp")]
pub async fn nas_list_ftp_connections(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    crate::api::unavailable::tool("ftpwho", "net-ftp/proftpd")?;
    use crate::nas::shares::ftp::FtpManager;
    let manager = FtpManager::new();
    match manager.get_connections().await {
        Ok(connections) => {
            let json_conns: Vec<serde_json::Value> = connections
                .iter()
                .map(|c| serde_json::to_value(c).unwrap_or_default())
                .collect();
            Ok(Json(json_conns))
        }
        Err(e) => Err(ApiError::Internal(format!(
            "Failed to get FTP connections: {}",
            e
        ))),
    }
}

#[cfg(not(feature = "ftp"))]
pub async fn nas_list_ftp_connections(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    Ok(Json(vec![]))
}

#[cfg(feature = "ftp")]
pub async fn nas_disconnect_ftp(
    State(_state): State<Arc<AppState>>,
    Path(conn_id): Path<String>,
) -> Result<(), ApiError> {
    use crate::nas::shares::ftp::FtpManager;
    let pid: u32 = conn_id
        .parse()
        .map_err(|_| ApiError::BadRequest("Invalid connection ID (expected PID)".to_string()))?;

    let manager = FtpManager::new();
    manager
        .disconnect_session(pid)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to disconnect FTP session: {}", e)))
}

#[cfg(not(feature = "ftp"))]
pub async fn nas_disconnect_ftp(
    State(_state): State<Arc<AppState>>,
    Path(_conn_id): Path<String>,
) -> Result<(), ApiError> {
    Err(ApiError::Internal("FTP feature not enabled".to_string()))
}

// ==========================================================================
// WebDAV handlers
// ==========================================================================

pub async fn nas_get_webdav_config(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "webdav")]
    {
        use crate::nas::shares::webdav::WebdavManager;
        let manager = WebdavManager::new();
        Ok(Json(serde_json::json!({
            "enabled": true,
            "config_path": "/etc/nginx/sites-available/webdav.conf",
            "config": serde_json::to_value(manager.config()).unwrap_or_default(),
        })))
    }
    #[cfg(not(feature = "webdav"))]
    {
        Ok(Json(serde_json::json!({"enabled": false})))
    }
}

#[cfg(feature = "webdav")]
pub async fn nas_update_webdav_config(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    crate::api::unavailable::tool("nginx", "www-servers/nginx")?;
    use crate::nas::shares::webdav::{WebdavGlobalConfig, WebdavManager};

    let config = WebdavGlobalConfig {
        listen_port: body
            .get("listen_port")
            .and_then(|v| v.as_u64())
            .unwrap_or(8080) as u16,
        ssl_enabled: body
            .get("ssl_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        ssl_port: body
            .get("ssl_port")
            .and_then(|v| v.as_u64())
            .unwrap_or(8443) as u16,
        ssl_certificate: body
            .get("ssl_certificate")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        ssl_certificate_key: body
            .get("ssl_certificate_key")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        auth_type: body
            .get("auth_type")
            .and_then(|v| v.as_str())
            .map(|s| match s.to_lowercase().as_str() {
                "digest" => crate::nas::shares::webdav::WebdavAuthType::Digest,
                "none" => crate::nas::shares::webdav::WebdavAuthType::None,
                _ => crate::nas::shares::webdav::WebdavAuthType::Basic,
            })
            .unwrap_or(crate::nas::shares::webdav::WebdavAuthType::Basic),
        realm: body
            .get("realm")
            .and_then(|v| v.as_str())
            .unwrap_or("WebDAV")
            .to_string(),
        client_body_temp_path: body
            .get("client_body_temp_path")
            .and_then(|v| v.as_str())
            .unwrap_or("/var/lib/nginx/webdav")
            .to_string(),
        client_max_body_size: body
            .get("client_max_body_size")
            .and_then(|v| v.as_str())
            .unwrap_or("10G")
            .to_string(),
    };

    let mut manager = WebdavManager::new();
    manager.set_global_config(config.clone());
    manager
        .reload()
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to reload WebDAV config: {}", e)))?;

    Ok(Json(serde_json::to_value(&config).unwrap_or_default()))
}

#[cfg(not(feature = "webdav"))]
pub async fn nas_update_webdav_config(
    State(_state): State<Arc<AppState>>,
    Json(_body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Err(ApiError::Internal("WebDAV feature not enabled".to_string()))
}

pub async fn nas_list_webdav_connections(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    // WebDAV connections are HTTP connections managed by nginx
    // We can parse nginx access logs or use stub module status if available
    Ok(Json(vec![serde_json::json!({
        "note": "WebDAV connections are managed by nginx. Check nginx status for connection info."
    })]))
}

// ==========================================================================
// AFP handlers
// ==========================================================================

pub async fn nas_get_afp_config(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    #[cfg(feature = "afp")]
    {
        use crate::nas::shares::afp::AfpManager;
        let manager = AfpManager::new();
        Ok(Json(serde_json::json!({
            "enabled": true,
            "config_path": "/etc/netatalk/afp.conf",
            "config": serde_json::to_value(manager.config()).unwrap_or_default(),
        })))
    }
    #[cfg(not(feature = "afp"))]
    {
        Ok(Json(serde_json::json!({"enabled": false})))
    }
}

#[cfg(feature = "afp")]
pub async fn nas_update_afp_config(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use crate::nas::shares::afp::{AfpGlobalConfig, AfpManager};
    use std::collections::HashMap;

    let config = AfpGlobalConfig {
        hostname: body
            .get("hostname")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        uam_list: body
            .get("uam_list")
            .and_then(|v| v.as_str())
            .unwrap_or("uams_dhx2.so")
            .to_string(),
        save_password: body
            .get("save_password")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        set_password: body
            .get("set_password")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        mimic_model: body
            .get("mimic_model")
            .and_then(|v| v.as_str())
            .unwrap_or("RackMac")
            .to_string(),
        log_level: body
            .get("log_level")
            .and_then(|v| v.as_str())
            .unwrap_or("default:warn")
            .to_string(),
        zeroconf: body
            .get("zeroconf")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        spotlight: body
            .get("spotlight")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        fce_listener: body
            .get("fce_listener")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        fce_coalesce: body
            .get("fce_coalesce")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32),
        extra_parameters: body
            .get("extra_parameters")
            .and_then(|v| v.as_object())
            .map(|obj| {
                obj.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_else(HashMap::new),
    };

    let mut manager = AfpManager::new();
    manager.set_global_config(config.clone());
    manager
        .reload()
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to reload AFP config: {}", e)))?;

    Ok(Json(serde_json::to_value(&config).unwrap_or_default()))
}

#[cfg(not(feature = "afp"))]
pub async fn nas_update_afp_config(
    State(_state): State<Arc<AppState>>,
    Json(_body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Err(ApiError::Internal("AFP feature not enabled".to_string()))
}

#[cfg(feature = "afp")]
pub async fn nas_list_afp_connections(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    use crate::nas::shares::afp::AfpManager;
    let manager = AfpManager::new();
    match manager.get_connections().await {
        Ok(connections) => {
            let json_conns: Vec<serde_json::Value> = connections
                .iter()
                .map(|c| serde_json::to_value(c).unwrap_or_default())
                .collect();
            Ok(Json(json_conns))
        }
        Err(e) => Err(ApiError::Internal(format!(
            "Failed to get AFP connections: {}",
            e
        ))),
    }
}

#[cfg(not(feature = "afp"))]
pub async fn nas_list_afp_connections(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    Ok(Json(vec![]))
}

#[cfg(feature = "afp")]
pub async fn nas_disconnect_afp(
    State(_state): State<Arc<AppState>>,
    Path(conn_id): Path<String>,
) -> Result<(), ApiError> {
    use crate::nas::shares::afp::AfpManager;
    let pid: u32 = conn_id
        .parse()
        .map_err(|_| ApiError::BadRequest("Invalid connection ID (expected PID)".to_string()))?;

    let manager = AfpManager::new();
    manager
        .disconnect_session(pid)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to disconnect AFP session: {}", e)))
}

#[cfg(not(feature = "afp"))]
pub async fn nas_disconnect_afp(
    State(_state): State<Arc<AppState>>,
    Path(_conn_id): Path<String>,
) -> Result<(), ApiError> {
    Err(ApiError::Internal("AFP feature not enabled".to_string()))
}

#[cfg(feature = "afp")]
pub async fn nas_list_timemachine_targets(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    use crate::nas::shares::afp::AfpManager;
    let manager = AfpManager::new();

    // Get shares that have time_machine enabled
    let shares = manager.shares();
    let tm_targets: Vec<serde_json::Value> = shares
        .iter()
        .filter(|s| s.time_machine)
        .map(|s| {
            serde_json::json!({
                "name": s.name,
                "path": s.path,
                "volume_size_limit": s.volume_size_limit,
                "enabled": true,
            })
        })
        .collect();

    Ok(Json(tm_targets))
}

#[cfg(not(feature = "afp"))]
pub async fn nas_list_timemachine_targets(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    Ok(Json(vec![]))
}

#[cfg(test)]
mod tests {
    use super::{destroy_ticket_cache, ldap_probe_uri, ticket_cache_file};

    #[test]
    fn ldap_probe_uri_honours_port_and_scheme() {
        assert_eq!(ldap_probe_uri("dc1", None).unwrap(), "ldap://dc1:389");
        assert_eq!(
            ldap_probe_uri(" dc1 ", Some(3268)).unwrap(),
            "ldap://dc1:3268"
        );
        assert_eq!(
            ldap_probe_uri("dc1:1389", Some(3268)).unwrap(),
            "ldap://dc1:1389"
        );
        assert_eq!(
            ldap_probe_uri("ldaps://dc1", None).unwrap(),
            "ldaps://dc1:636"
        );
        assert_eq!(
            ldap_probe_uri("ldap://dc1/", Some(10389)).unwrap(),
            "ldap://dc1:10389"
        );
        assert_eq!(
            ldap_probe_uri("10.0.0.5", Some(636)).unwrap(),
            "ldap://10.0.0.5:636"
        );
        assert_eq!(
            ldap_probe_uri("fd00::5", None).unwrap(),
            "ldap://[fd00::5]:389"
        );
        assert_eq!(
            ldap_probe_uri("[fd00::5]:636", None).unwrap(),
            "ldap://[fd00::5]:636"
        );
    }

    #[test]
    fn ldap_probe_uri_rejects_garbage() {
        for bad in [
            "",
            "   ",
            "ldap://",
            "dc1/ou=x",
            "dc1?x",
            "user@dc1",
            "dc 1",
            "dc1:0",
            "dc1:99999",
            "dc1:abc",
            "[fd00::5",
            "[fd00::5]x",
            "[]",
            ":389",
        ] {
            assert!(ldap_probe_uri(bad, None).is_err(), "{bad:?} accepted");
        }
        assert!(ldap_probe_uri("dc1", Some(0)).is_err());
        assert!(ldap_probe_uri("dc1", Some(70000)).is_err());
    }

    #[test]
    fn ticket_cache_is_the_users_own_file() {
        let f = |e, k| ticket_cache_file(e, k, 1000);
        assert_eq!(
            f(None, None).unwrap(),
            std::path::Path::new("/tmp/krb5cc_1000")
        );
        assert_eq!(
            f(Some("FILE:/run/c"), None).unwrap(),
            std::path::Path::new("/run/c")
        );
        assert_eq!(
            f(Some("/run/c2"), None).unwrap(),
            std::path::Path::new("/run/c2")
        );
        assert_eq!(
            f(
                None,
                Some("Ticket cache: FILE:/var/t/x\nDefault principal: a@B\n")
            )
            .unwrap(),
            std::path::Path::new("/var/t/x")
        );
        for bad in [
            "KEYRING:persistent:1000",
            "KCM:",
            "DIR:/x",
            "MEMORY:x",
            "FILE:rel",
            "rel",
        ] {
            assert!(f(Some(bad), None).is_err(), "{bad}");
        }
        assert!(f(None, Some("Ticket cache: KEYRING:persistent:1000\n")).is_err());
    }

    #[test]
    fn ticket_cache_destroy_removes_only_a_regular_file_of_the_user() {
        use std::os::unix::fs::MetadataExt;
        let d = tempfile::tempdir().unwrap();
        let me = std::fs::metadata(d.path()).unwrap().uid();
        let f = d.path().join("krb5cc_x");
        std::fs::write(&f, b"secret ticket").unwrap();
        assert!(destroy_ticket_cache(&f, me.wrapping_add(1)).is_err());
        assert!(f.exists());
        destroy_ticket_cache(&f, me).unwrap();
        assert!(!f.exists());
        assert!(matches!(
            destroy_ticket_cache(&f, me),
            Err(super::TicketCacheError::Missing(_))
        ));
        let target = d.path().join("target");
        std::fs::write(&target, b"keep").unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(destroy_ticket_cache(&link, me).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        assert!(destroy_ticket_cache(d.path(), me).is_err());
    }
}

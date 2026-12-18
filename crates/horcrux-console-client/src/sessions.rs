//! Session management: who is connected to a guest's console and ending a
//! session (docs/design/horcrux-console.md, "console sessions"). The node
//! lists a user's own sessions to everyone with VM.Console, every session
//! of the VM to users with VM.Audit or VM.PowerMgmt, and lets a user end
//! their own; ending another user's needs VM.PowerMgmt. A client shows the
//! list and calls [`end`]; asking for a view-only session (shadowing) is the
//! `view_only` option of [`crate::Options`].

use crate::net::Api;
use serde_json::Value;

/// One console session of a VM.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRow {
    pub id: String,
    pub user: String,
    pub profile: String,
    /// RFC 3339 start time.
    pub started: String,
    pub connected: bool,
    /// `guest` (guest tools) or `host` (the node's capture), `shm` for the
    /// same-host viewer.
    pub video_source: String,
    pub input_denied: u64,
    pub frames_sent: u64,
}

/// Rows of the node's session list answer.
pub fn parse(list: &Value) -> Vec<SessionRow> {
    list.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    Some(SessionRow {
                        id: s["id"].as_str()?.to_string(),
                        user: s["user"].as_str().unwrap_or("").to_string(),
                        profile: s["profile"].as_str().unwrap_or("").to_string(),
                        started: s["started"].as_str().unwrap_or("").to_string(),
                        connected: s["stats"]["connected"].as_bool().unwrap_or(false),
                        video_source: s["stats"]["video_source"]
                            .as_str()
                            .unwrap_or("")
                            .to_string(),
                        input_denied: s["stats"]["input_denied"].as_u64().unwrap_or(0),
                        frames_sent: s["stats"]["frames_sent"].as_u64().unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The sessions on `vm` this user may see.
pub async fn list(api: &Api, vm: &str) -> Result<Vec<SessionRow>, String> {
    Ok(parse(
        &api.get(&format!("/console/{vm}/hxc/sessions")).await?,
    ))
}

/// End session `id` on `vm`.
pub async fn end(api: &Api, vm: &str, id: &str) -> Result<(), String> {
    api.delete(&format!("/console/{vm}/hxc/sessions/{id}"))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rows_come_from_the_nodes_list() {
        let v = json!([
            {"id": "a1", "vm_id": "100", "user": "admin", "profile": "desktop",
             "started": "2026-12-17T10:00:00+00:00",
             "stats": {"connected": true, "video_source": "guest", "input_denied": 0, "frames_sent": 42}},
            {"id": "b2", "user": "viewer", "stats": {"connected": false, "input_denied": 3}},
            {"user": "no id: skipped"}
        ]);
        let r = parse(&v);
        assert_eq!(r.len(), 2);
        assert_eq!(
            (r[0].id.as_str(), r[0].user.as_str(), r[0].connected),
            ("a1", "admin", true)
        );
        assert_eq!(
            (r[0].video_source.as_str(), r[0].frames_sent),
            ("guest", 42)
        );
        assert_eq!(
            (r[1].id.as_str(), r[1].input_denied, r[1].connected),
            ("b2", 3, false)
        );
        assert!(parse(&json!({"error": "x"})).is_empty());
    }
}

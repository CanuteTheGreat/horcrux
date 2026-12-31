//! Tasks as the dock shows them. The node's task list has two shapes: the one today (`upid`, `task_type`, `start_time`
//! unix seconds, `status` text) and the one the VM backend work adds (`id`, `kind`, `title`, `target:{type,id,name}`,
//! `status: running|ok|failed|cancelled`, `started_at` ISO, `progress` 0..100 or null, `error`). `parse` reads both, so
//! the dock works before and after that API lands, and shows `progress` only when the node reports it.

use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TStatus {
    Running,
    Ok,
    Failed,
    Cancelled,
}

impl TStatus {
    pub fn label(self) -> &'static str {
        match self {
            TStatus::Running => "Running",
            TStatus::Ok => "Done",
            TStatus::Failed => "Failed",
            TStatus::Cancelled => "Cancelled",
        }
    }
    pub fn chip(self) -> &'static str {
        match self {
            TStatus::Running => "info",
            TStatus::Ok => "ok",
            TStatus::Failed => "failed",
            TStatus::Cancelled => "stopped",
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Task {
    pub id: String,
    /// One line: "Backup", "Start", "Download ISO".
    pub title: String,
    /// What it acts on, when the node says: a guest or pool name.
    pub target: Option<String>,
    pub user: Option<String>,
    pub status: TStatus,
    /// Unix seconds.
    pub started: i64,
    pub finished: Option<i64>,
    /// 0..100 when the node measures it.
    pub progress: Option<f64>,
    /// The failure in the node's words.
    pub error: Option<String>,
}

fn secs(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n
            .as_i64()
            .map(|x| if x > 20_000_000_000 { x / 1000 } else { x }),
        Value::String(s) => super::clock::parse_iso(s).or_else(|| s.parse().ok()),
        _ => None,
    }
}

fn text(v: Option<&Value>) -> Option<String> {
    v.and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn status_of(raw: &str, exit_code: Option<i64>, ended: bool) -> TStatus {
    let s = raw.to_ascii_lowercase();
    if s.starts_with("cancel") || s.starts_with("abort") || s.starts_with("kill") || s == "stopped"
    {
        TStatus::Cancelled
    } else if s == "interrupted" {
        // the node restarted while it ran
        TStatus::Failed
    } else if s == "running"
        || s == "queued"
        || s == "pending"
        || s == "started"
        || s.starts_with("run")
    {
        TStatus::Running
    } else if s == "ok"
        || s == "success"
        || s == "succeeded"
        || s == "completed"
        || s == "done"
        || s == "finished"
    {
        if exit_code.is_some_and(|c| c != 0) {
            TStatus::Failed
        } else {
            TStatus::Ok
        }
    } else if s.contains("fail") || s.contains("error") {
        TStatus::Failed
    } else if !ended {
        TStatus::Running
    } else if exit_code.is_some_and(|c| c != 0) {
        TStatus::Failed
    } else {
        TStatus::Ok
    }
}

/// Words for the node's task type ("vm_start" becomes "Start VM" only where the node says it; otherwise a tidy form).
pub fn tidy_title(kind: &str) -> String {
    let t = kind.replace(['_', '-', '.'], " ");
    let mut c = t.trim().chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

pub fn parse(v: &Value) -> Option<Task> {
    let id = text(v.get("id")).or_else(|| text(v.get("upid")))?;
    let title = text(v.get("title")).or_else(|| {
        text(v.get("kind"))
            .or_else(|| text(v.get("task_type")))
            .map(|k| tidy_title(&k))
    })?;
    let target = v.get("target").and_then(|t| {
        if t.is_object() {
            text(t.get("name")).or_else(|| text(t.get("id")))
        } else {
            text(Some(t))
        }
    });
    let started = secs(v.get("start_time")).or_else(|| secs(v.get("started_at")))?;
    let finished = secs(v.get("end_time")).or_else(|| secs(v.get("finished_at")));
    let exit = v.get("exit_code").and_then(|x| x.as_i64());
    let status = status_of(
        v.get("status").and_then(|s| s.as_str()).unwrap_or(""),
        exit,
        finished.is_some(),
    );
    let progress = v
        .get("progress")
        .and_then(|p| p.as_f64())
        .filter(|p| (0.0..=100.0).contains(p));
    // the node's one-line outcome ("failed: disk is full") stands in for an error text
    let error = text(v.get("error"))
        .or_else(|| text(v.get("result")))
        .filter(|_| status == TStatus::Failed);
    Some(Task {
        id,
        title,
        target,
        user: text(v.get("user")),
        status,
        started,
        finished,
        progress,
        error,
    })
}

/// Newest first.
pub fn parse_list(v: &Value) -> Vec<Task> {
    let arr = v
        .as_array()
        .cloned()
        .or_else(|| v.get("tasks").and_then(|t| t.as_array()).cloned())
        .unwrap_or_default();
    let mut t: Vec<Task> = arr.iter().filter_map(parse).collect();
    t.sort_by_key(|x| std::cmp::Reverse(x.started));
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn node_task_fields() {
        let t = parse(&json!({"upid":"UPID:n:1","task_type":"iso-download","target":"win11.iso","user":"root","status":"error","start_time":1_797_976_354,"end_time":1_797_976_380,"started_at":"2026-12-22T21:52:34Z","finished_at":"2026-12-22T21:53:00Z","duration_secs":26,"progress":40,"result":"failed: disk is full"})).unwrap();
        assert_eq!(t.status, TStatus::Failed);
        assert_eq!(t.error.as_deref(), Some("failed: disk is full"));
        assert_eq!(t.progress, Some(40.0));
        assert_eq!(t.finished.map(|f| f - t.started), Some(26));
        let s = |x: &str| {
            parse(&json!({"upid":"u","task_type":"vm-clone","status":x,"start_time":10,"end_time":20})).unwrap().status
        };
        assert_eq!(s("stopped"), TStatus::Cancelled);
        assert_eq!(s("interrupted"), TStatus::Failed);
        assert_eq!(s("ok"), TStatus::Ok);
        assert_eq!(s("running"), TStatus::Running);
    }

    #[test]
    fn old_shape() {
        let t = parse(&json!({"upid":"UPID:x","node":"n","task_type":"vm_start","target":"web","user":"root","status":"running","start_time":1_700_000_000})).unwrap();
        assert_eq!(t.title, "Vm start");
        assert_eq!(t.target.as_deref(), Some("web"));
        assert_eq!(t.status, TStatus::Running);
        assert_eq!(t.progress, None);
    }

    #[test]
    fn new_shape_with_progress_and_error() {
        let t = parse(&json!({"id":"t1","kind":"backup","title":"Backup","user":"admin","target":{"type":"vm","id":"101","name":"db"},
            "status":"failed","started_at":1_700_000_000,"finished_at":1_700_000_060,"progress":63,"error":"disk full"}))
        .unwrap();
        assert_eq!(t.target.as_deref(), Some("db"));
        assert_eq!(t.status, TStatus::Failed);
        assert_eq!(t.progress, Some(63.0));
        assert_eq!(t.error.as_deref(), Some("disk full"));
        assert_eq!(t.finished, Some(1_700_000_060));
    }

    #[test]
    fn status_words() {
        assert_eq!(status_of("OK", Some(0), true), TStatus::Ok);
        assert_eq!(status_of("OK", Some(2), true), TStatus::Failed);
        assert_eq!(status_of("error: boom", None, true), TStatus::Failed);
        assert_eq!(status_of("", None, false), TStatus::Running);
        assert_eq!(status_of("", None, true), TStatus::Ok);
        assert_eq!(status_of("cancelled", None, true), TStatus::Cancelled);
    }

    #[test]
    fn list_is_newest_first_and_skips_junk() {
        let v = json!([{"id":"a","title":"A","status":"ok","started_at":10},{"nope":1},{"id":"b","title":"B","status":"ok","started_at":20}]);
        let l = parse_list(&v);
        assert_eq!(
            l.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["b", "a"]
        );
    }
}

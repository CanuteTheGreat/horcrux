//! Run-time settings kept in the database (the "settings store").
//!
//! `config.toml` holds only startup keys (port, user, paths, database
//! connection). Settings an administrator changes while the node runs live
//! here: each key has a default, a validator, who changed it, when, the
//! old value, and a way back to an earlier value.
//!
//! Rules (owner, 2026-12-23):
//! * Imported once on upgrade from what the file/env resolved to (marker row
//!   in `migrations`); afterwards the file never overwrites the database.
//! * Database down or empty: the last good values (`settings-last-good.json`
//!   next to the database) or the built-in defaults apply. A safety list
//!   (`auth.admin_groups`) can never be empty.
//! * No secrets here: every key is a plain policy switch or name list.

use crate::config::{AuthConfig, HorcruxConfig};
use serde::Serialize;
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

const IMPORT_MARKER: &str = "settings_import_v1";
const LAST_GOOD: &str = "settings-last-good.json";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Bool,
    /// List of system group names; `non_empty` for safety lists.
    Groups {
        non_empty: bool,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct KeyDef {
    pub key: &'static str,
    pub kind: Kind,
    pub help: &'static str,
}

/// Every key the store manages. Order is the display order.
pub const KEYS: &[KeyDef] = &[
    KeyDef {
        key: "auth.allow_registration",
        kind: Kind::Bool,
        help: "Let anyone create an account at /api/auth/register (accounts start without permissions).",
    },
    KeyDef {
        key: "auth.admin_groups",
        kind: Kind::Groups { non_empty: true },
        help: "System groups whose members are full administrators. Never empty.",
    },
    KeyDef {
        key: "auth.operator_groups",
        kind: Kind::Groups { non_empty: false },
        help: "System groups mapped to the VMAdmin role.",
    },
    KeyDef {
        key: "auth.readonly_groups",
        kind: Kind::Groups { non_empty: false },
        help: "System groups mapped to the read-only Auditor role.",
    },
    KeyDef {
        key: "auth.login_groups",
        kind: Kind::Groups { non_empty: false },
        help: "System groups whose members may sign in with no built-in role (their rights are the roles granted in Horcrux).",
    },
    KeyDef {
        key: "auth.allow_root",
        kind: Kind::Bool,
        help: "Let root (uid 0) sign in over the web.",
    },
    KeyDef {
        key: "auth.legacy_local_login",
        kind: Kind::Bool,
        help: "Keep accepting the old Horcrux-only accounts (read-only).",
    },
    KeyDef {
        key: "guest_exec.enabled",
        kind: Kind::Bool,
        help: "Allow running commands in VMs through the guest agent.",
    },
];

fn def(key: &str) -> Option<&'static KeyDef> {
    KEYS.iter().find(|k| k.key == key)
}

/// Built-in default of a key (the same values the old file defaults had).
pub fn default_value(key: &str) -> Option<Value> {
    Some(match key {
        "auth.allow_registration" | "auth.allow_root" => json!(false),
        "auth.legacy_local_login" | "guest_exec.enabled" => json!(true),
        "auth.admin_groups" => json!(["horcrux-admin", "wheel"]),
        "auth.operator_groups" => json!(["horcrux-operator"]),
        "auth.readonly_groups" => json!(["horcrux-viewer"]),
        "auth.login_groups" => json!(["horcrux-users"]),
        _ => return None,
    })
}

/// Check a value for a key; returns the normalised value.
pub fn validate(key: &str, v: &Value) -> Result<Value, String> {
    let d = def(key).ok_or_else(|| format!("unknown setting '{key}'"))?;
    match d.kind {
        Kind::Bool => v
            .as_bool()
            .map(Value::Bool)
            .ok_or_else(|| format!("{key} must be true or false")),
        Kind::Groups { non_empty } => {
            let arr = v
                .as_array()
                .ok_or_else(|| format!("{key} must be a list of group names"))?;
            let mut out: Vec<String> = Vec::new();
            for g in arr {
                let s = g
                    .as_str()
                    .ok_or_else(|| format!("{key} must be a list of group names"))?
                    .trim();
                if s.is_empty()
                    || s.len() > 64
                    || !s
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
                {
                    return Err(format!("'{s}' is not a valid group name"));
                }
                if !out.iter().any(|x| x == s) {
                    out.push(s.to_string());
                }
            }
            if non_empty && out.is_empty() {
                return Err(format!(
                    "{key} cannot be empty: nobody could administer the node"
                ));
            }
            Ok(json!(out))
        }
    }
}

/// What the file/env resolved to for each key (input of the one-time import).
pub fn values_from_config(c: &HorcruxConfig) -> BTreeMap<String, Value> {
    let mut m = BTreeMap::new();
    m.insert(
        "auth.allow_registration".into(),
        json!(c.auth.allow_registration),
    );
    m.insert("auth.admin_groups".into(), json!(c.auth.admin_groups));
    m.insert("auth.operator_groups".into(), json!(c.auth.operator_groups));
    m.insert("auth.readonly_groups".into(), json!(c.auth.readonly_groups));
    m.insert("auth.login_groups".into(), json!(c.auth.login_groups));
    m.insert("auth.allow_root".into(), json!(c.auth.allow_root));
    m.insert(
        "auth.legacy_local_login".into(),
        json!(c.auth.legacy_local_login),
    );
    m.insert("guest_exec.enabled".into(), json!(c.guest_exec.enabled));
    m
}

/// Keys of `text` (config.toml) that moved to the store and are now ignored.
pub fn moved_keys_in_file(text: &str) -> Vec<String> {
    let Ok(toml::Value::Table(root)) = toml::from_str::<toml::Value>(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for d in KEYS {
        let (sec, name) = d.key.split_once('.').unwrap_or(("", d.key));
        if root
            .get(sec)
            .and_then(|t| t.as_table())
            .is_some_and(|t| t.contains_key(name))
        {
            out.push(d.key.to_string());
        }
    }
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub key: &'static str,
    pub help: &'static str,
    pub value: Value,
    pub default: Value,
    /// "database", "default" or "last-good" (database unreadable).
    pub source: &'static str,
    pub updated_by: Option<String>,
    pub updated_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryRow {
    pub id: i64,
    pub key: String,
    /// `None` = the key had no stored value (the default applied).
    pub old_value: Option<Value>,
    /// `None` = reset to default.
    pub new_value: Option<Value>,
    pub changed_by: String,
    pub changed_at: i64,
    pub action: String,
}

pub struct SettingsStore {
    cache: RwLock<BTreeMap<String, Value>>,
    last_good: PathBuf,
    from_db: RwLock<bool>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

impl SettingsStore {
    /// Built before the database is touched: last-good file, else defaults.
    pub fn new(data_dir: &Path) -> Self {
        let last_good = data_dir.join(LAST_GOOD);
        let mut m: BTreeMap<String, Value> = KEYS
            .iter()
            .map(|k| (k.key.to_string(), default_value(k.key).unwrap()))
            .collect();
        if let Ok(text) = std::fs::read_to_string(&last_good) {
            if let Ok(Value::Object(o)) = serde_json::from_str::<Value>(&text) {
                for (k, v) in o {
                    if let Ok(v) = validate(&k, &v) {
                        m.insert(k, v);
                    }
                }
            }
        }
        Self {
            cache: RwLock::new(m),
            last_good,
            from_db: RwLock::new(false),
        }
    }

    fn get(&self, key: &str) -> Value {
        self.cache
            .read()
            .unwrap()
            .get(key)
            .cloned()
            .or_else(|| default_value(key))
            .unwrap_or(Value::Null)
    }

    fn bool(&self, key: &str) -> bool {
        self.get(key).as_bool().unwrap_or(false)
    }

    fn groups(&self, key: &str) -> Vec<String> {
        let v: Vec<String> = serde_json::from_value(self.get(key)).unwrap_or_default();
        if v.is_empty() && key == "auth.admin_groups" {
            return serde_json::from_value(default_value(key).unwrap()).unwrap();
        }
        v
    }

    /// The auth policy with the file defaults replaced by the stored values.
    pub fn auth(&self) -> AuthConfig {
        AuthConfig {
            allow_registration: self.bool("auth.allow_registration"),
            admin_groups: self.groups("auth.admin_groups"),
            operator_groups: self.groups("auth.operator_groups"),
            readonly_groups: self.groups("auth.readonly_groups"),
            login_groups: self.groups("auth.login_groups"),
            allow_root: self.bool("auth.allow_root"),
            legacy_local_login: self.bool("auth.legacy_local_login"),
        }
    }

    pub fn guest_exec_enabled(&self) -> bool {
        self.bool("guest_exec.enabled")
    }

    fn persist_last_good(&self) {
        let map = self.cache.read().unwrap().clone();
        if let Ok(text) = serde_json::to_string_pretty(&map) {
            let tmp = self.last_good.with_extension("tmp");
            if std::fs::write(&tmp, text).is_ok() {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
                let _ = std::fs::rename(&tmp, &self.last_good);
            }
        }
    }

    /// Start-up: import once, then load stored values. A database error
    /// leaves the last-good/default values in place and returns the error.
    pub async fn load(&self, pool: &SqlitePool, file: &HorcruxConfig) -> Result<(), String> {
        match self.load_inner(pool, file).await {
            Ok(()) => {
                *self.from_db.write().unwrap() = true;
                self.persist_last_good();
                Ok(())
            }
            Err(e) => {
                *self.from_db.write().unwrap() = false;
                Err(e)
            }
        }
    }

    async fn load_inner(&self, pool: &SqlitePool, file: &HorcruxConfig) -> Result<(), String> {
        let e = |x: sqlx::Error| x.to_string();
        let done: i64 = sqlx::query("SELECT COUNT(*) FROM migrations WHERE name = ?")
            .bind(IMPORT_MARKER)
            .fetch_one(pool)
            .await
            .map_err(e)?
            .get(0);
        if done == 0 {
            let mut tx = pool.begin().await.map_err(e)?;
            for (k, v) in values_from_config(file) {
                let v = match validate(&k, &v) {
                    Ok(v) => v,
                    Err(why) => {
                        tracing::warn!(
                            "settings import: {k} from config.toml refused ({why}); default kept"
                        );
                        continue;
                    }
                };
                if Some(&v) == default_value(&k).as_ref() {
                    continue; // equal to the default: no row needed
                }
                sqlx::query("INSERT OR IGNORE INTO settings (key, value, updated_by, updated_at) VALUES (?,?,?,?)")
                    .bind(&k)
                    .bind(v.to_string())
                    .bind("import")
                    .bind(now())
                    .execute(&mut *tx)
                    .await
                    .map_err(e)?;
                sqlx::query("INSERT INTO settings_history (key, old_value, new_value, changed_by, changed_at, action) VALUES (?,?,?,?,?,?)")
                    .bind(&k)
                    .bind(Option::<String>::None)
                    .bind(v.to_string())
                    .bind("import")
                    .bind(now())
                    .bind("import")
                    .execute(&mut *tx)
                    .await
                    .map_err(e)?;
            }
            sqlx::query("INSERT INTO migrations (name) VALUES (?)")
                .bind(IMPORT_MARKER)
                .execute(&mut *tx)
                .await
                .map_err(e)?;
            tx.commit().await.map_err(e)?;
        }
        let rows = sqlx::query("SELECT key, value FROM settings")
            .fetch_all(pool)
            .await
            .map_err(e)?;
        let mut m: BTreeMap<String, Value> = KEYS
            .iter()
            .map(|k| (k.key.to_string(), default_value(k.key).unwrap()))
            .collect();
        for r in rows {
            let k: String = r.get(0);
            let raw: String = r.get(1);
            let parsed = serde_json::from_str::<Value>(&raw)
                .map_err(|x| x.to_string())
                .and_then(|v| validate(&k, &v));
            match parsed {
                Ok(v) => {
                    m.insert(k, v);
                }
                Err(why) => {
                    // keep the last good (cache) value rather than the default
                    tracing::warn!(
                        "stored setting {k} is invalid ({why}); keeping the last good value"
                    );
                    if let Some(prev) = self.cache.read().unwrap().get(&k) {
                        m.insert(k, prev.clone());
                    }
                }
            }
        }
        *self.cache.write().unwrap() = m;
        Ok(())
    }

    pub async fn list(&self, pool: &SqlitePool) -> Vec<Entry> {
        let mut meta: BTreeMap<String, (String, i64)> = BTreeMap::new();
        let db_ok = if let Ok(rows) =
            sqlx::query("SELECT key, updated_by, updated_at FROM settings")
                .fetch_all(pool)
                .await
        {
            for r in rows {
                meta.insert(r.get(0), (r.get(1), r.get(2)));
            }
            true
        } else {
            false
        };
        KEYS.iter()
            .map(|d| {
                let m = meta.get(d.key);
                Entry {
                    key: d.key,
                    help: d.help,
                    value: self.get(d.key),
                    default: default_value(d.key).unwrap(),
                    source: if !db_ok {
                        "last-good"
                    } else if m.is_some() {
                        "database"
                    } else {
                        "default"
                    },
                    updated_by: m.map(|x| x.0.clone()),
                    updated_at: m.map(|x| x.1),
                }
            })
            .collect()
    }

    /// Store a value (`None` = back to the default). Validates first.
    pub async fn set(
        &self,
        pool: &SqlitePool,
        key: &str,
        value: Option<&Value>,
        who: &str,
        action: &str,
    ) -> Result<(), String> {
        def(key).ok_or_else(|| format!("unknown setting '{key}'"))?;
        let new = match value {
            Some(v) => Some(validate(key, v)?),
            None => None,
        };
        let e = |x: sqlx::Error| x.to_string();
        let mut tx = pool.begin().await.map_err(e)?;
        let old: Option<String> = sqlx::query("SELECT value FROM settings WHERE key = ?")
            .bind(key)
            .fetch_optional(&mut *tx)
            .await
            .map_err(e)?
            .map(|r| r.get(0));
        match &new {
            Some(v) => {
                sqlx::query("INSERT INTO settings (key, value, updated_by, updated_at) VALUES (?,?,?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_by=excluded.updated_by, updated_at=excluded.updated_at")
                    .bind(key).bind(v.to_string()).bind(who).bind(now())
                    .execute(&mut *tx).await.map_err(e)?;
            }
            None => {
                sqlx::query("DELETE FROM settings WHERE key = ?")
                    .bind(key)
                    .execute(&mut *tx)
                    .await
                    .map_err(e)?;
            }
        }
        sqlx::query("INSERT INTO settings_history (key, old_value, new_value, changed_by, changed_at, action) VALUES (?,?,?,?,?,?)")
            .bind(key).bind(old).bind(new.as_ref().map(|v| v.to_string()))
            .bind(who).bind(now()).bind(action)
            .execute(&mut *tx).await.map_err(e)?;
        tx.commit().await.map_err(e)?;
        let effective = new.unwrap_or_else(|| default_value(key).unwrap());
        self.cache
            .write()
            .unwrap()
            .insert(key.to_string(), effective);
        self.persist_last_good();
        Ok(())
    }

    pub async fn history(
        &self,
        pool: &SqlitePool,
        key: Option<&str>,
        limit: i64,
    ) -> Result<Vec<HistoryRow>, String> {
        let rows = sqlx::query("SELECT id, key, old_value, new_value, changed_by, changed_at, action FROM settings_history WHERE (?1 IS NULL OR key = ?1) ORDER BY id DESC LIMIT ?2")
            .bind(key)
            .bind(limit.clamp(1, 1000))
            .fetch_all(pool)
            .await
            .map_err(|x| x.to_string())?;
        let parse = |s: Option<String>| s.and_then(|s| serde_json::from_str(&s).ok());
        Ok(rows
            .into_iter()
            .map(|r| HistoryRow {
                id: r.get(0),
                key: r.get(1),
                old_value: parse(r.get(2)),
                new_value: parse(r.get(3)),
                changed_by: r.get(4),
                changed_at: r.get(5),
                action: r.get(6),
            })
            .collect())
    }

    /// Put a key back to what it was before history entry `id` changed it.
    pub async fn revert(
        &self,
        pool: &SqlitePool,
        key: &str,
        id: i64,
        who: &str,
    ) -> Result<(), String> {
        let row = sqlx::query("SELECT old_value FROM settings_history WHERE id = ? AND key = ?")
            .bind(id)
            .bind(key)
            .fetch_optional(pool)
            .await
            .map_err(|x| x.to_string())?
            .ok_or_else(|| format!("no history entry {id} for {key}"))?;
        let old: Option<String> = row.get(0);
        let old = old.and_then(|s| serde_json::from_str::<Value>(&s).ok());
        self.set(pool, key, old.as_ref(), who, &format!("revert of #{id}"))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn pool() -> SqlitePool {
        let db = crate::db::Database::new("sqlite::memory:").await.unwrap();
        db.migrate().await.unwrap();
        db.pool().clone()
    }

    fn cfg() -> HorcruxConfig {
        let mut c = HorcruxConfig::default();
        c.auth.allow_root = true;
        c.auth.operator_groups = vec!["ops".into()];
        c.auth.admin_groups = vec!["staff".into()];
        c.guest_exec.enabled = false;
        c
    }

    #[test]
    fn validation() {
        assert!(validate("auth.admin_groups", &json!([])).is_err());
        assert!(validate("auth.admin_groups", &json!(["a b"])).is_err());
        assert!(validate("auth.allow_root", &json!("yes")).is_err());
        assert!(validate("nope", &json!(true)).is_err());
        assert_eq!(
            validate("auth.operator_groups", &json!([])).unwrap(),
            json!([])
        );
    }

    #[tokio::test]
    async fn import_once_equal_and_never_overwritten() {
        let p = pool().await;
        let dir = tempfile::tempdir().unwrap();
        let c = cfg();
        let s = SettingsStore::new(dir.path());
        s.load(&p, &c).await.unwrap();
        // before == after on every imported key
        let a = s.auth();
        assert_eq!(a.allow_root, c.auth.allow_root);
        assert_eq!(a.admin_groups, c.auth.admin_groups);
        assert_eq!(a.operator_groups, c.auth.operator_groups);
        assert_eq!(a.legacy_local_login, c.auth.legacy_local_login);
        assert_eq!(s.guest_exec_enabled(), c.guest_exec.enabled);
        // admin changes a value; a later start with a different file keeps it
        s.set(&p, "auth.allow_root", Some(&json!(false)), "alice", "set")
            .await
            .unwrap();
        let s2 = SettingsStore::new(dir.path());
        let mut other = cfg();
        other.auth.allow_root = true;
        s2.load(&p, &other).await.unwrap();
        assert!(
            !s2.auth().allow_root,
            "file must not overwrite the database"
        );
    }

    #[tokio::test]
    async fn who_when_old_and_rollback() {
        let p = pool().await;
        let dir = tempfile::tempdir().unwrap();
        let s = SettingsStore::new(dir.path());
        s.load(&p, &HorcruxConfig::default()).await.unwrap();
        s.set(
            &p,
            "auth.operator_groups",
            Some(&json!(["a"])),
            "bob",
            "set",
        )
        .await
        .unwrap();
        s.set(
            &p,
            "auth.operator_groups",
            Some(&json!(["b"])),
            "carol",
            "set",
        )
        .await
        .unwrap();
        let h = s
            .history(&p, Some("auth.operator_groups"), 10)
            .await
            .unwrap();
        assert_eq!(h[0].changed_by, "carol");
        assert_eq!(h[0].old_value, Some(json!(["a"])));
        s.revert(&p, "auth.operator_groups", h[0].id, "dave")
            .await
            .unwrap();
        assert_eq!(s.auth().operator_groups, vec!["a"]);
        let h = s
            .history(&p, Some("auth.operator_groups"), 10)
            .await
            .unwrap();
        s.revert(&p, "auth.operator_groups", h.last().unwrap().id, "dave")
            .await
            .unwrap();
        assert_eq!(s.auth().operator_groups, vec!["horcrux-operator"]); // back to the default
        assert_eq!(s.auth().login_groups, vec!["horcrux-users"]);
        let l = s.list(&p).await;
        assert!(l.iter().all(|e| !e.key.is_empty()));
        assert!(s
            .set(&p, "auth.admin_groups", Some(&json!([])), "x", "set")
            .await
            .is_err());
        assert_eq!(s.auth().admin_groups, vec!["horcrux-admin", "wheel"]);
    }

    #[tokio::test]
    async fn db_down_or_empty_uses_last_good_then_defaults() {
        let p = pool().await;
        let dir = tempfile::tempdir().unwrap();
        let s = SettingsStore::new(dir.path());
        s.load(&p, &cfg()).await.unwrap();
        // database gone: a fresh store gets the last good values
        let down = SqlitePool::connect_lazy("sqlite:/nonexistent/dir/x.db").unwrap();
        let s2 = SettingsStore::new(dir.path());
        assert!(s2.load(&down, &cfg()).await.is_err());
        assert_eq!(s2.auth().admin_groups, vec!["staff"]);
        // nothing at all: defaults, admin list not empty
        let empty = tempfile::tempdir().unwrap();
        let s3 = SettingsStore::new(empty.path());
        assert!(!s3.auth().admin_groups.is_empty());
        assert!(!s3.auth().allow_root);
    }

    #[tokio::test]
    async fn backup_copy_holds_the_tables() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.db");
        let url = format!("sqlite:{}?mode=rwc", src.display());
        let db = crate::db::Database::new(&url).await.unwrap();
        db.migrate().await.unwrap();
        let s = SettingsStore::new(dir.path());
        s.load(db.pool(), &cfg()).await.unwrap();
        let copy = dir.path().join("restore.db");
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "VACUUM INTO '{}'",
            copy.display()
        )))
        .execute(db.pool())
        .await
        .unwrap();
        let scratch = SqlitePool::connect(&format!("sqlite:{}", copy.display()))
            .await
            .unwrap();
        let n: i64 = sqlx::query("SELECT COUNT(*) FROM settings")
            .fetch_one(&scratch)
            .await
            .unwrap()
            .get(0);
        let h: i64 = sqlx::query("SELECT COUNT(*) FROM settings_history")
            .fetch_one(&scratch)
            .await
            .unwrap()
            .get(0);
        assert!(n >= 3 && h == n);
    }
}

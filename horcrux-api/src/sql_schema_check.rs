//! Every SQL statement in the workspace is PREPARED against the real schema.
//!
//! Why: a handler that selects a column the schema does not have compiles,
//! passes review, and fails only at run time, where a `.unwrap_or_default()`
//! turns "no such column" into an empty list (nas_snapshot_policies,
//! nas_replication_tasks, ...). sqlx's `query!` macros would catch it but need
//! a build-time database; this test gets the same result with a plain unit test:
//!
//! 1. Build the schema: `run_migrations` (all features) plus the tables other
//!    modules create themselves at run time (`DatabaseAuditLogger::init_schema`).
//! 2. Walk every `.rs` file of the workspace with `syn`, find every call of
//!    `sqlx::query*`, `raw_sql`, and `.prepare/.execute/.fetch*` with a string
//!    literal; resolve literals, `concat!` and `const`/`static` names.
//! 3. `prepare` each one and fail with `file:line`, the SQL and sqlite's error.
//!
//! Statements built at run time (`format!`, `push_str`) cannot be prepared as
//! they stand. They must be listed in [`DYNAMIC`] with a reason and every
//! variant the code can produce; those variants are prepared too, and a drift
//! guard checks that each SQL fragment in the function still appears in a
//! variant. An unlisted dynamic statement fails the test, and so does a list
//! entry that matches nothing.
//!
//! Test count: set `HX_SQL_COUNT_FILE` to a path to get the number of
//! statements checked.

use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Connection, Executor, SqliteConnection, SqlitePool};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use syn::visit::Visit;

// ---------------------------------------------------------------------------
// Allowlist of statements built at run time.
// ---------------------------------------------------------------------------

/// A function that builds SQL at run time. `variants` is every statement it
/// can produce (one string per variant, bind placeholders left as `?`).
pub(crate) struct DynEntry {
    /// Workspace-relative path.
    pub file: &'static str,
    /// `Type::fn` or `fn`, as the scanner names the enclosing function.
    pub func: &'static str,
    /// How many dynamic statements the function contains.
    pub sinks: usize,
    pub reason: &'static str,
    /// Where the statements are exercised instead of prepared here (when
    /// `variants` is empty).
    pub covered_by: &'static str,
    pub variants: &'static [&'static str],
}

pub(crate) static DYNAMIC: &[DynEntry] = &[
    DynEntry {
        file: "crates/horcrux-auth/src/audit/database.rs",
        func: "DatabaseAuditLogger::query",
        sinks: 1,
        reason: "optional filters are appended (AND <fixed column> <op> <value>); the column names are fixed, only values vary",
        covered_by: "",
        variants: &[
            "SELECT * FROM audit_events WHERE 1=1 ORDER BY timestamp DESC",
            "SELECT * FROM audit_events WHERE 1=1 AND event_type = 'Login' AND username = 'bob' AND severity = 'Info' AND timestamp >= 1 AND timestamp < 2 ORDER BY timestamp DESC LIMIT 10",
        ],
    },
    DynEntry {
        file: "crates/horcrux-auth/src/audit/db_log.rs",
        func: "query_events",
        sinks: 1,
        reason: "optional filters are appended (AND <fixed column> = ?); the column names are fixed",
        covered_by: "",
        variants: &[
            "SELECT * FROM audit_logs WHERE 1=1 ORDER BY timestamp DESC LIMIT ?",
            "SELECT * FROM audit_logs WHERE 1=1 AND event_type = ? AND user = ? AND severity = ? ORDER BY timestamp DESC LIMIT ?",
        ],
    },
    DynEntry {
        file: "crates/horcrux-convert/src/migrate/gather.rs",
        func: "SqliteDb::snapshot",
        sinks: 1,
        reason: "VACUUM INTO takes a file name, which cannot be a bind parameter",
        covered_by: "",
        variants: &["VACUUM INTO '/tmp/snapshot.db'"],
    },
    DynEntry {
        file: "crates/horcrux-core/src/settings.rs",
        func: "backup_copy_holds_the_tables",
        sinks: 1,
        reason: "test: VACUUM INTO takes a file name, which cannot be a bind parameter",
        covered_by: "",
        variants: &["VACUUM INTO '/tmp/restore.db'"],
    },
    DynEntry {
        file: "crates/horcrux-core/src/db/migrations.rs",
        func: "seed_retired_table",
        sinks: 1,
        reason: "test: fills tables that migration 034 drops (nas_scheduled_jobs, nas_job_history), which the final schema no longer has",
        covered_by: "old_scheduler_jobs_move_to_snapshot_policies_and_replication reads the result back",
        variants: &[],
    },
    DynEntry {
        file: "crates/horcrux-core/src/db/migrations.rs",
        func: "run_migration",
        sinks: 1,
        reason: "executes the migration scripts themselves (the MIGRATION_* consts)",
        covered_by: "this test runs run_migrations() on an empty and on an old database",
        variants: &[],
    },
    DynEntry {
        file: "crates/horcrux-k8s/src/kubernetes/config.rs",
        func: "update_cluster_status",
        sinks: 1,
        reason: "version and node_count are optional SET items (fixed column names)",
        covered_by: "",
        variants: &[
            "UPDATE k8s_clusters SET status = ?, updated_at = ? WHERE id = ?",
            "UPDATE k8s_clusters SET status = ?, updated_at = ?, version = ? WHERE id = ?",
            "UPDATE k8s_clusters SET status = ?, updated_at = ?, node_count = ? WHERE id = ?",
            "UPDATE k8s_clusters SET status = ?, updated_at = ?, version = ?, node_count = ? WHERE id = ?",
        ],
    },
    DynEntry {
        file: "crates/horcrux-convert/tests/migrate_engine.rs",
        func: "make_db",
        sinks: 1,
        reason: "test fixture: a loop over literal statements (the converter reads a horcrux.db copy)",
        covered_by: "",
        variants: &[
            "CREATE TABLE vms (id TEXT PRIMARY KEY, name TEXT, hypervisor TEXT, memory INTEGER, cpus INTEGER, disk_size INTEGER, status TEXT, architecture TEXT, disks TEXT NOT NULL DEFAULT '[]', display TEXT NOT NULL DEFAULT '{}', hardware TEXT NOT NULL DEFAULT '{}')",
            "CREATE TABLE config_objects (kind TEXT, id TEXT, data TEXT, PRIMARY KEY(kind,id))",
            "CREATE TABLE users (id TEXT PRIMARY KEY, username TEXT)",
            "INSERT INTO users VALUES ('u1','admin'),('u2','bob')",
            "INSERT INTO config_objects VALUES ('storage_pool','p1','{\"id\":\"local\",\"pool_type\":\"Directory\",\"path\":\"/var/lib/horcrux/vms\"}'),('storage_pool','p2','{\"id\":\"nas\",\"pool_type\":\"Nfs\",\"path\":\"10.0.0.5:/x\"}'),('storage_pool','p3','{\"id\":\"old\",\"path\":\"/srv/old\"}'),('backup_job','j1','{}'),('firewall_rule','r1','{}'),('firewall_rule','r2','{}')",
            "INSERT INTO vms VALUES ('100','web','qemu',2048,2,20,'running','x86_64','[{\"path\":\"/var/lib/horcrux/vms/100.qcow2\",\"size_gb\":20}]','{}','{\"nets\":[{\"bridge\":\"vmbr0\",\"mac\":\"52:54:00:aa:00:01\"}]}')",
            "INSERT INTO vms VALUES ('101','db','qemu',4096,4,40,'running','x86_64','[{\"path\":\"/var/lib/horcrux/vms/101.qcow2\",\"size_gb\":40}]','{}','{\"nets\":[{\"bridge\":\"vmbr0\",\"mac\":\"52:54:00:aa:00:02\",\"vlan\":20}]}')",
            "INSERT INTO vms VALUES ('102','tv','qemu',1024,1,8,'stopped','x86_64','[]','{}','{\"nets\":[]}')",
        ],
    },
    DynEntry {
        file: "crates/horcrux-convert/tests/migrate_engine.rs",
        func: "sql",
        sinks: 1,
        reason: "test helper that runs the statement its caller passes (two literal callers)",
        covered_by: "",
        variants: &[
            "UPDATE vms SET memory = 8192 WHERE id = '101'",
            "INSERT INTO vms VALUES ('103','new','qemu',512,1,4,'stopped','x86_64','[]','{}','{\"nets\":[]}')",
        ],
    },
];

// ---------------------------------------------------------------------------
// Scanner
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Kind {
    Static(String),
    /// Built at run time; the string says why.
    Dynamic(String),
}

#[derive(Debug, Clone)]
pub(crate) struct Stmt {
    pub file: String,
    pub line: usize,
    pub func: String,
    pub in_test: bool,
    pub kind: Kind,
}

const SINK_FNS: &[&str] = &[
    "query",
    "query_as",
    "query_scalar",
    "query_with",
    "query_as_with",
    "query_scalar_with",
    "raw_sql",
];
/// Methods that take SQL text. Only counted when the first argument is a
/// string (`pool.execute("..")`, `conn.prepare("..")`).
const SINK_METHODS: &[&str] = &[
    "prepare",
    "describe",
    "execute",
    "execute_many",
    "fetch",
    "fetch_all",
    "fetch_one",
    "fetch_optional",
    "execute_batch",
];

type Consts = HashMap<String, Vec<syn::Expr>>;

fn collect_consts(file: &syn::File, out: &mut Consts) {
    struct C<'a>(&'a mut Consts);
    impl<'ast> Visit<'ast> for C<'_> {
        fn visit_item_const(&mut self, i: &'ast syn::ItemConst) {
            self.0
                .entry(i.ident.to_string())
                .or_default()
                .push((*i.expr).clone());
        }
        fn visit_item_static(&mut self, i: &'ast syn::ItemStatic) {
            self.0
                .entry(i.ident.to_string())
                .or_default()
                .push((*i.expr).clone());
        }
        fn visit_impl_item_const(&mut self, i: &'ast syn::ImplItemConst) {
            self.0
                .entry(i.ident.to_string())
                .or_default()
                .push(i.expr.clone());
        }
    }
    C(out).visit_file(file);
}

/// Resolve an expression to its text, or say why it is not a constant.
fn resolve(e: &syn::Expr, consts: &Consts, depth: usize) -> Result<String, String> {
    if depth > 8 {
        return Err("const chain too deep".into());
    }
    match e {
        syn::Expr::Lit(l) => match &l.lit {
            syn::Lit::Str(s) => Ok(s.value()),
            _ => Err("non-string literal".into()),
        },
        syn::Expr::Paren(p) => resolve(&p.expr, consts, depth),
        syn::Expr::Group(g) => resolve(&g.expr, consts, depth),
        syn::Expr::Reference(r) => resolve(&r.expr, consts, depth),
        syn::Expr::Macro(m) => {
            let name = m.mac.path.segments.last().map(|s| s.ident.to_string());
            if name.as_deref() == Some("concat") {
                let args = syn::parse::Parser::parse2(
                    syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated,
                    m.mac.tokens.clone(),
                )
                .map_err(|e| format!("concat! args: {e}"))?;
                let mut s = String::new();
                for a in &args {
                    s.push_str(&resolve(a, consts, depth + 1)?);
                }
                Ok(s)
            } else {
                Err(format!("macro {}!", name.unwrap_or_default()))
            }
        }
        syn::Expr::Path(p) => {
            let name = p.path.segments.last().map(|s| s.ident.to_string());
            let Some(name) = name else {
                return Err("empty path".into());
            };
            match consts.get(&name) {
                Some(v) => {
                    let mut vals = BTreeSet::new();
                    for x in v {
                        vals.insert(resolve(x, consts, depth + 1)?);
                    }
                    if vals.len() == 1 {
                        Ok(vals.into_iter().next().unwrap())
                    } else {
                        Err(format!("const {name} has {} different values", vals.len()))
                    }
                }
                None => Err(format!("variable `{name}`")),
            }
        }
        syn::Expr::MethodCall(_) => Err("method call result".into()),
        // sqlx 0.9 takes `AssertSqlSafe(text)` for a text that is not a `&'static str`: the
        // statement is the text inside.
        syn::Expr::Call(c)
            if c.args.len() == 1
                && matches!(&*c.func, syn::Expr::Path(p)
                    if p.path.segments.last().is_some_and(|s| s.ident == "AssertSqlSafe")) =>
        {
            resolve(&c.args[0], consts, depth + 1)
        }
        syn::Expr::Call(_) => Err("function call result".into()),
        _ => Err("expression".into()),
    }
}

fn is_cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        let p = a.path();
        if p.is_ident("cfg") {
            let mut s = String::new();
            if let syn::Meta::List(l) = &a.meta {
                s = l.tokens.to_string();
            }
            return s.trim() == "test";
        }
        // #[test], #[tokio::test], #[tokio::test(...)]
        p.segments
            .last()
            .map(|s| s.ident == "test")
            .unwrap_or(false)
    })
}

struct Scan<'a> {
    rel: &'a str,
    text: &'a str,
    consts: &'a Consts,
    cursors: HashMap<String, usize>,
    scope: Vec<String>,
    test_depth: usize,
    out: Vec<Stmt>,
    /// SQL-looking string literals per function key.
    fragments: BTreeMap<String, Vec<String>>,
    problems: Vec<String>,
    /// Count of sinks reached through a path starting with `sqlx::`.
    sqlx_path_sinks: usize,
}

impl Scan<'_> {
    fn line_of(&mut self, needle: &str) -> usize {
        let start = self.cursors.get(needle).copied().unwrap_or(0);
        let pos = self.text[start.min(self.text.len())..]
            .find(needle)
            .map(|p| p + start)
            .or_else(|| self.text.find(needle));
        match pos {
            Some(p) => {
                self.cursors.insert(needle.to_string(), p + 1);
                self.text[..p].matches('\n').count() + 1
            }
            None => 0,
        }
    }

    fn func_key(&self) -> String {
        if self.scope.is_empty() {
            "<module>".to_string()
        } else {
            self.scope.join("::")
        }
    }

    fn sink(&mut self, tail: &str, arg: &syn::Expr) {
        let key = self.func_key();
        let (kind, needle) = match resolve(arg, self.consts, 0) {
            Ok(s) => {
                let needle = first_lit_token(arg).unwrap_or_else(|| format!("{tail}("));
                (Kind::Static(s), needle)
            }
            Err(why) => (Kind::Dynamic(why), format!("{tail}({}", arg_head(arg))),
        };
        let line = self.line_of(&needle);
        self.out.push(Stmt {
            file: self.rel.to_string(),
            line,
            func: key,
            in_test: self.test_depth > 0,
            kind,
        });
    }

    fn enter_fn(&mut self, name: String, attrs: &[syn::Attribute], block: &syn::Block) -> bool {
        let t = is_cfg_test(attrs);
        if t {
            self.test_depth += 1;
        }
        self.scope.push(name);
        // SQL-looking fragments of this function, for the drift guard.
        let mut f = Frag(Vec::new());
        f.visit_block(block);
        self.fragments
            .entry(self.func_key())
            .or_default()
            .extend(f.0);
        t
    }
    fn leave_fn(&mut self, t: bool) {
        self.scope.pop();
        if t {
            self.test_depth -= 1;
        }
    }
}

/// How a non-literal argument starts in the source: `&q`, `&format!`, `sql`.
fn arg_head(e: &syn::Expr) -> String {
    match e {
        syn::Expr::Reference(r) => format!("&{}", arg_head(&r.expr)),
        syn::Expr::Path(p) => p
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_default(),
        syn::Expr::Macro(m) => format!(
            "{}!",
            m.mac
                .path
                .segments
                .last()
                .map(|s| s.ident.to_string())
                .unwrap_or_default()
        ),
        _ => String::new(),
    }
}

/// Source text of the first string literal inside an argument expression.
fn first_lit_token(e: &syn::Expr) -> Option<String> {
    match e {
        syn::Expr::Lit(l) => match &l.lit {
            syn::Lit::Str(s) => Some(s.token().to_string()),
            _ => None,
        },
        syn::Expr::Reference(r) => first_lit_token(&r.expr),
        syn::Expr::Paren(r) => first_lit_token(&r.expr),
        syn::Expr::Group(r) => first_lit_token(&r.expr),
        _ => None,
    }
}

struct Frag(Vec<String>);
impl<'ast> Visit<'ast> for Frag {
    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        if let Ok(args) = syn::parse::Parser::parse2(
            syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated,
            m.tokens.clone(),
        ) {
            for a in &args {
                self.visit_expr(a);
            }
        }
    }
    fn visit_lit_str(&mut self, s: &'ast syn::LitStr) {
        let v = s.value();
        // Upper-case SQL words (our statements are written that way; log and
        // error messages are not), or the operators of a WHERE fragment.
        let sqlish = [
            "SELECT ",
            "INSERT ",
            "UPDATE ",
            "DELETE ",
            " FROM ",
            " WHERE ",
            " SET ",
            " ORDER BY",
            " VALUES",
            "VACUUM ",
            "CREATE ",
            " TABLE ",
            " AND ",
            " LIMIT ",
        ]
        .iter()
        .any(|k| v.contains(k))
            || [" = ", ">= ", " < "].iter().any(|k| v.contains(k));
        if sqlish {
            self.0.push(v);
        }
    }
}

impl<'ast> Visit<'ast> for Scan<'_> {
    fn visit_item_mod(&mut self, i: &'ast syn::ItemMod) {
        let t = is_cfg_test(&i.attrs);
        if t {
            self.test_depth += 1;
        }
        syn::visit::visit_item_mod(self, i);
        if t {
            self.test_depth -= 1;
        }
    }
    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        let name = match &*i.self_ty {
            syn::Type::Path(p) => p
                .path
                .segments
                .last()
                .map(|s| s.ident.to_string())
                .unwrap_or_default(),
            _ => "impl".to_string(),
        };
        let t = is_cfg_test(&i.attrs);
        if t {
            self.test_depth += 1;
        }
        self.scope.push(name);
        syn::visit::visit_item_impl(self, i);
        self.scope.pop();
        if t {
            self.test_depth -= 1;
        }
    }
    fn visit_item_fn(&mut self, i: &'ast syn::ItemFn) {
        let t = self.enter_fn(i.sig.ident.to_string(), &i.attrs, &i.block);
        syn::visit::visit_item_fn(self, i);
        self.leave_fn(t);
    }
    fn visit_impl_item_fn(&mut self, i: &'ast syn::ImplItemFn) {
        let t = self.enter_fn(i.sig.ident.to_string(), &i.attrs, &i.block);
        syn::visit::visit_impl_item_fn(self, i);
        self.leave_fn(t);
    }
    fn visit_trait_item_fn(&mut self, i: &'ast syn::TraitItemFn) {
        if let Some(b) = &i.default {
            let t = self.enter_fn(i.sig.ident.to_string(), &i.attrs, b);
            syn::visit::visit_trait_item_fn(self, i);
            self.leave_fn(t);
        }
    }
    fn visit_expr_call(&mut self, i: &'ast syn::ExprCall) {
        if let syn::Expr::Path(p) = &*i.func {
            let segs: Vec<String> = p
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            if let Some(tail) = segs.last() {
                if SINK_FNS.contains(&tail.as_str()) && segs.len() >= 2 && segs[0] == "sqlx" {
                    self.sqlx_path_sinks += 1;
                    if let Some(a) = i.args.first() {
                        let tail = tail.clone();
                        self.sink(&tail, a);
                    }
                }
            }
        }
        syn::visit::visit_expr_call(self, i);
    }
    fn visit_expr_method_call(&mut self, i: &'ast syn::ExprMethodCall) {
        let m = i.method.to_string();
        if SINK_METHODS.contains(&m.as_str()) {
            if let Some(a) = i.args.first() {
                if i.args.len() == 1 && first_lit_token(a).is_some() {
                    self.sink(&m, a);
                }
            }
        }
        syn::visit::visit_expr_method_call(self, i);
    }
    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        // Look inside call-like macros (assert!, vec!, format!, ...).
        let parsed = syn::parse::Parser::parse2(
            syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated,
            m.tokens.clone(),
        );
        match parsed {
            Ok(args) => {
                for a in &args {
                    self.visit_expr(a);
                }
            }
            Err(_) => {
                if m.tokens.to_string().contains("sqlx") {
                    self.problems.push(format!(
                        "{}: macro `{}!` mentions sqlx but its body is not a comma list of expressions; the scanner cannot see inside it",
                        self.rel,
                        m.path.segments.last().map(|s| s.ident.to_string()).unwrap_or_default()
                    ));
                }
            }
        }
        syn::visit::visit_macro(self, m);
    }
}

/// Lines that are not comments, for the text cross-check.
fn code_text(text: &str) -> String {
    text.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) struct Parsed {
    rel: String,
    text: String,
    file: syn::File,
}

pub(crate) fn parse_sources(files: &[(String, String)]) -> Result<Vec<Parsed>, String> {
    let mut v = Vec::new();
    for (rel, text) in files {
        let file = syn::parse_file(text).map_err(|e| format!("{rel}: parse error: {e}"))?;
        v.push(Parsed {
            rel: rel.clone(),
            text: text.clone(),
            file,
        });
    }
    Ok(v)
}

pub(crate) struct Scanned {
    pub stmts: Vec<Stmt>,
    pub fragments: BTreeMap<(String, String), Vec<String>>,
    pub problems: Vec<String>,
}

pub(crate) fn scan(parsed: &[Parsed]) -> Scanned {
    let mut consts = Consts::new();
    for p in parsed {
        collect_consts(&p.file, &mut consts);
    }
    let mut res = Scanned {
        stmts: vec![],
        fragments: BTreeMap::new(),
        problems: vec![],
    };
    for p in parsed {
        let mut s = Scan {
            rel: &p.rel,
            text: &p.text,
            consts: &consts,
            cursors: HashMap::new(),
            scope: vec![],
            test_depth: 0,
            out: vec![],
            fragments: BTreeMap::new(),
            problems: vec![],
            sqlx_path_sinks: 0,
        };
        s.visit_file(&p.file);
        // Cross-check against a plain text count: every `sqlx::query...` the
        // text contains must have been seen as a call.
        let code = code_text(&p.text);
        let mut textual = 0;
        for f in SINK_FNS {
            let pat = format!("sqlx::{f}");
            let mut from = 0;
            while let Some(pos) = code[from..].find(&pat) {
                let end = from + pos + pat.len();
                // `sqlx::query` must not be the prefix of a longer identifier
                // such as `sqlx::query_as`, which is its own SINK_FNS entry.
                let next = code[end..].chars().next().unwrap_or(' ');
                if !(next.is_alphanumeric() || next == '_') {
                    textual += 1;
                }
                from = end;
            }
        }
        if textual != s.sqlx_path_sinks {
            s.problems.push(format!(
                "{}: text mentions sqlx::query*/raw_sql {textual} times but the scanner found {} calls \
                 (a `use sqlx::query`, a macro body or a function pointer hides statements)",
                p.rel, s.sqlx_path_sinks
            ));
        }
        res.problems.extend(s.problems);
        for (k, v) in s.fragments {
            res.fragments
                .entry((p.rel.clone(), k))
                .or_default()
                .extend(v);
        }
        res.stmts.extend(s.out);
    }
    res
}

// ---------------------------------------------------------------------------
// Workspace walk
// ---------------------------------------------------------------------------

pub(crate) fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("horcrux-api has a parent")
        .to_path_buf()
}

/// All `.rs` files of the workspace that mention SQL libraries.
pub(crate) fn read_workspace_sources(root: &Path) -> Vec<(String, String)> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut ents: Vec<_> = rd.flatten().collect();
        ents.sort_by_key(|e| e.file_name());
        for e in ents {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if p.is_dir() {
                if matches!(
                    name.as_str(),
                    "target" | ".git" | "node_modules" | "dist" | "fuzz" | "vendor"
                ) || name.starts_with("target-")
                {
                    continue;
                }
                walk(&p, root, out);
            } else if name.ends_with(".rs") {
                let Ok(text) = std::fs::read_to_string(&p) else {
                    continue;
                };
                if text.contains("sqlx") || text.contains("rusqlite") || text.contains("libsql") {
                    let rel = p.strip_prefix(root).unwrap().to_string_lossy().to_string();
                    // This file holds SQL snippets as test input.
                    if rel == "horcrux-api/src/sql_schema_check.rs" {
                        continue;
                    }
                    out.push((rel, text));
                }
            }
        }
    }
    let mut v = Vec::new();
    walk(root, root, &mut v);
    v
}

// ---------------------------------------------------------------------------
// Schema and checking
// ---------------------------------------------------------------------------

/// Which database a file's statements run against.
#[derive(Debug, PartialEq, Clone, Copy)]
pub(crate) enum Domain {
    /// The main horcrux.db: migrations + run-time tables of other modules.
    Main,
    /// A database of its own, made from the CREATE statements in the same file
    /// (the monitoring history store, the Proxmox `config.db` fixtures).
    SelfDdl,
}

pub(crate) fn domain_of(file: &str) -> Domain {
    match file {
        // history.db: `series`/`chunk`, created by HistoryStore::open itself.
        "crates/horcrux-monitoring/src/monitoring/history_store.rs"
        // Proxmox pmxcfs config.db (`tree`), read by the importer; the test
        // fixture creates it.
        | "horcrux-api/src/api/proxmox_import/adopt.rs"
        // Fixture databases of the converter's engine tests.
        | "crates/horcrux-convert/tests/migrate_engine.rs" => Domain::SelfDdl,
        _ => Domain::Main,
    }
}

async fn mem_pool() -> SqlitePool {
    // One connection: every connection to `:memory:` is a database of its own.
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            "sqlite::memory:"
                .parse::<SqliteConnectOptions>()
                .expect("memory url"),
        )
        .await
        .expect("open in-memory sqlite")
}

/// The main schema: migrations + whatever modules create at run time.
pub(crate) async fn main_schema_pool() -> SqlitePool {
    let pool = mem_pool().await;
    horcrux_core::db::migrations::run_migrations(&pool)
        .await
        .expect("run_migrations");
    horcrux_auth::audit::database::DatabaseAuditLogger::new(pool.clone())
        .init_schema()
        .await
        .expect("audit init_schema");
    pool
}

/// Split a script into statements (no `;` inside literals in our SQL; a
/// statement that does would fail loudly in prepare, never pass silently).
fn split_statements(sql: &str) -> Vec<&str> {
    sql.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

#[derive(Debug)]
pub(crate) struct Failure {
    pub what: String,
    pub sql: String,
    pub error: String,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}\n    SQL: {}\n    sqlite: {}",
            self.what,
            self.sql.trim(),
            self.error
        )
    }
}

/// Prepare every statement of `sql` on `conn`.
pub(crate) async fn prepare_all(
    conn: &mut SqliteConnection,
    what: &str,
    sql: &str,
) -> Vec<Failure> {
    let mut fails = vec![];
    for one in split_statements(sql) {
        if let Err(e) = (&mut *conn)
            .prepare(sqlx::SqlSafeStr::into_sql_str(sqlx::AssertSqlSafe(one)))
            .await
        {
            fails.push(Failure {
                what: what.to_string(),
                sql: one.to_string(),
                error: e.to_string(),
            });
        }
    }
    fails
}

fn is_ddl_create(sql: &str) -> bool {
    let l = sql.trim_start().to_ascii_lowercase();
    l.starts_with("create ")
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Check the allowlist against the scan: every dynamic statement is listed,
/// every entry matches, counts agree, fragments are covered by variants.
pub(crate) fn check_allowlist(sc: &Scanned, allow: &[DynEntry]) -> Vec<String> {
    let mut errs = vec![];
    let mut seen: BTreeMap<(String, String), usize> = BTreeMap::new();
    for s in &sc.stmts {
        if let Kind::Dynamic(why) = &s.kind {
            *seen.entry((s.file.clone(), s.func.clone())).or_default() += 1;
            if !allow.iter().any(|a| a.file == s.file && a.func == s.func) {
                errs.push(format!(
                    "{}:{}: dynamic SQL ({why}) in `{}` is not in DYNAMIC; list it with its variants and a reason, or make it a literal",
                    s.file, s.line, s.func
                ));
            }
        }
    }
    for a in allow {
        let n = seen
            .get(&(a.file.to_string(), a.func.to_string()))
            .copied()
            .unwrap_or(0);
        if n == 0 {
            errs.push(format!(
                "DYNAMIC entry {} :: {} matches no dynamic statement any more; remove it",
                a.file, a.func
            ));
            continue;
        }
        if n != a.sinks {
            errs.push(format!(
                "DYNAMIC entry {} :: {} says {} statements, the code has {n}",
                a.file, a.func, a.sinks
            ));
        }
        if a.reason.trim().is_empty() || (a.variants.is_empty() && a.covered_by.is_empty()) {
            errs.push(format!(
                "DYNAMIC entry {} :: {} needs a reason and variants (or covered_by)",
                a.file, a.func
            ));
        }
        // Drift guard: every SQL fragment of the function must be inside a variant.
        let variants: Vec<String> = a.variants.iter().map(|v| norm(v)).collect();
        // Literals that are statements of their own (checked as such) are no fragments.
        let statics: BTreeSet<&str> = sc
            .stmts
            .iter()
            .filter(|s| s.file == a.file && s.func == a.func)
            .filter_map(|s| match &s.kind {
                Kind::Static(q) => Some(q.as_str()),
                Kind::Dynamic(_) => None,
            })
            .collect();
        if let Some(frags) = sc.fragments.get(&(a.file.to_string(), a.func.to_string())) {
            for f in frags.iter().filter(|f| !statics.contains(f.as_str())) {
                for part in split_placeholders(f) {
                    let part = norm(&part);
                    if part.is_empty() {
                        continue;
                    }
                    if !variants.iter().any(|v| v.contains(&part)) {
                        errs.push(format!(
                            "DYNAMIC entry {} :: {}: the code now contains the SQL fragment {:?} that no listed variant has; update the variants",
                            a.file, a.func, part
                        ));
                    }
                }
            }
        }
    }
    errs
}

/// Split a format string on `{...}` placeholders.
fn split_placeholders(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '{' {
            if chars.peek() == Some(&'{') {
                chars.next();
                cur.push('{');
                continue;
            }
            for d in chars.by_ref() {
                if d == '}' {
                    break;
                }
            }
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out
}

/// Prepare all static statements (and dynamic variants) against the schemas.
/// Returns (statements checked, failures).
pub(crate) async fn check_statements(
    sc: &Scanned,
    allow: &[DynEntry],
    main: &SqlitePool,
) -> (usize, Vec<Failure>) {
    let mut checked = 0usize;
    let mut fails = vec![];
    let mut main_conn = main.acquire().await.expect("acquire");

    // Fixture databases: one per SelfDdl file, from that file's CREATE statements.
    let mut own: BTreeMap<String, SqliteConnection> = BTreeMap::new();
    for s in &sc.stmts {
        if domain_of(&s.file) == Domain::SelfDdl && !own.contains_key(&s.file) {
            let mut c = SqliteConnection::connect("sqlite::memory:")
                .await
                .expect("memory db");
            for t in &sc.stmts {
                if t.file == s.file {
                    if let Kind::Static(q) = &t.kind {
                        if is_ddl_create(q) {
                            for one in split_statements(q) {
                                if let Err(e) =
                                    sqlx::query(sqlx::AssertSqlSafe(one)).execute(&mut c).await
                                {
                                    fails.push(Failure {
                                        what: format!("{}:{} (fixture DDL)", t.file, t.line),
                                        sql: one.to_string(),
                                        error: e.to_string(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
            for a in allow.iter().filter(|a| a.file == s.file) {
                for v in a.variants.iter().filter(|v| is_ddl_create(v)) {
                    if let Err(e) = sqlx::query(sqlx::AssertSqlSafe(v.to_string()))
                        .execute(&mut c)
                        .await
                    {
                        fails.push(Failure {
                            what: format!("{} :: {} (fixture DDL)", a.file, a.func),
                            sql: v.to_string(),
                            error: e.to_string(),
                        });
                    }
                }
            }
            own.insert(s.file.clone(), c);
        }
    }

    for s in &sc.stmts {
        let at = format!("{}:{} in {}", s.file, s.line, s.func);
        match &s.kind {
            Kind::Static(q) => {
                checked += 1;
                if domain_of(&s.file) == Domain::SelfDdl {
                    if is_ddl_create(q) {
                        continue; // executed above
                    }
                    let c = own.get_mut(&s.file).unwrap();
                    fails.extend(prepare_all(c, &at, q).await);
                } else {
                    fails.extend(prepare_all(&mut main_conn, &at, q).await);
                }
            }
            Kind::Dynamic(_) => {}
        }
    }
    // Variants of the dynamic statements.
    for a in allow {
        for (i, v) in a.variants.iter().enumerate() {
            checked += 1;
            let at = format!("{} :: {} (variant {})", a.file, a.func, i + 1);
            if domain_of(a.file) == Domain::SelfDdl {
                if is_ddl_create(v) {
                    continue; // executed above
                }
                if let Some(c) = own.get_mut(a.file) {
                    fails.extend(prepare_all(c, &at, v).await);
                }
            } else {
                fails.extend(prepare_all(&mut main_conn, &at, v).await);
            }
        }
    }
    (checked, fails)
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn src(rel: &str, text: &str) -> Vec<(String, String)> {
        vec![(rel.to_string(), text.to_string())]
    }

    /// Every statement in the workspace prepares against the real schema.
    #[tokio::test]
    async fn every_sql_statement_matches_the_schema() {
        if !cfg!(feature = "nas") {
            eprintln!(
                "SKIPPED: the SQL schema check needs the feature set of `--all-features` (nas migrations)"
            );
            return;
        }
        let root = workspace_root();
        let files = read_workspace_sources(&root);
        assert!(
            files.len() > 10,
            "found only {} files with SQL under {}",
            files.len(),
            root.display()
        );
        let parsed = parse_sources(&files).unwrap_or_else(|e| panic!("{e}"));
        let sc = scan(&parsed);
        let mut errors: Vec<String> = sc.problems.clone();
        errors.extend(check_allowlist(&sc, DYNAMIC));

        let pool = main_schema_pool().await;
        let (checked, fails) = check_statements(&sc, DYNAMIC, &pool).await;
        for f in &fails {
            errors.push(f.to_string());
        }
        println!("SQL statements checked: {checked}");
        if let Ok(p) = std::env::var("HX_SQL_COUNT_FILE") {
            std::fs::write(&p, format!("{checked}\n")).expect("write HX_SQL_COUNT_FILE");
        }
        assert!(
            checked > 100,
            "only {checked} statements found; the scanner is broken"
        );
        assert!(
            errors.is_empty(),
            "{} SQL problem(s):\n\n{}\n",
            errors.len(),
            errors.join("\n\n")
        );
    }

    async fn tiny_schema() -> SqlitePool {
        let pool = mem_pool().await;
        sqlx::query("CREATE TABLE t (id TEXT PRIMARY KEY, a INTEGER NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    /// Red proof: a statement with a bad column makes the checker fail, a good
    /// one passes; literals in all the shapes the codebase uses are found.
    #[tokio::test]
    async fn checker_fails_on_a_bad_column() {
        let code = r##"
            const Q: &str = "SELECT id FROM t WHERE id = ?";
            const BAD: &str = concat!("SELECT ", "nope", " FROM t");
            async fn good(p: &sqlx::SqlitePool) {
                sqlx::query("INSERT INTO t (id, a) VALUES (?, ?)").execute(p).await.unwrap();
                sqlx::query_as::<_, (String,)>(Q).fetch_all(p).await.unwrap();
                sqlx::query(r#"
                    SELECT a
                    FROM t
                "#).execute(p).await.unwrap();
            }
            async fn bad(p: &sqlx::SqlitePool) {
                sqlx::query(BAD).execute(p).await.unwrap();
                sqlx::query("SELECT id, missing_col FROM t").execute(p).await.unwrap();
                sqlx::query("UPDATE nosuchtable SET a = 1").execute(p).await.unwrap();
            }
        "##;
        let parsed = parse_sources(&src("x/y.rs", code)).unwrap();
        let sc = scan(&parsed);
        assert!(sc.problems.is_empty(), "{:?}", sc.problems);
        assert_eq!(sc.stmts.len(), 6, "{:?}", sc.stmts);
        assert!(sc.stmts.iter().all(|s| matches!(s.kind, Kind::Static(_))));
        // Line numbers point at the literal.
        let l = sc
            .stmts
            .iter()
            .find(|s| matches!(&s.kind, Kind::Static(q) if q.contains("missing_col")))
            .unwrap();
        assert_eq!(l.line, 14);

        let pool = tiny_schema().await;
        let (checked, fails) = check_statements(&sc, &[], &pool).await;
        assert_eq!(checked, 6);
        let all = fails
            .iter()
            .map(|f| f.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(fails.len(), 3, "{all}");
        assert!(all.contains("no such column: nope"), "{all}");
        assert!(all.contains("no such column: missing_col"), "{all}");
        assert!(all.contains("no such table: nosuchtable"), "{all}");
        assert!(all.contains("x/y.rs:14"), "{all}");
        // Only the three bad ones fail: the good function is clean.
        assert!(!all.contains("INSERT INTO t"), "{all}");
    }

    /// A bad column inside an allowlisted dynamic variant fails as well.
    #[tokio::test]
    async fn dynamic_variants_are_prepared() {
        static BAD_VARIANT: &[DynEntry] = &[DynEntry {
            file: "x/y.rs",
            func: "upd",
            sinks: 1,
            reason: "test",
            covered_by: "",
            variants: &["UPDATE t SET a = ?", "UPDATE t SET b = ?"],
        }];
        let code = r#"
            async fn upd(p: &sqlx::SqlitePool, col: bool) {
                let q = if col { "UPDATE t SET a = ?" } else { "UPDATE t SET b = ?" };
                sqlx::query(q).execute(p).await.unwrap();
            }
        "#;
        let parsed = parse_sources(&src("x/y.rs", code)).unwrap();
        let sc = scan(&parsed);
        assert!(check_allowlist(&sc, BAD_VARIANT).is_empty());
        let pool = tiny_schema().await;
        let (checked, fails) = check_statements(&sc, BAD_VARIANT, &pool).await;
        assert_eq!(checked, 2);
        assert_eq!(fails.len(), 1);
        assert!(fails[0].to_string().contains("no such column: b"));
    }

    /// Dynamic SQL must be listed; stale and drifting entries fail.
    #[test]
    fn allowlist_is_enforced() {
        let code = r#"
            async fn build(p: &sqlx::SqlitePool, w: &str) {
                let q = format!("SELECT a FROM t WHERE {w}");
                sqlx::query(&q).execute(p).await.unwrap();
            }
        "#;
        let parsed = parse_sources(&src("x/y.rs", code)).unwrap();
        let sc = scan(&parsed);
        assert_eq!(sc.stmts.len(), 1);
        assert!(matches!(sc.stmts[0].kind, Kind::Dynamic(_)));
        // Not listed.
        let e = check_allowlist(&sc, &[]);
        assert_eq!(e.len(), 1, "{e:?}");
        assert!(e[0].contains("not in DYNAMIC"));
        // Listed correctly.
        static OK: &[DynEntry] = &[DynEntry {
            file: "x/y.rs",
            func: "build",
            sinks: 1,
            reason: "w is a fixed list",
            covered_by: "",
            variants: &["SELECT a FROM t WHERE id = ?"],
        }];
        assert!(check_allowlist(&sc, OK).is_empty());
        // Stale entry.
        static STALE: &[DynEntry] = &[DynEntry {
            file: "x/y.rs",
            func: "gone",
            sinks: 1,
            reason: "r",
            covered_by: "",
            variants: &["SELECT 1"],
        }];
        let e = check_allowlist(&sc, &[OK[0].clone_entry(), STALE[0].clone_entry()]);
        assert_eq!(e.len(), 1, "{e:?}");
        assert!(e[0].contains("matches no dynamic statement"));
        // Drift: the code's SQL fragment is not in any variant.
        static DRIFT: &[DynEntry] = &[DynEntry {
            file: "x/y.rs",
            func: "build",
            sinks: 1,
            reason: "r",
            covered_by: "",
            variants: &["SELECT b FROM t"],
        }];
        let e = check_allowlist(&sc, DRIFT);
        assert_eq!(e.len(), 1, "{e:?}");
        assert!(e[0].contains("no listed variant"));
    }

    impl DynEntry {
        fn clone_entry(&self) -> DynEntry {
            DynEntry {
                file: self.file,
                func: self.func,
                sinks: self.sinks,
                reason: self.reason,
                covered_by: self.covered_by,
                variants: self.variants,
            }
        }
    }

    /// The text cross-check catches a call the AST walk cannot see.
    #[test]
    fn hidden_calls_are_reported() {
        let code = r#"
            use sqlx::query;
            fn f() { let _ = query("SELECT 1"); }
        "#;
        let parsed = parse_sources(&src("x/y.rs", code)).unwrap();
        let sc = scan(&parsed);
        assert_eq!(sc.problems.len(), 1, "{:?}", sc.problems);
    }

    /// An old database (the migrations before the additive ones of this
    /// change) keeps its rows and keeps working after the new migrations.
    #[tokio::test]
    async fn old_databases_upgrade_in_place() {
        if !cfg!(feature = "nas") {
            eprintln!("SKIPPED: needs --all-features (nas migrations)");
            return;
        }
        let pool = mem_pool().await;
        // The database main 81a9aff9 built, loaded as a frozen dump.
        let dump = include_str!("sql_schema_check_old_main.sql");
        let mut old_stmts = 0;
        for stmt in dump
            .split("\n--@@\n")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let stmt: String = stmt
                .lines()
                .filter(|l| !l.starts_with("--"))
                .collect::<Vec<_>>()
                .join("\n");
            if stmt.trim().is_empty() {
                continue;
            }
            sqlx::query(sqlx::AssertSqlSafe(stmt.to_string()))
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("{e}: {stmt}"));
            old_stmts += 1;
        }
        assert!(old_stmts > 50, "dump too small: {old_stmts}");
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, realm) VALUES ('u1','alice','x','admin','local')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO nas_shares (id, name, path, owner_user, enabled, created_at, updated_at) VALUES ('s1','media','/srv/media','alice',1,1,1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let old_tables: BTreeSet<String> = table_names(&pool).await;

        horcrux_core::db::migrations::run_migrations(&pool)
            .await
            .expect("new migration set on an old database");
        // A second run changes nothing.
        horcrux_core::db::migrations::run_migrations(&pool)
            .await
            .expect("idempotent");
        // Nothing dropped, rows intact.
        let new_tables = table_names(&pool).await;
        // Tables a migration retires on purpose (034: the old NAS job scheduler).
        const RETIRED: [&str; 3] = [
            "nas_scheduled_jobs",
            "nas_job_history",
            "nas_job_dependencies",
        ];
        let lost: Vec<&String> = old_tables
            .difference(&new_tables)
            .filter(|t| !RETIRED.contains(&t.as_str()))
            .collect();
        assert!(lost.is_empty(), "tables lost: {lost:?}");
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE username = 'alice'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1);
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM nas_shares WHERE name = 'media'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1);

        // And every statement of the workspace prepares on the upgraded DB.
        horcrux_auth::audit::database::DatabaseAuditLogger::new(pool.clone())
            .init_schema()
            .await
            .unwrap();
        let files = read_workspace_sources(&workspace_root());
        let sc = scan(&parse_sources(&files).unwrap());
        let (checked, fails) = check_statements(&sc, DYNAMIC, &pool).await;
        assert!(checked > 100);
        assert!(
            fails.is_empty(),
            "{}",
            fails
                .iter()
                .map(|f| f.to_string())
                .collect::<Vec<_>>()
                .join("\n\n")
        );
    }

    async fn table_names(pool: &SqlitePool) -> BTreeSet<String> {
        sqlx::query_scalar::<_, String>("SELECT name FROM sqlite_master WHERE type = 'table'")
            .fetch_all(pool)
            .await
            .unwrap()
            .into_iter()
            .collect()
    }
}

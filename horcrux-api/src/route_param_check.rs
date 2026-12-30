//! Every route's handler takes exactly the path parameters the route gives.
//!
//! Why: axum checks `Path<(A, B)>` against the route only when a request
//! arrives. A handler that wants two parameters on a route with one compiles,
//! and every call answers 500 "Wrong number of path arguments"
//! (`DELETE /api/nas/iscsi/luns/:lun_id` and `.../acls/:acl_id` never worked).
//!
//! The test reads all `.rs` files of `horcrux-api/src` with `syn`:
//!
//! 1. every `.route("/path/:a/:b", get(handler).post(other))` call gives the
//!    route's parameters (`:name` and `*name` segments);
//! 2. every free `fn` with a `Path<T>` extractor gives what it wants: a tuple
//!    wants its length, a struct wants its field names, anything else one.
//!    A handler compiled in two variants (`#[cfg(feature)]` and its stub) is
//!    checked in both;
//! 3. a handler is looked up in its own file, else by name (with the module
//!    named in the route as a tie-break). Handlers that cannot be found or are
//!    closures are counted: more than [`MAX_UNRESOLVED`] fails the test, so a
//!    parser that stops seeing routes cannot pass.
//!
//! Test name: `route_param_check::every_handler_takes_the_paths_parameters_of_its_route`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use syn::visit::Visit;

/// Handlers the parser may fail to resolve (closures, names defined in macros).
/// Handlers defined outside this crate's sources that extract no `Path` at all.
const EXTERNAL_WITHOUT_PATH: &[&str] = &["websocket::ws_handler"];

const MAX_UNRESOLVED: usize = 8;
/// A parser that sees fewer routes than this has stopped working.
const MIN_ROUTES: usize = 900;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Want {
    /// `Path<(A, B)>` or a single type: this many parameters.
    Count(usize),
    /// `Path<SomeStruct>`: these field names.
    Names(BTreeSet<String>),
    /// `Path<HashMap<..>>`, `Path<Vec<..>>`: takes any.
    Any,
}

#[derive(Default)]
struct Fns {
    /// fn name -> (file, wants of each variant)
    by_name: BTreeMap<String, Vec<(String, Vec<Want>)>>,
    structs: BTreeMap<String, BTreeSet<String>>,
}

struct Routes {
    /// (file, route path, handler path segments)
    found: Vec<(String, String, Vec<String>)>,
    unresolved_exprs: usize,
}

fn last_segment_is<'a>(ty: &'a syn::Type, name: &str) -> Option<&'a syn::PathArguments> {
    if let syn::Type::Path(p) = ty {
        let seg = p.path.segments.last()?;
        if seg.ident == name {
            return Some(&seg.arguments);
        }
    }
    None
}

fn want_of(ty: &syn::Type, structs: &BTreeMap<String, BTreeSet<String>>) -> Want {
    match ty {
        syn::Type::Tuple(t) => Want::Count(t.elems.len()),
        syn::Type::Paren(p) => want_of(&p.elem, structs),
        syn::Type::Path(p) => {
            let seg = p.path.segments.last().expect("a path has a segment");
            let name = seg.ident.to_string();
            match name.as_str() {
                "HashMap" | "BTreeMap" | "Vec" | "Value" => Want::Any,
                "String" | "str" | "Uuid" | "bool" | "char" | "usize" | "isize" | "u8" | "u16"
                | "u32" | "u64" | "u128" | "i8" | "i16" | "i32" | "i64" | "i128" | "f32"
                | "f64" => Want::Count(1),
                other => match structs.get(other) {
                    Some(fields) => Want::Names(fields.clone()),
                    // an unknown newtype: a single value
                    None => Want::Count(1),
                },
            }
        }
        _ => Want::Count(1),
    }
}

/// The `T` of every `Path<T>` in a fn signature (normally zero or one).
fn path_types(sig: &syn::Signature) -> Vec<syn::Type> {
    let mut out = Vec::new();
    for arg in &sig.inputs {
        let syn::FnArg::Typed(pt) = arg else { continue };
        if let Some(syn::PathArguments::AngleBracketed(a)) = last_segment_is(&pt.ty, "Path") {
            if let Some(syn::GenericArgument::Type(t)) = a.args.first() {
                out.push(t.clone());
            }
        }
    }
    out
}

struct Collect<'a> {
    file: &'a str,
    raw: &'a mut Vec<(String, String, syn::Signature)>,
    structs: &'a mut BTreeMap<String, BTreeSet<String>>,
    routes: &'a mut Routes,
    /// `use a::b as c`: c -> b
    aliases: &'a mut BTreeMap<String, (String, Option<String>)>,
    /// `macro_rules! m`: the `Path<T>` types its body extracts
    macro_paths: &'a mut BTreeMap<String, Vec<syn::Type>>,
    /// (macro name, identifiers its invocation passes): handlers it generates
    macro_calls: &'a mut Vec<(String, String, Vec<String>)>,
}

/// The `T` of every `Path<T>` in the text of a macro body.
fn path_types_in_text(text: &str) -> Vec<syn::Type> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("Path <") {
        rest = &rest[i + "Path <".len()..];
        // balance the angle brackets of this Path<...>
        let mut depth = 1;
        let mut end = None;
        for (j, ch) in rest.char_indices() {
            match ch {
                '<' => depth += 1,
                '>' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(j);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        if let Ok(t) = syn::parse_str::<syn::Type>(&rest[..end]) {
            out.push(t);
        }
        rest = &rest[end..];
    }
    out
}

/// alias -> (original name, the module it was imported from)
fn use_renames(
    tree: &syn::UseTree,
    module: Option<String>,
    out: &mut BTreeMap<String, (String, Option<String>)>,
) {
    match tree {
        syn::UseTree::Path(p) => use_renames(&p.tree, Some(p.ident.to_string()), out),
        syn::UseTree::Rename(r) => {
            out.insert(r.rename.to_string(), (r.ident.to_string(), module));
        }
        syn::UseTree::Group(g) => g
            .items
            .iter()
            .for_each(|t| use_renames(t, module.clone(), out)),
        _ => {}
    }
}

fn lit_str(e: &syn::Expr) -> Option<String> {
    match e {
        syn::Expr::Lit(l) => match &l.lit {
            syn::Lit::Str(s) => Some(s.value()),
            _ => None,
        },
        syn::Expr::Group(g) => lit_str(&g.expr),
        syn::Expr::Paren(p) => lit_str(&p.expr),
        _ => None,
    }
}

const METHODS: &[&str] = &[
    "get", "post", "put", "delete", "patch", "head", "options", "any",
];

/// Handler paths of a method router expression: `get(a).post(b)`, `routing::get(a)`.
fn handlers_of(e: &syn::Expr, out: &mut Vec<Vec<String>>, closures: &mut usize) {
    match e {
        syn::Expr::MethodCall(m) => {
            if METHODS.contains(&m.method.to_string().as_str()) {
                if let Some(a) = m.args.first() {
                    handler_arg(a, out, closures);
                }
            }
            handlers_of(&m.receiver, out, closures);
        }
        syn::Expr::Call(c) => {
            if let syn::Expr::Path(p) = &*c.func {
                let last = p.path.segments.last().map(|s| s.ident.to_string());
                if last.is_some_and(|l| METHODS.contains(&l.as_str())) {
                    if let Some(a) = c.args.first() {
                        handler_arg(a, out, closures);
                    }
                }
            }
        }
        syn::Expr::Paren(p) => handlers_of(&p.expr, out, closures),
        _ => {}
    }
}

fn handler_arg(a: &syn::Expr, out: &mut Vec<Vec<String>>, closures: &mut usize) {
    match a {
        syn::Expr::Path(p) => out.push(
            p.path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect(),
        ),
        _ => *closures += 1,
    }
}

impl<'ast> Visit<'ast> for Collect<'_> {
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        self.raw.push((
            self.file.to_string(),
            f.sig.ident.to_string(),
            f.sig.clone(),
        ));
        syn::visit::visit_item_fn(self, f);
    }
    fn visit_item_use(&mut self, u: &'ast syn::ItemUse) {
        use_renames(&u.tree, None, self.aliases);
    }
    fn visit_item_macro(&mut self, m: &'ast syn::ItemMacro) {
        if let Some(name) = &m.ident {
            // macro_rules! name { ... }
            let t = path_types_in_text(&m.mac.tokens.to_string());
            if !t.is_empty() {
                self.macro_paths.insert(name.to_string(), t);
            }
        } else if let Some(seg) = m.mac.path.segments.last() {
            // name!(a, b, c); at item level: the identifiers it is given
            let idents: Vec<String> = m
                .mac
                .tokens
                .to_string()
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .filter(|w| !w.is_empty() && !w.starts_with(|c: char| c.is_ascii_digit()))
                .map(str::to_string)
                .collect();
            self.macro_calls
                .push((seg.ident.to_string(), self.file.to_string(), idents));
        }
    }
    fn visit_item_struct(&mut self, s: &'ast syn::ItemStruct) {
        if let syn::Fields::Named(n) = &s.fields {
            let names = n
                .named
                .iter()
                .map(|f| {
                    // `#[serde(rename = "x")]` changes the URL name
                    let mut name = f.ident.as_ref().expect("named").to_string();
                    for a in &f.attrs {
                        if a.path().is_ident("serde") {
                            let _ = a.parse_nested_meta(|m| {
                                if m.path.is_ident("rename") {
                                    let v: syn::LitStr = m.value()?.parse()?;
                                    name = v.value();
                                } else if m.input.peek(syn::Token![=]) {
                                    let _: syn::Expr = m.value()?.parse()?;
                                }
                                Ok(())
                            });
                        }
                    }
                    name
                })
                .collect();
            self.structs.insert(s.ident.to_string(), names);
        }
    }
    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        if m.method == "route" && m.args.len() == 2 {
            if let Some(path) = lit_str(&m.args[0]) {
                let mut hs = Vec::new();
                let mut closures = 0;
                handlers_of(&m.args[1], &mut hs, &mut closures);
                self.routes.unresolved_exprs += closures;
                for h in hs {
                    self.routes
                        .found
                        .push((self.file.to_string(), path.clone(), h));
                }
            }
        }
        syn::visit::visit_expr_method_call(self, m);
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut ents: Vec<_> = rd.flatten().collect();
    ents.sort_by_key(|e| e.file_name());
    for e in ents {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn route_params(path: &str) -> Vec<String> {
    path.split('/')
        .filter_map(|s| s.strip_prefix(':').or_else(|| s.strip_prefix('*')))
        .map(str::to_string)
        .collect()
}

/// The problems found in `files` (file name, source): empty when every handler
/// takes the parameters of its route. `(problems, routes seen, unresolved)`.
fn check(files: &[(String, String)]) -> (Vec<String>, usize, Vec<String>) {
    let mut raw = Vec::new();
    let mut structs = BTreeMap::new();
    let mut aliases = BTreeMap::new();
    let mut macro_paths = BTreeMap::new();
    let mut macro_calls = Vec::new();
    let mut routes = Routes {
        found: Vec::new(),
        unresolved_exprs: 0,
    };
    for (name, src) in files {
        let Ok(ast) = syn::parse_file(src) else {
            panic!("{name} does not parse");
        };
        let mut c = Collect {
            file: name,
            raw: &mut raw,
            structs: &mut structs,
            routes: &mut routes,
            aliases: &mut aliases,
            macro_paths: &mut macro_paths,
            macro_calls: &mut macro_calls,
        };
        c.visit_file(&ast);
    }
    let mut fns = Fns {
        structs,
        ..Default::default()
    };
    for (file, name, sig) in raw {
        let wants: Vec<Want> = path_types(&sig)
            .iter()
            .map(|t| want_of(t, &fns.structs))
            .collect();
        let entry = fns.by_name.entry(name).or_default();
        match entry.iter_mut().find(|(f, _)| *f == file) {
            Some((_, v)) => v.extend(wants),
            None => entry.push((file, wants)),
        }
    }

    // handlers a macro generates (`guest_handlers!(kind, vm_save, ..)`) take the `Path<T>`s of the macro body
    for (mac, file, idents) in &macro_calls {
        let Some(types) = macro_paths.get(mac) else {
            continue;
        };
        let wants: Vec<Want> = types.iter().map(|t| want_of(t, &fns.structs)).collect();
        for id in idents {
            fns.by_name
                .entry(id.clone())
                .or_default()
                .push((file.clone(), wants.clone()));
        }
    }

    let mut problems = Vec::new();
    let mut unresolved: Vec<String> = (0..routes.unresolved_exprs)
        .map(|_| "(a closure or expression, not a named handler)".to_string())
        .collect();
    for (file, route, handler) in &routes.found {
        let name = handler.last().expect("a path has a segment");
        let (name, alias_module) = match aliases.get(name) {
            Some((orig, module)) if !fns.by_name.contains_key(name) => (orig, module.as_ref()),
            _ => (name, None),
        };
        if EXTERNAL_WITHOUT_PATH.contains(&handler.join("::").as_str()) {
            continue;
        }
        let Some(defs) = fns.by_name.get(name) else {
            unresolved.push(format!(
                "{route}: {} (no fn of that name)",
                handler.join("::")
            ));
            continue;
        };
        let def = defs
            .iter()
            .find(|(f, _)| f == file)
            .or_else(|| (defs.len() == 1).then(|| &defs[0]))
            .or_else(|| {
                // `drain::list`: the module named before the handler
                let module = handler.iter().rev().nth(1).or(alias_module)?;
                let mut hit = defs.iter().filter(|(f, _)| {
                    f.ends_with(&format!("{module}.rs")) || f.contains(&format!("/{module}/"))
                });
                let first = hit.next()?;
                hit.next().is_none().then_some(first)
            });
        // several files define that name and none is the route's own: fine when they all agree
        let agreed = defs
            .first()
            .filter(|(_, w0)| defs.iter().all(|(_, w)| w == w0));
        let Some((_, wants)) = def.or(agreed) else {
            unresolved.push(format!(
                "{route}: {} (defined in several files)",
                handler.join("::")
            ));
            continue;
        };
        let have = route_params(route);
        for w in wants {
            let bad = match w {
                Want::Any => false,
                Want::Count(n) => *n != have.len(),
                Want::Names(names) => {
                    names.len() != have.len() || !names.iter().all(|n| have.contains(n))
                }
            };
            if bad {
                problems.push(format!(
                    "{route} ({file}): handler {} takes {} but the route gives {have:?}",
                    handler.join("::"),
                    match w {
                        Want::Count(n) => format!("{n} path parameter(s)"),
                        Want::Names(n) => format!("the fields {n:?}"),
                        Want::Any => unreachable!(),
                    }
                ));
            }
        }
    }
    problems.sort();
    problems.dedup();
    (problems, routes.found.len(), unresolved)
}

fn read_sources() -> Vec<(String, String)> {
    let root = std::env::var("HX_ROUTE_CHECK_ROOT")
        .unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_string());
    let src = Path::new(&root).join("src");
    let mut paths = Vec::new();
    rust_files(&src, &mut paths);
    // the handler modules compiled in their own crate (crates/horcrux-api-handlers, 2026-12-30)
    rust_files(
        &Path::new(&root).join("../crates/horcrux-api-handlers/src"),
        &mut paths,
    );
    paths
        .into_iter()
        .map(|p| {
            let rel = p
                .strip_prefix(&root)
                .unwrap_or(&p)
                .to_string_lossy()
                .to_string();
            let text = std::fs::read_to_string(&p).expect("a source file reads");
            (rel, text)
        })
        .collect()
}

#[test]
fn every_handler_takes_the_paths_parameters_of_its_route() {
    let (problems, routes, unresolved) = check(&read_sources());
    assert!(
        routes >= MIN_ROUTES,
        "the checker saw only {routes} routes: it no longer reads the router"
    );
    assert!(
        unresolved.len() <= MAX_UNRESOLVED,
        "{} handlers could not be resolved (limit {MAX_UNRESOLVED}):\n{}",
        unresolved.len(),
        unresolved.join("\n")
    );
    assert!(
        problems.is_empty(),
        "routes whose handler wants other path parameters than the route gives \
         (every call answers 500 'Wrong number of path arguments'):\n{}",
        problems.join("\n")
    );
}

/// The checker's own proof: the old iSCSI bug is found, the fix and the other
/// shapes pass.
#[test]
fn the_param_checker_finds_a_handler_that_wants_more_parameters_than_its_route() {
    let bad = r#"
        use axum::extract::Path;
        fn routes() -> Router {
            Router::new()
                .route("/api/nas/iscsi/luns/:lun_id", delete(del_lun))
                .route("/api/x/:a", get(one).post(two))
        }
        async fn del_lun(Path(params): Path<(String, u32)>) {}
        async fn one(Path(id): Path<String>) {}
        async fn two(Path((a, b)): Path<(String, String)>) {}
    "#;
    let (problems, routes, _) = check(&[("t.rs".into(), bad.into())]);
    assert_eq!(routes, 3);
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(problems[0].contains("/api/nas/iscsi/luns/:lun_id") && problems[0].contains("2 path"));
    assert!(problems[1].contains("/api/x/:a") && problems[1].contains("two"));

    let good = r#"
        #[derive(serde::Deserialize)]
        struct P { id: String, #[serde(rename = "vm")] vm_id: String }
        fn routes() -> Router {
            Router::new()
                .route("/api/t/:target_id/luns/:lun_id", delete(del))
                .route("/api/s/:id/:vm", get(by_struct))
                .route("/api/m/:a/:b", get(any_map))
                .route("/api/f/*rest", get(one))
        }
        #[cfg(feature = "x")]
        async fn del(Path((t, l)): Path<(String, u32)>) {}
        #[cfg(not(feature = "x"))]
        async fn del(Path((t, l)): Path<(String, u32)>) {}
        async fn by_struct(Path(p): Path<P>) {}
        async fn any_map(Path(m): Path<std::collections::HashMap<String, String>>) {}
        async fn one(Path(p): Path<String>) {}
    "#;
    let (problems, routes, _) = check(&[("t.rs".into(), good.into())]);
    assert_eq!(routes, 4);
    assert!(problems.is_empty(), "{problems:?}");

    // a stub variant that still has the old shape is found too
    let stub = r#"
        fn routes() -> Router { Router::new().route("/api/t/:a/l/:b", delete(del)) }
        #[cfg(feature = "x")]
        async fn del(Path((a, b)): Path<(String, u32)>) {}
        #[cfg(not(feature = "x"))]
        async fn del(Path(_id): Path<String>) {}
    "#;
    let (problems, _, _) = check(&[("t.rs".into(), stub.into())]);
    assert_eq!(problems.len(), 1, "{problems:?}");
}

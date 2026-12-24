//! The v2 route table. ONE line per lane, so lanes never edit the same line: each lane owns a module under `pages/` that
//! exports `ROUTES` (path pattern, title, view). A pattern is `/a/b`, `/a/:id` (one segment) or `/a/*rest` (the rest).
//! A path that is not in this table is not a v2 page: the classic UI loads it (see `world.rs`).
//!
//! Adding a page: add it to YOUR lane's `ROUTES` in `pages/<lane>/mod.rs`. Never edit another lane's file and never add a
//! line here except the one that already points at your module.

use leptos::*;
use std::collections::HashMap;

pub struct Route {
    pub pattern: &'static str,
    /// Page title without the product suffix: "Overview".
    pub title: &'static str,
    /// The page body (inside the shell). `fn` pointer so the tables can be `static`.
    pub view: fn() -> View,
    /// Full-screen pages (login, console) draw without the shell.
    pub bare: bool,
}

impl Route {
    pub const fn new(pattern: &'static str, title: &'static str, view: fn() -> View) -> Self {
        Self {
            pattern,
            title,
            view,
            bare: false,
        }
    }
    pub const fn bare(pattern: &'static str, title: &'static str, view: fn() -> View) -> Self {
        Self {
            pattern,
            title,
            view,
            bare: true,
        }
    }
}

/// All routes, lane by lane. One `extend` line per lane.
pub fn table() -> Vec<&'static Route> {
    let mut t: Vec<&'static Route> = Vec::new();
    t.extend(super::pages::shell_pages::ROUTES.iter()); // lane A: overview, login, error and empty pages, kit gallery
    t.extend(super::pages::guests::ROUTES.iter()); // lane B
    t.extend(super::pages::console::ROUTES.iter()); // lane C
    t.extend(super::pages::storage::ROUTES.iter()); // lane D
    t.extend(super::pages::network::ROUTES.iter()); // lane E
    t.extend(super::pages::backups::ROUTES.iter()); // lane F
    t.extend(super::pages::settings::ROUTES.iter()); // lane G
    t
}

/// Match `path` (no query) against `pattern`. Returns the named segments.
pub fn match_pattern(pattern: &str, path: &str) -> Option<HashMap<String, String>> {
    let path = path.split(['?', '#']).next().unwrap_or("");
    let pat: Vec<&str> = pattern
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let seg: Vec<&str> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let mut out = HashMap::new();
    for (i, p) in pat.iter().enumerate() {
        if let Some(name) = p.strip_prefix('*') {
            out.insert(name.to_string(), seg.get(i..).unwrap_or(&[]).join("/"));
            return Some(out);
        }
        let s = seg.get(i)?;
        if let Some(name) = p.strip_prefix(':') {
            out.insert(
                name.to_string(),
                urlencoding::decode(s)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| s.to_string()),
            );
        } else if p != s {
            return None;
        }
    }
    (pat.len() == seg.len()).then_some(out)
}

/// The route for `path`, most specific first (exact before `:param` before `*rest`).
pub fn resolve(path: &str) -> Option<(&'static Route, HashMap<String, String>)> {
    let mut best: Option<(u32, &'static Route, HashMap<String, String>)> = None;
    for r in table() {
        if let Some(p) = match_pattern(r.pattern, path) {
            let score = r
                .pattern
                .split('/')
                .map(|s| {
                    if s.starts_with('*') {
                        0
                    } else if s.starts_with(':') {
                        1
                    } else {
                        3
                    }
                })
                .sum::<u32>();
            if best.as_ref().is_none_or(|b| score > b.0) {
                best = Some((score, r, p));
            }
        }
    }
    best.map(|(_, r, p)| (r, p))
}

/// Segments of the matched route, for pages: `let id = use_param("id");`.
#[derive(Clone, Copy)]
pub struct Params(pub RwSignal<HashMap<String, String>>);

pub fn use_param(name: &str) -> Option<String> {
    use_context::<Params>().and_then(|p| p.0.with(|m| m.get(name).cloned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        assert!(match_pattern("/", "/").is_some());
        assert!(match_pattern("/", "/x").is_none());
        assert_eq!(
            match_pattern("/guests/:id", "/guests/101").unwrap()["id"],
            "101"
        );
        assert!(match_pattern("/guests/:id", "/guests").is_none());
        assert!(match_pattern("/guests/:id", "/guests/1/2").is_none());
        assert_eq!(match_pattern("/a/*rest", "/a/b/c").unwrap()["rest"], "b/c");
        assert_eq!(match_pattern("/a/*rest", "/a").unwrap()["rest"], "");
        assert_eq!(
            match_pattern("/vm/:id", "/vm/a%20b?x=1").unwrap()["id"],
            "a b"
        );
    }

    #[test]
    fn the_foundation_routes_exist_and_never_overlap_by_accident() {
        let t = table();
        for p in ["/", "/login", "/ui2/components", "/ui2/error", "/ui2/empty"] {
            assert!(resolve(p).is_some(), "{p}");
        }
        let mut seen = std::collections::HashSet::new();
        for r in &t {
            assert!(
                seen.insert(r.pattern),
                "pattern {} is listed twice",
                r.pattern
            );
        }
        assert!(
            resolve("/system/config").is_none(),
            "classic pages are not v2 pages until a lane ports them"
        );
    }
}

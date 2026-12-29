//! Generates the area registry for src/app/routes/ (see the header of
//! src/app/routes/mod.rs): one `mod`, one `.merge()` and one `start` call per
//! area file, so registering a route area needs no edit to a shared file.

use std::fmt::Write as _;
use std::path::Path;

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let dir = Path::new(&manifest).join("src/app/routes");
    println!("cargo:rerun-if-changed=src/app/routes");
    println!("cargo:rerun-if-changed=build.rs");

    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("src/app/routes")
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".rs") && n != "mod.rs")
        .map(|n| n.trim_end_matches(".rs").to_string())
        .collect();
    names.sort();

    let mut mods = String::new();
    let mut routes = String::new();
    let mut starts = String::new();
    let mut areas = String::new();
    for name in &names {
        let path = dir.join(format!("{name}.rs"));
        println!("cargo:rerun-if-changed={}", path.display());
        let text = std::fs::read_to_string(&path).unwrap();
        let cfg = text
            .lines()
            .take_while(|l| l.starts_with("//!") || l.trim().is_empty())
            .find_map(|l| l.strip_prefix("//! registry-cfg:"))
            .map(|c| format!("#[cfg({})]\n", c.trim()))
            .unwrap_or_default();
        writeln!(
            mods,
            "{cfg}#[path = {path:?}]\nmod {name};",
            path = path.display().to_string()
        )
        .unwrap();
        if text.contains("pub async fn routes(") {
            writeln!(
                routes,
                "    {cfg}    let router = router.merge({name}::routes(state).await?);"
            )
            .unwrap();
        }
        if text.contains("pub fn start(") {
            writeln!(starts, "    {cfg}    {name}::start(state);").unwrap();
        }
        writeln!(areas, "    {name:?},").unwrap();
    }

    let out = format!(
        "{mods}\n\
         /// Every area file, by name (the registry's input; used by a test).\n\
         pub(crate) const AREAS: &[&str] = &[\n{areas}];\n\n\
         /// All protected routes: every area's `routes`, merged.\n\
         pub(super) async fn protected_routes(\n    state: &Arc<AppState>,\n) -> anyhow::Result<Router<Arc<AppState>>> {{\n    let router = Router::new();\n{routes}    Ok(router)\n}}\n\n\
         /// Every area's background tasks.\n\
         pub(super) fn start_background(state: &Arc<AppState>) {{\n    let _ = state;\n{starts}}}\n"
    );
    let out_dir = std::env::var("OUT_DIR").unwrap();
    std::fs::write(Path::new(&out_dir).join("route_registry.rs"), out).unwrap();
}

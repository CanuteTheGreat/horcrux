//! `horcrux role` runs on this machine only: exercised against a synthetic root (`--root`), never the real host.

use std::process::Command;

fn horcrux(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_horcrux"))
        .args(args)
        .env("HORCRUX_NO_LOCAL_SOCKET", "1")
        .output()
        .unwrap()
}

#[test]
fn status_of_an_empty_root_is_server() {
    let d = tempfile::tempdir().unwrap();
    let o = horcrux(&[
        "role",
        "status",
        "--json",
        "--root",
        d.path().to_str().unwrap(),
    ]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["configured"], "server");
    assert_eq!(v["state"], "server");
}

#[test]
fn status_reads_role_toml_and_reports_pending_apply() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("etc/horcrux")).unwrap();
    std::fs::write(
        d.path().join("etc/horcrux/role.toml"),
        "role = \"occlumency\"\nsource = \"installer\"\n",
    )
    .unwrap();
    let o = horcrux(&[
        "role",
        "status",
        "--json",
        "--root",
        d.path().to_str().unwrap(),
    ]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["configured"], "occlumency");
    assert_eq!(v["state"], "pending-apply");
    assert_eq!(v["isolation"], "isolation: KVM, host kernel in TCB");
}

#[test]
fn preflight_of_an_empty_root_is_no_go_with_exit_2() {
    let d = tempfile::tempdir().unwrap();
    let o = horcrux(&[
        "role",
        "preflight",
        "--json",
        "--root",
        d.path().to_str().unwrap(),
    ]);
    assert_eq!(o.status.code(), Some(2));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["verdict"], "NO-GO");
    assert!(v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == "iommu.enabled" && c["status"] == "block"));
}

#[test]
fn apply_without_fresh_install_is_refused_before_touching_anything() {
    let o = horcrux(&["role", "apply"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--fresh-install"));
}

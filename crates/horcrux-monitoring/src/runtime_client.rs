//! Fixed container client invocations. All run under the API identity, never in helperd.
use std::process::{Output, Stdio};

pub async fn request(program: &str, args: &[&str]) -> std::io::Result<Output> {
    let name = |s: &str| {
        !s.is_empty() && s.len() <= 255 && !s.starts_with('-') && !s.contains(['/', ':', '\0'])
    };
    let allowed = match (program, args) {
        ("docker" | "podman", ["ps", "--format", "{{.ID}}"]) | ("lxc-ls", []) => true,
        ("docker" | "podman", ["inspect", "-f", "{{.State.Pid}}", id]) => name(id),
        ("lxc-info", ["-n", id, "-p", "-H"] | ["-P", _, "-n", id, "-p", "-H"]) => name(id),
        ("incus" | "lxc", ["query", path]) => path
            .strip_prefix("/1.0/instances/")
            .and_then(|s| s.strip_suffix("/state"))
            .is_some_and(name),
        (
            "incus" | "lxc",
            ["config", "set", id, "migration.stateful=true"]
            | ["stop", id, "--stateful"]
            | ["start", id]
            | ["start", "--stateless", id]
            | ["stop", "--force", id],
        ) => name(id),
        _ => false,
    };
    if !allowed {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "unsupported runtime request",
        ));
    }
    tokio::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn rejects_unlisted_programs_and_runtime_options() {
        for (bin, args) in [
            ("sh", vec!["start", "a"]),
            ("docker", vec!["run", "x"]),
            ("incus", vec!["start", "--help"]),
            ("lxc", vec!["query", "/1.0/instances/../other/state"]),
        ] {
            assert_eq!(
                super::request(bin, &args).await.unwrap_err().kind(),
                std::io::ErrorKind::InvalidInput
            );
        }
    }
}

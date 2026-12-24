//! Small helpers every page of the lane uses.

use crate::api::{self, Container};

/// One query parameter of the page URL (`?runtime=podman`).
pub fn query(name: &str) -> Option<String> {
    let s = web_sys::window()?.location().search().ok()?;
    s.trim_start_matches('?').split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == name).then(|| {
            urlencoding::decode(v)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| v.to_string())
        })
    })
}

/// The node's own words for an error, without a leading `HTTP 422:` and never raw JSON.
pub fn plain_error(raw: &str) -> String {
    let t = raw.trim();
    let body = t.find('{').map(|i| &t[i..]).unwrap_or(t);
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(m) = v
            .get("message")
            .or_else(|| v.get("error"))
            .and_then(|m| m.as_str())
        {
            return m.trim().to_string();
        }
        return "The node refused the request.".into();
    }
    let t = t.strip_prefix("HTTP ").unwrap_or(t);
    t.trim_start_matches(|c: char| c.is_ascii_digit())
        .trim_start_matches(':')
        .trim()
        .to_string()
}

/// The console error as one friendly sentence (same rules as the classic page, same words).
pub fn console_error(raw: &str) -> String {
    let msg = plain_error(raw);
    let lower = msg.to_lowercase();
    if lower.contains("not running") || lower.contains("no console state") {
        "This VM is not running. Start it to get a live console.".to_string()
    } else if msg.is_empty() || msg.contains('{') {
        "The console is not available right now. Try again in a moment.".to_string()
    } else {
        format!(
            "The console could not be opened: {}",
            msg.trim_end_matches('.')
        )
    }
}

pub fn is_oci(runtime: &str) -> bool {
    matches!(runtime, "docker" | "podman")
}

pub fn has_system_console(runtime: &str) -> bool {
    matches!(runtime, "lxc" | "lxd" | "incus")
}

/// Find one container by id, vmid or name.
pub async fn find_container(want: &str) -> Result<Option<Container>, api::ApiError> {
    Ok(api::get_containers()
        .await?
        .into_iter()
        .find(|c| c.id == want || c.vmid == want || c.name == want))
}

/// Strip ANSI escapes from terminal bytes so they read as text.
pub fn strip_ansi(s: &str) -> String {
    crate::pages::lxc::spec::strip_ansi(s)
}

/// The tab strip of the container area (list, images, volumes, networks, stacks, events).
pub fn area_tabs(
    f: &crate::features::Features,
    here: &str,
) -> Vec<(String, String, Option<usize>)> {
    let mut t = vec![("/containers".to_string(), "Containers".to_string(), None)];
    if f.has("docker|podman") {
        for (p, l) in [
            ("/containers/images", "Images"),
            ("/containers/volumes", "Volumes"),
            ("/containers/networks", "Networks"),
            ("/containers/stacks", "Stacks"),
            ("/containers/events", "Events"),
        ] {
            t.push((p.to_string(), l.to_string(), None));
        }
    }
    let _ = here;
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_sentences_not_json() {
        assert_eq!(
            plain_error("HTTP 422: {\"message\":\"Name taken\"}"),
            "Name taken"
        );
        assert_eq!(plain_error("{\"x\":1}"), "The node refused the request.");
        assert_eq!(plain_error("HTTP 500: boom"), "boom");
        assert!(console_error("{\"message\":\"VM is not running\"}").contains("Start it"));
        assert!(!console_error("{\"zzz\":1}").contains('{'));
    }

    #[test]
    fn runtimes_know_their_consoles() {
        assert!(is_oci("podman") && !is_oci("lxc"));
        assert!(has_system_console("incus") && !has_system_console("docker"));
    }
}

//! The browser client of the Horcrux Console, served by the node at
//! `GET /api/console/:vm_id/hxc` (same origin as the API, so the session
//! cookie authenticates the signalling WebSocket and the ticket request).
//! Plain HTML + JavaScript using the browser's own WebRTC stack: no
//! third-party viewer or library.

const CLIENT: &str = include_str!("client.html");

/// JSON string literal, safe inside the <script> (no "</" sequences).
fn js(v: &str) -> String {
    serde_json::to_string(v)
        .unwrap_or_else(|_| "\"\"".into())
        .replace("</", "<\\/")
}

fn page(key: &str, api: &str, classic: &str, kind: &str) -> String {
    CLIENT
        .replace("__VM_ID__", &js(key))
        .replace("__API__", &js(api))
        .replace("__CLASSIC__", &js(classic))
        .replace("__KIND__", &js(kind))
}

/// The client page for one VM.
pub fn html(vm_id: &str) -> String {
    let id = urlencoding::encode(vm_id);
    page(
        vm_id,
        &format!("/api/console/{id}/hxc"),
        &format!("/vms/{id}/console?classic=1"),
        "VM",
    )
}

/// The client page for a system container's desktop (C6): served at
/// `/api/console/ct/:id/hxc`; its sessions are the broker's `ct/<id>`.
pub fn container_html(ct_id: &str) -> String {
    let id = urlencoding::encode(ct_id);
    page(
        &super::container_key(ct_id),
        &format!("/api/console/ct/{id}/hxc"),
        &format!("/containers/{id}/console?classic=1"),
        "container",
    )
}

/// The client page for this computer's own desktop (C6): served at
/// `/api/console/host/:user/hxc` (`me` = the viewer's own account); its
/// sessions are the broker's `host/<user>`. No classic console.
pub fn host_html(user: &str, path_user: &str) -> String {
    let u = urlencoding::encode(path_user);
    page(
        &super::host::host_key(user),
        &format!("/api/console/host/{u}/hxc"),
        "",
        "host",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_id_is_escaped() {
        let h = html("vm-1");
        assert!(h.contains("const VM = \"vm-1\";"));
        let evil = html("</script><script>alert(1)</script>");
        assert!(!evil.contains("</script><script>alert(1)"));
        assert!(evil.contains("<\\/script>"));
    }

    #[test]
    fn container_page_targets_the_container_routes() {
        let h = container_html("desk 1");
        assert!(h.contains("const VM = \"ct/desk 1\";"));
        assert!(h.contains("const API = \"/api/console/ct/desk%201/hxc\";"));
        assert!(h.contains("\"/containers/desk%201/console?classic=1\""));
        assert!(h.contains("const KIND = \"container\";"));
        let v = html("vm-1");
        assert!(v.contains("const API = \"/api/console/vm-1/hxc\";"));
        assert!(v.contains("\"/vms/vm-1/console?classic=1\""));
        let evil = container_html("</script>");
        assert!(!evil.contains("</script>\""));
    }

    #[test]
    fn host_page_targets_the_host_routes() {
        let h = host_html("alice", "me");
        assert!(h.contains("const VM = \"host/alice\";"));
        assert!(h.contains("const API = \"/api/console/host/me/hxc\";"));
        assert!(h.contains("const KIND = \"host\";"));
        let evil = host_html("a", "</script>");
        assert!(!evil.contains("</script>\""));
    }

    #[test]
    fn page_uses_the_design_channels() {
        let h = html("x");
        for c in ["\"ctl\"", "\"keys\"", "\"input\"", "\"cursor\""] {
            assert!(h.contains(c), "{c}");
        }
        assert!(h.contains("maxRetransmits: 0"));
        assert!(h.contains("console.offer"));
    }
}

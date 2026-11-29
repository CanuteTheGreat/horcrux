//! The browser client of the Horcrux Console, served by the node at
//! `GET /api/console/:vm_id/hxc` (same origin as the API, so the session
//! cookie authenticates the signalling WebSocket and the ticket request).
//! Plain HTML + JavaScript using the browser's own WebRTC stack: no
//! third-party viewer or library.

const CLIENT: &str = include_str!("client.html");

/// The client page for one VM (no cluster entry address, default retry).
pub fn html(vm_id: &str) -> String {
    html_with(vm_id, "", 0, 3)
}

/// The client page with the cluster entry address the page returns to when
/// the VM's node goes away (empty = the node that served the page), how long
/// to keep trying (seconds, 0 = never) and how often.
pub fn html_with(vm_id: &str, entry: &str, retry_secs: u64, retry_every_secs: u64) -> String {
    // JSON string literals: safe inside the <script> (no "</" sequences).
    let lit = |s: &str| {
        serde_json::to_string(s)
            .unwrap_or_else(|_| "\"\"".into())
            .replace("</", "<\\/")
    };
    CLIENT
        .replace("__VM_ID__", &lit(vm_id))
        .replace("__ENTRY__", &lit(entry))
        .replace("__RETRY_SECS__", &retry_secs.to_string())
        .replace("__RETRY_EVERY__", &retry_every_secs.max(1).to_string())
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
    fn reconnect_settings_are_injected_and_escaped() {
        let h = html_with("vm-1", "https://games.example:8006", 180, 3);
        assert!(h.contains("const ENTRY = \"https://games.example:8006\";"));
        assert!(h.contains("const RETRY_SECS = 180;"));
        assert!(h.contains("const RETRY_EVERY = 3;"));
        assert!(!h.contains("__ENTRY__") && !h.contains("__RETRY"));
        // the default page never retries by itself
        assert!(html("vm-1").contains("const RETRY_SECS = 0;"));
        let evil = html_with("x", "</script><script>alert(1)", 1, 0);
        assert!(!evil.contains("</script><script>alert(1)"));
        assert!(evil.contains("const RETRY_EVERY = 1;"));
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

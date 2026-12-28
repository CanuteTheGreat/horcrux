//! The browser client of the Horcrux Console, served by the node at
//! `GET /api/console/:vm_id/hxc` (same origin as the API, so the session
//! cookie authenticates the signalling WebSocket and the ticket request).
//! Plain HTML + JavaScript using the browser's own WebRTC stack: no
//! third-party viewer or library.

const CLIENT: &str = include_str!("client.html");

/// The client page for one VM. `csrf` is the CSRF token of the viewer's cookie
/// session (empty for a bearer/API-key caller): the page sends it as
/// `X-CSRF-Token` on its own state-changing requests, which authenticate by cookie.
pub fn html(vm_id: &str, csrf: &str) -> String {
    render(vm_id, false, csrf, None)
}

/// The page of a domain's VM: with the host-drawn trust bar and frame. `label` must come from
/// `domain::label_for_viewer` (the signed record), never from anything the guest reported.
pub fn html_with_label(
    vm_id: &str,
    csrf: &str,
    label: Option<&horcrux_common::domain::SignedLabel>,
) -> String {
    render(vm_id, false, csrf, label)
}

/// The page of a VM that is NOT a domain, on a host that has domains: a grey bar that says so. Next to coloured domain windows a
/// window with no frame at all would be the one place where a guest-drawn fake bar looks real.
pub fn html_unlabelled(vm_id: &str, csrf: &str) -> String {
    let bar = "<div id=\"trust\" class=\"nodomain\" role=\"status\" aria-label=\"This VM is not a domain: no trust label\" data-verified=\"false\"><span class=\"t-text\">NO DOMAIN LABEL</span><span class=\"t-colour\">grey</span><span class=\"t-name\">this VM is not a domain</span></div><div id=\"trust-frame\" aria-hidden=\"true\"></div>";
    let vars = ":root { --trust-bg: #5f6b7a; --trust-fg: #ffffff; }";
    render_parts(vm_id, false, csrf, (vars.to_string(), bar.to_string()))
}

pub fn sandbox_html(vm_id: &str, csrf: &str) -> String {
    render(vm_id, true, csrf, None)
}

fn esc(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            '\'' => "&#39;".to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// Colour of a label as it is named to people (never colour alone).
fn colour_name(l: &horcrux_common::domain::SignedLabel) -> &'static str {
    l.trust.as_str()
}

fn trust_parts(l: &horcrux_common::domain::SignedLabel) -> (String, String) {
    // Only the fixed palette can reach the stylesheet: the colours are looked up from `Trust`, not copied from the record.
    let vars = format!(
        ":root {{ --trust-bg: {}; --trust-fg: {}; }}",
        l.trust.colour(),
        l.trust.on_colour()
    );
    let name = colour_name(l);
    let aria = format!("Domain {}, label {}, trust colour {}", l.name, l.text, name);
    let bar = format!(
        "<div id=\"trust\" role=\"status\" aria-label=\"{}\" data-verified=\"{}\"><span class=\"t-text\">{}</span><span class=\"t-colour\">{}</span><span class=\"t-name\">{}</span></div><div id=\"trust-frame\" aria-hidden=\"true\"></div>",
        esc(&aria),
        l.verified,
        esc(&l.text),
        esc(name),
        esc(&l.name)
    );
    (vars, bar)
}

fn render(
    vm_id: &str,
    sandbox: bool,
    csrf: &str,
    label: Option<&horcrux_common::domain::SignedLabel>,
) -> String {
    render_parts(
        vm_id,
        sandbox,
        csrf,
        label.map(trust_parts).unwrap_or_default(),
    )
}

fn render_parts(vm_id: &str, sandbox: bool, csrf: &str, (vars, bar): (String, String)) -> String {
    // JSON string literal: safe inside the <script> (no "</" sequences).
    let id = serde_json::to_string(vm_id)
        .unwrap_or_else(|_| "\"\"".into())
        .replace("</", "<\\/");
    CLIENT
        .replace("/*TRUST_VARS*/", &vars)
        .replace("<!--TRUST_BAR-->", &bar)
        .replace("__SANDBOX__", if sandbox { "true" } else { "false" })
        .replace("__CSRF__", &js_string(csrf))
        .replace("__VM_ID__", &id)
}

fn js_string(s: &str) -> String {
    serde_json::to_string(s)
        .unwrap_or_else(|_| "\"\"".into())
        .replace("</", "<\\/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_id_is_escaped() {
        let h = html("vm-1", "");
        assert!(h.contains("const VM = \"vm-1\";"));
        let evil = html("</script><script>alert(1)</script>", "");
        assert!(!evil.contains("</script><script>alert(1)"));
        assert!(evil.contains("<\\/script>"));
    }

    fn label(
        trust: horcrux_common::domain::Trust,
        name: &str,
        text: &str,
        verified: bool,
    ) -> horcrux_common::domain::SignedLabel {
        horcrux_common::domain::SignedLabel {
            domain_id: "dom1".into(),
            name: name.into(),
            class: horcrux_common::domain::Class::Work,
            trust,
            colour: "#000000".into(),
            on_colour: "#000000".into(),
            text: text.into(),
            sig: String::new(),
            verified,
        }
    }

    #[test]
    fn a_vm_that_is_not_a_domain_gets_a_grey_bar_that_says_so() {
        let h = html_unlabelled("vm-1", "");
        assert!(
            h.contains("class=\"nodomain\"")
                && h.contains("NO DOMAIN LABEL")
                && h.contains("--trust-bg: #5f6b7a")
        );
        assert!(!h.contains("TRUST_BAR") && !h.contains("TRUST_VARS"));
        assert!(h.contains("const VM = \"vm-1\";"));
    }

    #[test]
    fn a_page_without_label_has_no_trust_bar() {
        let h = html("vm-1", "");
        assert!(!h.contains("id=\"trust\"") && !h.contains("trust-frame\" aria"));
        assert!(!h.contains("TRUST_BAR") && !h.contains("TRUST_VARS"));
    }

    #[test]
    fn trust_bar_shows_text_and_colour_name_and_takes_the_colour_from_the_palette_only() {
        use horcrux_common::domain::Trust;
        // even a record carrying some other colour string draws the palette colour of its trust level
        let h = html_with_label("dom1", "", Some(&label(Trust::Blue, "work", "WORK", true)));
        assert!(
            h.contains("--trust-bg: #1565c0; --trust-fg: #ffffff;"),
            "palette colour"
        );
        assert!(
            !h.contains("#000000"),
            "the record's colour string is not used"
        );
        assert!(h.contains("<span class=\"t-text\">WORK</span><span class=\"t-colour\">blue</span><span class=\"t-name\">work</span>"));
        assert!(h.contains("data-verified=\"true\""));
        let y = html_with_label("dom1", "", Some(&label(Trust::Yellow, "x", "Y", true)));
        assert!(y.contains("--trust-fg: #000000;"), "dark text on yellow");
    }

    #[test]
    fn hostile_text_cannot_inject_markup_or_script() {
        use horcrux_common::domain::Trust;
        let evil = "</div><script>alert(1)</script><img src=x onerror=alert(2)>\"'";
        let h = html_with_label("dom1", "", Some(&label(Trust::Red, evil, evil, false)));
        assert!(!h.contains("<script>alert(1)"), "no injected script");
        assert!(!h.contains("<img src=x"), "no injected element");
        assert!(h.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(h.contains("data-verified=\"false\""));
        assert_eq!(h.matches("id=\"trust\"").count(), 1);
    }

    #[test]
    fn csrf_token_goes_into_the_page_escaped() {
        let h = html("vm-1", "tok123");
        assert!(h.contains("const CSRF = \"tok123\";"));
        assert!(!h.contains("__CSRF__"));
        assert!(!html("vm-1", "</script>").contains("</script>\";"));
    }

    #[test]
    fn page_uses_the_design_channels() {
        let h = html("x", "");
        for c in ["\"ctl\"", "\"keys\"", "\"input\"", "\"cursor\""] {
            assert!(h.contains(c), "{c}");
        }
        assert!(h.contains("maxRetransmits: 0"));
        assert!(h.contains("console.offer"));
    }
}

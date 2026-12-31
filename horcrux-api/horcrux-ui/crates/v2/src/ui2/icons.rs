//! Icons (24x24 line icons, stroke = currentColor). Same set as the approved mockup.
use leptos::*;

/// Path data of an icon; unknown names draw nothing.
pub fn path(name: &str) -> &'static str {
    match name {
        "home" => r#"<path d="M3 11l9-7 9 7v9a1 1 0 0 1-1 1h-5v-6H9v6H4a1 1 0 0 1-1-1z"/>"#,
        "server" => {
            r#"<rect x="3" y="4" width="18" height="7" rx="2"/><rect x="3" y="13" width="18" height="7" rx="2"/><path d="M7 7.5h.01M7 16.5h.01"/>"#
        }
        "vm" => r#"<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8M12 16v4"/>"#,
        "ct" => {
            r#"<path d="M12 3l8 4.5v9L12 21l-8-4.5v-9z"/><path d="M12 12l8-4.5M12 12v9M12 12L4 7.5"/>"#
        }
        "db" => {
            r#"<ellipse cx="12" cy="6" rx="8" ry="3"/><path d="M4 6v6c0 1.7 3.6 3 8 3s8-1.3 8-3V6M4 12v6c0 1.7 3.6 3 8 3s8-1.3 8-3v-6"/>"#
        }
        "net" => {
            r#"<circle cx="12" cy="5" r="2.2"/><circle cx="5" cy="19" r="2.2"/><circle cx="19" cy="19" r="2.2"/><path d="M12 7.2v4.3M12 11.5L6 17M12 11.5L18 17"/>"#
        }
        "backup" => r#"<path d="M3 12a9 9 0 1 0 3-6.7L3 8"/><path d="M3 3v5h5M12 7v5l3 2"/>"#,
        "update" => r#"<path d="M12 3v12m0 0l-4-4m4 4l4-4M4 19h16"/>"#,
        "gear" => {
            r#"<circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z"/>"#
        }
        "search" => r#"<circle cx="11" cy="11" r="7"/><path d="M20 20l-3.5-3.5"/>"#,
        "plus" => r#"<path d="M12 5v14M5 12h14"/>"#,
        "play" => r#"<path d="M7 4.5v15l12-7.5z"/>"#,
        "stop" => r#"<rect x="6" y="6" width="12" height="12" rx="1.5"/>"#,
        "power" => r#"<path d="M12 3v9M6.3 6.7a8 8 0 1 0 11.4 0"/>"#,
        "reboot" => r#"<path d="M20 11a8 8 0 1 0-2.3 5.7M20 4v7h-7"/>"#,
        "term" => {
            r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M7 9l3 3-3 3M13 15h4"/>"#
        }
        "console" => {
            r#"<rect x="3" y="4" width="18" height="13" rx="2"/><path d="M9 21h6M12 17v4"/><path d="M8 9l2.5 2L8 13"/>"#
        }
        "chev" => r#"<path d="M6 9l6 6 6-6"/>"#,
        "chevr" => r#"<path d="M9 6l6 6-6 6"/>"#,
        "chevl" => r#"<path d="M15 6l-6 6 6 6"/>"#,
        "dots" => {
            r#"<circle cx="5" cy="12" r="1.3"/><circle cx="12" cy="12" r="1.3"/><circle cx="19" cy="12" r="1.3"/>"#
        }
        "x" => r#"<path d="M6 6l12 12M18 6L6 18"/>"#,
        "check" => r#"<path d="M5 12.5l4.5 4.5L19 7.5"/>"#,
        "warn" => r#"<path d="M12 3l10 18H2z"/><path d="M12 10v5M12 18h.01"/>"#,
        "err" => r#"<circle cx="12" cy="12" r="9"/><path d="M12 7v6M12 16.5h.01"/>"#,
        "info" => r#"<circle cx="12" cy="12" r="9"/><path d="M12 11v6M12 7.5h.01"/>"#,
        "sun" => {
            r#"<circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M2 12h2M20 12h2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4"/>"#
        }
        "moon" => r#"<path d="M20 14.5A8 8 0 1 1 9.5 4a6.5 6.5 0 0 0 10.5 10.5z"/>"#,
        "pen" => r#"<path d="M4 20h4L19 9l-4-4L4 16z"/>"#,
        "snap" => r#"<circle cx="12" cy="13" r="4"/><path d="M4 8h3l2-3h6l2 3h3v11H4z"/>"#,
        "fw" => r#"<path d="M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z"/>"#,
        "task" => r#"<path d="M9 6h11M9 12h11M9 18h11M4 6h.01M4 12h.01M4 18h.01"/>"#,
        "disk" => r#"<circle cx="12" cy="12" r="9"/><circle cx="12" cy="12" r="2.5"/>"#,
        "cpu" => {
            r#"<rect x="6" y="6" width="12" height="12" rx="1.5"/><path d="M9 2v4M15 2v4M9 18v4M15 18v4M2 9h4M2 15h4M18 9h4M18 15h4"/>"#
        }
        "mem" => {
            r#"<rect x="2" y="8" width="20" height="8" rx="1"/><path d="M6 16v3M10 16v3M14 16v3M18 16v3M6 11v2M10 11v2"/>"#
        }
        "clip" => {
            r#"<rect x="6" y="4" width="12" height="17" rx="2"/><path d="M9 4h6v3H9zM9 12h6M9 16h4"/>"#
        }
        "kbd" => {
            r#"<rect x="2" y="6" width="20" height="12" rx="2"/><path d="M6 10h.01M10 10h.01M14 10h.01M18 10h.01M7 14h10"/>"#
        }
        "full" => r#"<path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5"/>"#,
        "vol" => r#"<path d="M4 9v6h4l5 4V5L8 9zM16 9a4 4 0 0 1 0 6"/>"#,
        "file" => r#"<path d="M6 3h8l4 4v14H6z"/><path d="M14 3v4h4"/>"#,
        "lock" => {
            r#"<rect x="5" y="11" width="14" height="10" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>"#
        }
        "user" => r#"<circle cx="12" cy="8" r="4"/><path d="M4 21a8 8 0 0 1 16 0"/>"#,
        "back" => r#"<path d="M19 12H5m6-6l-6 6 6 6"/>"#,
        "trash" => r#"<path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13"/>"#,
        "copy" => {
            r#"<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V5a1 1 0 0 0-1-1H5a1 1 0 0 0-1 1v10a1 1 0 0 0 1 1h3"/>"#
        }
        "up" => r#"<path d="M12 19V5m-6 6l6-6 6 6"/>"#,
        "tree" => r#"<path d="M3 5h6M3 12h6M3 19h6M9 5v14M9 12h12M9 19h12M9 5h12"/>"#,
        "help" => {
            r#"<circle cx="12" cy="12" r="9"/><path d="M9.5 9.5a2.5 2.5 0 1 1 3.5 2.3c-.7.4-1 1-1 1.7M12 17h.01"/>"#
        }
        "bell" => r#"<path d="M6 16V11a6 6 0 0 1 12 0v5l2 2H4zM10 21h4"/>"#,
        "pause" => r#"<path d="M8 5v14M16 5v14"/>"#,
        "shield" => {
            r#"<path d="M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z"/><path d="M9 12l2 2 4-4"/>"#
        }
        "more" => r#"<path d="M4 6h16M4 12h16M4 18h16"/>"#,
        "clone" => {
            r#"<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M4 16V6a2 2 0 0 1 2-2h10"/>"#
        }
        "move" => r#"<path d="M5 12h14m-5-5l5 5-5 5"/>"#,
        "usb" => {
            r#"<circle cx="7" cy="12" r="2"/><path d="M9 12h10M15 12l-2-3h-3M15 12l-2 3h-3"/>"#
        }
        "gpu" => {
            r#"<rect x="2" y="7" width="18" height="10" rx="1.5"/><circle cx="9" cy="12" r="2.5"/><path d="M20 10h2v4h-2M5 17v2"/>"#
        }
        _ => "",
    }
}

/// `<Icon name="home"/>`; `class` adds `sm` (13 px) or `lg` (20 px) and colour helpers.
#[component]
pub fn Icon(name: &'static str, #[prop(optional)] class: &'static str) -> impl IntoView {
    view! { <svg class=format!("i {class}") viewBox="0 0 24 24" aria-hidden="true" inner_html=path(name)></svg> }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_name_the_shell_uses_exists() {
        for n in [
            "home", "server", "vm", "ct", "db", "net", "backup", "update", "gear", "search",
            "plus", "play", "stop", "power", "reboot", "term", "console", "chev", "chevr", "dots",
            "x", "check", "warn", "err", "info", "sun", "moon", "task", "cpu", "mem", "help",
            "bell", "more", "tree", "user", "shield", "kbd", "back",
        ] {
            assert!(!super::path(n).is_empty(), "icon {n} missing");
        }
    }
}

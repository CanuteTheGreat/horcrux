//! `horcrux-console://HOST[:PORT]/VM[?profile=P&user=U]` links: the web UI's
//! "Open in the app" buttons and the system URL handlers of every client.

/// URL scheme of console app links (desktop and mobile).
pub const URL_SCHEME: &str = "horcrux-console";

/// What a `horcrux-console://` link asks for.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Link {
    /// `https://host:port` (links always use HTTPS).
    pub node: String,
    pub vm: String,
    pub profile: Option<String>,
    pub user: Option<String>,
}

pub fn vm_id_ok(v: &str) -> bool {
    // a system container's desktop (C6): `ct/<container id>`
    if let Some(ct) = v.strip_prefix("ct/") {
        return !ct.is_empty()
            && ct.len() <= 128
            && ct
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c));
    }
    !v.is_empty()
        && v.len() <= 128
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// Parse `horcrux-console://HOST[:PORT]/VM[?profile=P&user=U]`. Strict:
/// any other part (credentials, fragments, unknown keys, odd characters) is
/// refused, because any web page can open such a link.
pub fn parse_link(url: &str) -> Result<Link, String> {
    let rest = url
        .strip_prefix(URL_SCHEME)
        .and_then(|r| r.strip_prefix("://"))
        .ok_or_else(|| format!("not a {URL_SCHEME}:// link"))?;
    if rest.contains('#') || rest.contains('@') || rest.contains('\\') {
        return Err("link has parts a console link never has".into());
    }
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (hostport, vm) = path.split_once('/').ok_or("link has no VM")?;
    // "ct/" is a container prefix with no container, never the VM "ct"
    let container = vm.starts_with("ct/");
    let vm = vm.trim_end_matches('/');
    if !vm_id_ok(vm) || container != vm.starts_with("ct/") {
        return Err("link's VM is not a VM id".into());
    }
    let u = reqwest::Url::parse(&format!("https://{hostport}/"))
        .map_err(|e| format!("link's host: {e}"))?;
    let host = u.host_str().ok_or("link has no host")?;
    if host.is_empty() || !u.username().is_empty() || u.password().is_some() {
        return Err("link's host is not a host".into());
    }
    let mut link = Link {
        node: format!("https://{hostport}"),
        vm: vm.to_string(),
        ..Default::default()
    };
    for kv in query.split('&').filter(|kv| !kv.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        let v = urlencoding_decode(v)?;
        match k {
            "profile" if ["desktop", "gaming", "console", ""].contains(&v.as_str()) => {
                link.profile = Some(v)
            }
            "user"
                if !v.is_empty()
                    && v.len() <= 128
                    && v.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c)) =>
            {
                link.user = Some(v)
            }
            _ => return Err(format!("link parameter {k:?} is not allowed")),
        }
    }
    Ok(link)
}

fn urlencoding_decode(v: &str) -> Result<String, String> {
    let b = v.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = std::str::from_utf8(&b[i + 1..i + 3]).map_err(|e| e.to_string())?;
            out.push(u8::from_str_radix(h, 16).map_err(|_| "bad %-escape in link")?);
            i += 3;
        } else if b[i] == b'%' {
            return Err("bad %-escape in link".into());
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|e| e.to_string())
}

//! Parser of `policy.toml`. Never panics; every problem is a `Diagnostic` with a line number; a file with any
//! diagnostic is refused as a whole (the old policy stays active).
use crate::model::*;
use toml::Value;

pub const MAX_BYTES: usize = 256 * 1024;
pub const MAX_RULES: usize = 2000;

fn rule_lines(text: &str) -> Vec<usize> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| l.trim().split('#').next().unwrap_or("").trim() == "[[rule]]")
        .map(|(i, _)| i + 1)
        .collect()
}

fn d(line: usize, m: impl Into<String>) -> Diagnostic {
    Diagnostic {
        line,
        message: m.into(),
    }
}

fn decision(v: &Value, key: &str, line: usize, errs: &mut Vec<Diagnostic>) -> Option<Decision> {
    match v.as_str() {
        Some("allow") => Some(Decision::Allow),
        Some("deny") => Some(Decision::Deny),
        Some("ask") => Some(Decision::Ask),
        _ => {
            errs.push(d(
                line,
                format!("{key} must be \"allow\", \"deny\" or \"ask\""),
            ));
            None
        }
    }
}

pub fn parse(text: &str) -> Result<Policy, Vec<Diagnostic>> {
    if text.len() > MAX_BYTES {
        return Err(vec![d(0, format!("file is larger than {MAX_BYTES} bytes"))]);
    }
    if text.contains('\0') {
        return Err(vec![d(0, "file contains a NUL byte")]);
    }
    let table: toml::Table = match text.parse() {
        Ok(t) => t,
        Err(e) => {
            let line = e
                .span()
                .map(|s| text[..s.start.min(text.len())].matches('\n').count() + 1)
                .unwrap_or(0);
            return Err(vec![d(line, format!("not valid TOML: {}", e.message()))]);
        }
    };
    let mut errs = Vec::new();
    let mut pol = Policy::default();

    for k in table.keys() {
        if !["version", "defaults", "rule"].contains(&k.as_str()) {
            errs.push(d(
                0,
                format!("unknown top-level key {k:?} (allowed: version, defaults, rule)"),
            ));
        }
    }
    match table.get("version").and_then(Value::as_integer) {
        Some(1) => {}
        Some(n) => errs.push(d(
            0,
            format!("version {n} is not supported (this host reads version 1)"),
        )),
        None => errs.push(d(0, "missing `version = 1`")),
    }
    if let Some(def) = table.get("defaults") {
        match def.as_table() {
            None => errs.push(d(0, "[defaults] must be a table")),
            Some(t) => {
                for (k, v) in t {
                    match (k.as_str(), v.as_str()) {
                        ("audit", Some("all")) => pol.audit = AuditMode::All,
                        ("audit", Some("denied")) => pol.audit = AuditMode::Denied,
                        ("audit", _) => errs.push(d(0, "defaults.audit must be \"all\" or \"denied\"")),
                        ("ipv6", Some("off")) => pol.ipv6 = Ipv6Mode::Off,
                        ("ipv6", Some("eui64")) => pol.ipv6 = Ipv6Mode::Eui64,
                        ("ipv6", _) => errs.push(d(0, "defaults.ipv6 must be \"off\" or \"eui64\"")),
                        (other, _) => errs.push(d(
                            0,
                            format!("unknown key defaults.{other} (allowed: audit, ipv6; everything not named is denied and that cannot be changed)"),
                        )),
                    }
                }
            }
        }
    }
    let lines = rule_lines(text);
    let rules = match table.get("rule") {
        None => &[][..],
        Some(Value::Array(a)) => &a[..],
        Some(_) => {
            errs.push(d(0, "`rule` must be written as [[rule]] tables"));
            &[][..]
        }
    };
    if rules.len() > MAX_RULES {
        errs.push(d(0, format!("more than {MAX_RULES} rules")));
        return Err(errs);
    }
    for (i, r) in rules.iter().enumerate() {
        let line = lines.get(i).copied().unwrap_or(0);
        let Some(t) = r.as_table() else {
            errs.push(d(line, "a rule must be a table"));
            continue;
        };
        let mut rule = Rule {
            from: Selector::Any,
            to: Selector::Any,
            allow: vec![],
            clipboard: None,
            file: None,
            url: None,
            line,
        };
        let (mut has_from, mut has_to) = (false, false);
        for (k, v) in t {
            match k.as_str() {
                "from" | "to" => match v.as_str().map(Selector::parse) {
                    Some(Ok(s)) => {
                        if k == "from" {
                            rule.from = s;
                            has_from = true;
                        } else {
                            rule.to = s;
                            has_to = true;
                        }
                    }
                    Some(Err(m)) => errs.push(d(line, format!("{k}: {m}"))),
                    None => errs.push(d(line, format!("{k} must be a string"))),
                },
                "allow" => match v.as_array() {
                    None => errs.push(d(line, "allow must be a list, e.g. allow = [\"dns\", \"https\"]")),
                    Some(a) => {
                        for s in a {
                            match s.as_str().and_then(NetService::parse) {
                                Some(n) => {
                                    if rule.allow.contains(&n) {
                                        errs.push(d(line, format!("allow lists {n} twice")));
                                    } else {
                                        rule.allow.push(n)
                                    }
                                }
                                None => errs.push(d(
                                    line,
                                    format!("unknown network service {} (dns http https ssh ntp icmp tcp:PORT udp:PORT)", short(s)),
                                )),
                            }
                        }
                    }
                },
                "clipboard" => rule.clipboard = decision(v, "clipboard", line, &mut errs),
                "file" => rule.file = decision(v, "file", line, &mut errs),
                "url" => rule.url = decision(v, "url", line, &mut errs),
                other => errs.push(d(
                    line,
                    format!("unknown key {other:?} in rule (allowed: from, to, allow, clipboard, file, url)"),
                )),
            }
        }
        if !has_from || !has_to {
            errs.push(d(line, "a rule needs both `from` and `to`"));
        }
        pol.rules.push(rule);
    }
    if errs.is_empty() {
        Ok(pol)
    } else {
        Err(errs)
    }
}

fn short(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 40 {
        format!("{}...", s.chars().take(40).collect::<String>())
    } else {
        s
    }
}

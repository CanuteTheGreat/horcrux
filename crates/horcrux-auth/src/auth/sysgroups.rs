//! System accounts -> Horcrux roles.
//!
//! The web UI/API signs in host (PAM) users. What they may do comes from
//! their *system group memberships*, resolved through NSS (`getgrouplist`),
//! so local `/etc/group` and SSSD/FreeIPA/LDAP directories behave the same.
//! A user in none of the mapped groups is denied. root is refused unless
//! the operator allowed it.

use serde::{Deserialize, Serialize};

/// Built-in roles a group can map to (see `privileges::builtin_roles`).
pub const ROLE_ADMIN: &str = "Administrator";
pub const ROLE_OPERATOR: &str = "VMAdmin";
pub const ROLE_READONLY: &str = "Auditor";
/// Roles this mapping manages on `/` (a login re-syncs exactly these).
pub const MANAGED_ROLES: &[&str] = &[ROLE_ADMIN, ROLE_OPERATOR, ROLE_READONLY];

/// `[auth]` settings of `/etc/horcrux/config.toml` that decide who may log in.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GroupMap {
    /// Members get full admin rights.
    pub admin_groups: Vec<String>,
    /// Members get the `VMAdmin` role (manage guests, no user/ACL admin).
    pub operator_groups: Vec<String>,
    /// Members get the read-only `Auditor` role.
    pub readonly_groups: Vec<String>,
    /// Members may sign in but get no built-in role from the group: their
    /// rights are whatever roles an administrator granted them in Horcrux
    /// (accounts made with Add User and a role such as `VMUser`).
    #[serde(default)]
    pub login_groups: Vec<String>,
    /// Allow root (uid 0) to log in over the web (off by default).
    pub allow_root: bool,
}

/// Default group of accounts that sign in with Horcrux-granted roles only.
pub const DEFAULT_LOGIN_GROUP: &str = "horcrux-users";
/// Default groups for the `VMAdmin` and `Auditor` roles (Add User puts the account in the one that matches).
pub const DEFAULT_OPERATOR_GROUP: &str = "horcrux-operator";
pub const DEFAULT_READONLY_GROUP: &str = "horcrux-viewer";

impl Default for GroupMap {
    fn default() -> Self {
        Self {
            admin_groups: vec!["horcrux-admin".into(), "wheel".into()],
            operator_groups: vec![DEFAULT_OPERATOR_GROUP.into()],
            readonly_groups: vec![DEFAULT_READONLY_GROUP.into()],
            login_groups: vec![DEFAULT_LOGIN_GROUP.into()],
            allow_root: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Grant this built-in role on `/`.
    Role(&'static str),
    /// May sign in; rights come only from roles granted in Horcrux.
    LoginOnly,
    DeniedRoot,
    DeniedNoGroup,
}

impl GroupMap {
    /// The role for a user with the given uid (None = unknown) and groups.
    /// The highest matching role wins (admin > operator > read-only).
    pub fn decide(&self, username: &str, uid: Option<u32>, groups: &[String]) -> Decision {
        if (uid == Some(0) || username == "root") && !self.allow_root {
            return Decision::DeniedRoot;
        }
        let has = |wanted: &[String]| {
            wanted
                .iter()
                .filter(|g| !g.is_empty())
                .any(|g| groups.iter().any(|m| m == g))
        };
        if has(&self.admin_groups) {
            Decision::Role(ROLE_ADMIN)
        } else if has(&self.operator_groups) {
            Decision::Role(ROLE_OPERATOR)
        } else if has(&self.readonly_groups) {
            Decision::Role(ROLE_READONLY)
        } else if has(&self.login_groups) {
            Decision::LoginOnly
        } else {
            Decision::DeniedNoGroup
        }
    }
}

/// Host group of each built-in role in `map` (the first configured group, else
/// the default name): where Add User puts an account so its next sign-in maps
/// to that role. `None` for a role that has no group (granted in Horcrux).
pub fn group_for_role<'a>(map: &'a GroupMap, role: &str) -> Option<&'a str> {
    let pick = |v: &'a Vec<String>| v.iter().map(|s| s.as_str()).find(|s| !s.is_empty());
    match role {
        ROLE_ADMIN => pick(&map.admin_groups),
        ROLE_OPERATOR => pick(&map.operator_groups),
        ROLE_READONLY => pick(&map.readonly_groups),
        _ => None,
    }
}

/// A name `useradd` accepts everywhere (lower case, digits, `_`, `-`; max 32).
pub fn valid_system_username(name: &str) -> bool {
    let mut c = name.chars();
    matches!(c.next(), Some(f) if f.is_ascii_lowercase() || f == '_')
        && name.len() <= 32
        && c.all(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || x == '_' || x == '-')
}

fn host_tool(name: &str) -> std::path::PathBuf {
    for d in ["/usr/sbin", "/sbin", "/usr/bin", "/bin"] {
        let p = std::path::Path::new(d).join(name);
        if p.is_file() {
            return p;
        }
    }
    std::path::PathBuf::from(name)
}

fn run_tool(name: &str, args: &[&str], stdin: Option<&str>) -> Result<(), String> {
    if horcrux_helper::client::is_remote() {
        if let ("gpasswd", [flag @ ("-a" | "-d"), user, group]) = (name, args) {
            return horcrux_helper::client::backend()
                .call(horcrux_helper::proto::Op::SysGroupMember {
                    group: (*group).into(),
                    user: (*user).into(),
                    add: *flag == "-a",
                })
                .map(|_| ())
                .map_err(|e| e.to_string());
        }
        return Err("host account provisioning requires a host administrator".into());
    }
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(host_tool(name));
    cmd.args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{name} is not available on this host ({e})"))?;
    if let (Some(text), Some(mut si)) = (stdin, child.stdin.take()) {
        si.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim();
        Err(if err.is_empty() {
            format!("{name} failed ({})", out.status)
        } else {
            format!("{name}: {err}")
        })
    }
}

/// Whether a group exists on this host (NSS).
pub fn group_exists(name: &str) -> bool {
    nix::unistd::Group::from_name(name).ok().flatten().is_some()
}

/// Create the system account behind Add User: a login-less (no shell, no home)
/// Linux user in `groups` (created when missing) with `password`. The password
/// goes to `chpasswd` on stdin, never in an argument or a log line. A failure
/// after the account exists removes it again.
pub fn create_system_user(
    name: &str,
    comment: &str,
    groups: &[&str],
    password: &str,
) -> Result<(), String> {
    if !valid_system_username(name) {
        return Err("use 1-32 lower-case letters, digits, _ or -, starting with a letter".into());
    }
    if lookup(name).is_some() {
        return Err(format!("a system account named '{name}' already exists"));
    }
    for g in groups {
        if !group_exists(g) {
            run_tool("groupadd", &["--system", g], None)?;
        }
    }
    let shell = ["/usr/sbin/nologin", "/sbin/nologin", "/bin/false"]
        .into_iter()
        .find(|s| std::path::Path::new(s).exists())
        .unwrap_or("/bin/false");
    let comment: String = comment
        .chars()
        .filter(|c| !c.is_control() && *c != ':')
        .collect();
    let mut args: Vec<&str> = vec!["--no-create-home", "--shell", shell, "--comment", &comment];
    let joined = groups.join(",");
    if !groups.is_empty() {
        args.extend(["--groups", &joined]);
    }
    args.push(name);
    run_tool("useradd", &args, None)?;
    if let Err(e) = set_system_password(name, password) {
        let _ = run_tool("userdel", &[name], None);
        return Err(e);
    }
    Ok(())
}

/// Undo creation only on the legacy local provisioning path.
pub fn rollback_created_user(name: &str) {
    if valid_system_username(name) && name != "root" && !horcrux_helper::client::is_remote() {
        let _ = run_tool("userdel", &[name], None);
    }
}

/// Set a system account's password (`chpasswd`, root).
pub fn set_system_password(name: &str, password: &str) -> Result<(), String> {
    if password.contains(['\n', '\r']) {
        return Err("the password may not contain a line break".into());
    }
    run_tool("chpasswd", &[], Some(&format!("{name}:{password}\n")))
}

/// Replace the account's membership in `remove` groups by `add` groups
/// (`gpasswd`), so a role change moves it between role groups.
pub fn move_between_groups(name: &str, remove: &[&str], add: &[&str]) -> Result<(), String> {
    for g in add {
        if !group_exists(g) {
            run_tool("groupadd", &["--system", g], None)?;
        }
    }
    let have = lookup(name).map(|(_, g)| g).unwrap_or_default();
    for g in remove.iter().filter(|g| have.iter().any(|h| h == *g)) {
        if !add.contains(g) {
            run_tool("gpasswd", &["-d", name, g], None)?;
        }
    }
    for g in add {
        run_tool("gpasswd", &["-a", name, g], None)?;
    }
    Ok(())
}

/// uid and group names of a system user through NSS (None if unknown).
pub fn lookup(username: &str) -> Option<(u32, Vec<String>)> {
    use nix::unistd::{getgrouplist, Group, User};
    let u = User::from_name(username).ok().flatten()?;
    let name = std::ffi::CString::new(username).ok()?;
    let gids = getgrouplist(&name, u.gid).ok()?;
    let groups = gids
        .into_iter()
        .filter_map(|g| Group::from_gid(g).ok().flatten().map(|g| g.name))
        .collect();
    Some((u.uid.as_raw(), groups))
}

/// Host groups every web administrator also gets: on a Gentoo-based install
/// the admin runs `equery`/`eix` without sudo, which needs `portage`. The
/// installer puts the first administrator there; this covers administrators
/// added to an admin group later (applied at their next PAM login).
pub const ADMIN_HOST_GROUPS: &[&str] = &["portage"];

/// The `ADMIN_HOST_GROUPS` a human account (uid 1000..59999) still lacks.
/// System and unknown accounts get none.
pub fn missing_admin_host_groups(uid: Option<u32>, groups: &[String]) -> Vec<&'static str> {
    match uid {
        Some(u) if (1000..60000).contains(&u) => ADMIN_HOST_GROUPS
            .iter()
            .copied()
            .filter(|g| !groups.iter().any(|m| m == g))
            .collect(),
        _ => vec![],
    }
}

/// Adds an administrator to the missing `ADMIN_HOST_GROUPS` that exist on
/// this host (`gpasswd -a`, needs root; a host without the group, e.g. a
/// non-Gentoo node, is left alone). Returns the groups it was added to.
pub fn ensure_admin_host_groups(
    username: &str,
    uid: Option<u32>,
    groups: &[String],
) -> Vec<String> {
    use nix::unistd::{geteuid, Group};
    let mut added = vec![];
    if !geteuid().is_root() {
        return added;
    }
    for g in missing_admin_host_groups(uid, groups) {
        if Group::from_name(g).ok().flatten().is_none() {
            continue;
        }
        match run_tool("gpasswd", &["-a", username, g], None) {
            Ok(()) => added.push(g.to_string()),
            Err(e) => tracing::warn!("could not add administrator {username} to group {g}: {e}"),
        }
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn wheel_and_horcrux_admin_are_admin_by_default() {
        let m = GroupMap::default();
        assert_eq!(
            m.decide("ron", Some(1000), &g(&["ron", "wheel"])),
            Decision::Role(ROLE_ADMIN)
        );
        assert_eq!(
            m.decide("ron", Some(1000), &g(&["horcrux-admin"])),
            Decision::Role(ROLE_ADMIN)
        );
    }

    #[test]
    fn user_outside_every_mapped_group_is_denied() {
        let m = GroupMap::default();
        assert_eq!(
            m.decide("bob", Some(1001), &g(&["bob", "users"])),
            Decision::DeniedNoGroup
        );
        assert_eq!(m.decide("bob", Some(1001), &[]), Decision::DeniedNoGroup);
    }

    #[test]
    fn root_is_denied_by_default_even_in_wheel() {
        let m = GroupMap::default();
        assert_eq!(
            m.decide("root", Some(0), &g(&["root", "wheel"])),
            Decision::DeniedRoot
        );
        // a renamed uid-0 account is root too
        assert_eq!(
            m.decide("toor", Some(0), &g(&["wheel"])),
            Decision::DeniedRoot
        );
    }

    #[test]
    fn root_can_be_allowed() {
        let m = GroupMap {
            allow_root: true,
            ..GroupMap::default()
        };
        assert_eq!(
            m.decide("root", Some(0), &g(&["root", "wheel"])),
            Decision::Role(ROLE_ADMIN)
        );
    }

    #[test]
    fn operator_and_readonly_groups_map_to_roles_highest_wins() {
        let m = GroupMap {
            operator_groups: g(&["hx-ops"]),
            readonly_groups: g(&["hx-view"]),
            ..GroupMap::default()
        };
        assert_eq!(
            m.decide("a", Some(1), &g(&["hx-ops"])),
            Decision::Role(ROLE_OPERATOR)
        );
        assert_eq!(
            m.decide("a", Some(1), &g(&["hx-view"])),
            Decision::Role(ROLE_READONLY)
        );
        assert_eq!(
            m.decide("a", Some(1), &g(&["hx-view", "hx-ops"])),
            Decision::Role(ROLE_OPERATOR)
        );
        assert_eq!(
            m.decide("a", Some(1), &g(&["hx-view", "wheel"])),
            Decision::Role(ROLE_ADMIN)
        );
    }

    #[test]
    fn empty_group_names_never_match() {
        let m = GroupMap {
            admin_groups: g(&[""]),
            ..GroupMap::default()
        };
        assert_eq!(m.decide("a", Some(1), &g(&[""])), Decision::DeniedNoGroup);
    }

    #[test]
    fn lookup_finds_root_and_not_nonsense() {
        let (uid, _) = lookup("root").expect("root exists");
        assert_eq!(uid, 0);
        assert!(lookup("no-such-user-hxpam").is_none());
    }

    #[test]
    fn human_admins_get_portage_system_accounts_never() {
        assert_eq!(
            missing_admin_host_groups(Some(1000), &g(&["wheel"])),
            vec!["portage"]
        );
        assert_eq!(
            missing_admin_host_groups(Some(1001), &g(&["horcrux-admin", "portage"])),
            Vec::<&str>::new()
        );
        assert!(missing_admin_host_groups(Some(0), &g(&["wheel"])).is_empty());
        assert!(missing_admin_host_groups(Some(250), &g(&["wheel"])).is_empty());
        assert!(missing_admin_host_groups(Some(65534), &g(&["wheel"])).is_empty());
        assert!(missing_admin_host_groups(None, &g(&["wheel"])).is_empty());
    }

    #[test]
    fn ensure_skips_unknown_groups_and_accounts() {
        // system account: nothing to do, whatever the caller's privileges
        assert!(ensure_admin_host_groups("root", Some(0), &[]).is_empty());
    }
}

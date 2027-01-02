//! NAS operations: every refusal happens before a tool runs (the fake tools' log stays empty), passwords never reach an argument
//! list, paths are checked against the NAS roots, and an include file a checker refuses leaves the old file in place.
use horcrux_helper::ops::{execute, Ctx};
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{Code, Op, Request, VERSION};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

const FAKE: &str = "#!/bin/sh\nD=${0%/*}\necho \"${0##*/} $*\" >> \"$D/log\"\ncat > \"$D/stdin.$$\" 2>/dev/null </dev/null\ncase \"${0##*/}\" in\n  testparm) [ -f \"$D/testparm-fails\" ] && { echo bad >&2; exit 1; } ;;\n  *) ;;\nesac\nexit 0\n";

struct Lab {
    dir: tempfile::TempDir,
    ctx: Ctx,
}

fn lab() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let tools = dir.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    for t in [
        "useradd",
        "usermod",
        "userdel",
        "groupadd",
        "groupdel",
        "gpasswd",
        "chpasswd",
        "smbpasswd",
        "pdbedit",
        "setfacl",
        "getfacl",
        "testparm",
        "exportfs",
        "nginx",
        "proftpd",
        "sshd",
    ] {
        let p = tools.join(t);
        std::fs::write(&p, FAKE).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let root = dir.path().join("root");
    std::fs::create_dir_all(root.join("etc")).unwrap();
    std::fs::write(
        root.join("etc/passwd"),
        "root:x:0:0::/root:/bin/sh\nalice:x:10001:10001::/tank/home/alice:/bin/false\nbob:x:10002:10002::/home/bob:/bin/false\n",
    )
    .unwrap();
    std::fs::write(
        root.join("etc/group"),
        "root:x:0:\nhorcrux-nas:x:900:alice\nstaff:x:10001:alice\nwheel:x:10:\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("tank/share")).unwrap();
    let mut ctx = Ctx::new(Policy::builtin());
    ctx.store.san_tool_dir = Some(tools);
    ctx.store.root = root;
    ctx.policy.nas.roots = vec!["/tank".into()];
    Lab { dir, ctx }
}

impl Lab {
    fn run(&self, v: serde_json::Value) -> horcrux_helper::proto::Reply {
        execute(
            &self.ctx,
            Request {
                v: VERSION,
                id: 1,
                call: serde_json::from_value(v).unwrap(),
            },
        )
    }
    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("tools/log")).unwrap_or_default()
    }
}

#[test]
fn accounts_outside_the_nas_are_refused() {
    let l = lab();
    for v in [
        json!({"op":"nas_user","act":{"act":"user_remove","name":"root","smb":true}}),
        json!({"op":"nas_user","act":{"act":"user_remove","name":"bob","smb":false}}),
        json!({"op":"nas_user","act":{"act":"set_password","name":"bob","password":"x","unix":true,"smb":true}}),
        json!({"op":"nas_user","act":{"act":"user_lock","name":"root","lock":true,"smb":false}}),
        json!({"op":"nas_user","act":{"act":"group_remove","name":"wheel"}}),
        json!({"op":"nas_user","act":{"act":"group_member","group":"wheel","user":"alice","add":true}}),
        json!({"op":"nas_user","act":{"act":"group_add","name":"x","gid":5,"members":[]}}),
        json!({"op":"nas_user","act":{"act":"user_add","name":"eve","uid":0,"group":"staff","groups":[],"home":null,"shell":null,"comment":null}}),
        json!({"op":"nas_user","act":{"act":"user_add","name":"eve","uid":10009,"group":"wheel","groups":[],"home":null,"shell":null,"comment":null}}),
        json!({"op":"nas_user","act":{"act":"user_add","name":"eve","uid":10009,"group":"staff","groups":[],"home":"/etc","shell":null,"comment":null}}),
    ] {
        assert_eq!(l.run(v.clone()).code, Code::Refused, "{v}");
    }
    assert_eq!(l.log(), "");
}

#[test]
fn names_cannot_be_options_or_fields() {
    for n in ["-rf", "a:b", "a b", "", "a\nb", "root:x"] {
        assert!(
            serde_json::from_value::<Op>(
                json!({"op":"nas_user","act":{"act":"smb_delete","name":n}})
            )
            .is_err(),
            "{n:?}"
        );
    }
    assert!(serde_json::from_value::<Op>(
        json!({"op":"nas_user","act":{"act":"user_add","name":"a","uid":1,"group":"g","groups":[],"home":null,"shell":"/bin/evil","comment":null}})
    )
    .is_err());
}

#[test]
fn password_is_on_stdin_only() {
    let l = lab();
    let r = l.run(json!({"op":"nas_user","act":{"act":"set_password","name":"alice","password":"s3cret-pw","unix":true,"smb":true}}));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    assert!(l.log().contains("chpasswd"));
    assert!(!l.log().contains("s3cret-pw"));
    assert!(!serde_json::to_string(&r.data)
        .unwrap()
        .contains("s3cret-pw"));
}

#[test]
fn new_accounts_join_the_nas_group() {
    let l = lab();
    let r = l.run(json!({"op":"nas_user","act":{"act":"user_add","name":"carol","uid":10003,"group":"staff","groups":[],"home":null,"shell":null,"comment":null}}));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    assert!(
        l.log()
            .contains("useradd -u 10003 -g staff -G horcrux-nas -M -s /sbin/nologin carol"),
        "{}",
        l.log()
    );
}

#[test]
fn paths_only_below_the_roots() {
    let l = lab();
    for p in [
        "/",
        "/etc",
        "/etc/passwd",
        "/var/lib/horcrux",
        "/tank2",
        "/home",
        "/tank/../etc",
    ] {
        if p.contains("..") {
            assert!(serde_json::from_value::<Op>(json!({"op":"path_acl","path":p,"owner":null,"group":null,"mode":493,"recursive":false,"acl":null})).is_err());
            continue;
        }
        assert_eq!(
            l.run(json!({"op":"path_acl","path":p,"owner":null,"group":null,"mode":493,"recursive":false,"acl":null})).code,
            Code::Refused,
            "{p}"
        );
    }
    // setuid, owner root, owner outside the NAS range
    for v in [
        json!({"op":"path_acl","path":"/tank/share","owner":null,"group":null,"mode":2541,"recursive":false,"acl":null}),
        json!({"op":"path_acl","path":"/tank/share","owner":"root","group":null,"mode":null,"recursive":false,"acl":null}),
        json!({"op":"path_acl","path":"/tank/share","owner":null,"group":"wheel","mode":null,"recursive":false,"acl":null}),
        json!({"op":"path_acl","path":"/tank/share","owner":"5","group":null,"mode":null,"recursive":true,"acl":null}),
    ] {
        assert_eq!(l.run(v.clone()).code, Code::Refused, "{v}");
    }
    assert_eq!(l.log(), "");
}

#[test]
fn a_link_is_not_followed() {
    let l = lab();
    let root = &l.ctx.store.root;
    std::os::unix::fs::symlink("/etc", root.join("tank/link")).unwrap();
    let r = l.run(json!({"op":"path_acl","path":"/tank/link","owner":null,"group":null,"mode":448,"recursive":false,"acl":null}));
    assert_eq!(r.code, Code::Failed);
    std::os::unix::fs::symlink(root.join("etc"), root.join("tank/share/l2")).unwrap();
    let r = l.run(json!({"op":"path_acl","path":"/tank/share","owner":null,"group":null,"mode":448,"recursive":true,"acl":null}));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    // the link's target keeps its own mode
    let m = std::fs::metadata(root.join("etc"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_ne!(m, 0o700);
    let m = std::fs::metadata(root.join("tank/share"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(m, 0o700);
}

#[test]
fn acl_tool_gets_a_handle_not_a_path() {
    let l = lab();
    let r = l.run(json!({"op":"path_acl","path":"/tank/share","owner":null,"group":null,"mode":null,"recursive":true,
        "acl":{"kind":"modify","spec":"user:alice:rwx"}}));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    assert!(
        l.log()
            .contains("setfacl -R -m user:alice:rwx /proc/self/fd/"),
        "{}",
        l.log()
    );
    assert!(serde_json::from_value::<Op>(json!({"op":"path_acl","path":"/tank/share","owner":null,"group":null,"mode":null,"recursive":false,
        "acl":{"kind":"modify","spec":"user:a b:rwx -R"}})).is_err());
}

fn install(l: &Lab, target: &str, name: &str, text: &str) -> horcrux_helper::proto::Reply {
    l.run(json!({"op":"config_install","target":target,"name":name,"text":text}))
}

#[test]
fn config_texts_that_run_code_are_refused() {
    let l = lab();
    for (t, text) in [
        ("samba", "[global]\n root preexec = /bin/sh -c id\n"),
        ("samba", "[s]\n path = /etc\n"),
        ("samba", "[s]\n path = /tank/x\n vfs objects = evil\n"),
        ("samba", "[global]\n include = /etc/shadow\n"),
        ("nfs_exports", "/ *(rw,no_root_squash)\n"),
        ("nfs_exports", "/tank/x host(rw,refer=x)\n"),
        ("nginx", "server { location / { alias /etc/; } }\n"),
        ("nginx", "load_module /x.so;\n"),
        ("proftpd", "ExecScript /x\n"),
        ("proftpd", "User root\n"),
        ("rsyncd", "[m]\n path = /tank/x\n pre-xfer exec = /bin/id\n"),
        ("rsyncd", "[m]\n path = /tank/x\n uid = root\n"),
        ("sshd", "Match Group a\n ForceCommand /bin/sh\n"),
        (
            "avahi",
            "<!DOCTYPE x [<!ENTITY a SYSTEM \"file:///etc/passwd\">]>",
        ),
    ] {
        assert_eq!(
            install(&l, t, "horcrux", text).code,
            Code::Refused,
            "{t}: {text}"
        );
    }
    assert_eq!(l.log(), "");
    assert!(!l
        .ctx
        .store
        .root
        .join("etc/samba/horcrux.d/horcrux.conf")
        .exists());
}

#[test]
fn a_good_text_is_installed_and_a_refused_one_keeps_the_old_file() {
    let l = lab();
    let good =
        "[global]\n workgroup = W\n[s]\n path = /tank/share\n vfs objects = fruit streams_xattr\n";
    let r = install(&l, "samba", "horcrux", good);
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    let f = l.ctx.store.root.join("etc/samba/horcrux.d/horcrux.conf");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), good);
    assert_eq!(
        std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
        0o644
    );
    let main = std::fs::read_to_string(l.ctx.store.root.join("etc/samba/smb.conf")).unwrap();
    assert!(main.contains("include = /etc/samba/horcrux.d/horcrux.conf"));
    // the checker refuses: the old file stays
    std::fs::write(l.dir.path().join("tools/testparm-fails"), "").unwrap();
    let r = install(&l, "samba", "horcrux", "[global]\n workgroup = OTHER\n");
    assert_eq!(r.code, Code::Failed);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), good);
    // disabled targets
    let mut l2 = lab();
    l2.ctx.policy.nas.config = vec![];
    assert_eq!(install(&l2, "samba", "horcrux", good).code, Code::Refused);
    assert_eq!(l2.log(), "");
}

#[test]
fn exports_and_secrets() {
    let l = lab();
    let r = install(
        &l,
        "nfs_exports",
        "horcrux",
        "/tank/share 10.0.0.0/24(rw,sync,root_squash,anonuid=10001,sec=sys,no_subtree_check)\n",
    );
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    assert!(l.log().contains("exportfs -ra"));
    let r = install(&l, "rsync_secrets", "m", "u:pw\n");
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    let f = l.ctx.store.root.join("etc/rsyncd.d/m.secrets");
    assert_eq!(
        std::fs::metadata(f).unwrap().permissions().mode() & 0o777,
        0o640
    );
    let r = l.run(json!({"op":"config_remove","target":"nfs_exports","name":"horcrux"}));
    assert_eq!(r.code, Code::Ok);
}

//! Directory join and leave: every refusal happens before `net` runs (the fake tool's log stays empty), the password never reaches an
//! argument list or the environment, and the answer never carries it.
use horcrux_helper::ops::{execute, Ctx};
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{Code, Op, Request, VERSION};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const FAKE_NET: &str = r#"#!/bin/sh
D=$(dirname "$0")
echo "$*" >> "$D/log"
env >> "$D/envlog"
case "$1 $2" in
"ads join")
  IFS= read -r pw
  printf '%s\n' "$pw" > "$D/stdin"
  echo "trying with $pw" >&2
  case "$4 $5" in *slow*) sleep 30 ;; esac
  case "$4 $5" in *big*) head -c 3000000 /dev/zero | tr '\0' x ;; esac
  touch "$D/joined" ;;
"ads testjoin") [ -f "$D/joined" ] ;;
"ads leave") rm -f "$D/joined" ;;
*) exit 2 ;;
esac
"#;

struct Lab {
    dir: tempfile::TempDir,
    ctx: Ctx,
}

fn lab(domains: &[&str]) -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let net = dir.path().join("net");
    std::fs::write(&net, FAKE_NET).unwrap();
    std::fs::set_permissions(&net, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut ctx = Ctx::new(Policy::builtin());
    ctx.store.san_tool_dir = Some(dir.path().to_owned());
    ctx.policy.directory_domains = domains.iter().map(|s| s.to_string()).collect();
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
    fn file(&self, n: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(n)).unwrap_or_default()
    }
    fn joined(&self) -> bool {
        Path::new(&self.dir.path().join("joined")).exists()
    }
}

fn join(domain: &str, user: &str, pw: &str) -> serde_json::Value {
    json!({"op":"directory_join","domain":domain,"admin_user":user,"password":pw})
}

#[test]
fn join_of_a_domain_not_on_the_list_is_refused() {
    let l = lab(&["corp.example.com"]);
    assert_eq!(
        l.run(join("evil.example.org", "admin", "pw")).code,
        Code::Refused
    );
    assert_eq!(l.file("log"), "");
    let empty = lab(&[]);
    assert_eq!(
        empty.run(join("corp.example.com", "admin", "pw")).code,
        Code::Refused
    );
    assert_eq!(empty.file("log"), "");
    // a prefix or a suffix of a listed name is not the listed name
    for d in [
        "corp.example.com.evil.org",
        "xcorp.example.com",
        "example.com",
    ] {
        assert_eq!(l.run(join(d, "admin", "pw")).code, Code::Refused, "{d}");
    }
    assert_eq!(l.file("log"), "");
}

#[test]
fn option_injection_cannot_be_built() {
    let l = lab(&["corp.example.com"]);
    for d in [
        "-S.example.com",
        "-corp.example.com",
        "corp.example.com -S evil",
        "corp.example.com\n-S",
        "createcomputer=OU.example.com",
        "a..b",
        "",
        "corp.example.com.",
        "corp-.example.com",
        "co rp",
    ] {
        assert!(
            serde_json::from_value::<Op>(join(d, "admin", "pw")).is_err(),
            "domain {d:?}"
        );
    }
    for u in [
        "-U",
        "--debuglevel=10",
        "admin%secret",
        "admin%",
        "a b",
        "DOM\\admin",
        "admin\n",
        "",
        "@x",
        "a@b@c",
    ] {
        assert!(
            serde_json::from_value::<Op>(join("corp.example.com", u, "pw")).is_err(),
            "user {u:?}"
        );
    }
    for pw in ["", "a\nb", "a\0b", &"x".repeat(257)] {
        assert!(
            serde_json::from_value::<Op>(join("corp.example.com", "admin", pw)).is_err(),
            "password"
        );
    }
    // unknown fields (a server, extra arguments) are not part of the request
    assert!(serde_json::from_value::<Op>(
        json!({"op":"directory_join","domain":"corp.example.com",
        "admin_user":"admin","password":"pw","server":"evil"})
    )
    .is_err());
    assert!(serde_json::from_value::<Op>(json!({"op":"directory_leave","args":["-x"]})).is_err());
    assert_eq!(l.file("log"), "");
}

#[test]
fn password_is_on_stdin_only() {
    let l = lab(&["Corp.Example.com"]);
    let pw = "S3cr3t-pw!xyz";
    let r = l.run(join("corp.example.COM", "admin@corp.example.com", pw));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    assert_eq!(
        l.file("log"),
        "ads join -U admin@corp.example.com corp.example.COM\n"
    );
    assert_eq!(l.file("stdin"), format!("{pw}\n"));
    assert!(!l.file("log").contains(pw));
    assert!(!l.file("envlog").contains(pw));
    // `net` says the password back on stderr: it does not reach the caller
    let text = serde_json::to_string(&r.data).unwrap();
    assert!(!text.contains(pw), "{text}");
    assert!(text.contains("trying with ***"));
    // nothing prints it either
    let op: Op = serde_json::from_value(join("corp.example.com", "admin", pw)).unwrap();
    assert!(!format!("{op:?}").contains(pw));
    // no file with it was left in the lab besides the fake's own record
    for e in std::fs::read_dir(l.dir.path()).unwrap().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if !["stdin", "log", "envlog", "net", "joined"].contains(&n.as_str()) {
            panic!("stray file {n}");
        }
    }
}

#[test]
fn output_is_bounded() {
    let l = lab(&["big.example.com"]);
    let r = l.run(join("big.example.com", "admin", "pw"));
    assert_eq!(r.code, Code::Ok);
    assert!(serde_json::to_string(&r.data).unwrap().len() <= 2 * 48 * 1024 + 1024);
}

#[test]
fn leave_only_while_joined_and_listed() {
    let l = lab(&["corp.example.com"]);
    let r = l.run(json!({"op":"directory_leave"}));
    assert_eq!(r.code, Code::Refused);
    assert!(!l.file("log").contains("leave"), "{}", l.file("log"));
    assert_eq!(
        l.run(join("corp.example.com", "admin", "pw")).code,
        Code::Ok
    );
    assert!(l.joined());
    let r = l.run(json!({"op":"directory_leave"}));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    assert!(l.file("log").ends_with("ads leave\n"));
    assert!(!l.joined());
    // leaving twice: the second is refused again
    assert_eq!(l.run(json!({"op":"directory_leave"})).code, Code::Refused);
    // no policy entry: refused before `net` is even asked
    let none = lab(&[]);
    std::fs::write(none.dir.path().join("joined"), "").unwrap();
    assert_eq!(
        none.run(json!({"op":"directory_leave"})).code,
        Code::Refused
    );
    assert_eq!(none.file("log"), "");
    assert!(none.joined());
}

#[test]
fn a_join_that_hangs_is_cut_at_the_bound() {
    use horcrux_helper::ops::directory::join_within;
    use horcrux_helper::proto::{DirectoryDomain, DirectoryPassword, DirectoryUser};
    let l = lab(&["slow.example.com"]);
    let start = std::time::Instant::now();
    let r = join_within(
        &l.ctx,
        &DirectoryDomain::new("slow.example.com").unwrap(),
        &DirectoryUser::new("admin").unwrap(),
        &DirectoryPassword::new("pw").unwrap(),
        1,
    );
    let e = r.unwrap_err();
    assert_eq!(e.code, Code::Failed);
    assert!(e.msg.contains("did not finish within 1s"), "{}", e.msg);
    assert!(start.elapsed() < std::time::Duration::from_secs(10));
    assert!(!l.joined());
}

//! Keytabs and the machine account: every refusal happens before `ktutil` or `net` run (the fake tools' log stays empty), the
//! password reaches `ktutil` on standard input only, keytabs are root-only files in a closed directory replaced by a rename.
use horcrux_helper::ops::{execute, Ctx};
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{Code, Op, Request, VERSION};
use serde_json::json;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

// entries are lines `kvno principal enctype` in the fake's keytab files
const FAKE_KTUTIL: &str = r#"#!/bin/sh
D=${0%/*}
echo "run $*" >> "$D/log"
env >> "$D/envlog"
E=""
while IFS= read -r line; do
  echo "$line" >> "$D/script"
  case "$line" in
    "read_kt "*)
      f=${line#read_kt }
      exec 3< "$f" || exit 1
      while IFS= read -r e <&3; do [ -n "$e" ] && E="$E$e
"; done
      exec 3<&- ;;
    "add_entry "*)
      set -- $line
      IFS= read -r pw
      printf '%s\n' "$pw" >> "$D/pw"
      E="$E$6 $4 $8
" ;;
    "delete_entry "*)
      n=${line#delete_entry }; i=0; NE=""
      while IFS= read -r e; do [ -n "$e" ] || continue; i=$((i+1)); [ "$i" = "$n" ] || NE="$NE$e
"; done <<EOT
$E
EOT
      E=$NE ;;
    list)
      echo "slot KVNO Principal"; i=0
      while IFS= read -r e; do
        [ -n "$e" ] || continue
        i=$((i+1)); set -- $e; echo "  $i  $1 $2"
      done <<EOT
$E
EOT
      ;;
    "write_kt "*)
      [ -f "$D/failwrite" ] && { echo "write failed" >&2; exit 1; }
      f=${line#write_kt }
      printf '%s' "$E" > "$f" ;;
    quit) exit 0 ;;
  esac
done
"#;

const FAKE_NET: &str = r#"#!/bin/sh
D=${0%/*}
echo "$*" >> "$D/log"
case "$1 $2" in
"ads join") IFS= read -r pw ;;
"ads testjoin") [ -f "$D/joined" ] ;;
"ads keytab") case "$3" in create) printf '1 host/m@CORP.EXAMPLE.COM aes\n' > "$D/root/etc/krb5.keytab" ;; esac ;;
*) exit 0 ;;
esac
"#;

struct Lab {
    dir: tempfile::TempDir,
    ctx: Ctx,
}

fn lab() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    for (n, body) in [("ktutil", FAKE_KTUTIL), ("net", FAKE_NET)] {
        let p = dir.path().join(n);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::create_dir_all(dir.path().join("root/etc")).unwrap();
    let mut ctx = Ctx::new(Policy::builtin());
    ctx.store.san_tool_dir = Some(dir.path().to_owned());
    ctx.store.root = dir.path().join("root");
    ctx.policy.directory_domains = vec!["corp.example.com".into()];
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
    fn kt(&self, n: &str) -> std::path::PathBuf {
        self.dir.path().join("root/etc/horcrux/keytabs").join(n)
    }
}

const P: &str = "host/nas.corp.example.com@CORP.EXAMPLE.COM";

fn install(name: &str, principal: &str, pw: &str) -> serde_json::Value {
    json!({"op":"keytab_install","name":name,"principal":principal,"password":pw,"kvno":2,
           "enctypes":["aes256-cts-hmac-sha1-96","aes128-cts-hmac-sha1-96"]})
}

#[test]
fn values_that_could_inject_or_reach_a_path_cannot_be_built() {
    let l = lab();
    for n in [
        "../x",
        "/etc/passwd",
        "A",
        "",
        "a/b",
        "-x",
        ".hidden",
        "a..b",
        &"a".repeat(49),
    ] {
        assert!(
            serde_json::from_value::<Op>(install(n, P, "pw")).is_err(),
            "name {n:?}"
        );
    }
    for p in [
        "host/x@R\nwrite_kt /etc/cron.d/evil",
        "host/x@R write_kt /tmp/y",
        "-p@R",
        "a@b@c",
        "a/b/c@R",
        "nohost",
        "a@",
        "@R",
        "",
    ] {
        assert!(
            serde_json::from_value::<Op>(install("system", p, "pw")).is_err(),
            "principal {p:?}"
        );
    }
    for pw in ["", "a\nwrite_kt /etc/cron.d/evil", "a\rb", "a\0b"] {
        assert!(
            serde_json::from_value::<Op>(install("system", P, pw)).is_err(),
            "password"
        );
    }
    let mut bad = install("system", P, "pw");
    bad["enctypes"] = json!(["des-cbc-crc"]);
    assert!(serde_json::from_value::<Op>(bad).is_err());
    let mut bad = install("system", P, "pw");
    bad["kvno"] = json!(256);
    assert!(serde_json::from_value::<Op>(bad).is_err());
    let mut bad = install("system", P, "pw");
    bad["path"] = json!("/etc/cron.d/x");
    assert!(serde_json::from_value::<Op>(bad).is_err());
    for v in [
        json!({"op":"directory_machine","verb":{"kind":"keytab_add","principal":"-k@R"}}),
        json!({"op":"directory_machine","verb":{"kind":"keytab_create","name":"../x"}}),
        json!({"op":"directory_machine","verb":{"kind":"dns_register","args":["-S","evil"]}}),
        json!({"op":"directory_machine","verb":{"kind":"join"}}),
    ] {
        assert!(serde_json::from_value::<Op>(v).is_err());
    }
    assert_eq!(l.file("log"), "");
}

#[test]
fn counts_of_versions_and_types_are_checked_before_the_tool() {
    let l = lab();
    let mut v = install("web", P, "pw");
    v["kvno"] = json!(0);
    assert_eq!(l.run(v).code, Code::Refused);
    let mut v = install("web", P, "pw");
    v["enctypes"] = json!([]);
    assert_eq!(l.run(v).code, Code::Refused);
    let mut v = install("web", P, "pw");
    v["enctypes"] = json!(["arcfour-hmac", "arcfour-hmac"]);
    assert_eq!(l.run(v).code, Code::Refused);
    assert_eq!(l.file("log"), "");
    assert!(!l.kt("web.keytab").exists());
}

#[test]
fn a_directory_the_api_could_change_is_refused() {
    let l = lab();
    let dir = l.dir.path().join("root/etc/horcrux/keytabs");
    std::fs::create_dir_all(&dir).unwrap();
    // writable by others
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    std::fs::set_permissions(
        l.dir.path().join("root/etc/horcrux"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    // the closed-directory walk fixes nothing: it refuses
    assert_eq!(l.run(install("web", P, "pw")).code, Code::Refused);
    assert_eq!(
        l.run(json!({"op":"keytab_list","name":"web"})).code,
        Code::Refused
    );
    assert_eq!(l.file("log"), "");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    // owned by the API account
    let mut ctx = Ctx::new(Policy::builtin());
    ctx.store.san_tool_dir = Some(l.dir.path().to_owned());
    ctx.store.root = l.dir.path().join("root");
    ctx.policy.untrusted = vec![std::fs::metadata(&dir).unwrap().uid()];
    let l2 = Lab { dir: l.dir, ctx };
    assert_eq!(l2.run(install("web", P, "pw")).code, Code::Refused);
    assert_eq!(l2.file("log"), "");
}

#[test]
fn a_linked_directory_or_file_is_refused() {
    let l = lab();
    let elsewhere = l.dir.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::create_dir_all(l.dir.path().join("root/etc/horcrux")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, l.dir.path().join("root/etc/horcrux/keytabs")).unwrap();
    assert_eq!(l.run(install("web", P, "pw")).code, Code::Refused);
    assert_eq!(l.file("log"), "");
    assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
    std::fs::remove_file(l.dir.path().join("root/etc/horcrux/keytabs")).unwrap();
    // a link where the keytab file should be
    let dir = l.dir.path().join("root/etc/horcrux/keytabs");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", dir.join("web.keytab")).unwrap();
    assert_eq!(l.run(install("web", P, "pw")).code, Code::Refused);
    assert_eq!(
        l.run(json!({"op":"keytab_list","name":"web"})).code,
        Code::Refused
    );
    assert_eq!(l.file("log"), "");
}

#[test]
fn password_is_on_stdin_only_and_the_keytab_is_root_only() {
    let l = lab();
    let pw = "S3cr3t-pw!xyz";
    let r = l.run(install("web", P, pw));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    assert_eq!(l.file("pw"), format!("{pw}\n{pw}\n"));
    assert!(!l.file("log").contains(pw));
    assert!(!l.file("envlog").contains(pw));
    assert!(!serde_json::to_string(&r.data).unwrap().contains(pw));
    let op: Op = serde_json::from_value(install("web", P, pw)).unwrap();
    assert!(!format!("{op:?}").contains(pw));
    let f = l.kt("web.keytab");
    assert_eq!(std::fs::metadata(&f).unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        std::fs::metadata(f.parent().unwrap()).unwrap().mode() & 0o077,
        0
    );
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        format!("2 {P} aes256-cts-hmac-sha1-96\n2 {P} aes128-cts-hmac-sha1-96\n")
    );
    // nothing else was left in the directory
    let names: Vec<_> = std::fs::read_dir(f.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(names, vec!["web.keytab".to_string()]);
}

#[test]
fn install_replaces_the_principals_entries_keeps_others_and_remove_list_work() {
    let l = lab();
    let other = "nfs/nas.corp.example.com@CORP.EXAMPLE.COM";
    assert_eq!(l.run(install("web", P, "one")).code, Code::Ok);
    assert_eq!(l.run(install("web", other, "two")).code, Code::Ok);
    let r = l.run(install("web", P, "three"));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    assert_eq!(r.data["replaced"], 2);
    let r = l.run(json!({"op":"keytab_list","name":"web"}));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    let got: Vec<String> = serde_json::from_value(r.data["entries"].clone()).unwrap();
    assert_eq!(got.iter().filter(|p| *p == P).count(), 2);
    assert_eq!(got.iter().filter(|p| *p == other).count(), 2);
    let r = l.run(json!({"op":"keytab_remove","name":"web","principal":P}));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    assert_eq!(r.data["removed"], 2);
    let r = l.run(json!({"op":"keytab_list","name":"web"}));
    let got: Vec<String> = serde_json::from_value(r.data["entries"].clone()).unwrap();
    assert_eq!(got, vec![other.to_string(), other.to_string()]);
    assert_eq!(
        std::fs::metadata(l.kt("web.keytab")).unwrap().mode() & 0o777,
        0o600
    );
    // the last principal gone: no file
    assert_eq!(
        l.run(json!({"op":"keytab_remove","name":"web","principal":other}))
            .code,
        Code::Ok
    );
    assert!(!l.kt("web.keytab").exists());
    // a principal that is not there: nothing to do
    assert_eq!(
        l.run(json!({"op":"keytab_remove","name":"web","principal":P}))
            .data["removed"],
        0
    );
}

#[test]
fn a_failed_write_keeps_the_old_keytab_and_leaves_no_temporary_file() {
    let l = lab();
    assert_eq!(l.run(install("web", P, "one")).code, Code::Ok);
    let before = std::fs::read(l.kt("web.keytab")).unwrap();
    std::fs::write(l.dir.path().join("failwrite"), "").unwrap();
    let r = l.run(install("web", "nfs/x@CORP.EXAMPLE.COM", "two"));
    assert_eq!(r.code, Code::Failed);
    assert!(!r.message.contains("two"));
    assert_eq!(std::fs::read(l.kt("web.keytab")).unwrap(), before);
    assert_eq!(
        std::fs::read_dir(l.kt("web.keytab").parent().unwrap())
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn the_system_keytab_is_read_here_and_written_by_net_only() {
    let l = lab();
    for v in [
        install("system", P, "pw"),
        json!({"op":"keytab_remove","name":"system","principal":P}),
    ] {
        assert_eq!(l.run(v).code, Code::Refused);
    }
    assert_eq!(l.file("log"), "");
    assert!(!l.dir.path().join("root/etc/horcrux").exists());
    // reading it: the entries the fake finds
    std::fs::write(
        l.dir.path().join("root/etc/krb5.keytab"),
        format!("1 {P} aes\n"),
    )
    .unwrap();
    let r = l.run(json!({"op":"keytab_list","name":"system"}));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    assert_eq!(r.data["entries"], json!([P]));
    // an /etc the API could write into is refused
    std::fs::set_permissions(
        l.dir.path().join("root/etc"),
        std::fs::Permissions::from_mode(0o777),
    )
    .unwrap();
    let n = l.file("log").len();
    assert_eq!(
        l.run(json!({"op":"keytab_list","name":"system"})).code,
        Code::Refused
    );
    assert_eq!(l.file("log").len(), n);
}

#[test]
fn machine_verbs_need_a_listed_domain_and_a_joined_host() {
    let mut l = lab();
    let dns = json!({"op":"directory_machine","verb":{"kind":"dns_register"}});
    // not joined
    let r = l.run(dns.clone());
    assert_eq!(r.code, Code::Refused);
    assert_eq!(l.file("log"), "ads testjoin\n");
    // no domain on the policy: the tool is not even asked
    std::fs::remove_file(l.dir.path().join("log")).unwrap();
    l.ctx.policy.directory_domains.clear();
    for v in [
        dns.clone(),
        json!({"op":"directory_machine","verb":{"kind":"cache_flush"}}),
        json!({"op":"directory_machine","verb":{"kind":"keytab_create","name":"smb"}}),
    ] {
        assert_eq!(l.run(v).code, Code::Refused);
    }
    assert_eq!(l.file("log"), "");
    assert!(!l.dir.path().join("root/etc/horcrux").exists());
    l.ctx.policy.directory_domains = vec!["corp.example.com".into()];
    std::fs::write(l.dir.path().join("joined"), "").unwrap();
    assert_eq!(l.run(dns).code, Code::Ok);
    assert!(l.file("log").ends_with("ads dns register\n"));
    let r = l.run(json!({"op":"directory_machine","verb":{"kind":"keytab_add","principal":P}}));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    assert!(l.file("log").ends_with(&format!("ads keytab add {P}\n")));
    assert_eq!(
        l.run(json!({"op":"directory_machine","verb":{"kind":"cache_flush"}}))
            .code,
        Code::Ok
    );
    assert!(l.file("log").ends_with("cache flush\n"));
    // the machine keytab is copied, root-only, into the named keytab
    let r = l.run(json!({"op":"directory_machine","verb":{"kind":"keytab_create","name":"smb"}}));
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    assert_eq!(
        std::fs::metadata(l.kt("smb.keytab")).unwrap().mode() & 0o777,
        0o600
    );
    assert!(std::fs::read_to_string(l.kt("smb.keytab"))
        .unwrap()
        .contains("host/m@"));
}

#[test]
fn a_keytab_copy_into_a_bad_directory_is_refused_before_net_runs() {
    let l = lab();
    std::fs::write(l.dir.path().join("joined"), "").unwrap();
    let dir = l.dir.path().join("root/etc/horcrux/keytabs");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    let r = l.run(json!({"op":"directory_machine","verb":{"kind":"keytab_create","name":"smb"}}));
    assert_eq!(r.code, Code::Refused);
    assert_eq!(l.file("log"), "");
}

#[test]
fn join_options_are_typed() {
    let mut l = lab();
    for ou in ["-S evil", "OU=x,DC=y", "a//b", "/abs", "a\nb", "", "x;y"] {
        let v = json!({"op":"directory_join","domain":"corp.example.com","admin_user":"admin","password":"pw","computer_ou":ou});
        assert!(serde_json::from_value::<Op>(v).is_err(), "ou {ou:?}");
    }
    let v = json!({"op":"directory_join","domain":"corp.example.com","admin_user":"admin","password":"pw",
                   "computer_ou":"Computers/NAS Servers","no_dns_updates":true});
    l.ctx.policy.directory_domains = vec!["corp.example.com".into()];
    let r = l.run(v);
    assert_eq!(r.code, Code::Ok, "{}", r.message);
    assert_eq!(
        l.file("log"),
        "ads join -U admin corp.example.com createcomputer=Computers/NAS Servers --no-dns-updates\n"
    );
}

#[test]
fn a_realm_the_policy_does_not_list_gets_no_keys() {
    let mut l = lab();
    for (pr, code) in [
        ("host/x@EVIL.EXAMPLE.ORG", Code::Refused),
        ("host/x@CORP.EXAMPLE.COM.EVIL.ORG", Code::Refused),
        ("host/x@corp.example.com", Code::Ok),
    ] {
        assert_eq!(l.run(install("web", pr, "pw")).code, code, "{pr}");
    }
    assert_eq!(
        l.run(json!({"op":"keytab_remove","name":"web","principal":"host/x@EVIL.EXAMPLE.ORG"}))
            .code,
        Code::Refused
    );
    assert_eq!(l.file("log").matches("run").count(), 1);
    std::fs::remove_file(l.dir.path().join("log")).unwrap();
    l.ctx.policy.directory_domains.clear();
    assert_eq!(l.run(install("other", P, "pw")).code, Code::Refused);
    assert_eq!(
        l.run(json!({"op":"keytab_list","name":"web"})).code,
        Code::Refused
    );
    assert_eq!(
        l.run(json!({"op":"keytab_remove","name":"web","principal":P}))
            .code,
        Code::Refused
    );
    assert_eq!(l.file("log"), "");
    assert!(!l.kt("other.keytab").exists());
}

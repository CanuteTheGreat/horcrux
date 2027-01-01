//! Container lab client for the directory operations (a fake `net` stands in for Samba). `deny` expects refusals; otherwise it joins
//! and leaves once.
use horcrux_helper::{
    client,
    proto::{
        Code, DirectoryDomain, DirectoryPassword, DirectoryUser, KeytabName, KrbEnctype,
        KrbPrincipal, Op,
    },
};

const PRINCIPAL: &str = "host/lab.corp.example.com@CORP.EXAMPLE.COM";

/// `directory_lab kt deny|install|list N|remove`: the keytab operations, one step per call (the script looks at the files between).
fn keytab_step(args: &[String]) {
    let backend = client::backend();
    let name = || KeytabName::new("lab").unwrap();
    let principal = |p: &str| KrbPrincipal::new(p).unwrap();
    match args.first().map(String::as_str) {
        Some("deny") => {
            for p in [PRINCIPAL, "host/x@EVIL.EXAMPLE.ORG"] {
                let e = backend
                    .call(Op::KeytabInstall {
                        name: name(),
                        principal: principal(p),
                        password: DirectoryPassword::new("Kt-Secret-9").unwrap(),
                        kvno: 1,
                        enctypes: vec![KrbEnctype::Aes256Sha1],
                    })
                    .unwrap_err();
                assert_eq!(e.code, Code::Refused, "{p}");
            }
        }
        Some("foreign") => {
            let e = backend
                .call(Op::KeytabInstall {
                    name: name(),
                    principal: principal("host/x@EVIL.EXAMPLE.ORG"),
                    password: DirectoryPassword::new("Kt-Secret-9").unwrap(),
                    kvno: 1,
                    enctypes: vec![KrbEnctype::Aes256Sha1],
                })
                .unwrap_err();
            assert_eq!(e.code, Code::Refused);
        }
        Some("install") => {
            let r = backend
                .call(Op::KeytabInstall {
                    name: name(),
                    principal: principal(PRINCIPAL),
                    password: DirectoryPassword::new("Kt-Secret-9").unwrap(),
                    kvno: 1,
                    enctypes: vec![KrbEnctype::Aes256Sha1],
                })
                .unwrap();
            assert_eq!(r["ok"], true, "{r}");
        }
        Some("list") => {
            let want: usize = args[1].parse().unwrap();
            let r = backend.call(Op::KeytabList { name: name() }).unwrap();
            assert_eq!(r["entries"].as_array().unwrap().len(), want, "{r}");
        }
        Some("remove") => {
            let r = backend
                .call(Op::KeytabRemove {
                    name: name(),
                    principal: principal(PRINCIPAL),
                })
                .unwrap();
            assert_eq!(r["ok"], true, "{r}");
        }
        other => panic!("unknown keytab step {other:?}"),
    }
    println!(
        "keytab step {args:?} passed, remote={}",
        client::is_remote()
    );
}

fn main() {
    let backend = client::backend();
    let all: Vec<String> = std::env::args().skip(1).collect();
    if all.first().map(String::as_str) == Some("kt") {
        keytab_step(&all[1..]);
        return;
    }
    let join = |domain: &str| Op::DirectoryJoin {
        domain: DirectoryDomain::new(domain).unwrap(),
        admin_user: DirectoryUser::new("administrator").unwrap(),
        password: DirectoryPassword::new("Lab-Secret-7").unwrap(),
        computer_ou: None,
        no_dns_updates: false,
    };
    if std::env::args().nth(1).as_deref() == Some("deny") {
        // not on the list (or no list at all) and not joined: both refused
        assert_eq!(
            backend.call(join("corp.example.com")).unwrap_err().code,
            Code::Refused
        );
        assert_eq!(
            backend.call(Op::DirectoryLeave {}).unwrap_err().code,
            Code::Refused
        );
        return;
    }
    if client::is_remote() {
        assert_eq!(
            backend.call(join("evil.example.org")).unwrap_err().code,
            Code::Refused
        );
    }
    let r = backend.call(join("corp.example.com")).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    let r = backend.call(Op::DirectoryLeave {}).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    println!(
        "directory join and leave passed, remote={}",
        client::is_remote()
    );
}

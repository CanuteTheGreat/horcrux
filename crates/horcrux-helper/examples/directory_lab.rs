//! Container lab client for the directory operations (a fake `net` stands in for Samba). `deny` expects refusals; otherwise it joins
//! and leaves once.
use horcrux_helper::{
    client,
    proto::{Code, DirectoryDomain, DirectoryPassword, DirectoryUser, Op},
};

fn main() {
    let backend = client::backend();
    let join = |domain: &str| Op::DirectoryJoin {
        domain: DirectoryDomain::new(domain).unwrap(),
        admin_user: DirectoryUser::new("administrator").unwrap(),
        password: DirectoryPassword::new("Lab-Secret-7").unwrap(),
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

//! Container lab client for the host security and system tool operations. The tools are disposable stand-ins in the lab.
use horcrux_helper::{
    client,
    proto::{
        AuditKind, AuditPath, AuditPerm, AuditQueryVerb, AuditRule, AuditRuleSet, AuditRulesFile,
        BeName, BlockAdd, BlockChange, BootEnvVerb, Code, HostVerb, MigrateGuest, NftTable, Op,
        RoleMigrateVerb, UpdateEngineVerb,
    },
};

fn main() {
    let backend = client::backend();
    if std::env::args().nth(1).as_deref() == Some("deny") {
        // the policy of a new or upgraded install: role migration is off, and only the policy's tables can be changed
        for op in [
            Op::RoleMigrate {
                verb: RoleMigrateVerb::Back {},
            },
            Op::RoleMigrate {
                verb: RoleMigrateVerb::Start {
                    labels: vec![],
                    keep_server: vec![MigrateGuest::new("100").unwrap()],
                },
            },
            Op::SecBlock {
                table: NftTable::new("filter").unwrap(),
                change: BlockChange::Remove {
                    addr: "203.0.113.9".parse().unwrap(),
                },
            },
        ] {
            let err = backend.call(op).unwrap_err();
            assert_eq!(err.code, Code::Refused, "{err}");
        }
        println!("refusals passed, remote={}", client::is_remote());
        return;
    }
    let call = |op: Op| backend.call(op).unwrap_or_else(|e| panic!("{e}"));
    call(Op::AuditQuery {
        verb: AuditQueryVerb::Status,
    });
    call(Op::AuditLoad {
        rules: AuditRuleSet {
            backlog: 8192,
            immutable: false,
            rules: vec![AuditRule::Watch {
                path: AuditPath::new("/etc/passwd").unwrap(),
                perms: AuditPerm::WriteAttr,
                kind: AuditKind::Identity,
            }],
        },
        file: AuditRulesFile::new("/etc/audit/rules.d/50-horcrux.rules").unwrap(),
    });
    call(Op::AuditQuery {
        verb: AuditQueryVerb::List,
    });
    call(Op::AuditDelete {
        kind: AuditKind::Identity,
    });
    call(Op::BootEnv {
        verb: BootEnvVerb::List {},
    });
    call(Op::BootEnv {
        verb: BootEnvVerb::Snapshot {
            name: Some(BeName::new("lab1").unwrap()),
        },
    });
    call(Op::BootEnv {
        verb: BootEnvVerb::Destroy {
            name: BeName::new("lab1").unwrap(),
        },
    });
    call(Op::SecBlock {
        table: NftTable::new("horcrux_secblock").unwrap(),
        change: BlockChange::Add {
            adds: vec![BlockAdd {
                addr: "203.0.113.9".parse().unwrap(),
                secs: 60,
            }],
        },
    });
    call(Op::HostAdmin {
        verb: HostVerb::SshdConfig,
    });
    call(Op::HostAdmin {
        verb: HostVerb::JournalRotate,
    });
    call(Op::UpdateEngine {
        verb: UpdateEngineVerb::Tracks,
        setting: None,
    });
    println!("security operations passed, remote={}", client::is_remote());
}

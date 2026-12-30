//! Container lab client for the Ceph administration operations. The cluster, `ceph-volume` and the LVM tools are fixtures of the lab.
//!
//! * `ceph_lab deny`: every change is refused (policy without `ceph_admin`), reads are not.
//! * `ceph_lab strict` / `ceph_lab lax`: the whole replace-an-OSD flow; an unlisted pool is refused (`strict`, the helper answers) or
//!   made (`lax`, the switch is off: no policy).
use horcrux_helper::{
    client,
    proto::{
        CephAct, CephFlag, CephName, CephRead, Code, Op, OsdCheck, OsdLocal, OsdMark, PoolApp,
    },
};

fn pool(name: &str) -> Op {
    Op::CephAdmin {
        act: CephAct::PoolCreate {
            pool: CephName::new(name).unwrap(),
            pg_num: 8,
            size: 2,
            min_size: None,
            crush_rule: None,
            application: Some(PoolApp::Rbd),
        },
    }
}

fn main() {
    let b = client::backend();
    let mode = std::env::args().nth(1).unwrap_or_default();
    let read = b
        .call(Op::CephAdminRead {
            verb: CephRead::OsdTree,
        })
        .unwrap();
    assert!(read["text"].as_str().unwrap().contains("osd.3"), "{read}");
    if mode == "deny" {
        for op in [
            Op::CephAdmin {
                act: CephAct::Flag {
                    flag: CephFlag::Noout,
                    set: true,
                },
            },
            pool("labpool"),
            Op::CephOsdLocal {
                act: OsdLocal::Stop { osd: 3 },
            },
            Op::CephOsdLocal {
                act: OsdLocal::Remove { osd: 3 },
            },
        ] {
            assert_eq!(b.call(op).unwrap_err().code, Code::Refused);
        }
        println!("ceph changes refused, remote={}", client::is_remote());
        return;
    }
    let ok = |op: Op| b.call(op).unwrap_or_else(|e| panic!("{e}"));
    ok(Op::CephAdmin {
        act: CephAct::Flag {
            flag: CephFlag::Noout,
            set: true,
        },
    });
    ok(pool("labpool"));
    let other = b.call(pool("otherpool"));
    match (mode.as_str(), other) {
        ("strict", Err(e)) => assert_eq!(e.code, Code::Refused, "{e}"),
        ("lax", Ok(_)) => {}
        (m, r) => panic!("{m}: unexpected {r:?}"),
    }
    assert_eq!(
        ok(Op::CephOsdLocal {
            act: OsdLocal::Present { osd: 3 }
        })["present"],
        true
    );
    ok(Op::CephAdmin {
        act: CephAct::OsdCheck {
            osd: 3,
            check: OsdCheck::OkToStop,
        },
    });
    ok(Op::CephAdmin {
        act: CephAct::OsdMark {
            osd: 3,
            mark: OsdMark::Out,
        },
    });
    // an OSD that is still a member of the cluster keeps its disk
    let e = b
        .call(Op::CephOsdLocal {
            act: OsdLocal::Remove { osd: 3 },
        })
        .unwrap_err();
    assert!(e.message.contains("purge it first"), "{e}");
    ok(Op::CephOsdLocal {
        act: OsdLocal::Stop { osd: 3 },
    });
    ok(Op::CephAdmin {
        act: CephAct::OsdPurge { osd: 3 },
    });
    ok(Op::CephOsdLocal {
        act: OsdLocal::Remove { osd: 3 },
    });
    assert_eq!(
        ok(Op::CephOsdLocal {
            act: OsdLocal::Present { osd: 3 }
        })["present"],
        false
    );
    println!(
        "ceph admin flow passed ({mode}), remote={}",
        client::is_remote()
    );
}

//! Container lab client for the import operations. `zfs`, `virsh`, `qemu-img` and `rbd` are logging stand-ins in /usr/local/bin; the
//! init system and the helper daemon are real.
//!
//! * `imports_lab deny`: with the node's policy (no `adopt_sources`, no `ceph_pools`): ZFS adoption and the RBD import are refused and
//!   leave no call in the tool log; `libvirt_undefine` refuses a domain that is not shut off.
//! * `imports_lab allow`: with `adopt_sources`/`zfs_roots` listed: the clone, the destroy of the clone and the undefine of a shut-off
//!   domain reach the tools with the fixed command lines.
//! * `imports_lab direct`: the same calls with the switch off (no policy): they run as before.
//! * `imports_lab rbd`: image_to_rbd (needs the `ceph_pools` entry, or the switch off).
use horcrux_helper::{
    client,
    proto::{
        AbsPath, Code, LibvirtName, Op, RbdName, RbdPoolPath, SnapLabel, SourceFormat, VmId,
        ZfsAdoptStep, ZfsName,
    },
};

fn z(s: &str) -> ZfsName {
    ZfsName::new(s).unwrap()
}

fn clone() -> Op {
    Op::ZfsAdopt {
        step: ZfsAdoptStep::Clone {
            dataset: z("rpool/data/vm-1-disk-0"),
            snap: SnapLabel::new("s").unwrap(),
            target: z("tank/hx/g1"),
            guest: VmId::new("g1").unwrap(),
            size_bytes: None,
        },
    }
}

fn destroy() -> Op {
    Op::ZfsAdopt {
        step: ZfsAdoptStep::Destroy {
            dataset: z("tank/hx/g1"),
        },
    }
}

fn undefine() -> Op {
    Op::LibvirtUndefine {
        domain: LibvirtName::new("vm1").unwrap(),
    }
}

fn to_rbd() -> Op {
    Op::ImageToRbd {
        src: AbsPath::new("/srv/imp-src.qcow2").unwrap(),
        src_format: SourceFormat::Qcow2,
        pool: RbdPoolPath::new("vmpool").unwrap(),
        image: RbdName::new("img1").unwrap(),
        size_bytes: 1 << 30,
    }
}

fn main() {
    let b = client::backend();
    let mode = std::env::args().nth(1).unwrap_or_default();
    let ok = |op: Op| b.call(op).unwrap_or_else(|e| panic!("{e}"));
    let code = |op: Op| b.call(op).unwrap_err().code;
    let running = std::path::Path::new("/run/imp-lab/running").exists();
    match mode.as_str() {
        "deny" => {
            assert_eq!(code(clone()), Code::Refused);
            assert_eq!(code(destroy()), Code::Refused);
            assert_eq!(code(to_rbd()), Code::Refused);
            if running {
                assert_eq!(code(undefine()), Code::Refused);
            }
            println!("imports refused, remote={}", client::is_remote());
        }
        "allow" => {
            ok(clone());
            ok(destroy());
            // a source name outside the list, a target outside the roots
            let bad = |s: &str, t: &str| Op::ZfsAdopt {
                step: ZfsAdoptStep::Clone {
                    dataset: z(s),
                    snap: SnapLabel::new("s").unwrap(),
                    target: z(t),
                    guest: VmId::new("g1").unwrap(),
                    size_bytes: None,
                },
            };
            assert_eq!(code(bad("rpool/ROOT/default", "tank/hx/g2")), Code::Refused);
            assert_eq!(
                code(bad("rpool/data/vm-1-disk-0", "tank/other/g2")),
                Code::Refused
            );
            if !running {
                ok(undefine());
            }
            println!("imports flow, remote={}", client::is_remote());
        }
        "direct" => {
            ok(clone());
            ok(destroy());
            ok(to_rbd());
            if !running {
                ok(undefine());
            }
            println!("imports direct, remote={}", client::is_remote());
        }
        "rbd" => {
            ok(to_rbd());
            println!("imports rbd, remote={}", client::is_remote());
        }
        _ => panic!("mode"),
    }
}

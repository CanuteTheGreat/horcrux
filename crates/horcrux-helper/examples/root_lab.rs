//! Lab client of the sensor, bundle and encrypted volume operations (run by `horcrux-api/tests/helper_root_init_e2e.sh` in a
//! disposable init container, as the API account through the socket, or as root with the switch off).
//!
//!   `sensor`            socket: a refused program, a start with the node's fake Falco, its JSON lines in a file the API can read but not write, a stop
//!   `scratch ID`        socket: the scratch directory of a bundle below the move root
//!   `extract ID ok|no`  socket: unpack `<scratch>/bundle.tar` into `<move root>/ID`; `no` = the bundle must be refused
//!   `create ID`         socket: pack `<move root>/ID` into `<scratch>/out.tar`
//!   `crypt`             socket: what the volume operations refuse, and a query
//!   `direct`            switch off: this process runs the sensor and the bundle operations (no policy)
use horcrux_helper::client;
use horcrux_helper::proto::{
    AbsPath, Code, CryptVolume, Op, SensorRule, SensorSettings, SensorTag, ZfsName,
};

const MOVE: &str = "/var/lib/lxc/.horcrux-move";

fn abs(s: &str) -> AbsPath {
    AbsPath::new(s).unwrap()
}

fn settings(binary: &str, dir: Option<&str>) -> SensorSettings {
    SensorSettings {
        binary: abs(binary),
        plugin_dir: abs("/usr/share/falco/plugins"),
        extra_rules_files: vec![],
        disabled_rules: vec![SensorRule::new("Some Rule").unwrap()],
        cpu_limit_percent: 100,
        memory_limit_mb: 1024,
        nice: 10,
        tag: SensorTag::new("lab").unwrap(),
        dir: dir.map(abs),
    }
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let mode = a.first().expect("mode").as_str();
    let backend = client::backend();
    let refused = |op: Op| {
        let e = backend.call(op).unwrap_err();
        assert_eq!(e.code, Code::Refused, "{e:?}");
    };
    match mode {
        "sensor" => {
            refused(Op::SensorStart {
                settings: settings("/bin/sh", None),
            });
            refused(Op::SensorStart {
                settings: settings("/usr/bin/falco", Some("/tmp")),
            });
            let v = backend
                .call(Op::SensorStart {
                    settings: settings("/usr/bin/falco", None),
                })
                .unwrap();
            let out = v["output"].as_str().unwrap().to_string();
            assert_eq!(v["running"], true, "{v}");
            let mut text = String::new();
            for _ in 0..50 {
                text = std::fs::read_to_string(&out).unwrap_or_default();
                if text.contains("lab-event") {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            assert!(text.contains("lab-event"), "no event in {out}: {text:?}");
            // readable, not writable, not replaceable
            assert!(std::fs::OpenOptions::new().append(true).open(&out).is_err());
            assert!(std::fs::remove_file(&out).is_err());
            let s = backend.call(Op::SensorStatus {}).unwrap();
            assert_eq!(s["running"], true);
            backend.call(Op::SensorStop {}).unwrap();
            let s = backend.call(Op::SensorStatus {}).unwrap();
            assert_eq!(s["running"], false, "{s}");
        }
        "scratch" => {
            let id = &a[1];
            backend
                .call(Op::BackupScratch {
                    path: abs(&format!("{MOVE}/.stage-{id}")),
                })
                .unwrap();
        }
        "extract" => {
            let id = &a[1];
            let op = Op::TarExtract {
                archive: abs(&format!("{MOVE}/.stage-{id}/bundle.tar")),
                stage: abs(&format!("{MOVE}/{id}")),
            };
            if a[2] == "ok" {
                backend.call(op).unwrap();
            } else {
                let e = backend.call(op).unwrap_err();
                assert!(matches!(e.code, Code::Refused | Code::Failed), "{e:?}");
            }
        }
        "create" => {
            let id = &a[1];
            backend
                .call(Op::TarCreate {
                    stage: abs(&format!("{MOVE}/{id}")),
                    archive: abs(&format!("{MOVE}/.stage-{id}/out.tar")),
                })
                .unwrap();
        }
        "crypt" => {
            let luks = |i: &str| CryptVolume::Luks { image: abs(i) };
            let zfs = |d: &str| CryptVolume::Zfs {
                dataset: ZfsName::new(d).unwrap(),
            };
            let gib = 1u64 << 30;
            for (v, mp) in [
                (luks("/var/lib/horcrux/saved-state/vault/store.img"), "/etc"),
                (luks("/home/x.img"), "/var/lib/horcrux/saved-state/data"),
                (luks("/dev/sda"), "/var/lib/horcrux/saved-state/data"),
                (zfs("rpool/ROOT/x"), "/var/lib/horcrux/saved-state/data"),
            ] {
                refused(Op::CryptVolumeCreate {
                    volume: v.clone(),
                    mountpoint: abs(mp),
                    size_bytes: 8 * gib,
                });
                refused(Op::CryptVolumeOpen {
                    volume: v,
                    mountpoint: abs(mp),
                });
            }
            let q = backend
                .call(Op::CryptVolumeQuery {
                    volume: luks("/var/lib/horcrux/saved-state/vault/store.img"),
                })
                .unwrap();
            assert_eq!(q["exists"], false, "{q}");
            assert_eq!(q["unlocked"], false);
            assert!(!std::path::Path::new("/var/lib/horcrux/saved-state/vault/store.img").exists());
        }
        "direct" => {
            // root API, no policy: the sensor names its own directory, a bundle is unpacked where it is told
            let dir = "/run/root-lab/falco";
            let v = backend
                .call(Op::SensorStart {
                    settings: settings("/usr/bin/falco", Some(dir)),
                })
                .unwrap();
            assert_eq!(v["running"], true, "{v}");
            let out = v["output"].as_str().unwrap().to_string();
            assert!(out.starts_with(dir), "{out}");
            for _ in 0..50 {
                if std::fs::read_to_string(&out)
                    .unwrap_or_default()
                    .contains("lab-event")
                {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            assert!(std::fs::read_to_string(&out).unwrap().contains("lab-event"));
            backend.call(Op::SensorStop {}).unwrap();
            backend
                .call(Op::TarExtract {
                    archive: abs("/run/root-lab/b.tar"),
                    stage: abs("/run/root-lab/stage"),
                })
                .unwrap();
            backend
                .call(Op::TarCreate {
                    stage: abs("/run/root-lab/stage"),
                    archive: abs("/run/root-lab/out.tar"),
                })
                .unwrap();
        }
        _ => panic!("unknown mode"),
    }
    println!("root_lab {mode} ok");
}

//! The runtime sensor (Falco), the container bundle tar operations and the encrypted volume operations: what a taken-over API
//! asks for, and that each refusal leaves the fake tool's log empty (or, where the refusal comes while an archive is read, that
//! the tool was never handed the member).
use horcrux_helper::ops::{execute, Ctx};
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{parse_frame_body, Code, Request, VERSION};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Lab {
    dir: tempfile::TempDir,
    ctx: Ctx,
}

const ZFS_MP: &str = "@MP@";

/// What a fake mount does to the directory `d`: a NEW directory takes its place. The new one is made while the old one still
/// exists, so it can never get the old one's inode number (`rmdir; mkdir` may: ext4 and overlayfs reuse it at once, tmpfs does not).
fn swap_for_new_directory(d: &str) -> String {
    format!("mkdir '{d}.new'; mv '{d}' '{d}.old'; mv '{d}.new' '{d}'")
}

/// A script the tests can run at once. The tests of this file run in threads of one process, and another thread that forks while
/// this one still holds the file open for writing keeps a copy of that descriptor until its own `exec`. An `exec` of the new
/// script in that window fails with ETXTBSY ("Text file busy"); the helper then reports the tool as failed (75540, 75946: "the
/// saved-state dataset ... does not exist", `Failed` instead of `Ok`/`Refused`, 1 run in 150). So the script is not handed out
/// before it has been run once (`HX_PROBE` makes it exit at its first line) without that error.
fn script(path: &Path, body: &str) {
    std::fs::write(
        path,
        format!("#!/bin/sh\n[ -n \"$HX_PROBE\" ] && exit 0\n{body}"),
    )
    .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let start = std::time::Instant::now();
    loop {
        match Command::new(path).env("HX_PROBE", "1").status() {
            Err(e) if e.raw_os_error() == Some(nix::libc::ETXTBSY) => {
                eprintln!("{} was busy (ETXTBSY), waiting", path.display());
                assert!(
                    start.elapsed() < std::time::Duration::from_secs(30),
                    "{} stays busy",
                    path.display()
                );
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(e) => panic!("{}: {e}", path.display()),
            Ok(_) => break,
        }
    }
}

/// A tool that logs its arguments and what it is given on its standard input.
fn logger(path: &Path, log: &Path, extra: &str) {
    script(
        path,
        &format!(
            "echo \"$0 $*\" >> '{log}'\ncat >> '{log}.stdin'\n{extra}\n",
            log = log.display()
        ),
    );
}

fn uid() -> u32 {
    nix::unistd::getuid().as_raw()
}

impl Lab {
    fn new() -> Lab {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let mut ctx = Ctx::new(Policy::builtin());
        for sub in [
            "tools",
            "bin",
            "plugins",
            "rules",
            "falco",
            "move",
            "lxc/ct1",
            "vault",
            "data",
            "dev/mapper",
            "elsewhere",
        ] {
            std::fs::create_dir_all(p.join(sub)).unwrap();
        }
        for sub in ["", "bin", "plugins", "rules", "move", "vault"] {
            std::fs::set_permissions(p.join(sub), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // sensor
        script(
            &p.join("bin/falco"),
            &format!(
                "echo \"$0 $*\" >> '{log}'\nout=$(sed -n 's/^  filename: \"\\(.*\\)\"$/\\1/p' \"$2\")\necho '{{\"rule\":\"x\"}}' >> \"$out\"\nwhile :; do sleep 1; done\n",
                log = p.join("falco.log").display()
            ),
        );
        std::fs::write(p.join("plugins/libcontainer.so"), b"x").unwrap();
        std::fs::write(p.join("rules/extra.yaml"), b"- rule: x\n").unwrap();
        ctx.policy.falco_binaries = vec![p.join("bin/falco")];
        ctx.policy.falco_plugin_dirs = vec![p.join("plugins")];
        ctx.policy.falco_rules_dirs = vec![p.join("rules")];
        ctx.policy.falco_dir = p.join("falco");
        // bundles
        ctx.policy.move_roots = vec![p.join("move")];
        ctx.policy.lxc_paths = vec![p.join("lxc")];
        // volumes
        ctx.policy.crypt_roots = vec![p.join("vault")];
        ctx.policy.crypt_mountpoints = vec![p.join("data")];
        ctx.policy.crypt_datasets = vec!["*/horcrux/saved-state".into()];
        std::fs::write(p.join("key"), [7u8; 32]).unwrap();
        std::fs::set_permissions(p.join("key"), std::fs::Permissions::from_mode(0o400)).unwrap();
        ctx.policy.crypt_key_files = vec![p.join("key")];
        ctx.store.san_tool_dir = Some(p.join("tools"));
        ctx.store.zfs = vec![p.join("tools/zfs").display().to_string()];
        ctx.store.dev_dir = p.join("dev");
        ctx.store.proc_mountinfo = p.join("mountinfo");
        ctx.store.mount_tool = vec![p.join("tools/mount").display().to_string()];
        logger(&p.join("tools/tar"), &p.join("tar.log"), "printf TARDATA");
        logger(
            &p.join("tools/cryptsetup"),
            &p.join("crypt.log"),
            &format!(
                "[ \"$1\" = open ] && : > '{}'",
                p.join("dev/mapper/horcrux-saved-state").display()
            ),
        );
        logger(&p.join("tools/mkfs.ext4"), &p.join("crypt.log"), "");
        logger(&p.join("tools/mount"), &p.join("crypt.log"), "");
        logger(
            &p.join("tools/zfs"),
            &p.join("zfs.log"),
            &format!(
                "case \"$*\" in\n*encryption,keystatus,mounted,mountpoint*) printf 'aes-256-gcm\\navailable\\nyes\\n{mp}\\n';;\n*keystatus,mounted,mountpoint*) printf 'available\\nyes\\n{mp}\\n';;\n*available*) echo 1000000000000;;\nesac",
                mp = p.join("data").display()
            ),
        );
        let _ = ZFS_MP;
        Lab { dir, ctx }
    }
    /// `mountinfo` says the directory `dir` (below the lab) is a mount of `src` (type `ty`) with the device the directory has now.
    fn mountinfo(&self, dir: &str, ty: &str, src: &str) {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(self.path(dir)).unwrap();
        std::fs::write(
            self.path("mountinfo"),
            format!(
                "36 25 {}:{} / {} rw - {ty} {src} rw\n",
                nix::sys::stat::major(m.dev()),
                nix::sys::stat::minor(m.dev()),
                self.path(dir).display()
            ),
        )
        .unwrap();
    }
    /// A `zfs` that reports the saved-state dataset as not mounted and runs `on_mount` (shell) when asked to mount it.
    fn zfs_unmounted(&self, on_mount: &str) {
        script(
            &self.path("tools/zfs"),
            &format!(
                "echo \"$0 $*\" >> '{log}'\ncase \"$*\" in\n*keystatus,mounted,mountpoint*) printf 'available\\nno\\n{mp}\\n';;\nesac\nif [ \"$1\" = mount ]; then\n{on_mount}\nfi\n",
                log = self.path("zfs.log").display(),
                mp = self.path("data").display()
            ),
        );
    }
    fn path(&self, n: &str) -> PathBuf {
        self.dir.path().join(n)
    }
    fn s(&self, n: &str) -> String {
        self.path(n).to_str().unwrap().to_string()
    }
    fn run(&self, call: Value) -> (Code, String) {
        let r = execute(
            &self.ctx,
            Request {
                v: VERSION,
                id: 1,
                call: serde_json::from_value(call).expect("parses"),
            },
        );
        (r.code, r.message)
    }
    fn wire_refuses(&self, call: Value) -> bool {
        let body = json!({"v": VERSION, "id": 1, "call": call}).to_string();
        parse_frame_body(body.as_bytes()).is_err()
    }
    fn log_empty(&self, names: &[&str]) -> bool {
        names.iter().all(|f| !self.path(f).exists())
    }
    fn no_tool_ran(&self) -> bool {
        self.log_empty(&[
            "falco.log",
            "tar.log",
            "tar.log.stdin",
            "crypt.log",
            "crypt.log.stdin",
            "zfs.log",
            "zfs.log.stdin",
        ])
    }
    fn settings(&self) -> Value {
        json!({
            "binary": self.s("bin/falco"), "plugin_dir": self.s("plugins"),
            "extra_rules_files": [], "disabled_rules": [],
            "cpu_limit_percent": 100, "memory_limit_mb": 1024, "nice": 10, "tag": "t1",
        })
    }
    fn start(&self, s: Value) -> (Code, String) {
        self.run(json!({"op": "sensor_start", "settings": s}))
    }
    /// A scratch directory the way `backup_scratch` makes one, and a tar file in it.
    fn bundle(&self, name: &str, members: &Path, extra: &[&str]) -> String {
        let scratch = self.path("move").join(".stage-b1");
        std::fs::create_dir_all(&scratch).unwrap();
        let f = scratch.join(name);
        let mut c = Command::new("tar");
        c.arg("-cf").arg(&f);
        c.args(extra).arg("-C").arg(members).arg(".");
        assert!(c.status().unwrap().success());
        f.to_str().unwrap().to_string()
    }
}

// ------------------------------------------------------------------ sensor

#[test]
fn sensor_refusals_leave_the_fake_log_empty() {
    let lab = Lab::new();
    let s = lab.settings();
    let with = |k: &str, v: Value| {
        let mut x = s.clone();
        x[k] = v;
        x
    };
    for bad in [
        // a program the policy does not list, a shell, the plug-in directory of somebody else
        with("binary", json!("/bin/sh")),
        with("binary", json!(lab.s("tools/tar"))),
        with("plugin_dir", json!(lab.s("elsewhere"))),
        // rule files outside the rules directories
        with("extra_rules_files", json!(["/etc/passwd"])),
        with(
            "extra_rules_files",
            json!([lab.s("plugins/libcontainer.so")]),
        ),
        // the directory is the policy's, not a request's
        with("dir", json!(lab.s("elsewhere"))),
        // limits out of range
        with("cpu_limit_percent", json!(0)),
        with("cpu_limit_percent", json!(100000)),
        with("memory_limit_mb", json!(1)),
        with("nice", json!(40)),
    ] {
        let (code, msg) = lab.start(bad.clone());
        assert_eq!(code, Code::Refused, "{bad}: {msg}");
    }
    // the wire refuses what cannot be expressed: extra fields (no argv), quotes and newlines in the text fields
    for (k, v) in [
        ("args", json!(["--unsafe"])),
        ("env", json!({"LD_PRELOAD": "/tmp/x"})),
        ("disabled_rules", json!(["a\"\nplugins: []"])),
        ("tag", json!("a\nb")),
        ("binary", json!("falco")),
    ] {
        let mut x = s.clone();
        x[k] = v;
        assert!(
            lab.wire_refuses(json!({"op": "sensor_start", "settings": x})),
            "{k}"
        );
    }
    assert!(lab.wire_refuses(json!({"op": "sensor_start", "settings": s, "extra": 1})));
    assert!(lab.no_tool_ran());
}

#[test]
fn a_sensor_program_the_api_can_write_is_refused() {
    let mut lab = Lab::new();
    lab.ctx.policy.untrusted = vec![uid()];
    let (code, msg) = lab.start(lab.settings());
    assert_eq!(code, Code::Refused, "{msg}");
    assert!(lab.no_tool_ran());
    // and a group-writable plug-in directory
    let mut lab = Lab::new();
    std::fs::set_permissions(lab.path("plugins"), std::fs::Permissions::from_mode(0o775)).unwrap();
    let (code, _) = lab.start(lab.settings());
    assert_eq!(code, Code::Refused);
    // a link in place of the plug-in
    std::fs::set_permissions(lab.path("plugins"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::remove_file(lab.path("plugins/libcontainer.so")).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", lab.path("plugins/libcontainer.so")).unwrap();
    let (code, _) = lab.start(lab.settings());
    assert_eq!(code, Code::Refused);
    lab.ctx.policy.untrusted = vec![];
    assert!(lab.no_tool_ran());
}

#[test]
fn the_sensor_runs_from_its_own_configuration_and_stops() {
    let lab = Lab::new();
    let (code, msg) = lab.start(lab.settings());
    assert_eq!(code, Code::Ok, "{msg}");
    let conf = std::fs::read_to_string(lab.path("falco/falco.yaml")).unwrap();
    assert!(conf.contains("file_output") && conf.contains("keep_alive: false"));
    assert!(conf.contains(&lab.s("falco/sensor-output.jsonl")));
    // the process was started with the configuration the helper wrote and nothing else
    let mut seen = false;
    for _ in 0..50 {
        // the shell creates the file before it writes the line: an empty file is "not yet" (run 75301)
        if let Some(l) = std::fs::read_to_string(lab.path("falco.log"))
            .ok()
            .filter(|l| l.ends_with('\n'))
        {
            assert_eq!(
                l.trim(),
                format!("{} -c {}", lab.s("bin/falco"), lab.s("falco/falco.yaml"))
            );
            seen = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(seen, "the fake sensor never ran");
    let (code, _) = lab.run(json!({"op": "sensor_status"}));
    assert_eq!(code, Code::Ok);
    // the output file is the helper's, never the API's to create: it exists before the sensor writes
    assert!(lab.path("falco/sensor-output.jsonl").exists());
    let (code, _) = lab.run(json!({"op": "sensor_stop"}));
    assert_eq!(code, Code::Ok);
}

// --------------------------------------------------------------------- tar

#[test]
fn tar_path_refusals_leave_the_fake_log_empty() {
    let lab = Lab::new();
    let src = lab.path("elsewhere");
    std::fs::write(src.join("f"), b"x").unwrap();
    let good = lab.bundle("bundle.tar", &src, &[]);
    let stage = lab.s("move/ct1");
    let x = |archive: &str, stage: &str| json!({"op": "tar_extract", "archive": archive, "stage": stage});
    for (a, s) in [
        // the stage must be a direct child of a move root
        (good.clone(), lab.s("elsewhere/ct1")),
        (good.clone(), lab.s("move/a/b")),
        (good.clone(), lab.s("move")),
        (good.clone(), "/etc".to_string()),
        (good.clone(), lab.s("move/.hidden")),
        // the archive must be a .tar in a scratch directory directly below the root
        (lab.s("elsewhere/f"), stage.clone()),
        (lab.s("move/bundle.tar"), stage.clone()),
        (lab.s("move/.stage-b1/f"), stage.clone()),
        ("/etc/passwd".to_string(), stage.clone()),
    ] {
        let (code, msg) = lab.run(x(&a, &s));
        assert_eq!(code, Code::Refused, "{a} -> {s}: {msg}");
    }
    let (code, _) =
        lab.run(json!({"op": "tar_create", "stage": lab.s("elsewhere"), "archive": good}));
    assert_eq!(code, Code::Refused);
    let (code, _) =
        lab.run(json!({"op": "tar_create", "stage": stage, "archive": lab.s("move/x.tar")}));
    assert_eq!(code, Code::Refused);
    // a path that is not normalised does not parse
    assert!(lab.wire_refuses(x(&good, &lab.s("move/.."))));
    assert!(lab.wire_refuses(x(&lab.s("move/.stage-b1/../.stage-b1/bundle.tar"), &stage)));
    assert!(lab.wire_refuses(
        json!({"op": "tar_extract", "archive": good, "stage": stage, "args": ["--to-command=sh"]})
    ));
    assert!(lab.wire_refuses(json!({"op": "tar_extract", "archive": "a.tar", "stage": stage})));
    assert!(lab.no_tool_ran());
}

#[test]
fn a_move_root_the_api_can_write_is_refused() {
    let mut lab = Lab::new();
    let src = lab.path("elsewhere");
    std::fs::write(src.join("f"), b"x").unwrap();
    let good = lab.bundle("bundle.tar", &src, &[]);
    lab.ctx.policy.untrusted = vec![uid()];
    let (code, msg) =
        lab.run(json!({"op": "tar_extract", "archive": good, "stage": lab.s("move/ct1")}));
    assert_eq!(code, Code::Refused, "{msg}");
    lab.ctx.policy.untrusted = vec![];
    std::fs::set_permissions(lab.path("move"), std::fs::Permissions::from_mode(0o775)).unwrap();
    let (code, _) =
        lab.run(json!({"op": "tar_extract", "archive": good, "stage": lab.s("move/ct1")}));
    assert_eq!(code, Code::Refused);
    assert!(lab.no_tool_ran());
    assert!(!lab.path("move/ct1").exists());
}

#[test]
fn hostile_members_never_reach_tar_and_leave_no_stage() {
    let lab = Lab::new();
    let src = lab.path("elsewhere");
    std::fs::write(src.join("f"), b"x").unwrap();
    let stage = lab.s("move/ct1");
    // absolute member name, `..`, a link the archive made and then a write through it
    let abs = lab.bundle(
        "abs.tar",
        &src,
        &["-P", "--transform=s,^\\./f,/tmp/hx-abs,"],
    );
    let dots = lab.bundle("dots.tar", &src, &["--transform=s,^\\./f,../escape,"]);
    let linkdir = lab.path("linkdir");
    std::fs::create_dir_all(&linkdir).unwrap();
    std::os::unix::fs::symlink("/etc", linkdir.join("l")).unwrap();
    let viaa = lab.bundle("via.tar", &linkdir, &[]);
    assert!(Command::new("tar")
        .args([
            "-rf",
            &viaa,
            "-C",
            src.to_str().unwrap(),
            "--transform=s,^f,l/pwn,",
            "f"
        ])
        .status()
        .unwrap()
        .success());
    for a in [abs, dots, viaa] {
        let _ = std::fs::remove_file(lab.path("tar.log.stdin"));
        let (code, msg) = lab.run(json!({"op": "tar_extract", "archive": a, "stage": stage}));
        assert_eq!(code, Code::Refused, "{a}: {msg}");
        assert!(!lab.path("move/ct1").exists(), "the stage is removed");
        let seen = std::fs::read(lab.path("tar.log.stdin")).unwrap_or_default();
        let text = String::from_utf8_lossy(&seen);
        assert!(
            !text.contains("hx-abs") && !text.contains("escape") && !text.contains("l/pwn"),
            "the hostile member reached tar: {a}"
        );
    }
}

#[test]
fn a_plain_bundle_is_extracted_and_a_stage_is_archived() {
    let lab = Lab::new();
    let src = lab.path("elsewhere");
    std::fs::write(src.join("f"), b"x").unwrap();
    let good = lab.bundle("bundle.tar", &src, &[]);
    let (code, msg) =
        lab.run(json!({"op": "tar_extract", "archive": good, "stage": lab.s("move/ct1")}));
    assert_eq!(code, Code::Ok, "{msg}");
    let log = std::fs::read_to_string(lab.path("tar.log")).unwrap();
    assert!(
        log.contains("-x --numeric-owner --xattrs --same-owner -p -f - -C"),
        "{log}"
    );
    assert!(!log.contains("--to-command") && !log.contains("--checkpoint-action"));
    // what tar was given is the archive as it was
    let trim = |mut v: Vec<u8>| {
        while v.last() == Some(&0) {
            v.pop();
        }
        v
    };
    assert_eq!(
        trim(std::fs::read(lab.path("tar.log.stdin")).unwrap()),
        trim(std::fs::read(&good).unwrap())
    );
    // a non-empty stage is not reused
    std::fs::write(lab.path("move/ct1/f"), b"x").unwrap();
    let (code, _) =
        lab.run(json!({"op": "tar_extract", "archive": good, "stage": lab.s("move/ct1")}));
    assert_eq!(code, Code::Refused);
    // creation
    let out = lab.s("move/.stage-b1/out.tar");
    let (code, msg) =
        lab.run(json!({"op": "tar_create", "stage": lab.s("move/ct1"), "archive": out}));
    assert_eq!(code, Code::Ok, "{msg}");
    assert_eq!(std::fs::read(&out).unwrap(), b"TARDATA");
    let log = std::fs::read_to_string(lab.path("tar.log")).unwrap();
    assert!(
        log.contains("--numeric-owner") && log.contains("--xattrs"),
        "{log}"
    );
    // never over an existing file
    let (code, _) =
        lab.run(json!({"op": "tar_create", "stage": lab.s("move/ct1"), "archive": out}));
    assert_ne!(code, Code::Ok);
}

#[test]
fn a_stage_link_out_of_the_container_store_is_refused() {
    let lab = Lab::new();
    std::fs::create_dir_all(lab.path("move/ct2")).unwrap();
    std::os::unix::fs::symlink("/etc", lab.path("move/ct2/ct2")).unwrap();
    let out = lab.s("move/.stage-b1/o.tar");
    std::fs::create_dir_all(lab.path("move/.stage-b1")).unwrap();
    let (code, msg) =
        lab.run(json!({"op": "tar_create", "stage": lab.s("move/ct2"), "archive": out}));
    assert_eq!(code, Code::Refused, "{msg}");
    assert!(lab.log_empty(&["tar.log", "tar.log.stdin"]));
    assert!(!lab.path("move/.stage-b1/o.tar").exists());
}

// ------------------------------------------------------------------- crypt

#[test]
fn crypt_refusals_leave_the_fake_logs_empty() {
    let lab = Lab::new();
    let img = lab.s("vault/store.img");
    let mp = lab.s("data");
    let luks = |i: &str| json!({"kind": "luks", "image": i});
    let zfs = |d: &str| json!({"kind": "zfs", "dataset": d});
    let create = |v: Value, m: &str, size: u64| json!({"op": "crypt_volume_create", "volume": v, "mountpoint": m, "size_bytes": size});
    let gib = 1u64 << 30;
    for call in [
        // a mount point the policy does not list
        create(luks(&img), "/etc", 8 * gib),
        create(luks(&img), &lab.s("elsewhere"), 8 * gib),
        create(luks(&img), &lab.s("data/sub"), 8 * gib),
        // an image outside the roots, a device, a hidden or option-looking name
        create(luks(&lab.s("elsewhere/store.img")), &mp, 8 * gib),
        create(luks("/dev/sda"), &mp, 8 * gib),
        create(luks(&lab.s("vault/-rf")), &mp, 8 * gib),
        create(luks(&lab.s("vault/.hidden")), &mp, 8 * gib),
        create(luks(&lab.s("vault/a b")), &mp, 8 * gib),
        // a dataset the policy does not list
        create(zfs("rpool/ROOT/x"), &mp, 8 * gib),
        create(zfs("rpool/horcrux/other"), &mp, 8 * gib),
        // the same for open
        json!({"op": "crypt_volume_open", "volume": luks(&img), "mountpoint": "/etc"}),
        json!({"op": "crypt_volume_open", "volume": luks(&lab.s("elsewhere/store.img")), "mountpoint": mp}),
        json!({"op": "crypt_volume_open", "volume": zfs("rpool/ROOT/x"), "mountpoint": mp}),
        json!({"op": "crypt_volume_query", "volume": zfs("rpool/ROOT/x")}),
    ] {
        let (code, msg) = lab.run(call.clone());
        assert_eq!(code, Code::Refused, "{call}: {msg}");
    }
    // sizes: the wire refuses them
    for size in [0u64, 1, 2 * gib - 1, (16u64 << 40) + 1] {
        assert!(lab.wire_refuses(create(luks(&img), &mp, size)), "{size}");
    }
    // nothing else can be said: no device kind, no key or option fields, a quote or newline in a name
    assert!(lab.wire_refuses(json!({"op": "crypt_volume_create", "volume": {"kind": "device", "path": "/dev/sda"}, "mountpoint": mp, "size_bytes": 8 * gib})));
    assert!(lab.wire_refuses(json!({"op": "crypt_volume_create", "volume": luks(&img), "mountpoint": mp, "size_bytes": 8 * gib, "key_file": "/tmp/k"})));
    assert!(lab.wire_refuses(json!({"op": "crypt_volume_open", "volume": zfs("rpool/horcrux/saved-state\nmountpoint=/"), "mountpoint": mp})));
    assert!(
        lab.wire_refuses(json!({"op": "crypt_volume_open", "volume": zfs("-o"), "mountpoint": mp}))
    );
    assert!(lab.no_tool_ran());
    assert!(!lab.path("vault/store.img").exists());
}

#[test]
fn an_image_the_api_controls_is_never_opened() {
    let mut lab = Lab::new();
    let img = lab.path("vault/store.img");
    std::fs::write(&img, b"LUKS").unwrap();
    let open = |lab: &Lab, i: &str| {
        lab.run(json!({"op": "crypt_volume_open", "volume": {"kind": "luks", "image": i}, "mountpoint": lab.s("data")}))
    };
    // a link, a directory
    std::os::unix::fs::symlink("/etc/passwd", lab.path("vault/link.img")).unwrap();
    std::fs::create_dir(lab.path("vault/dir.img")).unwrap();
    for i in ["vault/link.img", "vault/dir.img"] {
        let (code, msg) = open(&lab, &lab.s(i));
        assert_eq!(code, Code::Refused, "{i}: {msg}");
    }
    // writable by others, or owned by the API account
    std::fs::set_permissions(&img, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert_eq!(open(&lab, &lab.s("vault/store.img")).0, Code::Refused);
    std::fs::set_permissions(&img, std::fs::Permissions::from_mode(0o600)).unwrap();
    lab.ctx.policy.untrusted = vec![uid()];
    assert_eq!(open(&lab, &lab.s("vault/store.img")).0, Code::Refused);
    // a key file the API account owns is no key
    lab.ctx.policy.untrusted = vec![];
    std::fs::set_permissions(lab.path("key"), std::fs::Permissions::from_mode(0o644)).unwrap();
    let (code, _) = open(&lab, &lab.s("vault/store.img"));
    assert_ne!(code, Code::Ok);
    assert!(lab.no_tool_ran());
}

#[test]
fn a_volume_is_opened_with_the_root_key_and_mounted_once() {
    let lab = Lab::new();
    let img = lab.path("vault/store.img");
    std::fs::write(&img, b"LUKS").unwrap();
    let call = json!({"op": "crypt_volume_open", "volume": {"kind": "luks", "image": lab.s("vault/store.img")}, "mountpoint": lab.s("data")});
    let (code, msg) = lab.run(call.clone());
    assert_eq!(code, Code::Ok, "{msg}");
    let log = std::fs::read_to_string(lab.path("crypt.log")).unwrap();
    assert!(
        log.contains(&format!(
            "open --key-file {} {} horcrux-saved-state",
            lab.s("key"),
            lab.s("vault/store.img")
        )),
        "{log}"
    );
    assert!(log.contains("tools/mount"), "{log}");
    // the key is a file name on the command line, never its content
    assert!(!log.contains('\u{7}'));
}

#[test]
fn a_zfs_volume_is_opened_only_at_the_dataset_mount_point() {
    let lab = Lab::new();
    lab.mountinfo("data", "zfs", "rpool/horcrux/saved-state");
    let call = |mp: &str| json!({"op": "crypt_volume_open", "volume": {"kind": "zfs", "dataset": "rpool/horcrux/saved-state"}, "mountpoint": mp});
    // the fake dataset says it is mounted at the listed directory: fine, and nothing is loaded or mounted (key available, mounted)
    let (code, msg) = lab.run(call(&lab.s("data")));
    assert_eq!(code, Code::Ok, "{msg}");
    let log = std::fs::read_to_string(lab.path("zfs.log")).unwrap();
    assert!(
        !log.contains("load-key") && !log.contains(" mount "),
        "{log}"
    );
    // a listed mount point that is not the dataset's own: refused before anything is loaded
    let mut lab2 = Lab::new();
    lab2.ctx
        .policy
        .crypt_mountpoints
        .push(lab2.path("elsewhere"));
    let (code, msg) = lab2.run(call(&lab2.s("elsewhere")));
    assert_eq!(code, Code::Refused, "{msg}");
    let log = std::fs::read_to_string(lab2.path("zfs.log")).unwrap();
    assert!(
        !log.contains("load-key") && !log.contains("mount -"),
        "{log}"
    );
}

#[test]
fn the_query_reports_the_volume() {
    let lab = Lab::new();
    let (code, msg) = lab.run(json!({"op": "crypt_volume_query", "volume": {"kind": "zfs", "dataset": "rpool/horcrux/saved-state"}}));
    assert_eq!(code, Code::Ok, "{msg}");
    let (code, _) = lab.run(json!({"op": "crypt_volume_query", "volume": {"kind": "luks", "image": lab.s("vault/none.img")}}));
    assert_eq!(code, Code::Ok);
}

// ----------------------------------------------------- the ZFS mount-point race

fn zfs_open_call(lab: &Lab) -> Value {
    json!({"op": "crypt_volume_open", "volume": {"kind": "zfs", "dataset": "rpool/horcrux/saved-state"}, "mountpoint": lab.s("data")})
}

fn mode_of(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[test]
fn a_zfs_mount_that_landed_on_the_directory_is_handed_over() {
    let lab = Lab::new();
    let d = lab.s("data");
    // the fake mount puts a new directory in place (a new inode, as a mounted file system's root is one)
    lab.zfs_unmounted(&swap_for_new_directory(&d));
    lab.mountinfo("data", "zfs", "rpool/horcrux/saved-state");
    let (code, msg) = lab.run(zfs_open_call(&lab));
    assert_eq!(code, Code::Ok, "{msg}");
    assert_eq!(mode_of(&lab.path("data")), 0o700);
}

#[test]
fn a_mount_point_swapped_for_a_link_while_zfs_mounts_is_not_handed_over() {
    let lab = Lab::new();
    let (d, e) = (lab.s("data"), lab.s("elsewhere"));
    // between the check and the mount the directory is replaced by a link to somebody else's directory
    lab.zfs_unmounted(&format!("mv '{d}' '{d}.orig'; ln -s '{e}' '{d}'"));
    lab.mountinfo("elsewhere", "zfs", "rpool/horcrux/saved-state");
    let before = mode_of(&lab.path("elsewhere"));
    let (code, msg) = lab.run(zfs_open_call(&lab));
    assert_eq!(code, Code::Refused, "{msg}");
    assert_eq!(
        mode_of(&lab.path("elsewhere")),
        before,
        "ownership/mode landed on the decoy"
    );
    assert_ne!(mode_of(&lab.path("data.orig")), 0o700);
    // and the mount was taken back
    let log = std::fs::read_to_string(lab.path("zfs.log")).unwrap();
    assert!(
        log.contains("unmount -- rpool/horcrux/saved-state"),
        "{log}"
    );
}

#[test]
fn a_mount_that_is_swapped_back_after_it_landed_elsewhere_is_refused() {
    let lab = Lab::new();
    // the path is the very directory it was before (the mount went to another inode and the path was put back)
    lab.zfs_unmounted("true");
    lab.mountinfo("data", "zfs", "rpool/horcrux/saved-state");
    let (code, msg) = lab.run(zfs_open_call(&lab));
    assert_eq!(code, Code::Refused, "{msg}");
    assert_ne!(mode_of(&lab.path("data")), 0o700);
    let log = std::fs::read_to_string(lab.path("zfs.log")).unwrap();
    assert!(log.contains("unmount --"), "{log}");
}

#[test]
fn a_replaced_directory_that_mountinfo_does_not_call_the_dataset_is_refused() {
    let lab = Lab::new();
    let d = lab.s("data");
    for (ty, src) in [
        ("ext4", "rpool/horcrux/saved-state"),
        ("zfs", "rpool/other"),
    ] {
        lab.zfs_unmounted(&swap_for_new_directory(&d));
        lab.mountinfo("data", ty, src);
        let (code, msg) = lab.run(zfs_open_call(&lab));
        assert_eq!(code, Code::Refused, "{ty} {src}: {msg}");
        // refused by what mountinfo says, not by the directory's number (it is a new one here, by construction)
        assert!(msg.contains("is not the mount of"), "{ty} {src}: {msg}");
        assert_ne!(mode_of(&lab.path("data")), 0o700);
    }
    // a device number that is not the directory's
    lab.zfs_unmounted(&swap_for_new_directory(&d));
    std::fs::write(
        lab.path("mountinfo"),
        format!("36 25 0:999999 / {d} rw - zfs rpool/horcrux/saved-state rw\n"),
    )
    .unwrap();
    let (code, msg) = lab.run(zfs_open_call(&lab));
    assert_eq!(code, Code::Refused, "{msg}");
    assert!(msg.contains("is not the mount of"), "{msg}");
    assert_ne!(mode_of(&lab.path("data")), 0o700);
}

#[test]
fn a_directory_that_kept_its_inode_number_is_refused_even_when_mountinfo_agrees() {
    // A swapped directory that got the old one's number (`rmdir; mkdir` on ext4) looks like "nothing was mounted" to the
    // before/after comparison: refused and unmounted. The directory itself stays as it is, with mountinfo saying everything right.
    let lab = Lab::new();
    lab.zfs_unmounted("true");
    lab.mountinfo("data", "zfs", "rpool/horcrux/saved-state");
    let (code, msg) = lab.run(zfs_open_call(&lab));
    assert_eq!(code, Code::Refused, "{msg}");
    assert!(msg.contains("still the directory it was before"), "{msg}");
    assert_ne!(mode_of(&lab.path("data")), 0o700);
    let log = std::fs::read_to_string(lab.path("zfs.log")).unwrap();
    assert!(log.contains("unmount --"), "{log}");
}

#[test]
fn a_mount_point_that_is_a_link_before_the_mount_never_reaches_zfs_mount() {
    let lab = Lab::new();
    let (d, e) = (lab.s("data"), lab.s("elsewhere"));
    lab.zfs_unmounted("true");
    std::fs::remove_dir(&d).unwrap();
    std::os::unix::fs::symlink(&e, &d).unwrap();
    let (code, msg) = lab.run(zfs_open_call(&lab));
    assert_eq!(code, Code::Refused, "{msg}");
    let log = std::fs::read_to_string(lab.path("zfs.log")).unwrap_or_default();
    assert!(!log.contains("mount rpool"), "{log}");
}

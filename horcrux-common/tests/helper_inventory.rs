//! Inventory of every helper program the manager starts, and the memory rule each one lives under.
//!
//! Why this test exists: on 2026-12-28 a vulnerability scanner started by horcrux-api grew to 6.4 GB and took the host into a
//! global OOM. The fix is `horcrux_common::helper_guard` (admission check + cgroup with a hard limit, no swap, low priority)
//! plus a backstop cap on the manager's own cgroup. This test keeps the list honest: a program that is spawned in product
//! code and is not classified below fails the build, so nobody can add an unbounded helper by accident.
//!
//! Classes:
//! * GUARDED   memory-hungry: runs in a `helper_guard` cgroup (or its own limited cgroup); the sites are checked by NEEDLES.
//! * QUERY     short-lived command line tool that prints or sets a status; resident memory in the low MB, exits at once.
//! * STORAGE   streams data through fixed buffers (copy, image, volume, ISO tools); memory does not grow with the data.
//! * RUNTIME   client of a container or VM runtime; the workload is a guest with its own configured memory limit.
//! * SERVICE   started through the init system, so it lives in its own service cgroup, not in the manager's.
//!
//! The manager's own cgroup has a hard cap (`limit_own_cgroup`), so a QUERY or STORAGE program that misbehaves is killed by
//! the cgroup OOM killer, never by the global one.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

// Computed names, so not found by the scan; listed for the record. tar/compressors/qemu-img of backups run through archive.rs
// `command()`, 7z/xz unpack of test images through pentest.rs; both are proven by NEEDLES below.
#[allow(dead_code)]
const GUARDED: &[&str] = &[
    "grype", "trivy", "falco", "7zz", "7z", "xz", "zstd", "gzip", "clamscan", "yara",
];

const QUERY: &[&str] = &[
    "afpstats",
    "auditctl",
    "bridge",
    "certbot",
    "chmod",
    "chown",
    "chpasswd",
    "corosync-cfgtool",
    "corosync-quorumtool",
    "curl",
    "dbd",
    "df",
    "dmesg",
    "dpkg-query",
    "du",
    "exportfs",
    "fallocate",
    "find",
    "findmnt",
    "ftpasswd",
    "ftpcount",
    "ftpkill",
    "ftpwho",
    "getent",
    "getfacl",
    "gpasswd",
    "groupadd",
    "groupdel",
    "groupmod",
    "groups",
    "horcrux",
    "horcrux-be",
    "host",
    "htpasswd",
    "id",
    "ionice",
    "ip",
    "ipmitool",
    "iscsiadm",
    "kadmin",
    "kdestroy",
    "kill",
    "kinit",
    "klist",
    "ktutil",
    "ldapadd",
    "ldapdelete",
    "ldapmodify",
    "ldapsearch",
    "logger",
    "losetup",
    "lsblk",
    "lspci",
    "lsscsi",
    "macusers",
    "mail",
    "modprobe",
    "mount",
    "mount.cifs",
    "mount.nfs",
    "nc",
    "net",
    "nfs4_getfacl",
    "nfs4_setfacl",
    "nfsidmap",
    "nft",
    "nice",
    "ntpdate",
    "openssl",
    "ovs-ofctl",
    "ovs-vsctl",
    "pdbedit",
    "pgrep",
    "ping",
    "pkill",
    "plistutil",
    "plutil",
    "ps",
    "quota",
    "quotacheck",
    "quotaon",
    "rc-service",
    "rc-update",
    "reboot",
    "repquota",
    "rpcinfo",
    "sendmail",
    "setfacl",
    "setquota",
    "sh",
    "showmount",
    "slappasswd",
    "smartctl",
    "smbcontrol",
    "smbpasswd",
    "smbstatus",
    "snmpget",
    "snmpset",
    "ssh",
    "stat",
    "sudo",
    "systemctl",
    "systemd-run",
    "tail",
    "targetcli",
    "testparm",
    "tgt-admin",
    "tgtadm",
    "truncate",
    "udevadm",
    "umount",
    "uname",
    "useradd",
    "userdel",
    "usermod",
    "vgs",
    "which",
    "wbinfo",
    "zpool",
    "cryptsetup",
];

const STORAGE: &[&str] = &[
    "btrfs",
    "ceph",
    "ceph-volume",
    "cp",
    "dd",
    "e2fsck",
    "genisoimage",
    "gluster",
    "lvconvert",
    "lvcreate",
    "lvextend",
    "lvm",
    "lvremove",
    "lvs",
    "mkfs.ext4",
    "mkisofs",
    "qemu-img",
    "qemu-nbd",
    "rbd",
    "resize2fs",
    "rsync",
    "slapadd",
    "slapcat",
    "xorriso",
    "zfs",
    "tar",
];

const RUNTIME: &[&str] = &[
    "ctr",
    "docker",
    "incus",
    "lxc",
    "lxc-checkpoint",
    "lxc-info",
    "lxc-ls",
    "lxc-start",
    "lxc-stop",
    "lxc-usernsexec",
    "podman",
    "virsh",
];

const SERVICE: &[&str] = &[
    "afpd",
    "netatalk",
    "nginx",
    "nmbd",
    "proftpd",
    "rpc.mountd",
    "rpc.nfsd",
    "rpc.statd",
    "smbd",
    "sshd",
];

/// Programs started with a name that is not a string literal (`Command::new(bin)`): file -> what they run and the rule.
/// A new file with such a spawn must be added here with a reason.
const DYNAMIC: &[(&str, &str)] = &[
    ("crates/horcrux-api-handlers/src/handlers/security/mod.rs", "GUARDED: grype/trivy via run_scanner (helper_guard::admit Scanner, cgroup limit, one at a time); scanner version query is QUERY"),
    ("crates/horcrux-api-handlers/src/handlers/security/pentest.rs", "GUARDED: 7z/xz unpack through helper_guard::limit_only(Archive); gpg is QUERY"),
    ("crates/horcrux-helper/src/ops/engine/podman.rs", "RUNTIME: `podman system service` only (fixed arguments, the socket path is the helper's own root-only directory; the program is `podman` from PATH or the policy's `podman_program`), started on demand, ends when idle (--time); containers are the workload and the engine limits them by their own configuration"),
    ("crates/horcrux-helper/src/ops/falco.rs", "GUARDED: falco only (a program of the policy's falco_binaries), started by the helper in its own cgroup (memory.max, no swap), configuration rendered by the helper, one process at a time"),
    ("crates/horcrux-helper/src/ops/tar.rs", "GUARDED: tar only (`tar_extract`, `tar_create`), through helper_guard::limit_only(Archive), idle priority, cleared environment; fixed argument layouts, members of an archive checked before extraction"),
    ("crates/horcrux-backup/src/backup/archive.rs", "GUARDED: tar, compressors, qemu-img through command() (helper_guard::limit_only Archive)"),
    ("crates/horcrux-auth/src/auth/sysgroups.rs", "QUERY: group tools"),
    ("crates/horcrux-container/src/container/lxc.rs", "RUNTIME and STORAGE: lxc tools, e2fsck/resize2fs/cp/tar of a rootfs"),
    ("crates/horcrux-container/src/container/probe.rs", "QUERY: runtime version probes"),
    ("crates/horcrux-container/src/container/savestate.rs", "RUNTIME: checkpoint/restore through the runtime CLI or criu; dumps stream to files"),
    ("crates/horcrux-container/src/container/stack.rs", "RUNTIME: docker/podman compose-style calls"),
    ("crates/horcrux-container/src/container/transfer.rs", "RUNTIME and STORAGE: runtime CLI, tar of volumes (streams)"),
    ("crates/horcrux-container/src/container/ws_handlers.rs", "RUNTIME: console/exec into a container (the guest's own limit applies)"),
    ("crates/horcrux-convert/src/occlumency.rs", "QUERY: host role checks"),
    ("crates/horcrux-k8s/src/kubernetes/helm/cli.rs", "RUNTIME: helm client; the workload runs in the cluster"),
    ("crates/horcrux-measured/src/runner.rs", "QUERY: measured-boot tool runner with a timeout"),
    ("crates/horcrux-nas/src/nas/auth/probe.rs", "QUERY: the one directory probe (wbinfo, getent, klist, kinit, kdestroy, ldapsearch, net ads info, ntlm_auth): eight fixed programs, fixed argument layouts, 30 s deadline, output cut at 1 MiB; a test names every program"),
    ("crates/horcrux-helper/src/ops/nastarget.rs", "GUARDED: only `targetcli` (the `san_tool` of the typed op; a test directory may stand in), fixed argument layouts for a target the policy lists; the CHAP secret goes on its standard input, deadline 120 s, cleared environment"),
    ("crates/horcrux-helper/src/ops/nas.rs", "GUARDED: only the account and ACL tools of the NAS ops (useradd, usermod, userdel, groupadd, groupdel, gpasswd, chpasswd, smbpasswd, pdbedit, setfacl, nfs4_setfacl, getfacl), chosen by the typed op, arguments validated, secrets on stdin, deadline and process group"),
    ("crates/horcrux-nas/src/nas/privops.rs", "QUERY: the one `probe` function with a fixed program list for unprivileged queries (smartctl only as --scan --json)"),
    ("crates/horcrux-nas/src/nas/auto.rs", "STORAGE: only `zfs` (snapshot, destroy, list, send, recv) and `ssh`; send | recv streams through the pipe in fixed buffers (zfs send/recv memory does not grow with the stream), ssh only carries it; names are validated, no shell"),
    ("crates/horcrux-nas/src/nas/scheduler.rs", "RUNTIME: the script of a custom job: the absolute path of an executable file (`sysutil::script_path`: no blanks, not world-writable), run directly as the API account, never through a shell"),
    ("crates/horcrux-nas/src/nas/storage/replication.rs", "RUNTIME: the pre/post script of a replication task (same rule as the scheduler's custom job); the rsync/ssh/zfs lines use fixed program names"),
    ("crates/horcrux-nas/src/nas/services/s3.rs", "SERVICE: S3 gateway started as a service"),
    ("crates/horcrux-netvm/src/zones.rs", "QUERY: ip/nft"),
    ("crates/horcrux-sdn/src/sdn/cni.rs", "QUERY: CNI plugin binary, short-lived"),
    ("crates/horcrux-vm/src/console/hxc/audio.rs", "STORAGE: ffmpeg audio encoder of a console session (fixed buffers, ends with the session)"),
    ("crates/horcrux-vm/src/console/hxc/encode.rs", "STORAGE: video encoder for a console stream (fixed frame buffers; ends with the session)"),
    ("crates/horcrux-vm/src/console/hxc/qemu_dbus.rs", "QUERY: qemu -display help"),
    ("crates/horcrux-vm/src/console/hxc/record.rs", "STORAGE: console recording muxer (fixed buffers)"),
    ("crates/horcrux-vm/src/domain/backend.rs", "STORAGE: qemu-img info"),
    ("crates/horcrux-vm/src/vm/advanced.rs", "SERVICE: virtiofsd (small, one per shared folder) and a helper script"),
    ("crates/horcrux-vm/src/vm/gaming.rs", "STORAGE: ISO builder (xorriso/genisoimage) for a driver disc, streams"),
    ("crates/horcrux-vm/src/vm/scope.rs", "RUNTIME: puts guest processes into their own cgroup (the guest limit)"),
    ("crates/horcrux-vm/src/vm/vhost_guard.rs", "QUERY: capability check of the QEMU binary"),
    ("crates/horcrux-helper/src/ops/net.rs", "QUERY: the program is the TapEnv entry (nft, modprobe; only tests put a stand-in there), never from a request: the request is a typed operation, the argv is built by the helper; short-lived, output read in full, a ruleset on stdin is at most 40 KiB; the root helper's own unit has a memory cap"),
    ("crates/horcrux-helper/src/ops/dnsmasq.rs", "SERVICE: dnsmasq only (small resident daemon per DHCP network): found in the helper's fixed PATH, started with its own `--conf-file` of a configuration the helper wrote from typed fields"),
    ("crates/horcrux-helper/src/ops/mgmt.rs", "QUERY: the policy's management link tool and rollback timer (fixed paths of the root policy), fixed arguments, a deadline, output cut to the end of each stream"),
    ("crates/horcrux-helper/src/ops/tap.rs", "QUERY: ip, bridge, tc from TapEnv (fixed names, tests substitute stand-ins), typed arguments from the helper, short-lived"),
    ("crates/horcrux-helper/src/ops/vm.rs", "RUNTIME: the launcher (setsid/setpriv, in a systemd-run scope on systemd hosts) and the QEMU binary, which must be one of the policy's listed binaries (resolved path executed); the workload is a guest whose memory is its configured size (-m, memlock from the scan), in its own scope; setfacl is QUERY"),
    ("crates/horcrux-helper/src/ops/own.rs", "STORAGE: the helper's own tool runner; the program is a fixed name chosen by the operation (zfs, zpool, lvm tools, mount, blkid, ...) or a test stand-in from StorageEnv, never from a request; the argv is built by the helper from typed fields, short-lived, output read in full"),
    ("crates/horcrux-helper/src/ops/sec.rs", "GUARDED: audit event collection and AIDE through run_probe (helper_guard::admit Probe, cgroup limit, idle IO, deadline); auditctl, horcrux-be, nft, sshd, journalctl, smartctl and the update-policy tool are QUERY (fixed program from the policy, typed arguments built by the helper, short-lived, output bounded)"),
    ("crates/horcrux-helper/src/ops/directory.rs", "SERVICE: `net` only (ads join / leave / testjoin), the program is the policy's fixed tool, typed domain and user, the password on standard input, fixed environment, own process group killed at a deadline, output cut and the password removed from it"),
    ("crates/horcrux-helper/src/ops/zfs.rs", "STORAGE: zfs and zpool only (names after `--`), typed arguments, one request at a time per frame; send/receive stream to a file the helper opens, in fixed buffers"),
    ("crates/horcrux-helper/src/ops/backup.rs", "GUARDED: tar and the compressors (gzip, xz, zstd) piped by the helper, qemu-img convert; fixed layouts built from typed fields, written as `.partial` and renamed; same programs the archive code runs through helper_guard::limit_only(Archive) on the switch-off path"),
    ("crates/horcrux-helper/src/ops/ceph.rs", "STORAGE: rbd and ceph only (names after `--`), typed arguments; `rbd export | rbd import` is piped by the helper in fixed buffers, no shell"),
    ("crates/horcrux-isolate/src/lib.rs", "RUNTIME and QUERY: builds the launcher command of a sandboxed QEMU (the guest's configured memory applies); setpriv is run to check the account's access, short-lived"),
    ("crates/horcrux-api-handlers/src/handlers/probes.rs", "QUERY: fixed API-user probes for LDAP, AD, DNS and Kerberos"),
    ("horcrux-api/src/api/node_shell.rs", "SERVICE: the operator's own shell session"),
];

/// Files that must keep their memory guard: (file, text that proves it).
const NEEDLES: &[(&str, &str)] = &[
    (
        "crates/horcrux-helper/src/ops/sec.rs",
        "admit(Class::Probe, 0)",
    ),
    (
        "crates/horcrux-api-handlers/src/handlers/security/mod.rs",
        "ScanStatus::Skipped",
    ),
    (
        "crates/horcrux-api-handlers/src/handlers/security/pentest.rs",
        "helper_guard::limit_only",
    ),
    ("crates/horcrux-helper/src/ops/falco.rs", "memory.max"),
    (
        "crates/horcrux-helper/src/ops/tar.rs",
        "helper_guard::limit_only",
    ),
    (
        "crates/horcrux-backup/src/backup/archive.rs",
        "helper_guard::limit_only",
    ),
    (
        "crates/horcrux-api-handlers/src/handlers/node_memory.rs",
        "limit_own_cgroup",
    ),
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Product sources that run on the host (not the in-guest agent, not tests, not the desktop/mobile clients).
fn product_files() -> Vec<PathBuf> {
    let r = root();
    let mut v = Vec::new();
    rs_files(&r.join("horcrux-api/src"), &mut v);
    rs_files(&r.join("horcrux-common/src"), &mut v);
    if let Ok(rd) = std::fs::read_dir(r.join("crates")) {
        for e in rd.flatten() {
            if e.file_name() != "horcrux-guest-tools" {
                rs_files(&e.path().join("src"), &mut v);
            }
        }
    }
    v
}

/// Code before the first `#[cfg(test)]` (test modules sit at the end of a file).
fn non_test(path: &Path) -> String {
    let t = std::fs::read_to_string(path).unwrap();
    match t.find("#[cfg(test)]") {
        Some(i) => t[..i].to_string(),
        None => t,
    }
}

fn rel(p: &Path) -> String {
    p.strip_prefix(root())
        .unwrap()
        .to_string_lossy()
        .to_string()
}

/// Literal program names and files with a computed program name.
fn scan() -> (BTreeSet<String>, BTreeSet<String>) {
    let mut lit = BTreeSet::new();
    let mut dynf = BTreeSet::new();
    for f in product_files() {
        let t = non_test(&f);
        for key in ["Command::new(", "run_secs(", "run_tool("] {
            let mut rest = t.as_str();
            while let Some(i) = rest.find(key) {
                let after = rest[i + key.len()..].trim_start();
                if let Some(s) = after.strip_prefix('"') {
                    if let Some(end) = s.find('"') {
                        lit.insert(s[..end].to_string());
                    }
                } else if key == "Command::new(" {
                    dynf.insert(rel(&f));
                }
                rest = &rest[i + key.len()..];
            }
        }
    }
    (lit, dynf)
}

fn classified() -> BTreeSet<&'static str> {
    QUERY
        .iter()
        .chain(STORAGE.iter())
        .chain(RUNTIME.iter())
        .chain(SERVICE.iter())
        .copied()
        .collect()
}

#[test]
fn every_spawned_program_has_a_memory_rule() {
    let (lit, _) = scan();
    let known = classified();
    let unknown: Vec<&String> = lit.iter().filter(|n| !known.contains(n.as_str())).collect();
    assert!(
        unknown.is_empty(),
        "these helper programs are started by the product but have no memory rule in tests/helper_inventory.rs: {unknown:?}\n\
         Run heavy ones through horcrux_common::helper_guard (admit / limit_only) and list them under GUARDED, or classify them \
         as QUERY / STORAGE / RUNTIME / SERVICE with a reason."
    );
}

#[test]
fn every_computed_program_site_is_listed() {
    let (_, dynf) = scan();
    let listed: BTreeSet<String> = DYNAMIC.iter().map(|(f, _)| f.to_string()).collect();
    let missing: Vec<&String> = dynf.iter().filter(|f| !listed.contains(*f)).collect();
    assert!(
        missing.is_empty(),
        "files that start a program by a computed name are not listed in DYNAMIC (add them with the rule that bounds the program): {missing:?}"
    );
    let stale: Vec<&String> = listed.iter().filter(|f| !dynf.contains(*f)).collect();
    assert!(
        stale.is_empty(),
        "DYNAMIC lists files that no longer spawn by computed name: {stale:?}"
    );
}

#[test]
fn a_program_is_in_one_class_only() {
    let mut seen = BTreeSet::new();
    for (name, list) in [("QUERY", QUERY), ("RUNTIME", RUNTIME), ("SERVICE", SERVICE)] {
        for p in list {
            assert!(seen.insert(*p), "{p} appears twice (second time in {name})");
        }
    }
}

#[test]
fn guarded_sites_keep_their_guard() {
    for (file, needle) in NEEDLES {
        let t = std::fs::read_to_string(root().join(file)).unwrap();
        assert!(
            t.contains(needle),
            "{file} must contain `{needle}`: its helper programs are memory-limited by it"
        );
    }
}

#[test]
fn the_scanner_never_runs_unlimited() {
    // The scanner is started in exactly one place; that place must apply the grant to the command and honour the refusal.
    let t = non_test(&root().join("crates/horcrux-api-handlers/src/handlers/security/mod.rs"));
    assert!(t.contains("grant.apply(cmd.as_std_mut())"));
    assert!(t.contains("not scanned: {why}"));
    assert!(t.contains("acquire(1)"), "one scan at a time");
    assert_eq!(
        t.matches("run_scanner(&bin").count(),
        2,
        "VM and container/image paths both pass the grant"
    );
}

#[test]
fn inventory_size_is_reported() {
    // helpers_checked in the run proof = classified programs + listed computed-name files.
    let n = classified().len() + DYNAMIC.len();
    assert!(n >= 100, "{n}");
    println!(
        "helpers checked: {} programs, {} computed-name sites, {n} in all",
        classified().len(),
        DYNAMIC.len()
    );
}

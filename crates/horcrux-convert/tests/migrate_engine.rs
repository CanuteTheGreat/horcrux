//! Adoption and the way back on the shared engine, against a REAL sqlite file shaped like the node database.
//! Crash test: an error is injected at every single effect (command, database call, domain call), then the run is resumed
//! (must finish) and, separately, rolled back (must give back exactly the original).
#![cfg(feature = "live")]

use horcrux_convert::engine::Engine;
use horcrux_convert::migrate::adapter::{Migrate, Unmigrate};
use horcrux_convert::migrate::db::{Db, DomainBackend};
use horcrux_convert::migrate::gather::{Runtimes, SqliteDb};
use horcrux_convert::migrate::inventory::Inventory;
use horcrux_convert::migrate::manifest::{self, MGuest};
use horcrux_convert::occlumency::Runner;
use horcrux_convert::probe::Probe;
use horcrux_convert::role::RoleConfig;
use horcrux_convert::state::Phase;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

// ---- injection: every effect counts; at the nth one the process "loses power": a panic that no stage can catch or clean up after,
// so the state file is left with that stage marked `running`, exactly as after a real cut ----
#[derive(Default)]
struct Cut {
    seen: usize,
    at: Option<usize>,
}
#[derive(Clone, Default)]
struct Chaos(Arc<Mutex<Cut>>);
impl Chaos {
    fn hit(&self, what: &str) -> Result<(), String> {
        let die = {
            let mut g = self.0.lock().unwrap();
            let n = g.seen;
            g.seen += 1;
            g.at == Some(n)
        };
        if die {
            panic!("POWER CUT before effect: {what}");
        }
        Ok(())
    }
    fn arm(&self, at: Option<usize>) {
        let mut g = self.0.lock().unwrap();
        g.seen = 0;
        g.at = at;
    }
    fn count(&self) -> usize {
        self.0.lock().unwrap().seen
    }
}
/// Runs `f`; true when it lost power.
fn cut<T>(f: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok()
}
struct R(Chaos);
impl Runner for R {
    fn run(&mut self, argv: &[&str]) -> Result<String, String> {
        self.0.hit(&argv.join(" "))?;
        Ok(String::new())
    }
}
struct D(Chaos, SqliteDb);
impl Db for D {
    fn snapshot(&self, dst: &Path) -> Result<(), String> {
        self.0.hit("db.snapshot")?;
        self.1.snapshot(dst)
    }
    fn nets(&self, vm: &str) -> Result<serde_json::Value, String> {
        self.1.nets(vm)
    }
    fn set_nets(&self, vm: &str, n: &serde_json::Value) -> Result<(), String> {
        self.0.hit("db.set_nets")?;
        self.1.set_nets(vm, n)
    }
    fn guest_digest(&self) -> Result<String, String> {
        self.1.guest_digest()
    }
    fn inventory(&self) -> Result<Inventory, String> {
        self.1.inventory()
    }
}
#[derive(Clone)]
struct B(Chaos, Arc<Mutex<Vec<String>>>);
impl DomainBackend for B {
    fn adopt(&mut self, g: &MGuest) -> Result<Option<String>, String> {
        self.0.hit(&format!("domain.adopt {}", g.id))?;
        let mut v = self.1.lock().unwrap();
        if !v.contains(&g.id) {
            v.push(g.id.clone());
        }
        Ok(Some(format!("dom-{}", g.id)))
    }
    fn unadopt(&mut self, g: &MGuest) -> Result<(), String> {
        self.0.hit(&format!("domain.unadopt {}", g.id))?;
        self.1.lock().unwrap().retain(|x| x != &g.id);
        Ok(())
    }
}

// ---- the host ----
fn w(root: &Path, p: &str, c: &str) {
    let f = root.join(p.trim_start_matches('/'));
    std::fs::create_dir_all(f.parent().unwrap()).unwrap();
    std::fs::write(f, c).unwrap();
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn make_db(path: &Path) {
    use sqlx::{Connection, SqliteConnection};
    rt().block_on(async {
        let mut c = SqliteConnection::connect(&format!("sqlite://{}?mode=rwc", path.display())).await.unwrap();
        for q in [
            "CREATE TABLE vms (id TEXT PRIMARY KEY, name TEXT, hypervisor TEXT, memory INTEGER, cpus INTEGER, disk_size INTEGER, status TEXT, architecture TEXT, disks TEXT NOT NULL DEFAULT '[]', display TEXT NOT NULL DEFAULT '{}', hardware TEXT NOT NULL DEFAULT '{}')",
            "CREATE TABLE config_objects (kind TEXT, id TEXT, data TEXT, PRIMARY KEY(kind,id))",
            "CREATE TABLE users (id TEXT PRIMARY KEY, username TEXT)",
            "INSERT INTO users VALUES ('u1','admin'),('u2','bob')",
            "INSERT INTO config_objects VALUES ('storage_pool','p1','{\"id\":\"local\",\"pool_type\":\"Directory\",\"path\":\"/var/lib/horcrux/vms\"}'),('storage_pool','p2','{\"id\":\"nas\",\"pool_type\":\"Nfs\",\"path\":\"10.0.0.5:/x\"}'),('storage_pool','p3','{\"id\":\"old\",\"path\":\"/srv/old\"}'),('backup_job','j1','{}'),('firewall_rule','r1','{}'),('firewall_rule','r2','{}')",
            "INSERT INTO vms VALUES ('100','web','qemu',2048,2,20,'running','x86_64','[{\"path\":\"/var/lib/horcrux/vms/100.qcow2\",\"size_gb\":20}]','{}','{\"nets\":[{\"bridge\":\"vmbr0\",\"mac\":\"52:54:00:aa:00:01\"}]}')",
            "INSERT INTO vms VALUES ('101','db','qemu',4096,4,40,'running','x86_64','[{\"path\":\"/var/lib/horcrux/vms/101.qcow2\",\"size_gb\":40}]','{}','{\"nets\":[{\"bridge\":\"vmbr0\",\"mac\":\"52:54:00:aa:00:02\",\"vlan\":20}]}')",
            "INSERT INTO vms VALUES ('102','tv','qemu',1024,1,8,'stopped','x86_64','[]','{}','{\"nets\":[]}')",
        ] {
            sqlx::query(q).execute(&mut c).await.unwrap();
        }
    });
}

struct Host {
    _d: tempfile::TempDir,
    root: PathBuf,
    db: PathBuf,
    state: PathBuf,
}

fn host() -> Host {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().to_path_buf();
    // a healthy ZFS host (same shape as the framework tests)
    w(&root, "/etc/hostname", "old-install\n");
    w(
        &root,
        "/proc/cpuinfo",
        "processor : 0\nflags : fpu vmx sse\n",
    );
    w(&root, "/sys/class/iommu/dmar0/x", "");
    w(
        &root,
        "/dmesg.txt",
        "DMAR-IR: Enabled IRQ remapping in x2apic mode\n",
    );
    w(&root, "/sys/class/tpm/tpm0/tpm_version_major", "2\n");
    std::fs::create_dir_all(root.join("sys/firmware/efi")).unwrap();
    w(&root, "/proc/mounts", "rpool/ROOT/default / zfs rw 0 0\n");
    w(&root, "/proc/cmdline", "root=ZFS=rpool/ROOT/default\n");
    w(&root, "/usr/bin/horcrux-be", "#!/bin/sh\n");
    w(&root, "/boot/keep", "");
    w(&root, "/proc/meminfo", "MemTotal:       16777216 kB\n");
    w(&root, "/etc/horcrux/zfs-encrypted", "");
    w(&root, "/etc/horcrux/config.toml", "node = \"old\"\n");
    w(&root, "/var/lib/horcrux/vms/100.qcow2", "DISK-100");
    let db = root.join("var/lib/horcrux/horcrux.db");
    make_db(&db);
    let state = root.join("var/lib/horcrux/convert");
    Host {
        _d: d,
        root,
        db,
        state,
    }
}

fn db_of(h: &Host) -> SqliteDb {
    db_with(h, vec![])
}

fn db_with(h: &Host, containers: Vec<horcrux_convert::migrate::inventory::Guest>) -> SqliteDb {
    SqliteDb {
        path: h.db.clone(),
        probe: Probe::new(&h.root),
        // never the Docker/Podman/Incus of the machine the tests run on (CI job containers!)
        runtimes: Runtimes::Fixed(containers),
    }
}

fn cfg() -> RoleConfig {
    RoleConfig::occlumency("cli")
}

fn migrate_engine(
    h: &Host,
    ch: &Chaos,
    backend: &B,
    labels: &[&str],
    keep: &[&str],
) -> Engine<Migrate<R, D, B>> {
    let sdb = db_of(h);
    let inv = sdb.inventory().unwrap();
    let choices = manifest::choices(
        &inv,
        &labels.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        &keep.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    )
    .unwrap();
    let a = Migrate::new(
        &h.root,
        R(ch.clone()),
        D(ch.clone(), sdb),
        backend.clone(),
        inv,
        choices,
        cfg(),
    );
    Engine::new(&h.state, a, Probe::new(&h.root))
}

fn back_engine(h: &Host, ch: &Chaos, backend: &B) -> Engine<Unmigrate<R, D, B>> {
    Engine::new(
        &h.state,
        Unmigrate::new(
            &h.root,
            R(ch.clone()),
            D(ch.clone(), db_of(h)),
            backend.clone(),
        ),
        Probe::new(&h.root),
    )
}

fn rows(h: &Host) -> Vec<String> {
    use sqlx::{Connection, Row, SqliteConnection};
    rt().block_on(async {
        let mut c = SqliteConnection::connect(&format!("sqlite://{}?mode=ro", h.db.display()))
            .await
            .unwrap();
        sqlx::query(
            "SELECT id||'|'||name||'|'||memory||'|'||disks||'|'||hardware FROM vms ORDER BY id",
        )
        .fetch_all(&mut c)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.get::<String, _>(0))
        .collect()
    })
}

fn sql(h: &Host, q: &str) {
    use sqlx::{Connection, SqliteConnection};
    rt().block_on(async {
        let mut c = SqliteConnection::connect(&format!("sqlite://{}", h.db.display()))
            .await
            .unwrap();
        sqlx::query(sqlx::AssertSqlSafe(q))
            .execute(&mut c)
            .await
            .unwrap();
    })
}

fn m_of(h: &Host) -> manifest::Manifest {
    manifest::load(&Probe::new(&h.root)).unwrap().unwrap()
}

#[test]
fn labels_default_untrusted_and_trusted_only_by_the_owners_word() {
    let h = host();
    let inv = db_of(&h).inventory().unwrap();
    let c = manifest::choices(&inv, &["db=work".into()], &[]).unwrap();
    assert_eq!(
        c.iter().find(|c| c.guest == "100").unwrap().class,
        "untrusted"
    );
    assert_eq!(c.iter().find(|c| c.guest == "100").unwrap().trust, "red");
    assert_eq!(c.iter().find(|c| c.guest == "101").unwrap().class, "work");
    assert!(manifest::choices(&inv, &["db=trusted".into()], &[]).is_err());
    assert!(manifest::choices(&inv, &["nope=work".into()], &[]).is_err());
    assert!(manifest::choices(&inv, &["db=work".into()], &["db".into()]).is_err());
}

#[test]
fn adopts_every_guest_in_place_and_changes_no_guest_row() {
    let h = host();
    let ch = Chaos::default();
    let be = B(ch.clone(), Default::default());
    let before = rows(&h);
    let mut e = migrate_engine(&h, &ch, &be, &["db=work"], &["tv"]);
    let r = e.plan().unwrap();
    assert_ne!(
        r.verdict,
        horcrux_convert::plan::Verdict::NoGo,
        "{:?}",
        r.blockers
    );
    let st = e.apply(&r.id).unwrap();
    assert_eq!(st.phase, Phase::Done);
    let m = m_of(&h);
    assert_eq!(m.phase, "adopted");
    assert_eq!(m.guests.iter().filter(|g| g.adopted).count(), 2);
    assert_eq!(
        m.guests.iter().find(|g| g.id == "102").unwrap().becomes,
        "server-workload"
    );
    assert_eq!(
        m.guests.iter().find(|g| g.id == "100").unwrap().text,
        "UNTRUSTED"
    );
    assert_eq!(
        m.guests.iter().find(|g| g.id == "101").unwrap().text,
        "WORK"
    );
    assert_eq!(rows(&h), before, "no guest row may change");
    assert_eq!(
        std::fs::read(h.root.join("var/lib/horcrux/vms/100.qcow2")).unwrap(),
        b"DISK-100"
    );
    // restore point exists and is a copy of the database
    let rd = h.root.join("var/lib/horcrux/migrate/restore");
    assert!(rd.join("COMPLETE").exists() && rd.join("horcrux.db").exists());
    assert!(rd.join("etc-horcrux/config.toml").exists());
    assert_eq!(be.1.lock().unwrap().len(), 2);
}

/// Power cut at EVERY effect of the migration: resume finishes; a rollback instead gives back exactly the original.
#[test]
fn power_cut_at_every_effect_of_the_migration() {
    // count the effects of a clean run first
    let n = {
        let h = host();
        let ch = Chaos::default();
        let be = B(ch.clone(), Default::default());
        let mut e = migrate_engine(&h, &ch, &be, &["db=work"], &[]);
        let r = e.plan().unwrap();
        ch.arm(None);
        e.apply(&r.id).unwrap();
        ch.count()
    };
    assert!(n >= 6, "{n}");
    for at in 0..n {
        for how in ["resume", "rollback"] {
            let h = host();
            let ch = Chaos::default();
            let be = B(ch.clone(), Default::default());
            let before = rows(&h);
            let mut e = migrate_engine(&h, &ch, &be, &["db=work"], &[]);
            let r = e.plan().unwrap();
            ch.arm(Some(at));
            assert!(
                cut(|| e.apply(&r.id)).is_none(),
                "effect {at} should have cut the power"
            );
            ch.arm(None);
            if how == "resume" {
                let st = e
                    .resume(&r.id)
                    .unwrap_or_else(|x| panic!("resume after cut at {at}: {x}"));
                assert_eq!(st.phase, Phase::Done, "cut at {at}");
                assert_eq!(m_of(&h).phase, "adopted");
                assert_eq!(be.1.lock().unwrap().len(), 3);
            } else {
                let st = e
                    .rollback(&r.id)
                    .unwrap_or_else(|x| panic!("rollback after cut at {at}: {x}"));
                assert_eq!(st.phase, Phase::RolledBack);
                assert!(
                    manifest::load(&Probe::new(&h.root)).is_none(),
                    "manifest left after rollback (cut at {at})"
                );
                assert!(!h.root.join("var/lib/horcrux/migrate/restore").exists());
                assert!(be.1.lock().unwrap().is_empty());
            }
            assert_eq!(rows(&h), before, "{how} cut at {at}: guest rows changed");
        }
    }
}

#[test]
fn way_back_keeps_changes_made_since_and_puts_moved_nics_back() {
    let h = host();
    let ch = Chaos::default();
    let be = B(ch.clone(), Default::default());
    let mut e = migrate_engine(&h, &ch, &be, &[], &[]);
    let r = e.plan().unwrap();
    e.apply(&r.id).unwrap();
    // pretend a cut-over moved guest 100's card to a zone bridge
    let mut m = m_of(&h);
    let moved = serde_json::json!([{"bridge":"hxz-untrusted","mac":"52:54:00:aa:00:01"}]);
    m.guests[0].nics_moved = true;
    m.guests[0].moved_nets = Some(moved.clone());
    manifest::save(&Probe::new(&h.root), &m).unwrap();
    db_of(&h).set_nets("100", &moved).unwrap();
    // changes made in the migrated period: more memory, a brand-new guest
    sql(&h, "UPDATE vms SET memory = 8192 WHERE id = '101'");
    sql(&h, "INSERT INTO vms VALUES ('103','new','qemu',512,1,4,'stopped','x86_64','[]','{}','{\"nets\":[]}')");

    let mut b = back_engine(&h, &ch, &be);
    let r = b.plan().unwrap();
    let st = b.apply(&r.id).unwrap();
    assert_eq!(st.phase, Phase::Done);
    let m = m_of(&h);
    assert_eq!(m.phase, "back");
    assert!(m.guests.iter().all(|g| !g.adopted && !g.nics_moved));
    let now = rows(&h).join("\n");
    assert!(
        now.contains("\"bridge\":\"vmbr0\",\"mac\":\"52:54:00:aa:00:01\""),
        "{now}"
    );
    assert!(
        now.contains("101|db|8192"),
        "memory change since the migration must be kept: {now}"
    );
    assert!(
        now.contains("103|new|"),
        "the guest created since must be kept: {now}"
    );
    assert!(be.1.lock().unwrap().is_empty());
    // and a second migration is possible afterwards
    let mut e2 = migrate_engine(&h, &ch, &be, &[], &[]);
    let r2 = e2.plan().unwrap();
    assert_eq!(e2.apply(&r2.id).unwrap().phase, Phase::Done);
}

#[test]
fn power_cut_at_every_effect_of_the_way_back() {
    let setup = |h: &Host, ch: &Chaos, be: &B| {
        let mut e = migrate_engine(h, ch, be, &[], &[]);
        let r = e.plan().unwrap();
        e.apply(&r.id).unwrap();
        let mut m = m_of(h);
        let moved = serde_json::json!([{"bridge":"hxz-untrusted","mac":"52:54:00:aa:00:01"}]);
        m.guests[0].nics_moved = true;
        m.guests[0].moved_nets = Some(moved.clone());
        manifest::save(&Probe::new(&h.root), &m).unwrap();
        db_of(h).set_nets("100", &moved).unwrap();
    };
    let n = {
        let h = host();
        let ch = Chaos::default();
        let be = B(ch.clone(), Default::default());
        setup(&h, &ch, &be);
        let mut b = back_engine(&h, &ch, &be);
        let r = b.plan().unwrap();
        ch.arm(None);
        b.apply(&r.id).unwrap();
        ch.count()
    };
    for at in 0..n {
        for how in ["resume", "rollback"] {
            let h = host();
            let ch = Chaos::default();
            let be = B(ch.clone(), Default::default());
            setup(&h, &ch, &be);
            let migrated_rows = rows(&h);
            let mut b = back_engine(&h, &ch, &be);
            let r = b.plan().unwrap();
            ch.arm(Some(at));
            assert!(
                cut(|| b.apply(&r.id)).is_none(),
                "effect {at} should have cut the power"
            );
            ch.arm(None);
            if how == "resume" {
                assert_eq!(b.resume(&r.id).unwrap().phase, Phase::Done, "cut at {at}");
                let m = m_of(&h);
                assert_eq!(m.phase, "back");
                assert!(rows(&h)
                    .join("\n")
                    .contains("\"bridge\":\"vmbr0\",\"mac\":\"52:54:00:aa:00:01\""));
            } else {
                assert_eq!(b.rollback(&r.id).unwrap().phase, Phase::RolledBack);
                let m = m_of(&h);
                assert_eq!(
                    m.phase, "adopted",
                    "a failed way back leaves the migrated state (cut at {at})"
                );
                assert!(m.guests.iter().all(|g| g.adopted));
                assert_eq!(rows(&h), migrated_rows);
            }
        }
    }
}

/// The CLI's main and the API's handlers run inside a tokio runtime: the database calls must not start a runtime on that thread
/// (found by the old-install bench: "Cannot start a runtime from within a runtime").
#[test]
fn database_calls_work_inside_a_running_tokio_runtime() {
    let h = host();
    rt().block_on(async {
        let d = db_of(&h);
        let inv = d.inventory().unwrap();
        assert_eq!(inv.guests.len(), 3);
        let kinds: Vec<(&str, &str)> = inv
            .pools
            .iter()
            .map(|p| (p.id.as_str(), p.kind.as_str()))
            .collect();
        assert_eq!(kinds, [("local", "dir"), ("nas", "nfs"), ("old", "dir")]);
        assert!(d.guest_digest().is_ok());
        d.snapshot(&h.root.join("snap.db")).unwrap();
        assert!(d.set_nets("100", &serde_json::json!([])).is_ok());
    });
}

/// Containers the owner started themselves (not Horcrux's): the migration lists them, leaves them
/// alone and goes on; the way back leaves them alone too. Never a dead end.
#[test]
fn foreign_containers_on_a_single_node_are_left_alone_and_do_not_stop_the_migration() {
    use horcrux_convert::migrate::inventory::{Guest, GuestKind};
    let h = host();
    let ct = |id: &str, name: &str| Guest {
        id: id.into(),
        name: name.into(),
        kind: GuestKind::Container,
        runtime: "docker".into(),
        running: true,
        nics: vec![],
        hostpci: vec![],
        usb: vec![],
        disks: vec![],
        snapshots: 0,
        host_ports: vec![3000],
        ha: false,
        memory_mb: 0,
    };
    let cts = vec![ct("c1", "grafana"), ct("c2", "pihole")];
    let ch = Chaos::default();
    let be = B(ch.clone(), Default::default());
    let sdb = db_with(&h, cts);
    let inv = sdb.inventory().unwrap();
    assert_eq!(
        inv.guests
            .iter()
            .filter(|g| g.kind == GuestKind::Container)
            .count(),
        2
    );
    let choices = manifest::choices(&inv, &[], &[]).unwrap();
    let a = Migrate::new(
        &h.root,
        R(ch.clone()),
        D(ch.clone(), sdb),
        be.clone(),
        inv,
        choices,
        cfg(),
    );
    let mut e = Engine::new(&h.state, a, Probe::new(&h.root));
    let r = e.plan().unwrap();
    assert_ne!(
        r.verdict,
        horcrux_convert::plan::Verdict::NoGo,
        "{:?}",
        r.blockers
    );
    let before = rows(&h);
    assert_eq!(e.apply(&r.id).unwrap().phase, Phase::Done);
    let m = m_of(&h);
    for id in ["c1", "c2"] {
        let g = m.guests.iter().find(|g| g.id == id).unwrap();
        assert_eq!(g.becomes, "server-workload");
        assert!(!g.adopted);
    }
    // the three virtual machines are adopted; the two containers are not
    assert_eq!(be.1.lock().unwrap().len(), 3);
    assert_eq!(rows(&h), before);
    let mut b = back_engine(&h, &ch, &be);
    let r = b.plan().unwrap();
    assert_eq!(b.apply(&r.id).unwrap().phase, Phase::Done);
}

// ---- the network card stage: the move itself is `horcrux-handover` (shell, tested on its own); the engine asks, waits for the verdict, writes it down ----
#[derive(Clone)]
struct Scripted {
    log: Arc<Mutex<Vec<String>>>,
    verdict: &'static str,
}
impl Runner for Scripted {
    fn run(&mut self, argv: &[&str]) -> Result<String, String> {
        let line = argv.join(" ");
        self.log.lock().unwrap().push(line.clone());
        if line == "horcrux-handover status" {
            // before the mover was started there is nothing; afterwards the verdict
            let started = self
                .log
                .lock()
                .unwrap()
                .iter()
                .any(|l| l.contains("setsid -f horcrux-handover move"));
            return Ok(if started { self.verdict } else { "none" }.into());
        }
        Ok(String::new())
    }
}

fn card_engine(h: &Host, s: &Scripted) -> Engine<Migrate<Scripted, D, B>> {
    let ch = Chaos::default();
    let sdb = db_of(h);
    let inv = sdb.inventory().unwrap();
    let choices = manifest::choices(&inv, &[], &[]).unwrap();
    let a = Migrate::new(
        &h.root,
        s.clone(),
        D(ch.clone(), sdb),
        B(ch, Default::default()),
        inv,
        choices,
        cfg(),
    )
    .with_card(Some(horcrux_convert::migrate::adapter::CardRequest {
        nic: "0000:00:19.0".into(),
        vlan: Some(20),
        confirm_secs: 120,
    }));
    Engine::new(&h.state, a, Probe::new(&h.root))
}

#[test]
fn a_confirmed_card_move_is_kept_in_the_record_and_the_way_back_gives_the_card_back() {
    let h = host();
    let s = Scripted {
        log: Default::default(),
        verdict: "confirmed",
    };
    let mut e = card_engine(&h, &s);
    let r = e.plan().unwrap();
    assert!(r.changes.iter().any(|c| c.kind == "card"));
    assert_eq!(e.apply(&r.id).unwrap().phase, Phase::Done);
    let m = m_of(&h);
    assert_eq!(m.card.as_ref().unwrap().nic, "0000:00:19.0");
    assert_eq!(m.card.as_ref().unwrap().vlan, Some(20));
    let log = s.log.lock().unwrap().join("\n");
    assert!(log.contains("setsid -f horcrux-handover move 0000:00:19.0 120 20"));
    assert!(log.contains("horcrux-handover forget"));
    // the way back
    let ch = Chaos::default();
    let be = B(ch.clone(), Default::default());
    let back = Unmigrate::new(&h.root, s.clone(), D(ch.clone(), db_of(&h)), be);
    let mut e = Engine::new(&h.state, back, Probe::new(&h.root));
    let r = e.plan().unwrap();
    assert_eq!(e.apply(&r.id).unwrap().phase, Phase::Done);
    assert!(m_of(&h).card.is_none());
    assert!(s
        .log
        .lock()
        .unwrap()
        .iter()
        .any(|l| l == "horcrux-handover revert migrate back"));
}

#[test]
fn a_card_that_went_back_by_itself_does_not_stop_the_migration() {
    let h = host();
    let s = Scripted {
        log: Default::default(),
        verdict: "reverted nobody confirmed before the deadline",
    };
    let mut e = card_engine(&h, &s);
    let r = e.plan().unwrap();
    assert_eq!(e.apply(&r.id).unwrap().phase, Phase::Done);
    let m = m_of(&h);
    assert!(m.card.is_none());
    assert!(
        m.guests.iter().all(|g| g.adopted || g.becomes != "domain"),
        "the guests are adopted all the same"
    );
    assert!(m
        .notes
        .iter()
        .any(|n| n.contains("NOT moved") && n.contains("nobody confirmed")));
}

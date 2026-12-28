//! The two adapters on the shared engine: [`Migrate`] (server -> occlumency, adopting the guests in place) and [`Unmigrate`]
//! (the way back). Both have the engine's contract: a `running` marker before every stage, idempotent stages, `rollback`
//! until done, never a reboot. Guests are never recreated, renamed or copied; their disks are never opened.
//!
//! What this version does NOT do yet (stated in the plan, not hidden): the host hardening and the hand-over of the host's
//! network card to the network VM wait for the netvm lane. Until then the migration adopts and labels the guests and leaves
//! the host exactly as it is, so the owner cannot lose access.

use super::check::{self, MigrateReport};
use super::db::{Db, DomainBackend};
use super::inventory::Inventory;
use super::manifest::{self, Choice, Counts, MGuest, Manifest};
use crate::engine::{Adapter, StageCtx};
use crate::occlumency::Runner;
use crate::plan::Change;
use crate::preflight::{Check, Status};
use crate::probe::Probe;
use crate::role::RoleConfig;
use std::path::PathBuf;

fn copy_dir(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let t = dst.join(e.file_name());
        let ft = e.file_type()?;
        if ft.is_dir() {
            copy_dir(&e.path(), &t)?;
        } else if ft.is_symlink() {
            let _ = std::fs::remove_file(&t);
            std::os::unix::fs::symlink(std::fs::read_link(e.path())?, &t)?;
        } else {
            std::fs::copy(e.path(), &t)?;
        }
    }
    Ok(())
}

fn report_checks(r: &MigrateReport) -> Vec<Check> {
    // what only the host hardening step needs (IOMMU, devices, TPM, kernel fragment, ...) is not judged here: this version does not do it
    let mut v: Vec<Check> = r
        .preflight
        .iter()
        .filter(|c| check::HARDENING_AVAILABLE || !check::hardening_only(&c.id))
        .cloned()
        .collect();
    for (n, i) in r.will_not_work.iter().enumerate().filter(|(_, i)| !i.later) {
        v.push(Check::new(
            format!("migrate.{}.{n}", i.area),
            if i.blocks {
                Status::Block
            } else {
                Status::Warn
            },
            i.what.clone(),
            format!("{} ({})", i.fix, i.why),
        ));
    }
    v
}

/// The owner asked for the network card to move to the network VM (`--move-card`): the whole move, its rehearsal and its way back live in
/// `horcrux-handover` (shell, so that it also runs from the boot service); this only asks for it and waits for the verdict.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CardRequest {
    pub nic: String,
    pub vlan: Option<u16>,
    /// seconds the owner has to confirm from the new path (at least 60)
    pub confirm_secs: u64,
}

pub struct Migrate<R: Runner, D: Db, B: DomainBackend> {
    pub card: Option<CardRequest>,
    root: PathBuf,
    pub runner: R,
    pub db: D,
    pub backend: B,
    pub choices: Vec<Choice>,
    pub cfg: RoleConfig,
    pub inv: Inventory,
    pub snap: String,
}

impl<R: Runner, D: Db, B: DomainBackend> Migrate<R, D, B> {
    pub fn new(
        root: impl Into<PathBuf>,
        runner: R,
        db: D,
        backend: B,
        inv: Inventory,
        choices: Vec<Choice>,
        cfg: RoleConfig,
    ) -> Self {
        Migrate {
            card: None,
            root: root.into(),
            runner,
            db,
            backend,
            choices,
            cfg,
            inv,
            snap: format!("pre-migrate-{}", crate::state::now()),
        }
    }
    pub fn with_card(mut self, c: Option<CardRequest>) -> Self {
        self.card = c;
        self
    }
    fn p(&self) -> Probe {
        Probe::new(&self.root)
    }
    fn manifest(&self) -> Result<Manifest, String> {
        manifest::load(&self.p()).ok_or("no migration manifest")?
    }
    fn handover(&mut self, args: &[&str]) -> Result<String, String> {
        let mut v = vec!["horcrux-handover"];
        v.extend_from_slice(args);
        self.runner.run(&v)
    }
    /// The card stage. Never fails the migration: a card that cannot move (rehearsal says no, the net VM does not start, nobody confirms)
    /// goes back by itself and is written down as a note; the guests stay adopted. Safe to run again after a power cut or a killed command:
    /// the mover is a detached process with its own state file, this only watches it.
    fn move_card(&mut self, req: &CardRequest) -> Result<(), String> {
        let mut m = self.manifest()?;
        if m.card.is_some() {
            return Ok(());
        }
        let word = |s: &str| s.split_whitespace().next().unwrap_or("none").to_string();
        let mut st = word(&self.handover(&["status"]).unwrap_or_default());
        if st != "pending" && st != "moving" {
            self.handover(&["forget"]).ok(); // an old verdict must not be taken for this one
            let mut cmd = format!(
                "setsid -f horcrux-handover move {} {}",
                req.nic, req.confirm_secs
            );
            if let Some(v) = req.vlan {
                cmd.push_str(&format!(" {v}"));
            }
            cmd.push_str(" >> /var/lib/horcrux/migrate/handover.out 2>&1 < /dev/null");
            self.runner.run(&["sh", "-c", &cmd])?;
        }
        let give_up = crate::state::now() + 900 + req.confirm_secs;
        loop {
            let full = self.handover(&["status"]).unwrap_or_default();
            st = word(&full);
            match st.as_str() {
                "confirmed" => {
                    m.card = Some(manifest::CardMove {
                        nic: req.nic.clone(),
                        vlan: req.vlan,
                        kept_at: crate::state::now(),
                    });
                    m.notes.push(format!(
                        "the network card {} is now carried by the network VM; you confirmed it from the new path",
                        req.nic
                    ));
                    return manifest::save(&self.p(), &m);
                }
                "reverted" | "refused" => {
                    m.notes.push(format!(
                        "the network card was NOT moved and is the host's again ({}): the guests are adopted all the same",
                        full.trim()
                    ));
                    return manifest::save(&self.p(), &m);
                }
                _ => {}
            }
            if crate::state::now() > give_up {
                return Err(format!(
                    "the card move gave no answer (state {st}); `horcrux-handover status` says more, `horcrux-handover revert` gives the card back"
                ));
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    }
    fn restore_dir(&self) -> PathBuf {
        self.p().path(manifest::RESTORE_DIR)
    }
}

impl<R: Runner, D: Db, B: DomainBackend> Adapter for Migrate<R, D, B> {
    fn product(&self) -> &str {
        "horcrux"
    }
    fn from(&self) -> &str {
        "server"
    }
    fn to(&self) -> &str {
        "occlumency-adopt"
    }
    fn preflight(&self, probe: &Probe) -> Vec<Check> {
        let mut v = report_checks(&check::run(probe, &self.inv, &self.cfg));
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    }
    fn plan(&self, _checks: &[Check]) -> Vec<Change> {
        let mut v = vec![
            Change::new("snapshot", format!("boot environment {}", self.snap), "taken and pinned before anything changes"),
            Change::new("file", manifest::MANIFEST, "the record of what every guest was and what you chose (on its own dataset, outside the boot environment)"),
            Change::new("copy", manifest::RESTORE_DIR, "a consistent copy of the node database and /etc/horcrux: the way back reads it"),
        ];
        for c in &self.choices {
            let g = self.inv.guests.iter().find(|g| g.id == c.guest);
            let name = g.map(|g| g.name.as_str()).unwrap_or(&c.guest);
            v.push(if c.keep_server {
                Change::new("guest", name, "stays an ordinary server workload (not adopted)")
            } else {
                Change::new("guest", name, format!("adopted as a domain: class {}, label {} ({}), zone {}; disks, MAC, snapshots, backups, rights untouched", c.class, c.text, c.trust, c.zone))
            });
        }
        match &self.card {
            None => v.push(Change::new(
                "host",
                "network and services",
                "NOT changed: the host keeps its network card and sshd (add --move-card ADDR to also hand the card to the network VM, with a rehearsal first and a way back)",
            )),
            Some(c) => v.push(Change::new(
                "card",
                &c.nic,
                format!(
                    "rehearsed first (VLAN, DHCP, gateway, DNS next to the live card; nothing moves if it fails), then handed to the network VM. You reach the machine through it (ssh and the web page on the same address) and must confirm with `horcrux-handover confirm` within {} s. No confirmation, a network VM that does not start, a path that does not work, a power cut or the boot menu entry \"no network VM\": the card goes back to the host by itself",
                    c.confirm_secs
                ),
            )),
        }
        v
    }
    fn downtime(&self) -> Vec<String> {
        vec!["no guest is stopped by adopting it; the API restarts for a moment while the database is read".into()]
    }
    fn snapshot(&mut self, ctx: &mut StageCtx) -> Result<(), String> {
        let out = self.runner.run(&["horcrux-be", "snapshot", &self.snap])?;
        let name = out
            .lines()
            .last()
            .and_then(|l| l.strip_prefix("snapshot "))
            .map(|s| s.rsplit('/').next().unwrap_or(s).to_string())
            .unwrap_or_else(|| self.snap.clone());
        self.runner.run(&["horcrux-be", "pin", &name])?;
        if !ctx.state.be_names.contains(&name) {
            ctx.state.be_names.push(name);
        }
        Ok(())
    }
    fn stage(&mut self, _ctx: &mut StageCtx) -> Result<(), String> {
        Ok(()) // the packages came with the normal update; nothing is installed here
    }
    fn apply_stages(&self) -> Vec<String> {
        let mut v = vec![
            "shared-state".into(),
            "restore-point".into(),
            "adopt".into(),
        ];
        if self.card.is_some() {
            v.push("move-card".into());
        }
        v
    }
    fn apply(&mut self, stage: &str, ctx: &mut StageCtx) -> Result<(), String> {
        match stage {
            "shared-state" => {
                let dir = self.p().path(manifest::SHARED_DIR);
                if !dir.join("manifest.json").exists() {
                    // its own dataset: the node database sits in the boot environment, so a boot-environment rollback would take this
                    // record with it; a dataset of its own is mounted whichever boot environment runs
                    let pool = self
                        .p()
                        .read("/proc/cmdline")
                        .and_then(|c| {
                            c.split_whitespace()
                                .find_map(|w| w.strip_prefix("root=ZFS=").map(String::from))
                        })
                        .and_then(|r| r.split('/').next().map(String::from))
                        .ok_or("the root is not on ZFS: no safe place for the migration record")?;
                    let ds = format!("{pool}/horcrux-migrate");
                    if self
                        .runner
                        .run(&["zfs", "list", "-H", "-o", "name", &ds])
                        .is_err()
                    {
                        self.runner.run(&[
                            "zfs",
                            "create",
                            "-o",
                            &format!("mountpoint={}", manifest::SHARED_DIR),
                            &ds,
                        ])?;
                    }
                }
                std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                if let Ok(m) = self.manifest() {
                    if m.phase != "back" {
                        return Ok(()); // resume: keep what is there
                    }
                    let _ = std::fs::rename(
                        dir.join("manifest.json"),
                        dir.join(format!("manifest.{}.json", m.id)),
                    );
                }
                let inv = self.db.inventory()?; // read only: the API keeps running
                let digest = self.db.guest_digest()?;
                let mut guests = vec![];
                for g in &inv.guests {
                    let c = self
                        .choices
                        .iter()
                        .find(|c| c.guest == g.id)
                        .ok_or_else(|| format!("no choice for {}", g.name))?;
                    let orig = if g.kind == super::inventory::GuestKind::Vm {
                        self.db.nets(&g.id).unwrap_or_default()
                    } else {
                        serde_json::Value::Null
                    };
                    guests.push(MGuest {
                        id: g.id.clone(),
                        name: g.name.clone(),
                        becomes: if c.keep_server {
                            "server-workload"
                        } else {
                            "domain"
                        }
                        .into(),
                        class: c.class.clone(),
                        trust: c.trust.clone(),
                        text: c.text.clone(),
                        zone: c.zone.clone(),
                        adopted: false,
                        domain_id: None,
                        orig_nets: orig,
                        nics_moved: false,
                        moved_nets: None,
                    });
                }
                let m = Manifest {
                    schema_version: manifest::SCHEMA,
                    id: ctx.state.id.clone(),
                    created: crate::state::now(),
                    updated: 0,
                    host: self.p().hostname(),
                    phase: "prepared".into(),
                    be_before: ctx.state.be_names.first().cloned(),
                    counts: Counts::of(&inv, digest),
                    guests,
                    notes: vec![],
                    card: None,
                };
                manifest::save(&self.p(), &m)
            }
            "restore-point" => {
                let rd = self.restore_dir();
                if rd.join("COMPLETE").exists() {
                    return Ok(());
                }
                let _ = std::fs::remove_dir_all(&rd);
                std::fs::create_dir_all(&rd).map_err(|e| e.to_string())?;
                self.db.snapshot(&rd.join("horcrux.db"))?;
                let etc = self.p().path("/etc/horcrux");
                if etc.exists() {
                    copy_dir(&etc, &rd.join("etc-horcrux"))
                        .map_err(|e| format!("copy /etc/horcrux: {e}"))?;
                }
                // written last: a power cut leaves a directory without it, and the next run starts the copy again
                std::fs::write(rd.join("COMPLETE"), crate::state::now().to_string())
                    .map_err(|e| e.to_string())
            }
            "adopt" => {
                let mut m = self.manifest()?;
                for i in 0..m.guests.len() {
                    if m.guests[i].adopted || m.guests[i].becomes != "domain" {
                        continue;
                    }
                    let id = self.backend.adopt(&m.guests[i])?;
                    m.guests[i].adopted = true;
                    m.guests[i].domain_id = id;
                    manifest::save(&self.p(), &m)?; // after every guest: a power cut resumes at the next one
                }
                m.phase = "adopted".into();
                manifest::save(&self.p(), &m)
            }
            "move-card" => match self.card.clone() {
                Some(req) => self.move_card(&req),
                None => Ok(()),
            },
            other => Err(format!("unknown stage {other}")),
        }
    }
    fn verify(&mut self, _ctx: &mut StageCtx) -> Result<(), String> {
        let m = self.manifest()?;
        let inv = self.db.inventory()?;
        let now = Counts::of(&inv, self.db.guest_digest()?);
        if now != m.counts {
            return Err(format!(
                "something changed while adopting: before {:?}, now {:?}",
                m.counts, now
            ));
        }
        if let Some(g) = m
            .guests
            .iter()
            .find(|g| g.becomes == "domain" && !g.adopted)
        {
            return Err(format!("guest {} was not adopted", g.name));
        }
        Ok(())
    }
    fn rollback(&mut self, stage: &str, _ctx: &mut StageCtx) -> Result<(), String> {
        match stage {
            "adopt" => {
                if let Ok(mut m) = self.manifest() {
                    for i in 0..m.guests.len() {
                        if m.guests[i].adopted {
                            self.backend.unadopt(&m.guests[i])?;
                            m.guests[i].adopted = false;
                            m.guests[i].domain_id = None;
                            manifest::save(&self.p(), &m)?;
                        }
                    }
                    m.phase = "prepared".into();
                    manifest::save(&self.p(), &m)?;
                }
                Ok(())
            }
            "move-card" => {
                // a rolled back migration gives the card back too (idempotent: nothing to give back when it never moved)
                let _ = self.handover(&["revert", "migration rolled back"]);
                if let Ok(mut m) = self.manifest() {
                    m.card = None;
                    manifest::save(&self.p(), &m)?;
                }
                Ok(())
            }
            "restore-point" => {
                let _ = std::fs::remove_dir_all(self.restore_dir());
                Ok(())
            }
            "shared-state" => {
                let _ = std::fs::remove_file(self.p().path(manifest::MANIFEST));
                Ok(())
            }
            "snapshot" | "stage" | "verify" => Ok(()), // the pinned boot environment stays for at least 7 days
            other => Err(format!("unknown stage {other}")),
        }
    }
}

/// The way back: un-adopt every guest and put back what the migration moved. Changes made to guests since are kept (the
/// database is never replaced, only the NIC lists of guests the tool itself moved).
pub struct Unmigrate<R: Runner, D: Db, B: DomainBackend> {
    root: PathBuf,
    pub runner: R,
    pub db: D,
    pub backend: B,
}

impl<R: Runner, D: Db, B: DomainBackend> Unmigrate<R, D, B> {
    pub fn new(root: impl Into<PathBuf>, runner: R, db: D, backend: B) -> Self {
        Unmigrate {
            root: root.into(),
            runner,
            db,
            backend,
        }
    }
    fn p(&self) -> Probe {
        Probe::new(&self.root)
    }
    fn manifest(&self) -> Result<Manifest, String> {
        manifest::load(&self.p()).ok_or("this machine was not migrated (no manifest)")?
    }
    fn api(&mut self, verb: &str) {
        // the API keeps guests in memory: it is stopped while the database is edited and started again after. Guests keep running.
        let systemd = self.p().exists("/run/systemd/system");
        let _ = if systemd {
            self.runner.run(&["systemctl", verb, "horcrux-api"])
        } else {
            self.runner.run(&["rc-service", "horcrux-api", verb])
        };
    }
}

impl<R: Runner, D: Db, B: DomainBackend> Adapter for Unmigrate<R, D, B> {
    fn product(&self) -> &str {
        "horcrux"
    }
    fn from(&self) -> &str {
        "occlumency-adopt"
    }
    fn to(&self) -> &str {
        "server"
    }
    fn preflight(&self, _probe: &Probe) -> Vec<Check> {
        match self.manifest() {
            Ok(m) if m.phase == "adopted" || m.phase == "prepared" => vec![Check::new(
                "back.manifest",
                Status::Ok,
                format!("migration {} found, {} guest(s)", m.id, m.guests.len()),
                "",
            )],
            Ok(m) => vec![Check::new(
                "back.manifest",
                Status::Block,
                format!("migration {} is already {}", m.id, m.phase),
                "nothing to undo",
            )],
            Err(e) => vec![Check::new("back.manifest", Status::Block, e, "")],
        }
    }
    fn plan(&self, _checks: &[Check]) -> Vec<Change> {
        let mut v = vec![Change::new(
            "copy",
            "node database",
            "a copy is kept before anything changes",
        )];
        if let Ok(m) = self.manifest() {
            for g in &m.guests {
                if g.adopted {
                    v.push(Change::new("guest", &g.name, "back to an ordinary guest: same disks, same MAC, same everything; changes made since are kept"));
                }
                if g.nics_moved {
                    v.push(Change::new(
                        "network",
                        &g.name,
                        "network card put back on its old bridge",
                    ));
                }
            }
        }
        v
    }
    fn downtime(&self) -> Vec<String> {
        vec!["no guest is stopped; a guest whose network card is put back needs one restart to use it".into()]
    }
    fn snapshot(&mut self, _ctx: &mut StageCtx) -> Result<(), String> {
        let dst = self
            .p()
            .path(&format!("{}/pre-back.db", manifest::RESTORE_DIR));
        self.db.snapshot(&dst)
    }
    fn stage(&mut self, _ctx: &mut StageCtx) -> Result<(), String> {
        Ok(())
    }
    fn apply_stages(&self) -> Vec<String> {
        vec!["restore-nets".into(), "unadopt".into(), "finish".into()]
    }
    fn apply(&mut self, stage: &str, _ctx: &mut StageCtx) -> Result<(), String> {
        let mut m = self.manifest()?;
        match stage {
            "restore-nets" => {
                // the network card goes back to the host first (idempotent): the owner is not left reaching the machine through a net VM that the way back stops
                if m.card.is_some() {
                    self.runner
                        .run(&["horcrux-handover", "revert", "migrate back"])
                        .map_err(|e| format!("giving the network card back: {e}"))?;
                    m.card = None;
                    manifest::save(&self.p(), &m)?;
                }
                // the API keeps guests in memory: it is stopped while their network cards are written back (running guests are not touched)
                let any = m.guests.iter().any(|g| g.nics_moved);
                if any {
                    self.api("stop");
                }
                let mut r = Ok(());
                for i in 0..m.guests.len() {
                    if m.guests[i].nics_moved {
                        r = self
                            .db
                            .set_nets(&m.guests[i].id, &m.guests[i].orig_nets)
                            .and_then(|_| {
                                m.guests[i].nics_moved = false;
                                manifest::save(&self.p(), &m)
                            });
                        if r.is_err() {
                            break;
                        }
                    }
                }
                if any {
                    self.api("start");
                }
                r
            }
            "unadopt" => {
                for i in 0..m.guests.len() {
                    if m.guests[i].adopted {
                        self.backend.unadopt(&m.guests[i])?;
                        m.guests[i].adopted = false;
                        m.guests[i].domain_id = None;
                        manifest::save(&self.p(), &m)?;
                    }
                }
                Ok(())
            }
            "finish" => {
                m.phase = "back".into();
                manifest::save(&self.p(), &m)
            }
            other => Err(format!("unknown stage {other}")),
        }
    }
    fn verify(&mut self, _ctx: &mut StageCtx) -> Result<(), String> {
        let m = self.manifest()?;
        if m.guests.iter().any(|g| g.adopted || g.nics_moved) {
            return Err("a guest is still adopted or still has a moved network card".into());
        }
        Ok(())
    }
    fn rollback(&mut self, stage: &str, _ctx: &mut StageCtx) -> Result<(), String> {
        // a failed way back leaves the migrated state as it was: re-adopt what this run un-adopted
        let Ok(mut m) = self.manifest() else {
            return Ok(());
        };
        match stage {
            "finish" => {
                m.phase = "adopted".into();
                manifest::save(&self.p(), &m)
            }
            "unadopt" => {
                for i in 0..m.guests.len() {
                    if !m.guests[i].adopted && m.guests[i].becomes == "domain" {
                        let id = self.backend.adopt(&m.guests[i])?;
                        m.guests[i].adopted = true;
                        m.guests[i].domain_id = id;
                        manifest::save(&self.p(), &m)?;
                    }
                }
                Ok(())
            }
            "restore-nets" => {
                for i in 0..m.guests.len() {
                    if let Some(n) = m.guests[i].moved_nets.clone() {
                        self.db.set_nets(&m.guests[i].id, &n)?;
                        m.guests[i].nics_moved = true;
                        manifest::save(&self.p(), &m)?;
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

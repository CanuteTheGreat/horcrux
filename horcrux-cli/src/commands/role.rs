//! registry-order: 50
//! `horcrux role`: the host security role on THIS machine (design docs/design/occlumency-and-patronus-vm.md sections 2, 11, 12).
//! Local only: it reads sysfs and writes /etc, so it needs no manager and no login. Milestone M1 applies the role to FRESH
//! installs only (`apply --fresh-install`); in-place conversion of a host with guests is milestone M3.

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use horcrux_convert::engine::{Engine, EngineError};
use horcrux_convert::migrate::adapter::{Migrate, Unmigrate};
use horcrux_convert::migrate::db::{Db, ManifestOnly};
use horcrux_convert::migrate::{gather, manifest};
use horcrux_convert::occlumency::{FreshInstall, Recorder, Sh};
use horcrux_convert::plan::{self, Verdict};
use horcrux_convert::preflight::DeviceClass;
use horcrux_convert::probe::Probe;
use horcrux_convert::role::{self, Role, RoleConfig};
use horcrux_convert::state;
use std::path::PathBuf;

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Host security role: show it, check this machine for the Occlumency role, apply it to a fresh install
    Role {
        #[command(subcommand)]
        command: crate::commands::role::RoleCommands,
    },
}

impl crate::commands::Area for Cmd {
    fn local(&self, output: &str) -> Option<anyhow::Result<()>> {
        let _ = output;
        match self {
            Cmd::Role { command } => Some(run(command)),
        }
    }
    async fn run(self, _ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        unreachable!("handled by `local`, before the API client is built")
    }
}


#[derive(Subcommand)]
pub enum RoleCommands {
    /// Show the configured role, its state and the claimed devices
    Status {
        #[arg(long)]
        json: bool,
        /// Read a synthetic or captured root instead of / (tests, CI evidence)
        #[arg(long, hide = true, default_value = "/")]
        root: PathBuf,
    },
    /// Read-only check of this machine for the Occlumency role (IOMMU groups, TPM, ZFS boot environments, self-cut risk)
    Preflight {
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        opts: RoleOpts,
        #[arg(long, hide = true, default_value = "/")]
        root: PathBuf,
    },
    /// Dry run: the go/no-go report and the exact change list. Saved in /var/lib/horcrux/convert/<id>/
    Plan {
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        opts: RoleOpts,
        #[arg(long, hide = true, default_value = "/")]
        root: PathBuf,
    },
    /// Apply the Occlumency role to a FRESH install: boot environment snapshot, claim list, initramfs. Never reboots.
    Apply {
        /// Required: this machine has no guests of its own (in-place conversion of an installed host arrives with M3)
        #[arg(long)]
        fresh_install: bool,
        /// Install the role packages first (emerge --usepkgonly sys-apps/horcrux-occlumency and its kernel fragment)
        #[arg(long)]
        emerge: bool,
        #[command(flatten)]
        opts: RoleOpts,
    },
    /// Continue after the reboot (verifies that the devices are on vfio-pci)
    Resume { id: Option<String> },
    /// Undo an applied or failed role change (available until it is done)
    Rollback { id: Option<String> },
    /// Move an EXISTING installation (with guests) to the Occlumency role, and back
    Migrate {
        #[command(subcommand)]
        command: MigrateCommands,
    },
}

#[derive(Subcommand)]
pub enum MigrateCommands {
    /// Changes nothing. Says in plain words whether this machine can do it, what will be different and what will not work afterwards
    Check {
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        opts: RoleOpts,
        /// Use this inventory file (JSON) instead of reading the node database (tests, CI evidence)
        #[arg(long, hide = true)]
        inventory: Option<PathBuf>,
        /// Node database to read (read-only)
        #[arg(long, hide = true, default_value = horcrux_convert::migrate::gather::DB_PATH)]
        db: PathBuf,
        #[arg(long, hide = true, default_value = "/")]
        root: PathBuf,
    },
    /// Adopt the guests of this installed machine as domains (labels: --label guest=class; default untrusted). Needs a GO from `check`. Never reboots, never stops a guest.
    Start {
        /// guest=class, class is work, personal, vault or untrusted. A guest without one becomes untrusted (red).
        #[arg(long = "label")]
        label: Vec<String>,
        /// Keep this guest an ordinary server workload (not adopted)
        #[arg(long = "keep-server")]
        keep_server: Vec<String>,
        /// Also hand this network card (PCI address, e.g. 0000:00:19.0) to the network VM. Rehearsed first; you must confirm from the new path
        /// (`horcrux-handover confirm`) or the card goes back by itself, also after a power cut. Needs the network VM image installed.
        #[arg(long = "move-card")]
        move_card: Option<String>,
        /// The card's network is a tagged VLAN
        #[arg(long)]
        vlan: Option<u16>,
        /// Seconds you have to confirm from the new path (at least 60)
        #[arg(long = "confirm-within", default_value_t = 300)]
        confirm_within: u64,
        #[command(flatten)]
        opts: RoleOpts,
    },
    /// Continue after a power cut or a stopped run
    Resume { id: Option<String> },
    /// Stop and undo a run that is not finished yet
    Rollback { id: Option<String> },
    /// The way back: guests become ordinary guests again, changes made since are kept
    Back,
    /// Where the migration stands
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args, Clone)]
pub struct RoleOpts {
    /// Device classes to claim (net, usb, audio)
    #[arg(long, value_delimiter = ',', default_value = "net,usb,audio")]
    claim: Vec<String>,
    /// PCI address that stays with the host (repeatable); stated in the dry run
    #[arg(long = "host-owned")]
    host_owned: Vec<String>,
    /// A claimed NIC leaves the host itself without network (the net service VM serves the domains only): say so, or NICs are not claimed
    #[arg(long)]
    accept_network_loss: bool,
}

fn config_from(opts: &RoleOpts, probe: &Probe) -> Result<RoleConfig> {
    // an existing role.toml (written by the installer) is the base; flags add to it
    let mut c = match role::load_config(probe) {
        Some(Ok(c)) if c.role == Role::Occlumency => c,
        Some(Err(e)) => bail!(e),
        _ => RoleConfig::occlumency("cli"),
    };
    let mut claim = vec![];
    for w in &opts.claim {
        claim.push(match w.as_str() {
            "net" => DeviceClass::Net,
            "usb" => DeviceClass::Usb,
            "audio" => DeviceClass::Audio,
            o => bail!("unknown device class {o:?} (net, usb, audio)"),
        });
    }
    c.claim = claim;
    c.host_owned.extend(opts.host_owned.iter().cloned());
    c.host_owned.sort();
    c.host_owned.dedup();
    c.accept_network_loss |= opts.accept_network_loss;
    Ok(c)
}

fn state_dir(probe: &Probe) -> PathBuf {
    probe.path(role::STATE_DIR)
}

fn print_json<T: serde::Serialize>(v: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

pub fn run(cmd: &RoleCommands) -> Result<()> {
    match cmd {
        RoleCommands::Status { json, root } => {
            let st = role::status(&Probe::new(root));
            if *json {
                return print_json(&st);
            }
            println!("role:      {} ({})", st.configured, st.state);
            if !st.isolation.is_empty() {
                println!("           {}", st.isolation);
            }
            if let Some(c) = &st.conversion {
                println!("change:    {c}");
            }
            for c in &st.claims {
                println!(
                    "  {} {} {:?} -> {} service VM: {}",
                    c.addr,
                    c.id,
                    c.class,
                    c.service,
                    if c.claimed {
                        "on vfio-pci"
                    } else {
                        "NOT claimed yet"
                    }
                );
            }
            for n in &st.notes {
                println!("note: {n}");
            }
            Ok(())
        }
        RoleCommands::Preflight { json, opts, root } => {
            let p = Probe::new(root);
            let cfg = config_from(opts, &p)?;
            let checks = role::preflight_checks(&p, &cfg);
            let verdict = plan::verdict_of(&checks);
            if *json {
                print_json(&serde_json::json!({ "verdict": verdict.as_str(), "checks": checks }))?;
            } else {
                println!("VERDICT: {}", verdict.as_str());
                for c in &checks {
                    println!("  [{:?}] {}: {}", c.status, c.id, c.evidence);
                    if c.status != horcrux_convert::preflight::Status::Ok && !c.fix_hint.is_empty()
                    {
                        println!("          fix: {}", c.fix_hint);
                    }
                }
            }
            if verdict == Verdict::NoGo {
                std::process::exit(2);
            }
            Ok(())
        }
        RoleCommands::Plan { json, opts, root } => {
            let p = Probe::new(root);
            let cfg = config_from(opts, &p)?;
            let engine = Engine::new(
                state_dir(&p),
                FreshInstall::new(root, cfg, Recorder::default(), false),
                p,
            );
            let r = engine.plan()?;
            if *json {
                print_json(&r)?;
            } else {
                print!("{}", plan::render_text(&r));
            }
            if r.verdict == Verdict::NoGo {
                std::process::exit(2);
            }
            Ok(())
        }
        RoleCommands::Apply {
            fresh_install,
            emerge,
            opts,
        } => {
            if !*fresh_install {
                bail!("`horcrux role apply` changes a machine that has no guests of its own and needs --fresh-install; converting an installed host (adoption of guests, cut-over, rollback timer) arrives with milestone M3 as `horcrux role convert`");
            }
            let p = Probe::real();
            let cfg = config_from(opts, &p)?;
            let mut e = Engine::new(state_dir(&p), FreshInstall::new("/", cfg, Sh, *emerge), p);
            let r = e.plan()?;
            print!("{}", plan::render_text(&r));
            if r.verdict == Verdict::NoGo {
                // an installer request stays visible as "blocked" with the reasons; nothing else was changed
                let _ = role::mark_blocked(&Probe::real(), &r.blockers);
                eprintln!("NO-GO: nothing was changed");
                std::process::exit(2);
            }
            finish(e.apply(&r.id), &r.id)
        }
        RoleCommands::Migrate { command } => migrate(command),
        RoleCommands::Resume { id } => {
            let p = Probe::real();
            let id = pick(&p, id)?;
            let cfg = config_from(
                &RoleOpts {
                    claim: vec!["net".into(), "usb".into(), "audio".into()],
                    host_owned: vec![],
                    accept_network_loss: false,
                },
                &p,
            )?;
            let mut e = Engine::new(state_dir(&p), FreshInstall::new("/", cfg, Sh, false), p);
            finish(e.resume(&id), &id)
        }
        RoleCommands::Rollback { id } => {
            let p = Probe::real();
            let id = pick(&p, id)?;
            let cfg = config_from(
                &RoleOpts {
                    claim: vec!["net".into(), "usb".into(), "audio".into()],
                    host_owned: vec![],
                    accept_network_loss: false,
                },
                &p,
            )?;
            let mut e = Engine::new(state_dir(&p), FreshInstall::new("/", cfg, Sh, false), p);
            let st = e.rollback(&id).context("rollback")?;
            println!("{}: {:?}. The pre-role boot environment is kept for at least 7 days; reboot to leave the claimed state.", st.id, st.phase);
            Ok(())
        }
    }
}

fn pick(p: &Probe, id: &Option<String>) -> Result<String> {
    if let Some(i) = id {
        return Ok(i.clone());
    }
    match state::find_active(&state_dir(p))? {
        Some(a) => Ok(a.id),
        None => bail!("no active role change (give an id)"),
    }
}

fn finish(r: Result<state::State, EngineError>, id: &str) -> Result<()> {
    match r {
        Ok(st) => {
            println!("{}: {:?}", st.id, st.phase);
            if st.reboot_needed {
                println!("Reboot when you are ready (the tool never reboots). Then: horcrux role resume {id}");
            }
            Ok(())
        }
        Err(e) => {
            eprintln!("{e}\nroll back with: horcrux role rollback {id}");
            std::process::exit(1);
        }
    }
}

fn migrate(cmd: &MigrateCommands) -> Result<()> {
    use horcrux_convert::migrate::{check, inventory::Inventory};
    match cmd {
        MigrateCommands::Check {
            json,
            opts,
            inventory,
            db,
            root,
        } => {
            let p = Probe::new(root);
            let cfg = config_from(opts, &p)?;
            let inv: Inventory = match inventory {
                Some(f) => serde_json::from_str(
                    &std::fs::read_to_string(f).with_context(|| f.display().to_string())?,
                )
                .context("inventory file")?,
                None => gather::from_db(&p, db, &gather::Runtimes::Host)
                    .map_err(|e| anyhow::anyhow!(e))?,
            };
            let r = check::run(&p, &inv, &cfg);
            if *json {
                print_json(&r)?;
            } else {
                print!("{}", check::render_text(&r));
            }
            if r.verdict == Verdict::NoGo {
                std::process::exit(2);
            }
            Ok(())
        }
        MigrateCommands::Start {
            label,
            keep_server,
            move_card,
            vlan,
            confirm_within,
            opts,
        } => {
            let p = Probe::real();
            let card = match move_card {
                Some(nic) => {
                    if *confirm_within < 60 {
                        bail!("--confirm-within under 60 s leaves no time to log in");
                    }
                    Some(horcrux_convert::migrate::adapter::CardRequest {
                        nic: nic.clone(),
                        vlan: *vlan,
                        confirm_secs: *confirm_within,
                    })
                }
                None => None,
            };
            let cfg = config_from(opts, &p)?;
            let (e, inv_choices) = {
                let db = gather::SqliteDb {
                    path: gather::DB_PATH.into(),
                    probe: Probe::real(),
                    runtimes: gather::Runtimes::Host,
                };
                let inv = db.inventory().map_err(|e| anyhow::anyhow!(e))?;
                let ch =
                    manifest::choices(&inv, label, keep_server).map_err(|e| anyhow::anyhow!(e))?;
                (
                    Migrate::new("/", Sh, db, ManifestOnly, inv, ch.clone(), cfg)
                        .with_card(card.clone()),
                    ch,
                )
            };
            let mut eng = Engine::new(state_dir(&p), e, p);
            let r = eng.plan()?;
            for c in &r.changes {
                println!("  {} {}: {}", c.kind, c.target, c.detail);
            }
            if r.verdict == Verdict::NoGo {
                eprintln!("NO-GO: nothing was changed. Run `horcrux role migrate check` for the reasons in plain words.");
                std::process::exit(2);
            }
            // the owner's choices are kept with the run: a resume after a power cut must not turn them into the defaults
            let dir = state::dir_for(&state_dir(&Probe::real()), &r.id);
            // atomic + fsync: a power cut right here (found by the old-install bench) must not leave an empty file
            state::write_atomic(
                &dir.join("choices.json"),
                &serde_json::to_vec_pretty(&inv_choices)?,
            )?;
            if let Some(c) = &card {
                state::write_atomic(&dir.join("card.json"), &serde_json::to_vec_pretty(c)?)?;
            }
            finish(eng.apply(&r.id), &r.id)
        }
        MigrateCommands::Resume { id } => {
            let p = Probe::real();
            let id = pick(&p, id)?;
            if goes_back(&p, &id) {
                let mut eng = back_engine();
                return finish(eng.resume(&id), &id);
            }
            let mut eng = migrate_engine(&id, true)?;
            finish(eng.resume(&id), &id)
        }
        MigrateCommands::Rollback { id } => {
            let p = Probe::real();
            let id = pick(&p, id)?;
            let st = if goes_back(&p, &id) {
                back_engine().rollback(&id)
            } else {
                migrate_engine(&id, false)?.rollback(&id)
            }
            .context("rollback")?;
            println!("{}: {:?}", st.id, st.phase);
            Ok(())
        }
        MigrateCommands::Back => {
            let p = Probe::real();
            let db = gather::SqliteDb {
                path: gather::DB_PATH.into(),
                probe: Probe::real(),
                runtimes: gather::Runtimes::Host,
            };
            let mut eng = Engine::new(state_dir(&p), Unmigrate::new("/", Sh, db, ManifestOnly), p);
            let r = eng.plan()?;
            for c in &r.changes {
                println!("  {} {}: {}", c.kind, c.target, c.detail);
            }
            if r.verdict == Verdict::NoGo {
                eprintln!("NO-GO: {}", r.blockers.join("; "));
                std::process::exit(2);
            }
            finish(eng.apply(&r.id), &r.id)
        }
        MigrateCommands::Status { json } => {
            let p = Probe::real();
            match manifest::load(&p) {
                None => {
                    if *json {
                        return print_json(&serde_json::json!({"phase": "none"}));
                    }
                    println!("This machine has not been migrated.");
                }
                Some(Err(e)) => bail!(e),
                Some(Ok(m)) => {
                    if *json {
                        return print_json(&m);
                    }
                    println!("migration {}: {}", m.id, m.phase);
                    for g in &m.guests {
                        println!(
                            "  {} ({}): {} {}{}",
                            g.name,
                            g.id,
                            g.becomes,
                            g.text,
                            if g.adopted { " [adopted]" } else { "" }
                        );
                    }
                }
            }
            Ok(())
        }
    }
}

type MigrateEngine = Engine<Migrate<Sh, gather::SqliteDb, ManifestOnly>>;
type BackEngine = Engine<Unmigrate<Sh, gather::SqliteDb, ManifestOnly>>;

fn goes_back(p: &Probe, id: &str) -> bool {
    state::load(&state_dir(p), id).is_ok_and(|s| s.to == "server")
}

fn back_engine() -> BackEngine {
    let p = Probe::real();
    let db = gather::SqliteDb {
        path: gather::DB_PATH.into(),
        probe: Probe::real(),
        runtimes: gather::Runtimes::Host,
    };
    Engine::new(state_dir(&p), Unmigrate::new("/", Sh, db, ManifestOnly), p)
}

fn migrate_engine(id: &str, need_choices: bool) -> Result<MigrateEngine> {
    let p = Probe::real();
    let db = gather::SqliteDb {
        path: gather::DB_PATH.into(),
        probe: Probe::real(),
        runtimes: gather::Runtimes::Host,
    };
    let inv = db.inventory().map_err(|e| anyhow::anyhow!(e))?;
    // the choices were saved with the run by `start`: a resume after a power cut must not turn them into the defaults
    let saved = state::dir_for(&state_dir(&p), id).join("choices.json");
    let ch: Vec<manifest::Choice> = match std::fs::read_to_string(&saved)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
    {
        Some(c) => c,
        // a rollback does not need them; a resume cannot go on without the owner's labels (never silently the defaults)
        None if !need_choices => vec![],
        None => bail!(
            "the labels you chose for run {id} were lost ({}): run `horcrux role migrate rollback {id}` and start again",
            saved.display()
        ),
    };
    let cfg = config_from(
        &RoleOpts {
            claim: vec!["net".into(), "usb".into(), "audio".into()],
            host_owned: vec![],
            accept_network_loss: false,
        },
        &p,
    )?;
    // the card request was saved with the run too: without it the resumed run would not know it has a stage left
    let card = std::fs::read_to_string(state::dir_for(&state_dir(&p), id).join("card.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    Ok(Engine::new(
        state_dir(&p),
        Migrate::new("/", Sh, db, ManifestOnly, inv, ch, cfg).with_card(card),
        p,
    ))
}

//! The conversion engine and the adapter interface (design section 12).
//!
//! Rollback contract, enforced here and not left to adapters:
//! * every stage writes a `running` marker BEFORE it runs and `done` after, so a crash is visible in state.json;
//! * a failed or aborted run always has `rollback` available until `done`;
//! * stages are re-runnable (idempotent): `resume` re-runs a stage left `running`;
//! * rollback runs the inverse of every stage that is `running`, `done` or `failed`, newest first, and can be repeated;
//! * the engine never reboots: it stops at `awaiting-reboot` and records `reboot_needed`;
//! * only one conversion may be active per host;
//! * nothing deletes the old boot environment for seven days ([`crate::state::be_deletable`]).

use crate::plan::{self, Change, Report, Verdict};
use crate::preflight::Check;
use crate::probe::Probe;
use crate::state::{self, Phase, StageRec, StageStatus, State};
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("verdict is NO-GO: {0}")]
    NoGo(String),
    #[error(
        "the machine changed since the dry-run (inputs hash {saved} != {now}); run plan again"
    )]
    Stale { saved: String, now: String },
    #[error("conversion {0} is already active on this host; finish or roll it back first")]
    Busy(String),
    #[error("stage {stage} failed: {msg}")]
    Stage { stage: String, msg: String },
    #[error(
        "rollback of stage {stage} failed: {msg} (state stays rolling-back; run rollback again)"
    )]
    RollbackFailed { stage: String, msg: String },
    #[error("not available in phase {0:?}")]
    NotAvailable(Phase),
}

/// What an adapter may touch while a stage runs: the state (to record BE names and device claims).
pub struct StageCtx<'a> {
    pub state: &'a mut State,
}

/// Per-target adapter. M0 ships none that mutates a host.
pub trait Adapter {
    fn product(&self) -> &str;
    fn from(&self) -> &str;
    fn to(&self) -> &str;
    /// Read-only checks (usually a selection from `horcrux_convert::preflight`).
    fn preflight(&self, probe: &Probe) -> Vec<Check>;
    /// The exact change list for the dry-run (`describe_changes`).
    fn plan(&self, checks: &[Check]) -> Vec<Change>;
    fn downtime(&self) -> Vec<String> {
        vec![]
    }
    /// ZFS boot environment `pre-convert-<ts>` plus the other snapshots; record names in `ctx.state.be_names`.
    fn snapshot(&mut self, ctx: &mut StageCtx) -> Result<(), String>;
    /// Stage packages into a NEW boot environment, never into the running root.
    fn stage(&mut self, ctx: &mut StageCtx) -> Result<(), String>;
    /// Names of the apply stages, in order. Every stage must be idempotent.
    fn apply_stages(&self) -> Vec<String>;
    fn apply(&mut self, stage: &str, ctx: &mut StageCtx) -> Result<(), String>;
    /// Apply stage after which a reboot is required (the engine stops there with `awaiting-reboot`).
    fn reboot_after(&self) -> Option<String> {
        None
    }
    fn verify(&mut self, ctx: &mut StageCtx) -> Result<(), String>;
    /// Inverse of `stage` ("snapshot", "stage", or an apply stage name). Must tolerate a stage that only half ran.
    fn rollback(&mut self, stage: &str, ctx: &mut StageCtx) -> Result<(), String>;
}

pub struct Engine<A: Adapter> {
    pub base: PathBuf,
    pub adapter: A,
    pub probe: Probe,
}

fn new_id(product: &str) -> String {
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    format!(
        "{product}-{}-{:x}-{}",
        state::now(),
        // temp-name-ok: a job key: the counter makes it unique inside the process, the process id and second separate processes; the state dir is the engine's own
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

impl<A: Adapter> Engine<A> {
    pub fn new(base: impl Into<PathBuf>, adapter: A, probe: Probe) -> Self {
        Engine {
            base: base.into(),
            adapter,
            probe,
        }
    }

    fn stage_names(&self) -> Vec<String> {
        let mut v = vec!["snapshot".to_string(), "stage".to_string()];
        v.extend(self.adapter.apply_stages());
        v.push("verify".to_string());
        v
    }

    /// preflight + plan: saves the dry-run report and a `planned` state. Read-only on the host.
    pub fn plan(&self) -> Result<Report, EngineError> {
        let checks = self.adapter.preflight(&self.probe);
        let verdict = plan::verdict_of(&checks);
        let changes = self.adapter.plan(&checks);
        let id = new_id(self.adapter.product());
        let blockers = checks
            .iter()
            .filter(|c| c.status == crate::preflight::Status::Block)
            .map(|c| format!("{}: {}", c.id, c.evidence))
            .collect();
        let hash = plan::inputs_hash(&checks);
        let report = Report {
            schema_version: state::SCHEMA_VERSION,
            id: id.clone(),
            product: self.adapter.product().into(),
            from: self.adapter.from().into(),
            to: self.adapter.to().into(),
            host: self.probe.hostname(),
            created: state::now(),
            verdict,
            blockers,
            checks,
            changes,
            downtime: self.adapter.downtime(),
            reboots_needed: self.adapter.reboot_after().is_some() as u32,
            rollback:
                "boot environment pre-convert-<ts> (pinned); `rollback` is available until done"
                    .into(),
            inputs_hash: hash.clone(),
        };
        plan::save(&self.base, &report)?;
        let st = State {
            schema_version: state::SCHEMA_VERSION,
            id,
            product: report.product.clone(),
            from: report.from.clone(),
            to: report.to.clone(),
            host: report.host.clone(),
            inputs_hash: hash,
            phase: Phase::Planned,
            stages: self
                .stage_names()
                .into_iter()
                .map(|name| StageRec {
                    name,
                    status: StageStatus::Pending,
                    ts: 0,
                })
                .collect(),
            be_names: vec![],
            claims: vec![],
            reboot_needed: false,
            created: report.created,
            updated: report.created,
            error: None,
        };
        state::save(&self.base, &st)?;
        Ok(report)
    }

    /// Start the conversion saved under `id`. Refuses NO-GO, a stale plan and a second active conversion.
    pub fn apply(&mut self, id: &str) -> Result<State, EngineError> {
        let report = plan::load(&self.base, id)?;
        if report.verdict == Verdict::NoGo {
            return Err(EngineError::NoGo(report.blockers.join("; ")));
        }
        if let Some(a) = state::find_active(&self.base)? {
            return Err(EngineError::Busy(a.id));
        }
        let now = plan::inputs_hash(&self.adapter.preflight(&self.probe));
        if now != report.inputs_hash {
            return Err(EngineError::Stale {
                saved: report.inputs_hash,
                now,
            });
        }
        let st = state::load(&self.base, id)?;
        if st.phase != Phase::Planned {
            return Err(EngineError::NotAvailable(st.phase));
        }
        self.run(st)
    }

    /// Continue after `awaiting-reboot` (the owner approved and did the reboot) or after a crash / failed stage.
    pub fn resume(&mut self, id: &str) -> Result<State, EngineError> {
        let st = state::load(&self.base, id)?;
        match st.phase {
            Phase::Planned | Phase::Done | Phase::RolledBack | Phase::RollingBack => {
                Err(EngineError::NotAvailable(st.phase))
            }
            _ => self.run(st),
        }
    }

    fn set_stage(
        &self,
        st: &mut State,
        name: &str,
        status: StageStatus,
    ) -> Result<(), EngineError> {
        let now = state::now();
        if let Some(s) = st.stage_mut(name) {
            s.status = status;
            s.ts = now;
        }
        st.updated = now;
        state::save(&self.base, st)?;
        Ok(())
    }

    /// Test hook for power-cut tests in a real (nested) machine: with `HX_CONVERT_PAUSE=before:<stage>` or `after:<stage>` the
    /// engine writes `paused-<when>-<stage>` into the run's state directory and then waits, so a test can kill the machine at that
    /// exact point. Inert when the variable is not set.
    fn pause_hook(&self, st: &State, when: &str, stage: &str) {
        if std::env::var("HX_CONVERT_PAUSE").ok().as_deref() == Some(&format!("{when}:{stage}")) {
            let _ = std::fs::write(
                state::dir_for(&self.base, &st.id).join(format!("paused-{when}-{stage}")),
                "",
            );
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
    }

    fn run(&mut self, mut st: State) -> Result<State, EngineError> {
        let reboot_after = self.adapter.reboot_after();
        let was_awaiting = st.phase == Phase::AwaitingReboot;
        st.reboot_needed = false;
        st.error = None;
        let names = self.stage_names();
        for name in names {
            let cur = st
                .stages
                .iter()
                .find(|s| s.name == name)
                .map(|s| s.status)
                .unwrap_or(StageStatus::Pending);
            if cur == StageStatus::Done {
                continue;
            }
            st.phase = match name.as_str() {
                "snapshot" => Phase::Snapshot,
                "stage" => Phase::Stage,
                "verify" => Phase::Verify,
                _ => Phase::Apply,
            };
            self.set_stage(&mut st, &name, StageStatus::Running)?;
            self.pause_hook(&st, "before", &name);
            let r = {
                let mut ctx = StageCtx { state: &mut st };
                match name.as_str() {
                    "snapshot" => self.adapter.snapshot(&mut ctx),
                    "stage" => self.adapter.stage(&mut ctx),
                    "verify" => self.adapter.verify(&mut ctx),
                    n => self.adapter.apply(n, &mut ctx),
                }
            };
            if let Err(msg) = r {
                self.set_stage(&mut st, &name, StageStatus::Failed)?;
                st.phase = Phase::Failed;
                st.error = Some(msg.clone());
                state::save(&self.base, &st)?;
                return Err(EngineError::Stage { stage: name, msg });
            }
            self.set_stage(&mut st, &name, StageStatus::Done)?;
            self.pause_hook(&st, "after", &name);
            if reboot_after.as_deref() == Some(name.as_str()) && !was_awaiting {
                st.phase = Phase::AwaitingReboot;
                st.reboot_needed = true;
                state::save(&self.base, &st)?;
                return Ok(st);
            }
        }
        st.phase = Phase::Done;
        st.updated = state::now();
        state::save(&self.base, &st)?;
        Ok(st)
    }

    /// Inverse of every stage that ran (or may have), newest first. Repeatable. Not available before anything ran or after `done`.
    pub fn rollback(&mut self, id: &str) -> Result<State, EngineError> {
        let mut st = state::load(&self.base, id)?;
        if !st.phase.rollback_available() {
            return Err(EngineError::NotAvailable(st.phase));
        }
        st.phase = Phase::RollingBack;
        state::save(&self.base, &st)?;
        let todo: Vec<String> = st
            .stages
            .iter()
            .rev()
            .filter(|s| {
                matches!(
                    s.status,
                    StageStatus::Running | StageStatus::Done | StageStatus::Failed
                )
            })
            .map(|s| s.name.clone())
            .collect();
        for name in todo {
            let r = {
                let mut ctx = StageCtx { state: &mut st };
                self.adapter.rollback(&name, &mut ctx)
            };
            if let Err(msg) = r {
                st.error = Some(msg.clone());
                state::save(&self.base, &st)?;
                return Err(EngineError::RollbackFailed { stage: name, msg });
            }
            self.set_stage(&mut st, &name, StageStatus::RolledBack)?;
        }
        st.phase = Phase::RolledBack;
        st.reboot_needed = false;
        st.updated = state::now();
        state::save(&self.base, &st)?;
        Ok(st)
    }
}

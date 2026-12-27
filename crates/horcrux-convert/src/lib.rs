//! Shared conversion framework (docs/design/occlumency-and-patronus-vm.md, sections 11 and 12).
//!
//! One engine, per-target adapters, one contract:
//!
//! ```text
//! phases: preflight -> plan (dry-run, saved) -> snapshot (BE) -> stage -> apply -> awaiting-reboot -> verify -> done | rollback
//! ```
//!
//! * [`preflight`]: small read-only checks returning `{id, status, evidence, fix_hint}`, run against a [`probe::Probe`]
//!   (the real `/` or a synthetic root directory, which is how the golden tests work).
//! * [`plan`]: the dry-run report (verdict GO / GO-WITH-WARNINGS / NO-GO, exact change list, input hash).
//! * [`state`]: `/var/lib/<product>/convert/<id>/state.json`, written atomically.
//! * [`engine`]: the [`engine::Adapter`] trait and the [`engine::Engine`] that enforces the rollback contract:
//!   a failed or aborted run always has `rollback` available until `done`, the tool never reboots, and nothing
//!   deletes the old boot environment for seven days.
//!
//! M0 ships no mutating adapter: the only adapters that exist are test doubles.

pub mod engine;
pub mod migrate;
pub mod occlumency;
pub mod plan;
pub mod preflight;
pub mod probe;
pub mod role;
pub mod state;

pub use engine::{Adapter, Engine, EngineError, StageCtx};
pub use plan::{Change, Report, Verdict};
pub use preflight::{Check, Status};
pub use state::{Phase, StageStatus, State};

//! The rules gate: a domain never starts before the rules that govern it are in the kernel.
//!
//! The policy engine lives in another crate (it needs nftables, vsock and the broker; this crate must not depend on it).
//! The API process installs a [`RulesGate`] at start-up and [`before_start`] asks it before QEMU is launched:
//!
//! * the gate loads (or finds loaded) the rules that cover this domain's port, and says whether the domain needs a vsock
//!   device for the services between domains (only a domain that a rule lets send a request gets one);
//! * if the gate says no, or fails, the start is refused with 409 and nothing runs ("default deny when in doubt");
//! * on a host that does not use policy at all (`required() == false`: no Occlumency role, no active policy) the gate
//!   is skipped and nothing changes for the domains lane as it landed.
use horcrux_common::domain::Domain;
use horcrux_common::{Error, Result};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the rules engine decided for one start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StartPlan {
    /// The vsock CID of the domain when it needs the device (a rule lets it make a request), else `None`.
    pub vsock_cid: Option<u32>,
}

pub trait RulesGate: Send + Sync {
    /// Does this host use policy (role on, or a policy was ever activated)? Evaluated at every start, because the
    /// owner can change the role. In doubt (role file unreadable) the answer is `true`.
    fn required(&self) -> bool;
    /// Load the rules for `d` (and everything else that is current) and return the plan, or why not.
    fn before_start<'a>(
        &'a self,
        d: &'a Domain,
    ) -> BoxFut<'a, std::result::Result<StartPlan, String>>;
}

static GATE: OnceLock<Arc<dyn RulesGate>> = OnceLock::new();

/// Installed once, by the API process.
pub fn install(g: Arc<dyn RulesGate>) {
    let _ = GATE.set(g);
}

pub fn installed() -> bool {
    GATE.get().is_some()
}

/// Called by `Service::start` after the label check and before QEMU.
pub async fn before_start(d: &Domain) -> Result<StartPlan> {
    let Some(g) = GATE.get() else {
        // No engine in this process (library use, tools): nothing to ask.
        return Ok(StartPlan::default());
    };
    if !g.required() {
        return Ok(StartPlan::default());
    }
    g.before_start(d).await.map_err(|why| {
        Error::Conflict(format!(
            "domain {}: its rules are not active, so it is not started ({why})",
            d.name
        ))
    })
}

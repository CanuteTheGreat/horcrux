//! The operations. `execute` is the only entry point: it takes a parsed [`Request`] and answers with a [`Reply`]; every refusal is a
//! reply, never a panic. The same code runs in the daemon (checks on, caller by socket credentials) and in-process in a root API
//! (`Ctx::direct`, checks off: today's behaviour, same code path).
pub mod net;
pub mod tap;
pub mod vm;

use crate::policy::Policy;
use crate::proto::{Code, Op, Reply, Request};
use std::sync::Mutex;

pub struct OpError {
    pub code: Code,
    pub msg: String,
}

impl OpError {
    pub fn refused(m: impl Into<String>) -> Self {
        OpError {
            code: Code::Refused,
            msg: m.into(),
        }
    }
    pub fn failed(m: impl Into<String>) -> Self {
        OpError {
            code: Code::Failed,
            msg: m.into(),
        }
    }
    pub fn needs_root(m: impl Into<String>) -> Self {
        OpError {
            code: Code::NeedsRoot,
            msg: m.into(),
        }
    }
}

pub type OpResult = Result<serde_json::Value, OpError>;

pub struct Ctx {
    pub policy: Policy,
    /// Check requests against the policy (daemon). Off in the in-process mode of a root API.
    pub enforce: bool,
    pub net: tap::TapEnv,
    /// A frame must arrive in full within this time (tests shorten it).
    pub frame_timeout: std::time::Duration,
    /// Operations on one VM never run at the same time (a launch racing a stop or a release).
    locks: Mutex<std::collections::HashMap<String, std::sync::Arc<Mutex<()>>>>,
}

impl Ctx {
    pub fn new(policy: Policy) -> Ctx {
        Ctx {
            policy,
            enforce: true,
            net: tap::TapEnv::system(),
            frame_timeout: crate::server::FRAME_TIMEOUT,
            locks: Mutex::new(Default::default()),
        }
    }
    /// A root API that calls the operations itself: its own node defaults, no policy check.
    pub fn direct() -> Ctx {
        Ctx {
            enforce: false,
            ..Ctx::new(Policy::builtin())
        }
    }
    fn vm_lock(&self, vm: &str) -> std::sync::Arc<Mutex<()>> {
        let mut m = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        m.entry(vm.to_string()).or_default().clone()
    }
}

pub fn execute(ctx: &Ctx, req: Request) -> Reply {
    let id = req.id;
    let name = req.call.name();
    let lock = req.call.vm().map(|v| ctx.vm_lock(v.as_str()));
    let _guard = lock
        .as_ref()
        .map(|l| l.lock().unwrap_or_else(|e| e.into_inner()));
    let r = match &req.call {
        Op::Ping {} => Ok(serde_json::json!({"pong": true, "enforce": ctx.enforce})),
        Op::VmLaunch {
            vm_id,
            binary,
            args,
        } => vm::launch(ctx, vm_id, binary, args),
        Op::VmStop {
            vm_id,
            term_grace_ms,
            kill_grace_ms,
        } => vm::stop(ctx, vm_id, *term_grace_ms, *kill_grace_ms),
        Op::VmRelease { vm_id } => vm::release(ctx, vm_id),
        Op::VmForget { vm_id } => vm::forget(ctx, vm_id),
        Op::VmGrant {
            vm_id,
            path,
            access,
        } => vm::grant(ctx, vm_id, path, *access),
        Op::VmGrantViaSocket { qmp, path, access } => vm::grant_via_socket(ctx, qmp, path, *access),
        Op::VmGrantUsb {
            vm_id,
            vendor,
            product,
        } => vm::grant_usb(ctx, vm_id, *vendor, *product),
        Op::TapCreate {
            vm_id,
            index,
            bridge,
            vlan,
            rate_mbps,
        } => tap::create(ctx, vm_id, *index, bridge, *vlan, *rate_mbps),
        Op::TapRemoveAll { vm_id } => tap::remove_all(ctx, vm_id),
        Op::BridgeCreate {
            name,
            vlan_filtering,
        } => net::bridge_create(ctx, name, *vlan_filtering),
        Op::LinkDelete { name } => net::link_delete(ctx, name),
        Op::LinkSetState { name, up } => net::link_set_state(ctx, name, *up),
        Op::BridgePortAdd { bridge, port } => net::bridge_port_add(ctx, bridge, port),
        Op::BridgePortRemove { port } => net::bridge_port_remove(ctx, port),
        Op::BridgeVlanFiltering { bridge, on } => net::bridge_vlan_filtering(ctx, bridge, *on),
        Op::VlanCreate { parent, id, name } => net::vlan_create(ctx, parent, *id, name),
        Op::RouteDefaultSet { via, dev } => net::route_default_set(ctx, via, dev),
        Op::Nft { cmd } => net::nft(ctx, cmd),
        Op::NftRuleset { script, check_only } => net::nft_ruleset(ctx, script, *check_only),
        Op::ModuleLoad { name } => net::module_load(ctx, name),
    };
    match r {
        Ok(data) => {
            tracing::info!(op = name, "ok");
            Reply::ok(id, data)
        }
        Err(e) => {
            tracing::warn!(op = name, code = ?e.code, "{}", e.msg);
            Reply::err(id, e.code, e.msg)
        }
    }
}

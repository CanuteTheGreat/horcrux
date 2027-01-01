//! Container engine operations: the helper owns the engine's socket and answers typed calls.
//!
//! Why the helper and not the API account: the socket of Docker, of Podman's root service, of Incus and of LXD is root. Whoever can
//! create a container through it can mount `/` or make the container privileged. So the API account never gets the socket (no
//! `docker` or `incus-admin` group); it asks for these calls, and they cannot express what makes a container dangerous:
//!
//! * the wire types have no field for `privileged`, host namespaces, devices, capabilities, security options, `volumes_from`,
//!   entry points or free labels (a request that carries one does not parse);
//! * a host directory may be mounted only when it resolves (symlinks included) below one of the policy's `engine.bind_roots`, and
//!   is not a socket;
//! * every call on an existing container needs the mark `horcrux.managed=1` (Docker, Podman: label; Incus, LXD: config key
//!   `user.horcrux.managed`); the helper puts it on everything it creates. Containers made by older versions carry only
//!   `horcrux.id`, which counts when `engine.legacy_label` is on (the default);
//! * before a start or an exec the helper reads the container's stored configuration and refuses it when it is privileged, shares
//!   a host namespace, has devices, added capabilities, a disabled seccomp/AppArmor profile or a bind mount outside the roots
//!   (a container somebody made by hand and labelled is refused, a swapped directory is found at the start);
//! * networks and volumes are changed only when they carry the mark too.
//!
//! With a root API (`Ctx::direct`, `enforce` off) none of the policy checks run, as for every other operation: the call is then the
//! same request the command line client would have sent.
mod http;
mod lxd;
mod oci;

use super::{Ctx, OpError, OpResult};
use crate::proto::{EngineCall, EngineKind};
use horcrux_common::runtime_socket::{socket_candidates, Engine};
use std::path::PathBuf;

pub fn run(ctx: &Ctx, kind: EngineKind, call: &EngineCall) -> OpResult {
    validate(call)?;
    let sock = socket(ctx, kind)?;
    let api = http::Api::new(sock, kind);
    if kind.is_oci() {
        oci::run(ctx, &api, kind, call)
    } else {
        lxd::run(ctx, &api, kind, call)
    }
}

/// Values the types cannot check on their own.
fn validate(call: &EngineCall) -> Result<(), OpError> {
    let bad = |e: crate::proto::ProtoError| OpError::refused(e.to_string());
    match call {
        EngineCall::Create { spec } => spec.check().map_err(bad),
        EngineCall::NetworkCreate { spec } => spec.check().map_err(bad),
        EngineCall::Stop {
            timeout_secs: Some(t),
            ..
        }
        | EngineCall::Restart {
            timeout_secs: Some(t),
            ..
        } if *t > 600 => Err(OpError::refused("timeout above 600 seconds")),
        EngineCall::Exec {
            argv, timeout_secs, ..
        } => {
            if argv.is_empty() || argv.len() > crate::proto::MAX_CMD_ARGS {
                return Err(OpError::refused("exec needs 1 to 128 arguments"));
            }
            if timeout_secs.is_some_and(|t| t == 0 || t > 600) {
                return Err(OpError::refused("exec timeout out of range"));
            }
            Ok(())
        }
        EngineCall::Logs { tail, .. } if tail.is_some_and(|t| t > 5000) => {
            Err(OpError::refused("log tail above 5000 lines"))
        }
        EngineCall::NetworkConnect { aliases, .. } if aliases.len() > crate::proto::MAX_ALIASES => {
            Err(OpError::refused("too many aliases"))
        }
        _ => Ok(()),
    }
}

fn socket(ctx: &Ctx, kind: EngineKind) -> Result<PathBuf, OpError> {
    use std::os::unix::fs::FileTypeExt;
    let e = &ctx.policy.engine;
    let (over, eng) = match kind {
        EngineKind::Docker => (&e.docker_socket, Engine::Docker),
        EngineKind::Podman => (&e.podman_socket, Engine::Podman),
        EngineKind::Incus => (&e.incus_socket, Engine::Incus),
        EngineKind::Lxd => (&e.lxd_socket, Engine::Lxd),
    };
    // the helper's own environment (root-owned unit), never the caller's
    let cands = match over {
        Some(p) => vec![p.clone()],
        None => socket_candidates(eng, &|k| std::env::var(k).ok(), 0),
    };
    cands
        .into_iter()
        .find(|p| std::fs::metadata(p).is_ok_and(|m| m.file_type().is_socket()))
        .ok_or_else(|| OpError::failed(format!("no {} socket on this host", kind.name())))
}

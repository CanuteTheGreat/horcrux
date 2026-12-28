//! `/api/occlumency/attestation` and `/api/occlumency/measured`: the attestation page's data (docs/OCCLUMENCY-MEASURED.md).
//!
//! Read-only apart from `verify`, which only checks a bundle and touches nothing. The sealed unlock itself (enable, unlock, reseal) is `horcrux measured` on the
//! host console as root: it handles the disk key, so it is deliberately not reachable over HTTP.
//! The quote needs the TPM's resource-managed device (`/dev/tpmrm0`, group `tss`): an API running as an unprivileged account must be in that group. Asking for a
//! quote needs no secret (the attestation key has no auth value) and changes nothing in the TPM.
//! RBAC: `/api/occlumency/*` = Sys.Audit to read, Sys.Modify for POST (privileges.rs).
use crate::error::ApiError;
use crate::AppState;
use axum::extract::Query;
use axum::routing::{get, post};
use axum::{Json, Router};
use horcrux_measured::runner::Real;
use horcrux_measured::{attest, seal, state, tpm};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/occlumency/measured", get(measured))
        .route("/api/occlumency/attestation", get(attestation))
        .route("/api/occlumency/attestation/bundle", get(bundle))
        .route("/api/occlumency/attestation/verify", post(verify))
}

fn no_tpm() -> ApiError {
    ApiError::NotAvailable {
        reason: "no_tpm",
        message:
            "this machine has no TPM 2.0 (no /dev/tpmrm0), so there is nothing to measure or attest"
                .into(),
        hint: "measured boot needs a TPM 2.0; see docs/OCCLUMENCY-MEASURED.md".into(),
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, horcrux_measured::Error> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .map_err(|e| ApiError::Internal(e.to_string()))
}

/// the state of the sealed unlock (cheap: no TPM call unless `?check=1`)
async fn measured(
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let check = q.get("check").map(|v| v == "1").unwrap_or(false);
    let s = blocking(move || seal::status(&Real, &state::dir(), check)).await?;
    Ok(Json(
        serde_json::to_value(s).map_err(|e| ApiError::Internal(e.to_string()))?,
    ))
}

/// a fresh quote verified here against the key pinned at enrolment and compared with the baseline
async fn attestation() -> Result<Json<Value>, ApiError> {
    if !tpm::present() {
        return Err(no_tpm());
    }
    let (rep, enrolled) = blocking(|| {
        let st = state::load(&state::dir())?;
        let (_, rep) = attest::quote_now(&Real, st.as_ref(), false)?;
        Ok((rep, st.map(|s| s.enabled).unwrap_or(false)))
    })
    .await?;
    let mut v = serde_json::to_value(rep).map_err(|e| ApiError::Internal(e.to_string()))?;
    v["enrolled"] = json!(enrolled);
    Ok(Json(v))
}

#[derive(Deserialize)]
struct BundleQ {
    nonce: String,
}

/// the signed bundle for a REMOTE verifier: it chooses the nonce (16 to 64 bytes of hex), so a recorded bundle cannot be replayed
async fn bundle(Query(q): Query<BundleQ>) -> Result<Json<Value>, ApiError> {
    if !tpm::present() {
        return Err(no_tpm());
    }
    let n = hex::decode(&q.nonce).map_err(|_| ApiError::BadRequest("nonce must be hex".into()))?;
    if !(16..=64).contains(&n.len()) {
        return Err(ApiError::BadRequest(
            "nonce must be 16 to 64 bytes (32 to 128 hex digits)".into(),
        ));
    }
    let b = blocking(move || {
        let t = tpm::Tpm::new(&Real)?;
        attest::collect(&t, &n, true)
    })
    .await?;
    Ok(Json(
        serde_json::to_value(b).map_err(|e| ApiError::Internal(e.to_string()))?,
    ))
}

#[derive(Deserialize)]
struct VerifyReq {
    bundle: attest::Bundle,
    nonce: String,
    /// compare against the key and baseline recorded on THIS host (default), or only check the signature
    #[serde(default = "yes")]
    use_local_baseline: bool,
}

fn yes() -> bool {
    true
}

async fn verify(Json(r): Json<VerifyReq>) -> Result<Json<Value>, ApiError> {
    let rep = blocking(move || {
        let st = if r.use_local_baseline {
            state::load(&state::dir())?
        } else {
            None
        };
        Ok(attest::report(&r.bundle, &r.nonce, st.as_ref()))
    })
    .await?;
    Ok(Json(
        serde_json::to_value(rep).map_err(|e| ApiError::Internal(e.to_string()))?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use horcrux_measured::pcr::Secureboot;
    use horcrux_measured::quote::testutil::Ak;
    use std::collections::BTreeMap;

    fn bundle(nonce: &[u8]) -> attest::Bundle {
        let ak = Ak::new();
        let pcrs: BTreeMap<u8, String> = [(7u8, "22".repeat(32)), (9, "33".repeat(32))]
            .into_iter()
            .collect();
        let (m, s) = ak.quote(nonce, &pcrs);
        let b64 = base64::engine::general_purpose::STANDARD;
        attest::Bundle {
            schema_version: 1,
            nonce: hex::encode(nonce),
            ak_pub: hex::encode(ak.point()),
            message: b64.encode(m),
            signature: b64.encode(s),
            pcrs: pcrs
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            secureboot: Secureboot::default(),
            collected_at: 1,
            kernel: "6.12".into(),
            cmdline: String::new(),
            event_log: None,
        }
    }

    #[tokio::test]
    async fn verify_accepts_a_good_bundle_and_refuses_every_tamper() {
        let n = b"0123456789abcdef";
        let ok = verify(Json(VerifyReq {
            bundle: bundle(n),
            nonce: hex::encode(n),
            use_local_baseline: false,
        }))
        .await
        .unwrap()
        .0;
        assert_eq!(ok["verified"], true);
        assert_eq!(ok["verdict"], "no-baseline");
        let other_nonce = verify(Json(VerifyReq {
            bundle: bundle(n),
            nonce: hex::encode(b"fedcba9876543210"),
            use_local_baseline: false,
        }))
        .await
        .unwrap()
        .0;
        assert_eq!(other_nonce["verdict"], "failed");
        let mut t = bundle(n);
        t.pcrs.insert("7".into(), "00".repeat(32));
        let tampered = verify(Json(VerifyReq {
            bundle: t,
            nonce: hex::encode(n),
            use_local_baseline: false,
        }))
        .await
        .unwrap()
        .0;
        assert_eq!(tampered["verified"], false);
        assert!(tampered["headline"].as_str().unwrap().contains("digest"));
        assert!(
            !tampered["does_not_prove"].as_array().unwrap().is_empty(),
            "the limits are always stated"
        );
    }

    #[tokio::test]
    async fn a_host_without_a_tpm_answers_with_the_reason_not_an_error() {
        if tpm::present() {
            return; // a CI host that really has one: nothing to assert here
        }
        match attestation().await {
            Err(ApiError::NotAvailable { reason, .. }) => assert_eq!(reason, "no_tpm"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            bundle_route("00".repeat(16)).await,
            Err(ApiError::NotAvailable { .. })
        ));
    }

    async fn bundle_route(nonce: String) -> Result<Json<Value>, ApiError> {
        super::bundle(Query(BundleQ { nonce })).await
    }

    #[tokio::test]
    async fn the_nonce_for_a_remote_verifier_is_checked_before_the_tpm_is_touched() {
        if !tpm::present() {
            return; // without a TPM the no_tpm answer comes first
        }
        assert!(matches!(
            bundle_route("zz".into()).await,
            Err(ApiError::BadRequest(_))
        ));
        assert!(matches!(
            bundle_route("00".repeat(8)).await,
            Err(ApiError::BadRequest(_))
        ));
        assert!(matches!(
            bundle_route("00".repeat(65)).await,
            Err(ApiError::BadRequest(_))
        ));
    }

    #[tokio::test]
    async fn measured_status_on_a_host_that_did_not_opt_in_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        std::env::set_var("HORCRUX_MEASURED_DIR", d.path());
        let v = measured(Query(Default::default())).await.unwrap().0;
        assert_eq!(v["enabled"], false);
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
    }
}

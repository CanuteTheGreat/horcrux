//! The one place the policy engine learns which domains exist: the domains component's own signed records.
//!
//! There is no second list. The API, the root-only local socket (used by `horcrux policy ...`), the start gate and the
//! watchdog all call [`policy_views`], which reads the domain records and the VMs behind them at that moment.
//! Rules of the road:
//! * a record whose signature does not verify is left out: its port is then unknown to the ruleset and dropped (fail closed);
//! * the NIC comes from the VM's stored config, and only when it is the single NIC on the zone's bridge that the record says;
//!   anything else gives the domain no known port (dropped), never a guessed one;
//! * the MAC is the one the HOST stored at create time (a guest cannot change it);
//! * `vsock_cid` is the signed CID; whether the domain really HAS the device is decided at start (the gate).
use crate::db::config_store::ConfigStore;
use crate::domain;
use crate::AppState;
use horcrux_common::domain::Domain;
use horcrux_policy::{DomainView, TapView};
use std::sync::Arc;

/// Domains as the policy engine sees them (without the network VM). Empty on a host with no domain.
pub async fn policy_views(state: &Arc<AppState>) -> Result<Vec<DomainView>, String> {
    let store = ConfigStore::new(&state.database);
    let all = domain::list(&store).await.map_err(|e| e.to_string())?;
    if all.is_empty() {
        return Ok(vec![]);
    }
    // read the key, never create one here: a missing key must not turn into a fresh one that "verifies" nothing
    let key = match domain::key() {
        Some(k) => k,
        None => {
            return Err("the domain key is not loaded, so no domain record can be verified".into());
        }
    };
    let mut out = Vec::with_capacity(all.len());
    for d in all {
        if !key.verify(&d) {
            tracing::warn!(
                "occlumency: domain {} has an unverified record; it is left out of the rules (its port is dropped)",
                d.id
            );
            continue;
        }
        let taps = match state.vm_manager.get_vm(&d.vm_id).await {
            Ok(vm) => taps_of(&d, &vm.hardware.nets),
            Err(_) => vec![],
        };
        out.push(DomainView {
            id: d.name.clone(),
            label: d.label.trust.as_str().to_string(),
            taps,
            vsock_cid: Some(d.vsock_cid),
            is_netvm: false,
            vm_id: Some(d.vm_id.clone()),
        });
    }
    Ok(out)
}

/// The port(s) the domain's QEMU will have. A domain without a network has none; a domain whose VM config does not match its
/// record (not exactly one NIC on its zone's bridge, no MAC) gets none either and so no connectivity.
pub fn taps_of(d: &Domain, nets: &[horcrux_common::VmNic]) -> Vec<TapView> {
    let Some(bridge) = d.bridge() else {
        return vec![];
    };
    match nets {
        [n] if n.bridge == bridge && n.attach.is_bridge() => match &n.mac {
            Some(mac) => vec![TapView {
                ifname: horcrux_common::vm_tap_name(&d.vm_id, 0),
                mac: mac.clone(),
                ipv4: None,
                bridge,
            }],
            None => vec![],
        },
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_common::domain::Class;

    fn dom(class: Class, zone: &str) -> Domain {
        Domain {
            id: "dom0123456789".into(),
            name: "work".into(),
            class,
            label: class.default_label(),
            zone: zone.into(),
            template: "t".into(),
            template_version: 1,
            disposable: false,
            vm_id: "dom0123456789".into(),
            memory_mb: 512,
            cpus: 1,
            vsock_cid: 1000,
            created_at: 0,
            home_encryption: Default::default(),
            sig: String::new(),
        }
    }
    fn nic(bridge: &str, mac: Option<&str>) -> horcrux_common::VmNic {
        serde_json::from_value(serde_json::json!({"bridge": bridge, "mac": mac})).unwrap()
    }

    #[test]
    fn a_port_exists_only_for_the_one_nic_the_record_describes() {
        let d = dom(Class::Work, "work");
        let t = taps_of(&d, &[nic("hxz-work", Some("52:54:00:aa:bb:cc"))]);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].ifname, horcrux_common::vm_tap_name("dom0123456789", 0));
        assert_eq!(t[0].bridge, "hxz-work");
        // wrong bridge, two NICs, no MAC, no NIC: no known port (dropped by the fail-closed rule)
        assert!(taps_of(&d, &[nic("vmbr0", Some("52:54:00:aa:bb:cc"))]).is_empty());
        assert!(taps_of(
            &d,
            &[
                nic("hxz-work", Some("52:54:00:aa:bb:cc")),
                nic("hxz-work", Some("52:54:00:aa:bb:cd"))
            ]
        )
        .is_empty());
        assert!(taps_of(&d, &[nic("hxz-work", None)]).is_empty());
        assert!(taps_of(&d, &[]).is_empty());
        // a vault has no port whatever its VM says
        assert!(taps_of(
            &dom(Class::Vault, "none"),
            &[nic("hxz-none", Some("52:54:00:aa:bb:cc"))]
        )
        .is_empty());
    }
}

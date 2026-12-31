//! Lab client of the round-3 operations (run by `horcrux-api/tests/helper_rest3_init_e2e.sh` in a disposable init container).
//!
//!   `deny`    no service on the node policy: every boot verb and every service by name is refused
//!   `allow`   `corosync` is listed: its boot verbs work, a service by name is still refused by the daemon, `pacemaker` is refused
//!   `direct`  the switch off (this process runs the operations): any valid service name, no policy
//!
//! The lab's units (`corosync`, `pacemaker`, `hxlab`) only write files below /run, so the init system's own state is the proof.
use horcrux_helper::client;
use horcrux_helper::proto::{Code, Op, ServiceName, ServiceUnit, ServiceVerb};

fn main() {
    let mode = std::env::args().nth(1).expect("deny, allow or direct");
    let backend = client::backend();
    let unit = |unit, verb| Op::ServiceControl { unit, verb };
    let named = |name: &str, verb| Op::ServiceControlLocal {
        name: ServiceName::new(name).unwrap(),
        verb,
    };
    let refused = |op: Op| {
        let e = backend.call(op).unwrap_err();
        assert_eq!(e.code, Code::Refused, "{e:?}");
    };
    match mode.as_str() {
        "deny" => {
            for verb in [
                ServiceVerb::BootEnable,
                ServiceVerb::BootDisable,
                ServiceVerb::BootEnabled,
                ServiceVerb::Start,
            ] {
                refused(unit(ServiceUnit::Corosync, verb));
            }
            refused(named("hxlab", ServiceVerb::Start));
            refused(named("hxlab", ServiceVerb::BootEnable));
        }
        "allow" => {
            let ok = |op: Op| {
                let v = backend.call(op).unwrap();
                assert_eq!(v["ok"], true, "{v}");
                v
            };
            ok(unit(ServiceUnit::Corosync, ServiceVerb::BootEnable));
            let on = ok(unit(ServiceUnit::Corosync, ServiceVerb::BootEnabled));
            assert!(
                on["stdout"].as_str().unwrap().contains("enabled")
                    || on["stdout"].as_str().unwrap().contains("corosync"),
                "{on}"
            );
            ok(unit(ServiceUnit::Corosync, ServiceVerb::BootDisable));
            // the daemon never serves a service by name, whatever the list holds
            refused(named("corosync", ServiceVerb::BootEnable));
            refused(named("hxlab", ServiceVerb::Start));
            refused(unit(ServiceUnit::Pacemaker, ServiceVerb::BootEnable));
        }
        "direct" => {
            let ok = |op: Op| {
                let v = backend.call(op).unwrap();
                assert_eq!(v["ok"], true, "{v}");
                v
            };
            // no policy: a unit of the closed list and a service the list does not name
            ok(unit(ServiceUnit::Corosync, ServiceVerb::BootEnable));
            ok(unit(ServiceUnit::Corosync, ServiceVerb::BootDisable));
            ok(named("hxlab", ServiceVerb::Start));
            ok(named("hxlab", ServiceVerb::BootEnable));
            let on = ok(named("hxlab", ServiceVerb::BootEnabled));
            assert!(
                on["stdout"].as_str().unwrap().contains("enabled")
                    || on["stdout"].as_str().unwrap().contains("hxlab"),
                "{on}"
            );
            ok(named("hxlab", ServiceVerb::BootDisable));
            ok(named("hxlab", ServiceVerb::Stop));
        }
        other => panic!("unknown mode {other}"),
    }
    println!("rest3 {mode} passed, remote={}", client::is_remote());
}

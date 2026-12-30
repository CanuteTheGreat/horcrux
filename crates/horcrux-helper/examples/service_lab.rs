//! Container lab client. The service is a disposable fixture inside the lab.
use horcrux_helper::{
    client,
    proto::{FenceAgent, FenceVerb, Op, ServiceUnit, ServiceVerb},
};

fn main() {
    let backend = client::backend();
    let call = Op::ServiceControl {
        unit: ServiceUnit::Corosync,
        verb: ServiceVerb::Restart,
    };
    if std::env::args().nth(1).as_deref() == Some("deny") {
        let err = backend.call(call).unwrap_err();
        assert_eq!(err.code, horcrux_helper::proto::Code::Refused);
        return;
    }
    let result = backend.call(call).unwrap();
    assert_eq!(result["ok"], true, "{result}");
    let result = backend
        .call(Op::FenceAction {
            agent: FenceAgent::Libvirt,
            target: "lab".into(),
            verb: FenceVerb::Off,
            dry_run: true,
        })
        .unwrap();
    assert_eq!(result["dry_run"], true);
    println!("restart and dry run passed, remote={}", client::is_remote());
}

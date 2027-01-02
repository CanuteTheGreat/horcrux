//! Lab client of the iSCSI target and quota operations (run by `horcrux-api/tests/helper_target_init_e2e.sh` in a disposable init container).
//!
//!   `ok JSON`        the operation must be answered
//!   `refused JSON`   the operation must be refused (Code::Refused), and nothing is printed about a tool
//!
//! The same client runs with the switch on (through the daemon) and off (in this process, no guard).
use horcrux_helper::{
    client,
    proto::{Code, Op},
};

fn main() {
    let mut a = std::env::args().skip(1);
    let (want, json) = (a.next().expect("ok or refused"), a.next().expect("JSON"));
    let op: Op = serde_json::from_str(&json).unwrap_or_else(|e| panic!("{json}: {e}"));
    let r = client::backend().call(op);
    match (want.as_str(), r) {
        ("ok", Ok(v)) => println!("ok {v}"),
        ("refused", Err(e)) if e.code == Code::Refused => println!("refused: {}", e.message),
        (w, r) => panic!("wanted {w}: {json}: {r:?}"),
    }
}

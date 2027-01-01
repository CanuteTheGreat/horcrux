//! Container lab client for the NAS operations: every request below must be refused by the policy (the fake or real tools see
//! nothing). Run against the daemon (switch on) in the init-system lab; with the switch off the same requests run in the process
//! and are not under the policy, so only the daemon run asserts refusals.
use horcrux_helper::{
    client,
    proto::{Code, Op},
};
use serde_json::json;

fn main() {
    let backend = client::backend();
    let refused = [
        json!({"op":"nas_user","act":{"act":"user_remove","name":"root","smb":true}}),
        json!({"op":"nas_user","act":{"act":"group_member","group":"wheel","user":"alice","add":true}}),
        json!({"op":"path_acl","path":"/etc","owner":null,"group":null,"mode":493,"recursive":false,"acl":null}),
        json!({"op":"path_acl","path":"/var/lib/horcrux","owner":null,"group":null,"mode":493,"recursive":true,"acl":null}),
        json!({"op":"config_install","target":"samba","name":"nas","text":"[global]\nroot preexec = /bin/sh\n"}),
    ];
    for v in refused {
        let op: Op = match serde_json::from_value(v.clone()) {
            Ok(op) => op,
            Err(_) => continue, // refused already at the wire
        };
        if client::is_remote() {
            assert_eq!(backend.call(op).unwrap_err().code, Code::Refused, "{v}");
        }
    }
    println!("nas refusals passed, remote={}", client::is_remote());
}

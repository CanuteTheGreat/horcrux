//! Lab client of the NAS operations (run by `horcrux-api/tests/helper_nas_init_e2e.sh` in a disposable init container).
//!
//!   `deny`       the daemon without `[nas] roots`: everything that would touch the system is refused (the script then sees no tool call)
//!   `up`         create a group and an account, set its password, give a share directory to it, install a Samba include file
//!   `down`       remove what `up` made
//!   `refusals`   with roots set, the daemon still refuses accounts outside the NAS, paths outside the roots, setuid, code-running text
//!
//! `up` and `down` run the same way with the switch on (through the daemon) and off (in this process); the script checks the result.
use horcrux_helper::{
    client,
    proto::{Code, Op},
};
use serde_json::{json, Value};

const SAMBA: &str =
    "[global]\n workgroup = LAB\n[labshare]\n path = /srv/nas/share\n read only = no\n";

fn op(v: Value) -> Op {
    serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("{v}: {e}"))
}

fn main() {
    let stage = std::env::args().nth(1).expect("deny, up, down or refusals");
    let backend = client::backend();
    let ok = |v: Value| {
        let r = backend
            .call(op(v.clone()))
            .unwrap_or_else(|e| panic!("{v}: {e:?}"));
        assert_eq!(r["ok"], true, "{v}: {r}");
    };
    let refused = |v: Value| {
        // refused at the wire (a value that is not valid at all) counts too
        if let Ok(o) = serde_json::from_value::<Op>(v.clone()) {
            let e = backend.call(o).unwrap_err();
            assert_eq!(e.code, Code::Refused, "{v}: {e:?}");
        }
    };
    let unsafe_ops = || {
        vec![
            json!({"op":"nas_user","act":{"act":"user_remove","name":"root","smb":true}}),
            json!({"op":"nas_user","act":{"act":"group_member","group":"wheel","user":"root","add":true}}),
            json!({"op":"nas_user","act":{"act":"group_remove","name":"wheel"}}),
            json!({"op":"path_acl","path":"/etc","owner":null,"group":null,"mode":493,"recursive":false,"acl":null}),
            json!({"op":"path_acl","path":"/var/lib/horcrux","owner":null,"group":null,"mode":493,"recursive":true,"acl":null}),
            json!({"op":"path_acl","path":"/","owner":null,"group":null,"mode":493,"recursive":false,"acl":null}),
            json!({"op":"config_install","target":"samba","name":"nas","text":"[global]\nroot preexec = /bin/sh\n"}),
        ]
    };
    match stage.as_str() {
        "deny" => {
            for v in unsafe_ops() {
                refused(v);
            }
            // well formed, but no NAS root is on the policy
            refused(
                json!({"op":"path_acl","path":"/srv/nas/share","owner":null,"group":null,"mode":488,"recursive":true,"acl":null}),
            );
            refused(json!({"op":"config_install","target":"samba","name":"nas","text":SAMBA}));
        }
        "refusals" => {
            for v in unsafe_ops() {
                refused(v);
            }
            refused(
                json!({"op":"path_acl","path":"/srv/nas/share","owner":null,"group":null,"mode":2536,"recursive":false,"acl":null}),
            );
            refused(
                json!({"op":"path_acl","path":"/srv/nas/share","owner":"root","group":null,"mode":null,"recursive":false,"acl":null}),
            );
            refused(
                json!({"op":"nas_user","act":{"act":"user_add","name":"evil","uid":0,"group":"nasgrp","groups":[],"home":null,"shell":null,"comment":null}}),
            );
        }
        "up" => {
            ok(
                json!({"op":"nas_user","act":{"act":"group_add","name":"nasgrp","gid":10100,"members":[]}}),
            );
            ok(
                json!({"op":"nas_user","act":{"act":"user_add","name":"labuser","uid":10101,"group":"nasgrp","groups":[],"home":null,"shell":null,"comment":"lab"}}),
            );
            ok(
                json!({"op":"nas_user","act":{"act":"set_password","name":"labuser","password":"Lab-Pw-91","unix":true,"smb":false}}),
            );
            ok(
                json!({"op":"path_acl","path":"/srv/nas/share","owner":"labuser","group":"nasgrp","mode":488,"recursive":true,"acl":null}),
            );
            if std::env::args().nth(2).as_deref() == Some("acl") {
                ok(
                    json!({"op":"path_acl","path":"/srv/nas/share","owner":null,"group":null,"mode":null,"recursive":true,
                    "acl":{"kind":"modify","spec":"user:labuser:rwx"}}),
                );
            }
            ok(json!({"op":"config_install","target":"samba","name":"nas","text":SAMBA}));
        }
        "down" => {
            ok(json!({"op":"config_remove","target":"samba","name":"nas"}));
            ok(json!({"op":"nas_user","act":{"act":"user_remove","name":"labuser","smb":false}}));
            ok(json!({"op":"nas_user","act":{"act":"group_remove","name":"nasgrp"}}));
        }
        _ => panic!("unknown stage"),
    }
    println!("nas {stage} passed, remote={}", client::is_remote());
}

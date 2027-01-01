//! Real-engine check of the helper's engine operations: `engine_lab docker|podman IMAGE [WORKDIR]` runs a life cycle of a marked
//! container against the engine's own socket, then the refusals for a container the engine was given by hand (unmarked, privileged,
//! a bind of `/`). Prints `OK name` / `FAIL name` lines and exits non-zero on a failure. Everything it makes is named `hx-lab-*`.
use horcrux_helper::ops::{execute, Ctx};
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{Code, Request, VERSION};
use serde_json::{json, Value};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (engine, image) = (a[1].clone(), a[2].clone());
    let work = a
        .get(3)
        .cloned()
        .unwrap_or_else(|| "/tmp/hx-lab-bind".into());
    std::fs::create_dir_all(&work).unwrap();
    let mut ctx = Ctx::new(Policy::builtin());
    ctx.policy.engine.bind_roots = vec![work.clone().into()];
    let mut fails = 0;
    let mut call = |c: Value| {
        let r = execute(
            &ctx,
            Request {
                v: VERSION,
                id: 1,
                call: serde_json::from_value(json!({"op":"engine","engine":engine,"call":c}))
                    .unwrap(),
            },
        );
        r
    };
    let mut check = |name: &str, ok: bool, detail: String| {
        println!(
            "{} {name} {}",
            if ok { "OK" } else { "FAIL" },
            if ok { String::new() } else { detail }
        );
        if !ok {
            fails += 1;
        }
    };
    let r = call(json!({"verb":"version"}));
    check("version", r.code == Code::Ok, format!("{r:?}"));
    println!("   {}", r.data);
    let r = call(json!({"verb":"network_create","spec":{"name":"hx-lab-net"}}));
    check("network_create", r.code == Code::Ok, format!("{r:?}"));
    let r = call(json!({"verb":"volume_create","name":"hx-lab-vol"}));
    check("volume_create", r.code == Code::Ok, format!("{r:?}"));
    let r = call(
        json!({"verb":"create","spec":{"name":"hx-lab-a","image":image,"memory_mb":64,"cpus":1,
        "labels":[{"key":"horcrux.id","value":"lab-1"}],"env":["A=1"],"network":"hx-lab-net","aliases":["laba"],
        "mounts":[{"kind":"volume","name":"hx-lab-vol","target":"/vol"},{"kind":"bind","source":format!("{work}/sub"),"target":"/b","ro":true}],
        "command":["sleep","300"]}}),
    );
    check("create", r.code == Code::Ok, format!("{r:?}"));
    let r = call(json!({"verb":"start","name":"hx-lab-a"}));
    check("start", r.code == Code::Ok, format!("{r:?}"));
    let r = call(json!({"verb":"inspect","name":"hx-lab-a"}));
    check(
        "inspect",
        r.code == Code::Ok
            && r.data["running"] == true
            && r.data["managed"] == true
            && r.data["pid"].as_u64().unwrap_or(0) > 0,
        format!("{r:?}"),
    );
    let r = call(
        json!({"verb":"exec","name":"hx-lab-a","argv":["sh","-c","echo out-$A; echo err >&2; exit 7"]}),
    );
    check(
        "exec",
        r.data["stdout"] == "out-1\n" && r.data["stderr"] == "err\n" && r.data["exit_code"] == 7,
        format!("{r:?}"),
    );
    let r = call(json!({"verb":"stats","name":"hx-lab-a"}));
    check(
        "stats",
        r.code == Code::Ok && r.data["memory_usage"].as_u64().unwrap_or(0) > 0,
        format!("{r:?}"),
    );
    let r = call(json!({"verb":"list","all":true}));
    check(
        "list",
        r.code == Code::Ok
            && r.data["containers"].as_array().is_some_and(|l| {
                l.iter()
                    .any(|c| c["name"] == "hx-lab-a" && c["managed"] == true)
            }),
        format!("{r:?}"),
    );
    let r = call(json!({"verb":"pause","name":"hx-lab-a"}));
    check("pause", r.code == Code::Ok, format!("{r:?}"));
    let r = call(json!({"verb":"unpause","name":"hx-lab-a"}));
    check("unpause", r.code == Code::Ok, format!("{r:?}"));
    let r = call(json!({"verb":"network_list"}));
    check(
        "network_list",
        r.data["networks"].as_array().is_some_and(|l| {
            l.iter()
                .any(|n| n["name"] == "hx-lab-net" && n["managed"] == true)
        }),
        format!("{r:?}"),
    );
    let r = call(json!({"verb":"image_list"}));
    check("image_list", r.code == Code::Ok, format!("{r:?}"));
    let r = call(json!({"verb":"commit","name":"hx-lab-a","image":"hx-lab-img:1"}));
    check("commit", r.code == Code::Ok, format!("{r:?}"));
    let r = call(json!({"verb":"image_remove","image":"hx-lab-img:1"}));
    check("image_remove", r.code == Code::Ok, format!("{r:?}"));
    let r = call(json!({"verb":"events","since":0}));
    check("events", r.code == Code::Ok, format!("{r:?}"));
    let r = call(json!({"verb":"stop","name":"hx-lab-a","timeout_secs":1}));
    check("stop", r.code == Code::Ok, format!("{r:?}"));
    let r = call(json!({"verb":"logs","name":"hx-lab-a","tail":5}));
    check("logs", r.code == Code::Ok, format!("{r:?}"));
    let r = call(json!({"verb":"remove","name":"hx-lab-a","volumes":true}));
    check("remove", r.code == Code::Ok, format!("{r:?}"));
    let r = call(json!({"verb":"network_remove","name":"hx-lab-net"}));
    check("network_remove", r.code == Code::Ok, format!("{r:?}"));
    let r = call(json!({"verb":"volume_remove","name":"hx-lab-vol"}));
    check("volume_remove", r.code == Code::Ok, format!("{r:?}"));
    // made by hand with the command line client (the caller made them before this run): must be refused
    for verb in ["start", "stop", "remove"] {
        let r = call(json!({"verb":verb,"name":"hx-lab-plain"}));
        check(
            &format!("unmarked: {verb} refused"),
            r.code == Code::Refused && !r.message.is_empty(),
            format!("{r:?}"),
        );
    }
    for n in ["hx-lab-priv", "hx-lab-root"] {
        let r = call(json!({"verb":"start","name":n}));
        check(
            &format!("{n}: start refused"),
            r.code == Code::Refused && r.message.contains("configuration refused"),
            format!("{r:?}"),
        );
    }
    let r = call(json!({"verb":"exec","name":"hx-lab-priv","argv":["id"]}));
    check(
        "privileged exec refused",
        r.code == Code::Refused,
        format!("{r:?}"),
    );
    let r = call(
        json!({"verb":"create","spec":{"name":"hx-lab-evil","image":image,"mounts":[{"kind":"bind","source":"/","target":"/host"}]}}),
    );
    check("bind / refused", r.code == Code::Refused, format!("{r:?}"));
    std::process::exit(i32::from(fails > 0));
}

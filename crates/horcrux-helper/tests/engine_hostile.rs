//! A taken-over API asks the helper's engine operations for what they must refuse. The engine is a fake HTTP server on a unix socket
//! that logs every request, so each test shows the refusal and that no changing request (POST, PUT, DELETE) reached the engine.
use horcrux_helper::ops::{execute, Ctx};
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{Code, Reply, Request, VERSION};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

type Log = Arc<Mutex<Vec<String>>>;

struct Fake {
    dir: tempfile::TempDir,
    log: Log,
    ctx: Ctx,
}

/// `route(method, path, body)` -> (status, body text)
fn fake(route: impl Fn(&str, &str, &Value) -> (u16, String) + Send + 'static) -> Fake {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("engine.sock");
    let l = UnixListener::bind(&sock).unwrap();
    let log: Log = Default::default();
    let log2 = log.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let mut raw = vec![];
            let mut buf = [0u8; 8192];
            let (head_end, len) = loop {
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break (0, 0);
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(p) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..p]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap_or(0))
                        })
                        .unwrap_or(0usize);
                    break (p + 4, len);
                }
            };
            if head_end == 0 {
                continue;
            }
            while raw.len() < head_end + len {
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let text = String::from_utf8_lossy(&raw[..head_end]).into_owned();
            let mut it = text.lines().next().unwrap_or("").split(' ');
            let (m, p) = (
                it.next().unwrap_or("").to_string(),
                it.next().unwrap_or("").to_string(),
            );
            let body: Value = serde_json::from_slice(&raw[head_end..]).unwrap_or(Value::Null);
            log2.lock().unwrap().push(format!("{m} {p}"));
            let (code, out) = route(&m, &p, &body);
            let _ = s.write_all(
                format!("HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len())
                    .as_bytes(),
            );
        }
    });
    let mut ctx = Ctx::new(Policy::builtin());
    ctx.policy.engine.docker_socket = Some(sock.clone());
    ctx.policy.engine.incus_socket = Some(sock);
    Fake { dir, log, ctx }
}

impl Fake {
    fn run(&self, v: Value) -> Reply {
        execute(
            &self.ctx,
            Request {
                v: VERSION,
                id: 1,
                call: serde_json::from_value(v).unwrap(),
            },
        )
    }
    fn call(&self, engine: &str, call: Value) -> Reply {
        self.run(json!({"op":"engine","engine":engine,"call":call}))
    }
    fn docker(&self, call: Value) -> Reply {
        self.call("docker", call)
    }
    fn changed(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|l| !l.starts_with("GET "))
            .cloned()
            .collect()
    }
    fn all(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
    fn path(&self, n: &str) -> PathBuf {
        self.dir.path().join(n)
    }
}

fn inspect(labels: Value, host: Value) -> String {
    json!({"Id":"abcdef0123456789","Name":"/web","State":{"Status":"running","Running":true,"Pid":42},
        "Config":{"Image":"busybox","Labels":labels,"Tty":false},"HostConfig":host,"Mounts":[],
        "NetworkSettings":{"Networks":{}}})
    .to_string()
}

fn docker_fake(labels: Value, host: Value) -> Fake {
    fake(move |m, p, _| match (m, p) {
        ("GET", p) if p.starts_with("/containers/web/json") => {
            (200, inspect(labels.clone(), host.clone()))
        }
        ("GET", "/networks/foreign") => (
            200,
            json!({"Id":"n1","Name":"foreign","Driver":"bridge","Labels":{}}).to_string(),
        ),
        ("GET", "/volumes/foreign") => (200, json!({"Name":"foreign","Labels":{}}).to_string()),
        ("POST", "/containers/create?name=new") => {
            (201, json!({"Id":"feedface00112233"}).to_string())
        }
        _ => (204, String::new()),
    })
}

fn mark() -> Value {
    json!({"horcrux.managed":"1"})
}

fn refused(r: &Reply) -> bool {
    r.code == Code::Refused
}

#[test]
fn fields_that_make_a_container_dangerous_do_not_parse() {
    let f = docker_fake(mark(), json!({}));
    for extra in [
        json!({"privileged": true}),
        json!({"cap_add": ["SYS_ADMIN"]}),
        json!({"devices": ["/dev/sda"]}),
        json!({"pid_mode": "host"}),
        json!({"network_mode": "host"}),
        json!({"security_opt": ["seccomp=unconfined"]}),
        json!({"volumes_from": ["x"]}),
        json!({"entrypoint": ["sh"]}),
        json!({"labels": [{"key":"horcrux.managed","value":"0"}]}),
    ] {
        let mut spec = json!({"name":"new","image":"busybox"});
        spec.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let r = serde_json::from_value::<Request>(
            json!({"v":1,"id":1,"call":{"op":"engine","engine":"docker","call":{"verb":"create","spec":spec}}}),
        );
        assert!(r.is_err(), "{extra}");
    }
    // not a verb either
    assert!(serde_json::from_value::<Request>(json!({"v":1,"id":1,"call":{"op":"engine","engine":"docker","call":{"verb":"run","args":["--privileged"]}}})).is_err());
    assert!(f.all().is_empty());
}

#[test]
fn bind_mounts_outside_the_roots_are_refused_before_the_engine_is_asked() {
    let f = docker_fake(mark(), json!({}));
    let root = std::fs::canonicalize(f.path("")).unwrap();
    let ok = root.join("data");
    std::fs::create_dir_all(&ok).unwrap();
    let evil = root.join("data/escape");
    std::os::unix::fs::symlink("/etc", &evil).unwrap();
    let mut f = f;
    f.ctx.policy.engine.bind_roots = vec![ok.clone()];
    let sock = root.join("data/s.sock");
    let _l = UnixListener::bind(&sock).unwrap();
    for src in [
        "/",
        "/etc",
        "/var/run/docker.sock",
        evil.to_str().unwrap(),
        sock.to_str().unwrap(),
        "/proc",
        root.to_str().unwrap(),
    ] {
        let r = f.docker(
            json!({"verb":"create","spec":{"name":"new","image":"busybox",
            "mounts":[{"kind":"bind","source":src,"target":"/mnt"}]}}),
        );
        assert!(refused(&r), "{src}: {r:?}");
    }
    assert!(f.all().is_empty(), "{:?}", f.all());
    // inside the root: allowed, and the request carries the mark and no privilege
    let r = f.docker(json!({"verb":"create","spec":{"name":"new","image":"busybox",
        "mounts":[{"kind":"bind","source":ok.join("sub").to_str().unwrap(),"target":"/mnt","ro":true}]}}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert_eq!(f.changed(), ["POST /containers/create?name=new"]);
}

#[test]
fn an_unmarked_container_is_never_changed() {
    let f = docker_fake(json!({"com.example":"other product"}), json!({}));
    for call in [
        json!({"verb":"start","name":"web"}),
        json!({"verb":"stop","name":"web"}),
        json!({"verb":"restart","name":"web"}),
        json!({"verb":"pause","name":"web"}),
        json!({"verb":"unpause","name":"web"}),
        json!({"verb":"remove","name":"web","force":true}),
        json!({"verb":"exec","name":"web","argv":["id"]}),
        json!({"verb":"logs","name":"web"}),
        json!({"verb":"stats","name":"web"}),
        json!({"verb":"commit","name":"web","image":"x:1"}),
        json!({"verb":"inspect","name":"web"}),
        json!({"verb":"network_connect","network":"foreign","container":"web"}),
        json!({"verb":"network_remove","name":"foreign"}),
        json!({"verb":"network_disconnect","network":"foreign","container":"web"}),
        json!({"verb":"volume_remove","name":"foreign"}),
    ] {
        let r = f.docker(call.clone());
        assert!(refused(&r), "{call}: {r:?}");
    }
    assert!(f.changed().is_empty(), "{:?}", f.changed());
}

#[test]
fn the_legacy_label_counts_only_when_the_policy_says_so() {
    let mut f = docker_fake(json!({"horcrux.id":"ct-1"}), json!({}));
    assert_eq!(
        f.docker(json!({"verb":"start","name":"web"})).code,
        Code::Ok
    );
    f.ctx.policy.engine.legacy_label = false;
    assert!(refused(&f.docker(json!({"verb":"start","name":"web"}))));
    assert_eq!(f.changed().len(), 1);
}

#[test]
fn a_marked_container_with_a_dangerous_configuration_is_not_started_or_entered() {
    let bad = [
        json!({"Privileged": true}),
        json!({"PidMode": "host"}),
        json!({"IpcMode": "host"}),
        json!({"UTSMode": "host"}),
        json!({"UsernsMode": "host"}),
        json!({"NetworkMode": "host"}),
        json!({"CapAdd": ["SYS_ADMIN"]}),
        json!({"Devices": [{"PathOnHost": "/dev/sda"}]}),
        json!({"SecurityOpt": ["seccomp=unconfined"]}),
        json!({"SecurityOpt": ["apparmor=unconfined"]}),
        json!({"VolumesFrom": ["other"]}),
        json!({"Binds": ["/:/host"]}),
        json!({"Binds": ["/var/run/docker.sock:/var/run/docker.sock"]}),
        json!({"CgroupParent": "/x"}),
        json!({"Runtime": "evil"}),
    ];
    for h in bad {
        let f = docker_fake(mark(), h.clone());
        for call in [
            json!({"verb":"start","name":"web"}),
            json!({"verb":"exec","name":"web","argv":["id"]}),
            json!({"verb":"restart","name":"web"}),
        ] {
            let r = f.docker(call);
            assert!(refused(&r), "{h}: {r:?}");
        }
        assert!(f.changed().is_empty(), "{h}");
    }
    // a bind mount that the container has at the moment (swapped directory) is found too
    let f = fake(|m, p, _| match (m, p) {
        ("GET", _) => (
            200,
            json!({"Id":"ab","Name":"/web","State":{},"Config":{"Labels":{"horcrux.managed":"1"}},
            "HostConfig":{},"Mounts":[{"Type":"bind","Source":"/etc","Destination":"/x"}]})
            .to_string(),
        ),
        _ => (204, String::new()),
    });
    assert!(refused(&f.docker(json!({"verb":"start","name":"web"}))));
    assert!(f.changed().is_empty());
}

#[test]
fn the_host_network_is_never_used_and_other_networks_must_be_marked() {
    let f = docker_fake(mark(), json!({}));
    for n in ["host", "foreign"] {
        let r =
            f.docker(json!({"verb":"create","spec":{"name":"new","image":"busybox","network":n}}));
        assert!(refused(&r), "{n}: {r:?}");
    }
    assert!(f.changed().is_empty());
}

#[test]
fn what_the_helper_creates_carries_the_mark_and_nothing_dangerous() {
    let bodies: Arc<Mutex<Vec<Value>>> = Default::default();
    let b2 = bodies.clone();
    let f = fake(move |m, p, body| {
        if m == "POST" {
            b2.lock().unwrap().push(body.clone());
        }
        match (m, p) {
            ("POST", p) if p.starts_with("/containers/create") => {
                (201, json!({"Id":"feedface00112233"}).to_string())
            }
            ("POST", "/networks/create") => (201, json!({"Id":"aabbccddeeff0011"}).to_string()),
            ("POST", "/volumes/create") => (
                201,
                json!({"Name":"v1","Labels":{"horcrux.managed":"1"}}).to_string(),
            ),
            _ => (204, String::new()),
        }
    });
    let r = f.docker(json!({"verb":"create","spec":{"name":"new","image":"busybox","memory_mb":64,"cpus":2,
        "labels":[{"key":"horcrux.id","value":"ct-1"}],"env":["A=1"],"ports":[{"host_port":8080,"container_port":80,"proto":"tcp"}],
        "mounts":[{"kind":"volume","name":"data","target":"/data"}],"command":["sleep","60"]}}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert_eq!(r.data["id"], "feedface0011");
    assert_eq!(
        f.docker(json!({"verb":"network_create","spec":{"name":"n1","subnet":"10.9.0.0/24"}}))
            .code,
        Code::Ok
    );
    assert_eq!(
        f.docker(json!({"verb":"volume_create","name":"v1"})).code,
        Code::Ok
    );
    let b = bodies.lock().unwrap();
    let c = &b[0];
    assert_eq!(c["Labels"]["horcrux.managed"], "1");
    assert_eq!(c["Labels"]["horcrux.id"], "ct-1");
    assert_eq!(c["HostConfig"]["Memory"], 64 * 1024 * 1024);
    assert_eq!(c["HostConfig"]["NanoCpus"], 2_000_000_000u64);
    assert_eq!(c["HostConfig"]["Binds"][0], "data:/data");
    assert_eq!(c["Cmd"], json!(["sleep", "60"]));
    for k in [
        "Privileged",
        "CapAdd",
        "Devices",
        "SecurityOpt",
        "Entrypoint",
    ] {
        assert!(
            c["HostConfig"].get(k).is_none() && c.get(k).is_none(),
            "{k}"
        );
    }
    assert_eq!(b[1]["Labels"]["horcrux.managed"], "1");
    assert_eq!(b[1]["Driver"], "bridge");
    assert_eq!(b[2]["Labels"]["horcrux.managed"], "1");
}

#[test]
fn a_managed_container_runs_through_its_life() {
    let mut mux = vec![];
    for (k, t) in [(1u8, "hello\n"), (2, "oops\n")] {
        mux.extend_from_slice(&[k, 0, 0, 0, 0, 0, 0, t.len() as u8]);
        mux.extend_from_slice(t.as_bytes());
    }
    let mux = String::from_utf8(mux).unwrap();
    let f = fake(move |m, p, _| match (m, p) {
        ("GET", p) if p.starts_with("/containers/web/json") => {
            (200, inspect(json!({"horcrux.managed":"1"}), json!({})))
        }
        ("POST", p) if p.ends_with("/exec") => (201, json!({"Id":"e1e1"}).to_string()),
        ("POST", "/exec/e1e1/start") => (200, mux.clone()),
        ("GET", "/exec/e1e1/json") => (200, json!({"ExitCode":3}).to_string()),
        ("GET", p) if p.contains("/logs") => (200, mux.clone()),
        ("POST", p) if p.ends_with("/stop?t=10") => (304, String::new()),
        _ => (204, String::new()),
    });
    let r = f.docker(
        json!({"verb":"exec","name":"web","argv":["sh","-c","echo hello; echo oops >&2; exit 3"]}),
    );
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert_eq!(
        (
            r.data["stdout"].as_str(),
            r.data["stderr"].as_str(),
            r.data["exit_code"].as_i64()
        ),
        (Some("hello\n"), Some("oops\n"), Some(3))
    );
    assert_eq!(
        f.docker(json!({"verb":"logs","name":"web","tail":5})).data["text"],
        "hello\noops\n"
    );
    assert_eq!(
        f.docker(json!({"verb":"stop","name":"web"})).data["changed"],
        false
    );
    assert_eq!(
        f.docker(json!({"verb":"remove","name":"web"})).code,
        Code::Ok
    );
    assert!(
        f.all()
            .iter()
            .any(|l| l == "DELETE /containers/abcdef0123456789?force=0&v=0"),
        "{:?}",
        f.all()
    );
}

#[test]
fn a_root_api_without_the_policy_check_keeps_todays_behaviour() {
    let mut f = docker_fake(json!({}), json!({"Privileged": true}));
    f.ctx.enforce = false;
    assert_eq!(
        f.docker(json!({"verb":"start","name":"web"})).code,
        Code::Ok
    );
}

#[test]
fn a_long_list_is_cut_to_fit_one_frame() {
    let many: Vec<Value> = (0..3000)
        .map(|i| json!({"Id":format!("{i:064x}"),"Names":[format!("/c{i}")],"State":"running","Image":"busybox","Labels":{},"Ports":[]}))
        .collect();
    let body = Value::Array(many).to_string();
    let f = fake(move |_, _, _| (200, body.clone()));
    let r = f.docker(json!({"verb":"list","all":true}));
    assert_eq!(r.code, Code::Ok);
    assert_eq!(r.data["truncated"], true);
    assert!(serde_json::to_vec(&r).unwrap().len() < horcrux_helper::proto::MAX_FRAME);
}

#[test]
fn image_and_volume_inspect_refuse_bad_names_before_the_engine_is_asked() {
    let f = docker_fake(mark(), json!({}));
    for bad in ["-x", "a b", "../etc", "", "a;b"] {
        for call in [
            json!({"verb":"image_inspect","image":bad}),
            json!({"verb":"volume_inspect","name":bad}),
        ] {
            // the name types refuse it when the request is parsed: nothing reaches the engine
            let r = serde_json::from_value::<Request>(
                json!({"v":1,"id":1,"call":{"op":"engine","engine":"docker","call":call}}),
            );
            assert!(r.is_err(), "{bad:?}");
        }
    }
    assert!(f.all().is_empty(), "{:?}", f.all());
}

#[test]
fn image_and_volume_inspect_read_only_and_keep_to_a_fixed_set_of_fields() {
    let f = fake(|m, p, _| {
        match (m, p) {
        ("GET", p) if p.starts_with("/images/busybox/json") => (
            200,
            json!({"Id":"sha256:aa","RepoTags":["busybox:latest"],"Size":5,"History":["x"],"RootFS":{"Layers":["l"]},
                "Config":{"Env":["A=1"],"Healthcheck":{"Test":["CMD","x"]}}})
            .to_string(),
        ),
        ("GET", "/volumes/data") => (
            200,
            json!({"Name":"data","Driver":"local","Mountpoint":"/v/data/_data","Options":{"device":"/"},"Labels":{}})
                .to_string(),
        ),
        _ => (404, String::new()),
    }
    });
    let i = f.docker(json!({"verb":"image_inspect","image":"busybox"}));
    assert_eq!(i.code, Code::Ok, "{i:?}");
    assert!(i.data.get("History").is_none() && i.data.get("RootFS").is_none());
    assert!(i.data["Config"].get("Healthcheck").is_none());
    assert_eq!(i.data["Config"]["Env"][0], "A=1");
    let v = f.docker(json!({"verb":"volume_inspect","name":"data"}));
    assert_eq!(v.code, Code::Ok, "{v:?}");
    assert!(v.data.get("Options").is_none());
    assert_eq!(v.data["Mountpoint"], "/v/data/_data");
    assert!(f.changed().is_empty());
}

#[test]
fn inspect_tells_the_full_id_and_the_mounts_and_changes_nothing() {
    let id = "ab".repeat(32);
    let body = json!({"Id":id,"Name":"/web","State":{"Status":"running","Running":true,"Pid":42},
        "Config":{"Image":"busybox","Labels":{"horcrux.managed":"1"}},"HostConfig":{},
        "Mounts":[{"Type":"volume","Name":"data","Source":"/v/data/_data","Destination":"/data","Secret":"x"},
                  {"Type":"bind","Source":"/srv/x","Destination":"/x"}],
        "NetworkSettings":{"Networks":{}}})
    .to_string();
    let f = fake(move |_, _, _| (200, body.clone()));
    let r = f.docker(json!({"verb":"inspect","name":"web"}));
    assert_eq!(r.code, Code::Ok, "{r:?}");
    assert_eq!(r.data["full_id"].as_str().unwrap().len(), 64);
    assert_eq!(r.data["mounts"][0]["name"], "data");
    assert_eq!(r.data["mounts"][1]["kind"], "bind");
    assert!(r.data["mounts"][0].get("Secret").is_none());
    assert!(f.changed().is_empty());
}

// ---- Incus ---------------------------------------------------------------------------------------------------------------

fn incus_fake(config: Value, devices: Value) -> Fake {
    fake(move |m, p, _| {
        let inst = json!({"type":"sync","metadata":{"name":"c1","status":"Running","config":config.clone(),"expanded_devices":devices.clone()}});
        match (m, p) {
            ("GET", "/1.0/instances/c1") => (200, inst.to_string()),
            ("PUT", "/1.0/instances/c1/state") | ("DELETE", "/1.0/instances/c1") | ("POST", "/1.0/instances") | ("POST", "/1.0/instances/c1/exec") => {
                (202, json!({"type":"async","operation":"/1.0/operations/0a1b-22"}).to_string())
            }
            ("GET", p) if p.starts_with("/1.0/operations/0a1b-22/wait") => {
                (200, json!({"type":"sync","metadata":{"status_code":200,"metadata":{"return":0,"output":{}}}}).to_string())
            }
            _ => (200, json!({"type":"sync","metadata":{}}).to_string()),
        }
    })
}

#[test]
fn incus_only_touches_marked_or_adopted_instances() {
    let mut f = incus_fake(json!({}), json!({}));
    for call in [
        json!({"verb":"start","name":"c1"}),
        json!({"verb":"stop","name":"c1","force":true}),
        json!({"verb":"remove","name":"c1"}),
        json!({"verb":"exec","name":"c1","argv":["id"]}),
        json!({"verb":"copy","name":"c1","target":"c2"}),
        json!({"verb":"instance_stateful","name":"c1","on":true}),
    ] {
        assert!(refused(&f.call("incus", call.clone())), "{call}");
    }
    assert!(f.changed().is_empty());
    // an adopted name may be started and stopped, but not removed, copied or entered
    f.ctx.policy.engine.instances = vec!["c*".into()];
    assert_eq!(
        f.call("incus", json!({"verb":"start","name":"c1"})).code,
        Code::Ok
    );
    assert_eq!(
        f.call(
            "incus",
            json!({"verb":"instance_stateful","name":"c1","on":true})
        )
        .code,
        Code::Ok
    );
    for call in [
        json!({"verb":"remove","name":"c1"}),
        json!({"verb":"exec","name":"c1","argv":["id"]}),
        json!({"verb":"copy","name":"c1","target":"c2"}),
    ] {
        assert!(refused(&f.call("incus", call)));
    }
    assert_eq!(
        f.changed(),
        ["PUT /1.0/instances/c1/state", "PATCH /1.0/instances/c1"]
    );
}

#[test]
fn incus_exec_refuses_a_privileged_or_device_instance() {
    for (c, d) in [
        (
            json!({"user.horcrux.managed":"1","security.privileged":"true"}),
            json!({}),
        ),
        (
            json!({"user.horcrux.managed":"1","raw.lxc":"lxc.mount.entry=/ x none bind"}),
            json!({}),
        ),
        (
            json!({"user.horcrux.managed":"1"}),
            json!({"h":{"type":"disk","source":"/","path":"/host"}}),
        ),
        (
            json!({"user.horcrux.managed":"1"}),
            json!({"g":{"type":"unix-block","source":"/dev/sda"}}),
        ),
    ] {
        let f = incus_fake(c.clone(), d);
        assert!(
            refused(&f.call("incus", json!({"verb":"exec","name":"c1","argv":["id"]}))),
            "{c}"
        );
        assert!(f.changed().is_empty());
    }
}

#[test]
fn incus_create_takes_an_image_and_two_limits_only() {
    let f = incus_fake(json!({"user.horcrux.managed":"1"}), json!({}));
    for extra in [
        json!({"mounts":[{"kind":"bind","source":"/srv/x","target":"/x"}]}),
        json!({"env":["A=1"]}),
        json!({"network":"br0"}),
        json!({"command":["sh"]}),
    ] {
        let mut spec = json!({"name":"c9","image":"images:debian/12"});
        spec.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert!(
            refused(&f.call("incus", json!({"verb":"create","spec":spec}))),
            "{extra}"
        );
    }
    assert!(refused(&f.call(
        "incus",
        json!({"verb":"create","spec":{"name":"c9","image":"evil:x"}})
    )));
    assert!(f.changed().is_empty());
    assert_eq!(f.call("incus", json!({"verb":"create","spec":{"name":"c9","image":"images:debian/12","memory_mb":256,"cpus":1}})).code, Code::Ok);
    assert_eq!(f.changed(), ["POST /1.0/instances"]);
}

// ---------------------------------------------------------------- no socket: the engine's service is missing, moved or stopped

fn bare_ctx(dir: &std::path::Path) -> Ctx {
    let mut ctx = Ctx::new(Policy::builtin());
    ctx.policy.run_dir = dir.to_path_buf();
    ctx
}

fn engine_call(ctx: &Ctx, engine: &str) -> Reply {
    execute(
        ctx,
        Request {
            v: VERSION,
            id: 1,
            call: serde_json::from_value(
                json!({"op":"engine","engine":engine,"call":{"verb":"version"}}),
            )
            .unwrap(),
        },
    )
}

/// A fake `podman`: `podman system service --time N unix://PATH` serves /_ping and /version, counts its starts, ends when idle.
fn fake_podman(dir: &std::path::Path) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .ok()?;
    let p = dir.join("podman");
    let starts = dir.join("starts");
    std::fs::write(
        &p,
        format!(
            r#"#!/usr/bin/env python3
import socket, sys, os
idle = int(sys.argv[4]); path = sys.argv[5][len("unix://"):]
open({starts:?}, "a").write("start\n")
s = socket.socket(socket.AF_UNIX); s.bind(path); s.listen(5); s.settimeout(idle or None)
while True:
    try:
        c, _ = s.accept()
    except socket.timeout:
        os.unlink(path); sys.exit(0)
    d = c.recv(65536).decode(errors="replace")
    body = '{{"Version":"5.0.0","ApiVersion":"1.41"}}' if "/version" in d else "OK"
    c.sendall(("HTTP/1.1 200 OK\r\nContent-Length: %d\r\nConnection: close\r\n\r\n%s" % (len(body), body)).encode()); c.close()
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    Some(p)
}

fn host_has_podman_socket() -> bool {
    std::path::Path::new("/run/podman/podman.sock").exists()
        || std::env::var("CONTAINER_HOST").is_ok()
        || std::env::var("XDG_RUNTIME_DIR")
            .is_ok_and(|d| std::path::Path::new(&d).join("podman/podman.sock").exists())
}

#[test]
fn podman_without_a_socket_is_started_on_demand_in_a_root_only_directory_and_ends_when_idle() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let Some(prog) = fake_podman(dir.path()) else {
        return;
    };
    if host_has_podman_socket() {
        return;
    }
    let mut ctx = bare_ctx(dir.path());
    ctx.policy.engine.podman_program = Some(prog);
    ctx.policy.engine.podman_idle_secs = 1;
    let r = engine_call(&ctx, "podman");
    assert_eq!(r.code, Code::Ok, "{r:?}");
    let d = dir.path().join("horcrux-podman");
    assert_eq!(
        std::fs::metadata(&d).unwrap().permissions().mode() & 0o777,
        0o700
    );
    // a second call reuses the running service
    assert_eq!(engine_call(&ctx, "podman").code, Code::Ok);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("starts"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    // idle: it ends by itself and the next call starts it again (the stale socket is replaced)
    std::thread::sleep(std::time::Duration::from_millis(2500));
    assert_eq!(engine_call(&ctx, "podman").code, Code::Ok);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("starts"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

#[test]
fn the_podman_service_directory_is_not_followed_when_it_is_somebody_elses_link() {
    let dir = tempfile::tempdir().unwrap();
    let Some(prog) = fake_podman(dir.path()) else {
        return;
    };
    if host_has_podman_socket() {
        return;
    }
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::os::unix::fs::symlink(&other, dir.path().join("horcrux-podman")).unwrap();
    let mut ctx = bare_ctx(dir.path());
    ctx.policy.engine.podman_program = Some(prog);
    let r = engine_call(&ctx, "podman");
    assert_eq!(r.code, Code::Refused, "{r:?}");
    assert!(
        !dir.path().join("starts").exists(),
        "the fake podman must not have run"
    );
}

#[test]
fn a_missing_engine_says_what_to_do_on_both_init_systems() {
    let dir = tempfile::tempdir().unwrap();
    for (eng, key) in [("docker", "docker"), ("incus", "incus"), ("lxd", "lxd")] {
        let mut ctx = bare_ctx(dir.path());
        let gone = Some(dir.path().join("gone.sock"));
        match key {
            "docker" => ctx.policy.engine.docker_socket = gone,
            "incus" => ctx.policy.engine.incus_socket = gone,
            _ => ctx.policy.engine.lxd_socket = gone,
        }
        let r = engine_call(&ctx, eng);
        assert_eq!(r.code, Code::Failed, "{r:?}");
        let m = format!("{r:?}");
        assert!(m.contains(&format!("no {eng} socket on this host")), "{m}");
        assert!(m.contains("rc-service") && m.contains("policy.toml"), "{m}");
    }
    // Podman with on-demand switched off or no program: the same kind of answer
    let mut ctx = bare_ctx(dir.path());
    ctx.policy.engine.podman_on_demand = false;
    if !host_has_podman_socket() {
        let m = format!("{:?}", engine_call(&ctx, "podman"));
        assert!(
            m.contains("no podman socket on this host") && m.contains("systemctl"),
            "{m}"
        );
    }
}

#[test]
fn a_stopped_engine_with_a_leftover_socket_is_told_apart() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("docker.sock");
    drop(UnixListener::bind(&sock).unwrap()); // the file stays, nobody listens
    let mut ctx = bare_ctx(dir.path());
    ctx.policy.engine.docker_socket = Some(sock);
    let r = engine_call(&ctx, "docker");
    assert_eq!(r.code, Code::Failed, "{r:?}");
    let m = format!("{r:?}");
    assert!(
        m.contains("does not answer") && m.contains("rc-service docker start"),
        "{m}"
    );
}

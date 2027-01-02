//! LAB TOOL (nested tests only, never packaged): the daemon's forwarding round, driven by a script, against a real USB VM and real domains.
//!   forward_lab STATE_DIR RUN_DIR POLICY_FILE SCRIPT SECS
//! SCRIPT lines: `SECOND|forward|KEYPART|DOMAIN`, `SECOND|answer|yes|no`, `SECOND|stop|KEYPART`, `SECOND|policy|FILE`.
//! Each round (one per second) does what `real.rs usb_poll` does for forwardings: list the USB VM, decide by the policy file, step the runner, publish.
//! It prints `LAB|...` lines for the test to check. It uses the product code for everything except the loop and the script.
use horcrux_netvm::vsock::vsock_request_cap;
use horcrux_svcvm::audio::DomainRef;
use horcrux_svcvm::config::*;
use horcrux_svcvm::fwdrun::Runner;
use horcrux_svcvm::store::Store;
use horcrux_svcvm::{ops, proto};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (sd, rd, mut pol, script, secs) = (
        PathBuf::from(&a[1]),
        PathBuf::from(&a[2]),
        PathBuf::from(&a[3]),
        std::fs::read_to_string(&a[4]).unwrap_or_default(),
        a[5].parse::<u64>().unwrap(),
    );
    std::fs::create_dir_all(&rd).unwrap();
    let store = Store::at(&sd);
    let domains = vec![
        DomainRef {
            id: "work1".into(),
            label: "blue".into(),
            vsock_cid: Some(1001),
        },
        DomainRef {
            id: "bad1".into(),
            label: "red".into(),
            vsock_cid: Some(1002),
        },
    ];
    let labels: Vec<(String, String)> = domains
        .iter()
        .map(|d| (d.id.clone(), d.label.clone()))
        .collect();
    let mut steps: Vec<(u64, Vec<String>)> = script
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let p: Vec<String> = l.split('|').map(|s| s.to_string()).collect();
            Some((p.first()?.parse().ok()?, p[1..].to_vec()))
        })
        .collect();
    steps.sort_by_key(|s| s.0);
    let mut runner = Runner::new();
    let t0 = Instant::now();
    let keys: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![]));
    let mut next = 0usize;
    let mut last_doc = String::new();
    let mut last_err = String::new();
    let mut gone = false;
    while t0.elapsed().as_secs() < secs {
        let t = t0.elapsed().as_secs();
        while next < steps.len() && steps[next].0 <= t {
            let (_, s) = steps[next].clone();
            next += 1;
            let (st2, rd2, ks) = (Store::at(&sd), rd.clone(), keys.clone());
            match s[0].as_str() {
                "policy" => {
                    pol = PathBuf::from(&s[1]);
                    println!("LAB|policy|{}", pol.display());
                }
                "forward" | "stop" => {
                    let key = ks
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|k| k.contains(&s[1]))
                        .cloned()
                        .unwrap_or_else(|| s[1].clone());
                    let s = s.clone();
                    std::thread::spawn(move || {
                        let r = if s[0] == "forward" {
                            ops::forward(&st2, &rd2, "lab", &key, &s[2], false)
                        } else {
                            ops::forward_stop(&st2, &rd2, "lab", &key)
                        };
                        println!("LAB|{}-result|{key}|{r:?}", s[0]);
                    });
                }
                "answer" => {
                    let yes = s[1] == "yes";
                    let doc: serde_json::Value = std::fs::read(rd.join("usb-forwards.json"))
                        .ok()
                        .and_then(|b| serde_json::from_slice(&b).ok())
                        .unwrap_or_default();
                    let ask = doc["asks"][0]["id"].as_str().unwrap_or("none").to_string();
                    std::thread::spawn(move || {
                        let r = ops::forward_answer(&st2, &rd2, "lab", &ask, yes);
                        println!("LAB|answer-result|{ask}|{r:?}");
                    });
                }
                o => println!("LAB|script-unknown|{o}"),
            }
        }
        let devices = vsock_request_cap(
            USBVM_CID,
            PORT_USB_AGENT,
            &proto::list_request(),
            proto::MAX_LINE,
            Duration::from_secs(3),
        )
        .map_err(|e| e.to_string())
        .and_then(|l| proto::parse_list(&l, 64));
        match devices {
            Ok(devices) => {
                gone = false;
                *keys.lock().unwrap() = devices.iter().map(|d| d.key()).collect();
                let text = std::fs::read_to_string(&pol).unwrap_or_default();
                let (rules, err) =
                    horcrux_policy::devices::DeviceRules::from_text(&text, &labels);
                if let Some(e) = err {
                    if last_err != e {
                        println!("LAB|policy-error|{e}");
                        last_err = e;
                    }
                }
                let _l = store.lock().unwrap();
                let mut st = store.load().unwrap_or_default();
                runner.step(&mut st, &store, &devices, &domains, &rules, ops::now());
                let _ = store.save(&st);
                runner.publish(&rd, ops::now());
            }
            Err(e) => {
                let _l = store.lock().unwrap();
                runner.usbvm_gone(&store, ops::now());
                if !gone {
                    println!("LAB|usbvm-gone|{e}");
                }
                gone = true;
            }
        }
        let d = runner.document(ops::now());
        let brief = format!(
            "sessions={} asks={} notices={}",
            d["sessions"]
                .as_array()
                .map(|a| a
                    .iter()
                    .map(|s| format!("{}:{}", s["key"].as_str().unwrap_or("?"), s["state"]))
                    .collect::<Vec<_>>()
                    .join(","))
                .unwrap_or_default(),
            d["asks"].as_array().map(|a| a.len()).unwrap_or(0),
            d["notices"]
                .as_array()
                .map(|a| a
                    .iter()
                    .map(|n| n["text"].as_str().unwrap_or("").to_string())
                    .collect::<Vec<_>>()
                    .join(" / "))
                .unwrap_or_default()
        );
        if brief != last_doc {
            println!("LAB|t={t}|{brief}");
            last_doc = brief;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let _ = Path::new("/");
    println!("LAB|done|");
}

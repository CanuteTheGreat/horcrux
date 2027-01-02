//! LAB TOOL (nested tests only, never packaged): forward one USB VM port to one domain CID and pump until a signal or `secs` pass.
//!   forward_once PATH DOMAIN_CID SECS
//! It does what the daemon does for one forwarding, without the policy and the owner's question (those have their own tests).
use horcrux_svcvm::fwdio;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (path, cid, secs) = (
        &a[1],
        a[2].parse::<u32>().unwrap(),
        a[3].parse::<u64>().unwrap(),
    );
    let mut ends = match fwdio::establish(path, cid) {
        Ok(e) => e,
        Err((m, exported)) => {
            println!("LAB|establish-failed|{m}");
            if exported {
                fwdio::unexport(path);
            }
            std::process::exit(2);
        }
    };
    println!(
        "LAB|established|devid={} speed={}",
        ends.export.devid, ends.export.speed
    );
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(secs));
        s2.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let end = fwdio::pump(&mut ends, &stop);
    println!("LAB|pump-ended|{end:?}");
    fwdio::unexport(path);
    println!("LAB|unexported|");
}

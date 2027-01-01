//! Container lab client for the scan/import mounts and the image conversion progress (init system and helper daemon are real).
//!
//! * `pm_lab progress SRC DST`: an `image_convert` that asks for progress; prints `PCT n` for every interim percentage and `DONE`.
//!   Works with the daemon (interim frames) and with the switch off (the same code in this process).
//! * `pm_lab scans IMAGE...`: mounts every image (each gets its own directory), asks for one more when all four slots are taken and
//!   expects the answer "waiting for another scan", then gives every mount back by its mount point. Prints `MOUNT dir` lines.
use horcrux_helper::{
    client,
    proto::{AbsPath, ImageFormat, Op, SourceFormat},
};

fn main() {
    let b = client::backend();
    let a: Vec<String> = std::env::args().collect();
    match a.get(1).map(String::as_str) {
        Some("progress") => {
            let op = Op::ImageConvert {
                src: AbsPath::new(&a[2]).unwrap(),
                dst: AbsPath::new(&a[3]).unwrap(),
                format: ImageFormat::Qcow2,
                vm_id: None,
                src_format: Some(SourceFormat::Raw),
                from_snapshot: None,
                progress: true,
            };
            let r = b.call_progress(
                op,
                std::time::Duration::from_secs(300),
                Some(Box::new(|p| println!("PCT {}", p as i32))),
            );
            r.unwrap_or_else(|e| panic!("{e}"));
            println!("DONE");
        }
        Some("scans") => {
            let mut held = Vec::new();
            for (i, img) in a[2..].iter().enumerate() {
                let op = Op::ScanMount {
                    image: AbsPath::new(img).unwrap(),
                    ro: true,
                };
                match b.call(op) {
                    Ok(r) => {
                        let mp = r["mountpoint"].as_str().unwrap().to_string();
                        println!("MOUNT {mp}");
                        held.push(mp);
                    }
                    Err(e) => {
                        assert!(
                            e.to_string().starts_with("waiting for another scan"),
                            "scan {i}: {e}"
                        );
                        println!("WAITING {i}");
                    }
                }
            }
            for mp in held {
                b.call(Op::ScanUnmount {
                    mountpoint: Some(AbsPath::new(&mp).unwrap()),
                })
                .unwrap_or_else(|e| panic!("{e}"));
                println!("GONE {mp}");
            }
        }
        _ => panic!("mode: progress | scans"),
    }
}

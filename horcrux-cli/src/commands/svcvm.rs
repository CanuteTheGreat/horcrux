//! registry-order: 85
//! `horcrux svcvm`: the Occlumency USB and audio service VMs on THIS machine (docs/OCCLUMENCY-USB-AUDIO.md). Local only, like `netvm` and `role`:
//! it reads what the daemon published under /run, writes the owner's decisions into the state store and signals the daemon. Nothing here starts a
//! thing on a host without /etc/horcrux/occlumency/svcvm.toml.

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use horcrux_svcvm::config::{Config, CONFIG_PATH};
use horcrux_svcvm::ops;
use horcrux_svcvm::store::Store;
use std::path::{Path, PathBuf};

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// The Occlumency USB and audio service VMs on this host: pending prompts, allow/deny, audio rules (opt-in; docs/OCCLUMENCY-USB-AUDIO.md)
    Svcvm {
        #[command(subcommand)]
        command: crate::commands::svcvm::SvcvmCommands,
    },
}

impl crate::commands::Area for Cmd {
    fn local(&self, output: &str) -> Option<anyhow::Result<()>> {
        let _ = output;
        match self {
            Cmd::Svcvm { command } => Some(run(command)),
        }
    }
    async fn run(self, _ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        unreachable!("handled by `local`, before the API client is built")
    }
}


#[derive(Subcommand)]
pub enum SvcvmCommands {
    /// What is plugged in, what is waiting for you, what the VMs are doing, the audio rule of every domain
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Check a svcvm.toml (default /etc/horcrux/occlumency/svcvm.toml) without touching anything
    CheckConfig { file: Option<PathBuf> },
    /// Write svcvm.toml for controllers the role has already claimed (devices.list). Starts nothing.
    Setup {
        /// PCI address of the USB (xHCI) controller to give to the USB VM
        #[arg(long = "usb")]
        usb: Vec<String>,
        /// PCI address of the HDA (sound) function to give to the audio VM
        #[arg(long = "audio")]
        audio: Vec<String>,
        #[arg(long, hide = true, default_value = CONFIG_PATH)]
        config: PathBuf,
        #[arg(
            long,
            hide = true,
            default_value = "/etc/horcrux/occlumency/devices.list"
        )]
        devices: PathBuf,
    },
    /// The supervisor itself (what the init scripts run). Exits 0 at once on a host with no svcvm.toml.
    Run {
        #[arg(long, default_value = CONFIG_PATH)]
        config: PathBuf,
    },
    /// Send one plugged-in USB device (a stick) to ONE domain you name. The policy (`[[usb]]` rules, default deny) decides: allow, deny, or ask you (see `forwards`, `answer`).
    /// A keyboard or mouse never goes this way. The device is not mounted or used by the host or by the USB VM.
    Forward {
        /// the device key from `status` (vendor:product:serial@port)
        key: String,
        /// the domain that gets the device
        #[arg(long)]
        domain: String,
        /// not possible for a forwarded device (refused with the reason)
        #[arg(long, hide = true)]
        read_only: bool,
    },
    /// Devices sent to domains right now, questions waiting for your answer, and what was cut off and why
    Forwards {
        #[arg(long)]
        json: bool,
    },
    /// Answer a question from `forwards`: --yes sends the device (or lets the domain record), --no (or no answer in time) does not
    Answer {
        /// the question number, like u3 (a device) or m1 (the microphone)
        ask: String,
        #[arg(long, conflicts_with = "no")]
        yes: bool,
        #[arg(long)]
        no: bool,
    },
    /// Stop sending a device to its domain (the domain loses it at once)
    Unforward { key: String },
    /// Stop a domain's microphone recording at once (it must ask again, and the policy decides again)
    MicStop {
        /// the domain that is recording (see `forwards`)
        domain: String,
    },
    /// Kill both VMs and start fresh ones; gives the restart budget back (domains are not touched)
    Restart,
    /// Stop both VMs and keep them down (no USB device and no sound for any domain)
    Stop,
    /// Prompts waiting for you (a new keyboard, storage that needs a domain, a device that changed)
    Pending,
    /// Say yes. A keyboard or pointer: no domain (it types into the console). Storage: --domain NAME, the ONE domain that gets it.
    Allow {
        id: String,
        #[arg(long)]
        domain: Option<String>,
        #[arg(long)]
        read_only: bool,
    },
    /// Say no (remembered for this device until you `forget` it)
    Deny { id: String },
    /// Forget everything about a device (approval, denial, storage grant): it asks again next time
    Forget { key: String },
    /// Take a storage device away from its domain (it asks again which domain)
    Revoke { key: String },
    /// Sound: who may play
    Audio {
        #[command(subcommand)]
        command: AudioCommands,
    },
    /// The last decisions (audit log)
    Audit {
        #[arg(short, default_value_t = 20)]
        n: usize,
    },
    /// The USB VM's and the audio VM's images (packages `sys-apps/horcrux-usbvm-image`, `horcrux-audiovm-image`): what is active, adopt a newly installed one, go back
    Image {
        #[command(subcommand)]
        command: ImageCommands,
    },
}

#[derive(clap::ValueEnum, Clone, Copy)]
pub enum Which {
    Usb,
    Audio,
}

#[derive(Subcommand)]
pub enum ImageCommands {
    /// The active and the previous image of this host's own store, verified now
    Status { which: Which },
    /// Verify the installed package's image (signature with the pinned key, hashes, age) and make it active when it is newer. Takes effect at the next start of that VM.
    Adopt { which: Which },
    /// Check an image directory against a key file without touching any state (what the build workflow runs on the image it just signed).
    /// Prints the refusal's real reason and exits 1, or `ok <created> <fingerprint>`.
    Verify {
        which: Which,
        dir: PathBuf,
        /// the OpenPGP public key file(s) to trust
        #[arg(long)]
        key: PathBuf,
        /// refuse an image created before this unix time (the host's `newest accepted`)
        #[arg(long, default_value_t = 0)]
        newest: u64,
    },
    /// Go back to the previous image (an operator's decision; the image rolled back from is not adopted again until a newer one is installed)
    Rollback { which: Which },
}

#[derive(Subcommand)]
pub enum AudioCommands {
    /// every domain with its effective rule
    List,
    /// Allow or mute playback of a domain. Recording from the microphone is not set here: it has its own rule (`[[mic]]` in the policy file) and its own question.
    Set {
        domain: String,
        #[arg(long)]
        play: Option<bool>,
        #[arg(long)]
        capture: Option<bool>,
    },
}

fn run_dir() -> PathBuf {
    PathBuf::from(horcrux_netvm::status::RUN_DIR)
}

fn signal_supervisor(sig: i32) -> Result<()> {
    let p = run_dir().join(horcrux_svcvm::config::SUPERVISOR_PID);
    let pid: i32 = std::fs::read_to_string(&p)
        .with_context(|| format!("{}: is horcrux-svcvm running?", p.display()))?
        .trim()
        .parse()?;
    // SAFETY: plain kill(2) on the supervisor's pid from its own pidfile
    if unsafe { libc::kill(pid, sig) } != 0 {
        bail!(
            "cannot signal the supervisor (pid {pid}): {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

fn who() -> String {
    format!("cli:uid{}", unsafe { libc::geteuid() })
}

pub fn run(cmd: &SvcvmCommands) -> Result<()> {
    // a host that did not choose the role has no svcvm.toml: the commands that read or change the owner's decisions refuse before they open (and so create) any state
    if !matches!(
        cmd,
        SvcvmCommands::Status { .. }
            | SvcvmCommands::CheckConfig { .. }
            | SvcvmCommands::Setup { .. }
            | SvcvmCommands::Run { .. }
            | SvcvmCommands::Image { .. }
            | SvcvmCommands::Forwards { .. }
            | SvcvmCommands::MicStop { .. }
    ) && !Path::new(CONFIG_PATH).exists()
    {
        bail!("USB and audio VMs are not configured on this host (no {CONFIG_PATH}); nothing to do, nothing was changed");
    }
    let store = Store::system();
    let rd = run_dir();
    let err = |e: String| anyhow::anyhow!(e);
    match cmd {
        SvcvmCommands::Status { json } => {
            let cfg = Config::load(CONFIG_PATH).map_err(err)?;
            let v = ops::overview(&store, &rd, cfg.as_ref()).map_err(err)?;
            if *json {
                println!("{v}");
                return Ok(());
            }
            let Some(c) = cfg else {
                println!("USB and audio VMs: not configured on this host (no {CONFIG_PATH}); the host keeps its own USB and sound, nothing is changed");
                return Ok(());
            };
            for (name, on, st) in [
                ("USB VM", c.usb.enabled, &v["usb"]["status"]),
                ("audio VM", c.audio.enabled, &v["audio"]["status"]),
            ] {
                println!(
                    "{name}: {} {}",
                    if on { "enabled" } else { "disabled" },
                    if st.is_null() {
                        String::new()
                    } else {
                        format!("state={}", st["state"].as_str().unwrap_or("?"))
                    }
                );
            }
            for k in ["usb", "audio"] {
                if let Some(m) = v[k]["message"].as_str() {
                    println!("  ! {m}");
                }
            }
            let p = v["pending"].as_array().cloned().unwrap_or_default();
            println!(
                "waiting for you: {}",
                if p.is_empty() {
                    "nothing".to_string()
                } else {
                    format!("{} (horcrux svcvm pending)", p.len())
                }
            );
            if let Some(devs) = v["usb"]["devices"]["devices"].as_array() {
                for d in devs {
                    println!(
                        "  usb {} {} [{}] -> {} {}",
                        d["path"].as_str().unwrap_or("?"),
                        d["product"].as_str().unwrap_or(""),
                        d["classes"],
                        d["decision"].as_str().unwrap_or("?"),
                        d["reason"].as_str().unwrap_or("")
                    );
                }
            }
            for r in v["forwards"]["mic"]["recording"]
                .as_array()
                .cloned()
                .unwrap_or_default()
            {
                println!(
                    "  MICROPHONE IS RECORDING: domain {} (horcrux svcvm mic-stop {})",
                    r["domain"].as_str().unwrap_or("?"),
                    r["domain"].as_str().unwrap_or("?")
                );
            }
            for a in v["audio"]["domains"]
                .as_array()
                .cloned()
                .unwrap_or_default()
            {
                println!(
                    "  audio {}: {}",
                    a["domain"].as_str().unwrap_or("?"),
                    if a["play"] == true {
                        "may play"
                    } else {
                        "muted"
                    }
                );
            }
            Ok(())
        }
        SvcvmCommands::Image { command } => {
            use horcrux_netvm::image::{cli, AUDIOVM, USBVM};
            let c = Config::load(CONFIG_PATH).map_err(err)?.unwrap_or_default();
            let pick = |w: &Which| match w {
                Which::Usb => (USBVM, &c.usb),
                Which::Audio => (AUDIOVM, &c.audio),
            };
            let out = match command {
                ImageCommands::Verify { which, dir, key, newest } => cli::verify(&pick(which).0, dir, key, *newest),
                ImageCommands::Status { which } => {
                    let (ik, v) = pick(which);
                    cli::status(ik, &v.image_store, &v.image_dir, &c.trust_key)
                        .map(|t| format!("source:   {:?}\n{t}", v.image_source))
                }
                ImageCommands::Adopt { which } => {
                    let (ik, v) = pick(which);
                    cli::adopt(ik, &v.image_store, &v.image_dir, &c.trust_key)
                }
                ImageCommands::Rollback { which } => {
                    let (ik, v) = pick(which);
                    cli::rollback(ik, &v.image_store, &c.trust_key)
                }
            };
            out.map(|t| print!("{}", if t.ends_with('\n') { t } else { format!("{t}\n") })).map_err(err)
        }
        SvcvmCommands::CheckConfig { file } => {
            let p = file.clone().unwrap_or_else(|| PathBuf::from(CONFIG_PATH));
            match Config::load(&p.to_string_lossy()).map_err(err)? {
                None => println!(
                    "{}: absent (no USB or audio VM configured): fine",
                    p.display()
                ),
                Some(c) => println!(
                    "{}: ok (usb {}, audio {})",
                    p.display(),
                    if c.usb.enabled { "enabled" } else { "off" },
                    if c.audio.enabled { "enabled" } else { "off" }
                ),
            }
            Ok(())
        }
        SvcvmCommands::Setup {
            usb,
            audio,
            config,
            devices,
        } => {
            if usb.is_empty() && audio.is_empty() {
                bail!("give --usb PCI and/or --audio PCI");
            }
            let list = std::fs::read_to_string(devices).with_context(|| {
                format!(
                    "{}: run `horcrux role apply` first (the role claims the devices)",
                    devices.display()
                )
            })?;
            let claimed: Vec<&str> = list
                .lines()
                .map(|l| l.split_whitespace().next().unwrap_or(""))
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .collect();
            for d in usb.iter().chain(audio.iter()) {
                if !claimed.contains(&d.as_str()) {
                    bail!("{d} is not in {}: it must be claimed by vfio-pci first (the host would keep using it otherwise)", devices.display());
                }
            }
            let q = |v: &[String]| {
                v.iter()
                    .map(|d| format!("\"{d}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let mut t = String::from("# written by `horcrux svcvm setup`; the daemon does nothing until horcrux-svcvm is enabled\n");
            if !usb.is_empty() {
                t += &format!("[usb]\nenabled = true\ndevices = [{}]\n", q(usb));
            }
            if !audio.is_empty() {
                t += &format!("[audio]\nenabled = true\ndevices = [{}]\n", q(audio));
            }
            Config::parse(&t).map_err(err)?;
            if config.exists() {
                bail!(
                    "{} exists already: edit it, or remove it first",
                    config.display()
                );
            }
            if let Some(p) = config.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::fs::write(config, t)?;
            println!("wrote {}. Enable the service: OpenRC `rc-update add horcrux-svcvm default`, systemd `systemctl enable --now horcrux-svcvm`", config.display());
            Ok(())
        }
        SvcvmCommands::Run { config } => horcrux_svcvm::real::run(&config.to_string_lossy())
            .map_err(|e| {
                if e.contains("does not exist") || e.contains("nothing to do") {
                    eprintln!("horcrux-svcvm: {e}");
                    std::process::exit(0);
                }
                anyhow::anyhow!(e)
            }),
        SvcvmCommands::Restart => {
            signal_supervisor(libc::SIGUSR1)?;
            println!("restart requested (the domains are not touched)");
            Ok(())
        }
        SvcvmCommands::Stop => {
            signal_supervisor(libc::SIGUSR2)?;
            println!("stop requested: no USB device and no sound for any domain until `horcrux svcvm restart`");
            Ok(())
        }
        SvcvmCommands::Forward { key, domain, read_only } => {
            println!("{}", ops::forward(&store, &rd, &who(), key, domain, *read_only).map_err(err)?);
            Ok(())
        }
        SvcvmCommands::Answer { ask, yes, no } => {
            if *yes == *no {
                bail!("say --yes or --no");
            }
            println!("{}", ops::forward_answer(&store, &rd, &who(), ask, *yes).map_err(err)?);
            Ok(())
        }
        SvcvmCommands::MicStop { domain } => {
            println!("{}", ops::mic_stop(&store, &rd, &who(), domain).map_err(err)?);
            Ok(())
        }
        SvcvmCommands::Unforward { key } => {
            println!("{}", ops::forward_stop(&store, &rd, &who(), key).map_err(err)?);
            Ok(())
        }
        SvcvmCommands::Forwards { json } => {
            let f = ops::forwards(&rd);
            if *json {
                println!("{f}");
                return Ok(());
            }
            if f["daemon"] != true {
                println!("the USB and audio supervisor has published nothing (is horcrux-svcvm running?)");
                return Ok(());
            }
            let list = |k: &str| f[k].as_array().cloned().unwrap_or_default();
            let mlist = |k: &str| f["mic"][k].as_array().cloned().unwrap_or_default();
            if list("sessions").is_empty() && list("asks").is_empty() && mlist("asks").is_empty() {
                println!("no device is sent to a domain and no question is waiting");
            }
            for r in mlist("recording") {
                println!(
                    "MICROPHONE IS RECORDING: domain {} since {} (stop it: `horcrux svcvm mic-stop {}`)",
                    r["domain"].as_str().unwrap_or("?"),
                    r["since"],
                    r["domain"].as_str().unwrap_or("?")
                );
            }
            for a in mlist("asks") {
                println!(
                    "QUESTION {}: may domain {} record from the microphone?  `horcrux svcvm answer {} --yes` or `--no` (no answer in a minute is no)",
                    a["id"].as_str().unwrap_or("?"),
                    a["domain"].as_str().unwrap_or("?"),
                    a["id"].as_str().unwrap_or("?")
                );
            }
            for n in mlist("notices") {
                println!("note: {}", n["text"].as_str().unwrap_or(""));
            }
            for s in list("sessions") {
                println!("{} -> domain {}: {}", s["key"].as_str().unwrap_or("?"), s["domain"].as_str().unwrap_or("?"), s["state"].as_str().unwrap_or("?"));
            }
            for a in list("asks") {
                println!(
                    "QUESTION {}: send {} ({} {}:{}) to domain {}?  `horcrux svcvm answer {} --yes` or `--no` (no answer in two minutes is no)",
                    a["id"].as_str().unwrap_or("?"),
                    a["key"].as_str().unwrap_or("?"),
                    a["class"].as_str().unwrap_or("?"),
                    a["vid"].as_str().unwrap_or("?"),
                    a["pid"].as_str().unwrap_or("?"),
                    a["domain"].as_str().unwrap_or("?"),
                    a["id"].as_str().unwrap_or("?")
                );
            }
            for n in list("notices") {
                println!("note: {}", n["text"].as_str().unwrap_or(""));
            }
            Ok(())
        }
        SvcvmCommands::Pending => {
            let v = ops::overview(&store, &rd, None).map_err(err)?;
            let p = v["pending"].as_array().cloned().unwrap_or_default();
            if p.is_empty() {
                println!("nothing is waiting for you");
            }
            for x in p {
                println!(
                    "{}  {}  {} {}  flags={}  (expires {})",
                    x["id"].as_str().unwrap_or(""),
                    x["kind"].as_str().unwrap_or(""),
                    x["product"].as_str().unwrap_or(""),
                    x["classes"],
                    x["flags"],
                    x["expires"]
                );
            }
            Ok(())
        }
        SvcvmCommands::Allow {
            id,
            domain,
            read_only,
        } => {
            let k = ops::approve(&store, &rd, &who(), id, domain.as_deref(), *read_only)
                .map_err(err)?;
            println!("allowed {k}");
            Ok(())
        }
        SvcvmCommands::Deny { id } => {
            let k = ops::deny(&store, &who(), id).map_err(err)?;
            println!("denied {k}");
            Ok(())
        }
        SvcvmCommands::Forget { key } => ops::forget(&store, &who(), key).map_err(err),
        SvcvmCommands::Revoke { key } => ops::revoke(&store, &who(), key).map_err(err),
        SvcvmCommands::Audio { command } => match command {
            AudioCommands::List => {
                let v = ops::overview(&store, &rd, None).map_err(err)?;
                for a in v["audio"]["domains"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                {
                    println!(
                        "{}  label={}  play={}  recording=by the [[mic]] rule of the policy{}",
                        a["domain"].as_str().unwrap_or(""),
                        a["label"].as_str().unwrap_or(""),
                        a["play"],
                        if a["explicit"] == true {
                            "  (your choice)"
                        } else {
                            "  (default)"
                        }
                    );
                }
                Ok(())
            }
            AudioCommands::Set {
                domain,
                play,
                capture,
            } => {
                let cur = ops::overview(&store, &rd, None).map_err(err)?;
                let was = cur["audio"]["domains"]
                    .as_array()
                    .and_then(|a| a.iter().find(|r| r["domain"] == domain.as_str()))
                    .map(|r| r["play"] == true)
                    .unwrap_or(false);
                ops::set_audio(
                    &store,
                    &rd,
                    &who(),
                    domain,
                    play.unwrap_or(was),
                    capture.unwrap_or(false),
                )
                .map_err(err)?;
                println!("ok");
                Ok(())
            }
        },
        SvcvmCommands::Audit { n } => {
            let t = std::fs::read_to_string(store.audit_path()).unwrap_or_default();
            let lines: Vec<&str> = t.lines().collect();
            for l in &lines[lines.len().saturating_sub(*n)..] {
                println!("{l}");
            }
            Ok(())
        }
    }
}

#[allow(dead_code)]
fn _unused(_: &Path) {}

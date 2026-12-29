//! registry-order: 90
//! Guest power commands: Hyper-V-style automatic stop/start actions and
//! manual save state / resume (`horcrux power ...`).
use crate::api::ApiClient;
use crate::output::{self, OutputFormat};
use anyhow::{bail, Result};
use serde_json::{json, Value};
use tabled::Tabled;

#[derive(clap::Subcommand)]
pub enum PowerCommands {
    /// Node defaults, CRIU availability and every guest's saved state
    Status,
    /// The encrypted place saved memory goes to: `status` shows it and what is
    /// wrong, `create` makes it (or unlocks it) and re-checks every guest
    SaveLocation {
        /// status | create
        #[arg(default_value = "status")]
        action: String,
    },
    /// Save a running guest's state to disk and stop it
    Save {
        /// vm or container
        kind: String,
        id: String,
    },
    /// Resume a guest from its saved state
    Resume { kind: String, id: String },
    /// Ask a VM's guest to hibernate itself now (start the VM to resume)
    Hibernate { id: String },
    /// Delete a guest's saved state (it then starts normally)
    Discard { kind: String, id: String },
    /// Set a guest's automatic stop/start action (overrides the node default)
    Policy {
        kind: String,
        id: String,
        /// save | shutdown | poweroff
        #[arg(long)]
        stop: Option<String>,
        /// resume_if_running | always | nothing
        #[arg(long)]
        start: Option<String>,
        /// Start delay in seconds
        #[arg(long)]
        delay: Option<u32>,
        /// Start order (lower first)
        #[arg(long)]
        order: Option<i32>,
        /// Passthrough VMs hibernate themselves at host shutdown: true | false
        #[arg(long)]
        guest_hibernate: Option<bool>,
        /// Infrastructure guest (router, DNS): never RAM-saved; clean shutdown at host
        /// stop, cold start first at boot, watched by the boot health gate: true | false
        #[arg(long)]
        critical: Option<bool>,
        /// Guests (ids) that must be up first, comma separated (critical guests only)
        #[arg(long, value_delimiter = ',')]
        depends_on: Option<Vec<String>>,
        /// Boot health check: qga | running | tcp:<host>:<port>
        #[arg(long)]
        health_check: Option<String>,
        /// Remove all overrides (follow the node default)
        #[arg(long)]
        clear: bool,
    },
    /// Set the node default actions
    NodeDefault {
        #[arg(long)]
        stop: Option<String>,
        #[arg(long)]
        start: Option<String>,
        #[arg(long)]
        delay: Option<u32>,
        /// Directory for saved states ("" = default)
        #[arg(long)]
        dir: Option<String>,
        /// When state cannot be saved: shutdown | poweroff
        #[arg(long)]
        fallback: Option<String>,
        /// Where saved memory may go: require (encrypted storage only) | allow_unencrypted
        #[arg(long)]
        encryption: Option<String>,
        /// Passthrough VMs hibernate themselves at host shutdown: true | false
        #[arg(long)]
        guest_hibernate: Option<bool>,
        /// Seconds a guest may take to hibernate before the fallback applies
        #[arg(long)]
        hibernate_timeout: Option<u64>,
    },
}

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Save state on host shutdown / resume on boot (Hyper-V style)
    Power {
        #[command(subcommand)]
        command: PowerCommands,
    },
}

impl crate::commands::Area for Cmd {
    async fn run(self, ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        match self {
            Cmd::Power { command } => handle_power_command(command, ctx.api, ctx.output).await,
        }
    }
}


#[derive(Tabled, serde::Serialize)]
struct GuestRow {
    kind: String,
    id: String,
    name: String,
    status: String,
    saved: String,
    stop_action: String,
    start_action: String,
    critical: String,
    note: String,
}

fn base(kind: &str) -> Result<&'static str> {
    match kind {
        "vm" => Ok("vms"),
        "container" | "ct" => Ok("containers"),
        _ => bail!("kind must be `vm` or `container`"),
    }
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

fn print_location(s: &Value) {
    let ready = s["ready"].as_bool().unwrap_or(false);
    output::print_info(&format!(
        "Save location {}: {} ({})",
        s["target"].as_str().unwrap_or("?"),
        if ready {
            "encrypted, ready"
        } else {
            "NOT encrypted/ready"
        },
        s["probe"]["detail"].as_str().unwrap_or("")
    ));
    if !ready {
        if let Some(p) = s["plan"].as_str() {
            output::print_info(&format!("`create` will: {p}"));
        }
        if let Some(f) = s["fix"].as_str() {
            output::print_info(&format!("Fix: {f}"));
        }
    }
}

pub async fn handle_power_command(
    command: PowerCommands,
    api: &ApiClient,
    output_format: &str,
) -> Result<()> {
    match command {
        PowerCommands::Status => {
            let o: Value = api.get("/api/nodes/guest-power").await?;
            let c = &o["capabilities"];
            output::print_info(&format!(
                "CRIU: {}",
                if c["criu"]["available"].as_bool().unwrap_or(false) {
                    format!(
                        "available ({})",
                        c["criu"]["version"].as_str().unwrap_or("?")
                    )
                } else {
                    format!(
                        "unavailable - {}",
                        c["criu"]["error"].as_str().unwrap_or("")
                    )
                }
            ));
            output::print_info(&format!(
                "Node default: stop={} start={} delay={}s dir={}",
                o["node"]["stop_action"].as_str().unwrap_or("?"),
                o["node"]["start_action"].as_str().unwrap_or("?"),
                o["node"]["start_delay_secs"],
                o["node"]["save_dir"].as_str().unwrap_or("(default)")
            ));
            print_location(&o["save_location"]);
            let rows: Vec<GuestRow> = o["guests"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|g| GuestRow {
                    kind: g["kind"].as_str().unwrap_or("").into(),
                    id: g["id"].as_str().unwrap_or("").into(),
                    name: g["name"].as_str().unwrap_or("").into(),
                    status: g["status"].as_str().unwrap_or("").into(),
                    saved: match g["saved"].as_object() {
                        Some(s) => format!(
                            "{} {}",
                            s.get("size_bytes")
                                .and_then(|b| b.as_u64())
                                .map(|b| format!("{} MB", b / 1024 / 1024))
                                .unwrap_or_default(),
                            s.get("saved_at").and_then(|v| v.as_str()).unwrap_or("")
                        ),
                        None => "-".into(),
                    },
                    stop_action: g["policy"]["stop_action"].as_str().unwrap_or("").into(),
                    start_action: g["policy"]["start_action"].as_str().unwrap_or("").into(),
                    critical: match (
                        g["policy"]["critical"].as_bool().unwrap_or(false),
                        g["critical_health"]["state"].as_str(),
                    ) {
                        (false, _) => "-".into(),
                        (true, Some(h)) => format!("critical: {h}"),
                        (true, None) => "critical".into(),
                    },
                    note: g["save_blocker"].as_str().unwrap_or("").into(),
                })
                .collect();
            output::print_output(rows, OutputFormat::from_str(output_format))?;
        }
        PowerCommands::SaveLocation { action } => match action.as_str() {
            "status" => {
                let s: Value = api.get("/api/nodes/guest-power/save-location").await?;
                print_location(&s);
            }
            "create" => {
                let r: Value = api
                    .post("/api/nodes/guest-power/save-location", &json!({}))
                    .await?;
                print_location(&r["location"]);
                for g in r["guests"].as_array().cloned().unwrap_or_default() {
                    if g["kind"] == "vm" || g["kind"] == "container" {
                        output::print_info(&format!(
                            "{} {}: {} -> {}{}",
                            g["kind"].as_str().unwrap_or(""),
                            g["name"].as_str().unwrap_or(""),
                            if g["can_save"].as_bool().unwrap_or(false) {
                                "can be saved"
                            } else {
                                "cannot be saved"
                            },
                            g["host_stop_action"].as_str().unwrap_or("?"),
                            g["save_blocker"]
                                .as_str()
                                .map(|b| format!(" ({b})"))
                                .unwrap_or_default()
                        ));
                    }
                }
            }
            _ => bail!("action must be `status` or `create`"),
        },
        PowerCommands::Save { kind, id } => {
            let s: Value = api
                .post(
                    &format!("/api/{}/{}/save-state", base(&kind)?, enc(&id)),
                    &json!({}),
                )
                .await?;
            output::print_success(&format!(
                "{} {} saved ({}, {} bytes)",
                kind,
                id,
                s["mechanism"].as_str().unwrap_or("?"),
                s["size_bytes"]
            ));
        }
        PowerCommands::Resume { kind, id } => {
            api.post::<Value, _>(
                &format!("/api/{}/{}/resume-state", base(&kind)?, enc(&id)),
                &json!({}),
            )
            .await?;
            output::print_success(&format!("{kind} {id} resumed"));
        }
        PowerCommands::Hibernate { id } => {
            let v: Value = api
                .post(&format!("/api/vms/{}/hibernate", enc(&id)), &json!({}))
                .await?;
            output::print_success(&format!(
                "vm {id} hibernated ({})",
                v["method"].as_str().unwrap_or("guest tools")
            ));
        }
        PowerCommands::Discard { kind, id } => {
            api.delete(&format!("/api/{}/{}/saved-state", base(&kind)?, enc(&id)))
                .await?;
            output::print_success(&format!("saved state of {kind} {id} discarded"));
        }
        PowerCommands::Policy {
            kind,
            id,
            stop,
            start,
            delay,
            order,
            guest_hibernate,
            critical,
            depends_on,
            health_check,
            clear,
        } => {
            let path = format!("/api/{}/{}/power-policy", base(&kind)?, enc(&id));
            let body = if clear {
                json!({})
            } else {
                // Keep what is already set unless overridden here.
                let cur: Value = api.get(&path).await?;
                let mut o = cur["override"].clone();
                if let Some(s) = stop {
                    o["stop_action"] = json!(s);
                }
                if let Some(s) = start {
                    o["start_action"] = json!(s);
                }
                if let Some(d) = delay {
                    o["start_delay_secs"] = json!(d);
                }
                if let Some(d) = order {
                    o["start_order"] = json!(d);
                }
                if let Some(h) = guest_hibernate {
                    o["guest_hibernate"] = json!(h);
                }
                if let Some(c) = critical {
                    o["critical"] = json!(c);
                }
                if let Some(d) = depends_on {
                    o["depends_on"] = json!(d);
                }
                if let Some(h) = health_check {
                    o["health_check"] = json!(h);
                }
                o
            };
            let v: Value = api.put(&path, &body).await?;
            output::print_single(&v["effective"], OutputFormat::from_str(output_format))?;
        }
        PowerCommands::NodeDefault {
            stop,
            start,
            delay,
            dir,
            fallback,
            encryption,
            guest_hibernate,
            hibernate_timeout,
        } => {
            let cur: Value = api.get("/api/nodes/guest-power").await?;
            let mut n = cur["node"].clone();
            if let Some(s) = stop {
                n["stop_action"] = json!(s);
            }
            if let Some(s) = start {
                n["start_action"] = json!(s);
            }
            if let Some(d) = delay {
                n["start_delay_secs"] = json!(d);
            }
            if let Some(d) = dir {
                n["save_dir"] = if d.is_empty() { Value::Null } else { json!(d) };
            }
            if let Some(f) = fallback {
                n["save_fallback"] = json!(f);
            }
            if let Some(e) = encryption {
                n["save_encryption"] = json!(e);
            }
            if let Some(h) = guest_hibernate {
                n["guest_hibernate"] = json!(h);
            }
            if let Some(t) = hibernate_timeout {
                n["hibernate_timeout_secs"] = json!(t);
            }
            let v: Value = api.put("/api/nodes/guest-power", &n).await?;
            output::print_single(&v, OutputFormat::from_str(output_format))?;
        }
    }
    Ok(())
}

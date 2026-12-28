//! registry-order: 100
use crate::{api::ApiClient, output};
use anyhow::Result;
use clap::{Subcommand, ValueEnum};
use horcrux_common::domain::{
    Class, CreateDomain, Domain, DomainView, EnableHomeEncryption, HomeEncryptionInfo, Label,
    SetLabel, SignedLabel, StartDomain, Template, TemplateSource, TemplateUpdate, Trust,
};

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Occlumency domains: VMs from read-only templates with a signed trust label
    Domain {
        #[command(subcommand)]
        command: crate::commands::domain::DomainCommands,
    },
}

impl crate::commands::Area for Cmd {
    async fn run(self, ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        match self {
            Cmd::Domain { command } => run(command, ctx.api, ctx.output).await,
        }
    }
}


/// A passphrase from a file (one line) so that it is never on a command line.
fn read_passphrase(path: &str) -> Result<String> {
    let s = std::fs::read_to_string(path)?;
    Ok(s.trim_end_matches(['\n', '\r']).to_string())
}

#[derive(Clone, ValueEnum)]
pub enum ClassArg {
    Work,
    Personal,
    Vault,
    Untrusted,
    Disposable,
    Custom,
}

impl From<ClassArg> for Class {
    fn from(c: ClassArg) -> Self {
        match c {
            ClassArg::Work => Class::Work,
            ClassArg::Personal => Class::Personal,
            ClassArg::Vault => Class::Vault,
            ClassArg::Untrusted => Class::Untrusted,
            ClassArg::Disposable => Class::Disposable,
            ClassArg::Custom => Class::Custom,
        }
    }
}

#[derive(Clone, ValueEnum)]
pub enum TrustArg {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Black,
}

impl From<TrustArg> for Trust {
    fn from(t: TrustArg) -> Self {
        match t {
            TrustArg::Red => Trust::Red,
            TrustArg::Orange => Trust::Orange,
            TrustArg::Yellow => Trust::Yellow,
            TrustArg::Green => Trust::Green,
            TrustArg::Blue => Trust::Blue,
            TrustArg::Black => Trust::Black,
        }
    }
}

#[derive(Subcommand)]
pub enum DomainCommands {
    /// List domains with their label (colour name and text), state and pending template update.
    List,
    /// Create a domain from a template.
    New {
        /// Name of the domain. A disposable domain ignores it and gets a random name, so that nothing it was called is
        /// kept or logged.
        name: String,
        #[arg(long, value_enum)]
        class: ClassArg,
        #[arg(long)]
        template: String,
        /// Label colour (default: the class's colour).
        #[arg(long, value_enum)]
        trust: Option<TrustArg>,
        /// Label text (default: the class's text).
        #[arg(long)]
        text: Option<String>,
        /// Network zone: `none` (no network device) or 1 to 8 lower-case letters and digits; the bridge is hxz-<zone>. A vault is always `none`.
        #[arg(long)]
        zone: Option<String>,
        #[arg(long)]
        memory_mb: Option<u64>,
        #[arg(long)]
        cpus: Option<u32>,
        #[arg(long)]
        home_gb: Option<u64>,
    },
    /// Start a domain: its root is rebuilt from the template's current version.
    Start {
        id: String,
        /// File with the home passphrase (a domain whose home volume is encrypted with a passphrase).
        #[arg(long)]
        passphrase_file: Option<String>,
    },
    /// Show whether the home volume is encrypted, what is allowed on this host, and what losing the key means.
    HomeEncryption { id: String },
    /// Encrypt the home volume of a stopped domain (its data is copied, compared and only then switched).
    EncryptHome {
        id: String,
        /// `host-key` (a key file on the host, works with nobody present) or `passphrase` (asked at start, desktops only).
        #[arg(long)]
        mode: String,
        /// Say that you have read what losing the key means (shown by `home-encryption`).
        #[arg(long)]
        i_understand_losing_the_key_loses_the_data: bool,
        #[arg(long)]
        passphrase_file: Option<String>,
    },
    /// Back to a plain home volume.
    DecryptHome {
        id: String,
        #[arg(long)]
        passphrase_file: Option<String>,
    },
    /// Stop a domain (a disposable one is deleted with everything it had).
    Stop { id: String },
    /// Delete a stopped domain and its volumes.
    Rm { id: String },
    /// Change the label (the host signs it again).
    Label {
        id: String,
        #[arg(long, value_enum)]
        trust: TrustArg,
        #[arg(long)]
        text: String,
    },
    /// Show the signed label a viewer draws.
    ShowLabel { id: String },
    /// Manage templates.
    #[command(subcommand)]
    Template(TemplateCommands),
}

#[derive(Subcommand)]
pub enum TemplateCommands {
    List,
    /// Add a template from a qcow2 or raw image on this node.
    Add {
        name: String,
        source_path: String,
    },
    /// Add a new version; every domain uses it from its next start.
    Update {
        name: String,
        source_path: String,
    },
}

pub async fn run(command: DomainCommands, api: &ApiClient, format: &str) -> Result<()> {
    let format = output::OutputFormat::from_str(format);
    let table = matches!(format, output::OutputFormat::Table);
    match command {
        DomainCommands::List => {
            let v: Vec<DomainView> = api.get("/api/domains").await?;
            if table {
                for d in &v {
                    println!(
                        "{:<14} {:<20} {:<10} {:<8} {:<26} {:<8} {}{}",
                        d.domain.id,
                        d.domain.name,
                        d.domain.class.as_str(),
                        d.domain.label.trust.as_str(),
                        d.domain.label.text,
                        d.state,
                        d.bridge.clone().unwrap_or_else(|| "no network".into()),
                        if !d.verified {
                            "  UNVERIFIED"
                        } else if d.update_pending {
                            "  template update pending (applies at next start)"
                        } else {
                            ""
                        }
                    );
                }
            } else {
                output::print_single(&v, format)?;
            }
        }
        DomainCommands::New {
            name,
            class,
            template,
            trust,
            text,
            zone,
            memory_mb,
            cpus,
            home_gb,
        } => {
            let class: Class = class.into();
            let mut label = class.default_label();
            let given = trust.is_some() || text.is_some();
            if let Some(t) = trust {
                label.trust = t.into();
            }
            if let Some(t) = text {
                label.text = t;
            }
            let req = CreateDomain {
                name,
                class: Some(class),
                template,
                label: given.then_some(Label { ..label }),
                zone,
                memory_mb,
                cpus,
                home_gb,
            };
            let d: Domain = api.post("/api/domains", &req).await?;
            output::print_single(&d, format)?;
        }
        DomainCommands::Start {
            id,
            passphrase_file,
        } => {
            let body = StartDomain {
                passphrase: passphrase_file
                    .as_deref()
                    .map(read_passphrase)
                    .transpose()?,
            };
            let d: Domain = api.post(&format!("/api/domains/{id}/start"), &body).await?;
            output::print_single(&d, format)?;
        }
        DomainCommands::HomeEncryption { id } => {
            let i: HomeEncryptionInfo = api
                .get(&format!("/api/domains/{id}/home-encryption"))
                .await?;
            if table {
                println!("home volume: {}", i.mode);
                println!(
                    "allowed here: host-key {}, passphrase {} (desktop: {})",
                    if i.host_key_allowed { "yes" } else { "no" },
                    if i.passphrase_allowed { "yes" } else { "no" },
                    if i.desktop { "yes" } else { "no" }
                );
                println!(
                    "key directory on encrypted storage: {}",
                    if i.key_dir_encrypted { "yes" } else { "no" }
                );
                println!("\n{}", i.warning);
            } else {
                output::print_single(&i, format)?;
            }
        }
        DomainCommands::EncryptHome {
            id,
            mode,
            i_understand_losing_the_key_loses_the_data,
            passphrase_file,
        } => {
            let req = EnableHomeEncryption {
                mode,
                acknowledge_key_loss: i_understand_losing_the_key_loses_the_data,
                passphrase: passphrase_file
                    .as_deref()
                    .map(read_passphrase)
                    .transpose()?,
            };
            let d: Domain = api
                .post(&format!("/api/domains/{id}/home-encryption"), &req)
                .await?;
            output::print_single(&d, format)?;
        }
        DomainCommands::DecryptHome {
            id,
            passphrase_file,
        } => {
            let body = StartDomain {
                passphrase: passphrase_file
                    .as_deref()
                    .map(read_passphrase)
                    .transpose()?,
            };
            let d: Domain = api
                .post(&format!("/api/domains/{id}/home-encryption/disable"), &body)
                .await?;
            output::print_single(&d, format)?;
        }
        DomainCommands::Stop { id } => {
            api.post_empty(&format!("/api/domains/{id}/stop"), &())
                .await?;
            output::print_success(&format!("Stopped domain {id}"));
        }
        DomainCommands::Rm { id } => {
            api.delete(&format!("/api/domains/{id}")).await?;
            output::print_success(&format!("Deleted domain {id}"));
        }
        DomainCommands::Label { id, trust, text } => {
            let d: Domain = api
                .put(
                    &format!("/api/domains/{id}/label"),
                    &SetLabel {
                        trust: trust.into(),
                        text,
                    },
                )
                .await?;
            output::print_single(&d, format)?;
        }
        DomainCommands::ShowLabel { id } => {
            let l: SignedLabel = api.get(&format!("/api/domains/{id}/label")).await?;
            output::print_single(&l, format)?;
        }
        DomainCommands::Template(t) => match t {
            TemplateCommands::List => {
                let v: Vec<Template> = api.get("/api/domains/templates").await?;
                output::print_single(&v, format)?;
            }
            TemplateCommands::Add { name, source_path } => {
                let t: Template = api
                    .post(
                        "/api/domains/templates",
                        &TemplateSource { name, source_path },
                    )
                    .await?;
                output::print_single(&t, format)?;
            }
            TemplateCommands::Update { name, source_path } => {
                let t: Template = api
                    .post(
                        &format!("/api/domains/templates/{name}/update"),
                        &TemplateUpdate { source_path },
                    )
                    .await?;
                output::print_single(&t, format)?;
            }
        },
    }
    Ok(())
}

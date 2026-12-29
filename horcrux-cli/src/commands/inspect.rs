//! registry-order: 245
//! Read-only operator views.
use clap::Subcommand;
use serde_json::Value;

#[derive(Subcommand)]
pub enum Cmd {
    /// Inspect node health, networking, firewall and installation media
    Inspect {
        #[command(subcommand)]
        view: View,
    },
}

#[derive(Subcommand)]
pub enum View {
    /// List network interfaces
    Interfaces,
    /// Show DNS servers and search domains
    Dns,
    /// Check time synchronization
    Ntp,
    /// Check node health
    Health,
    /// Show service states
    Services,
    /// List installation ISOs
    Isos,
    /// Show firewall IP sets
    Ipsets,
    /// Show firewall address aliases
    Aliases,
    /// Show firewall defaults
    Firewall,
    /// List recent firewall events
    FirewallLog,
}
impl crate::commands::Area for Cmd {
    async fn run(self, ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        let Cmd::Inspect { view } = self;
        let path = match view {
            View::Interfaces => "/api/system/network/interfaces",
            View::Dns => "/api/system/network/dns",
            View::Ntp => "/api/system/time/ntp",
            View::Health => "/api/system/health",
            View::Services => "/api/system/services",
            View::Isos => "/api/storage/isos",
            View::Ipsets => "/api/firewall/ipsets",
            View::Aliases => "/api/firewall/aliases",
            View::Firewall => "/api/firewall/options",
            View::FirewallLog => "/api/firewall/log",
        };
        let v: Value = ctx.api.get(path).await?;
        if ctx.output == "json" {
            println!("{v:#}");
        } else {
            print!("{}", serde_yaml::to_string(&v)?);
        }
        Ok(())
    }
}

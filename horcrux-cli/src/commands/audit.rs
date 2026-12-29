//! registry-order: 220
use crate::api::ApiClient;
use crate::output::{self, format_relative_time, OutputFormat};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use tabled::Tabled;

#[derive(clap::Subcommand)]
pub enum AuditCommands {
    /// Query audit logs
    Query {
        /// Event type filter
        #[arg(short = 't', long)]
        event_type: Option<String>,
        /// User filter
        #[arg(short, long)]
        user: Option<String>,
        /// Severity filter (info, warning, error, critical)
        #[arg(short, long)]
        severity: Option<String>,
        /// Limit results
        #[arg(short, long, default_value = "50")]
        limit: usize,
    },
    /// Show failed login attempts
    FailedLogins {
        /// User filter
        #[arg(short, long)]
        user: Option<String>,
        /// Limit results
        #[arg(short, long, default_value = "20")]
        limit: usize,
    },
    /// Show security events
    Security {
        /// Limit results
        #[arg(short, long, default_value = "20")]
        limit: usize,
    },
    /// Export audit logs
    Export {
        /// Output file path
        output: String,
    },
}

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Audit log operations
    Audit {
        #[command(subcommand)]
        command: AuditCommands,
    },
}

impl crate::commands::Area for Cmd {
    async fn run(self, ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        match self {
            Cmd::Audit { command } => handle_audit_command(command, ctx.api, ctx.output).await,
        }
    }
}


#[derive(Debug, Serialize, Deserialize)]
struct AuditEvent {
    timestamp: i64,
    event_type: String,
    severity: String,
    user: Option<String>,
    source_ip: Option<String>,
    action: String,
    result: String,
    details: Option<String>,
}

#[derive(Tabled, Serialize)]
struct AuditEventRow {
    timestamp: String,
    #[tabled(rename = "type")]
    event_type: String,
    severity: String,
    user: String,
    action: String,
    result: String,
}

impl From<AuditEvent> for AuditEventRow {
    fn from(e: AuditEvent) -> Self {
        Self {
            timestamp: format_relative_time(e.timestamp),
            event_type: e.event_type,
            severity: e.severity,
            user: e.user.unwrap_or_else(|| "-".to_string()),
            action: e.action,
            result: e.result,
        }
    }
}

#[derive(Tabled, Serialize)]
struct FailedLoginRow {
    timestamp: String,
    user: String,
    source_ip: String,
    details: String,
}

impl From<AuditEvent> for FailedLoginRow {
    fn from(e: AuditEvent) -> Self {
        Self {
            timestamp: format_relative_time(e.timestamp),
            user: e.user.unwrap_or_else(|| "-".to_string()),
            source_ip: e.source_ip.unwrap_or_else(|| "-".to_string()),
            details: e.details.unwrap_or_else(|| "-".to_string()),
        }
    }
}

#[derive(Tabled, Serialize)]
struct SecurityEventRow {
    timestamp: String,
    #[tabled(rename = "type")]
    event_type: String,
    severity: String,
    action: String,
    result: String,
}

impl From<AuditEvent> for SecurityEventRow {
    fn from(e: AuditEvent) -> Self {
        Self {
            timestamp: format_relative_time(e.timestamp),
            event_type: e.event_type,
            severity: e.severity,
            action: e.action,
            result: e.result,
        }
    }
}

pub async fn handle_audit_command(
    command: AuditCommands,
    api: &ApiClient,
    output_format: &str,
) -> Result<()> {
    match command {
        AuditCommands::Query {
            event_type,
            user,
            severity,
            limit,
        } => {
            // Build query string
            let mut params = vec![format!("limit={}", limit)];
            if let Some(et) = event_type {
                params.push(format!("event_type={}", et));
            }
            if let Some(u) = user {
                params.push(format!("user={}", u));
            }
            if let Some(s) = severity {
                params.push(format!("severity={}", s));
            }
            let query = params.join("&");

            let events: Vec<AuditEvent> = api.get(&format!("/api/audit/events?{}", query)).await?;
            let format = OutputFormat::from_str(output_format);
            let rows: Vec<AuditEventRow> = events.into_iter().map(AuditEventRow::from).collect();
            output::print_output(rows, format)?;
        }
        AuditCommands::FailedLogins { user, limit } => {
            let mut params = vec![format!("limit={}", limit)];
            if let Some(u) = user {
                params.push(format!("user={}", u));
            }
            let query = params.join("&");

            let events: Vec<AuditEvent> = api
                .get(&format!("/api/audit/failed-logins?{}", query))
                .await?;
            let format = OutputFormat::from_str(output_format);
            let rows: Vec<FailedLoginRow> = events.into_iter().map(FailedLoginRow::from).collect();
            output::print_output(rows, format)?;
        }
        AuditCommands::Security { limit } => {
            let events: Vec<AuditEvent> = api
                .get(&format!("/api/audit/security-events?limit={}", limit))
                .await?;
            let format = OutputFormat::from_str(output_format);
            let rows: Vec<SecurityEventRow> =
                events.into_iter().map(SecurityEventRow::from).collect();
            output::print_output(rows, format)?;
        }
        AuditCommands::Export { output: path } => {
            // The server answers with the log; the file is written here.
            let format = if path.ends_with(".csv") {
                "csv"
            } else {
                "json"
            };
            let data = api
                .get_bytes(&format!("/api/audit/export?format={format}"))
                .await?;
            std::fs::write(&path, data).map_err(|e| anyhow::anyhow!("writing {path}: {e}"))?;
            output::print_success(&format!("Audit logs exported to {}", path));
        }
    }
    Ok(())
}

//! registry-order: 230
//! Authentication commands
use crate::api::ApiClient;
use crate::config::Config;
use crate::output;
use anyhow::Result;
use clap::Subcommand;
use serde::{Deserialize, Serialize};

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Authentication commands
    Auth {
        #[command(subcommand)]
        command: AuthCommands,
    },
}

impl crate::commands::Area for Cmd {
    fn uses_local_socket(&self) -> bool {
        false
    }
    async fn run(self, ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        match self {
            Cmd::Auth { command } => handle_auth_command(command, ctx.api, ctx.config).await,
        }
    }
}


#[derive(Subcommand)]
pub enum AuthCommands {
    /// Login to the Horcrux server
    Login {
        /// Username
        #[arg(short, long)]
        username: String,

        /// Password (will be prompted if not provided)
        #[arg(short, long)]
        password: Option<String>,

        /// Authentication realm (local, or an LDAP/AD/PAM realm name);
        /// `user@realm` works too
        #[arg(short, long)]
        realm: Option<String>,

        /// Second-factor code (authenticator app or recovery code); prompted
        /// for when the account needs one
        #[arg(long)]
        code: Option<String>,
    },

    /// Register a new user account (only if the server allows self-registration)
    Register {
        /// Username
        #[arg(short, long)]
        username: String,

        /// Email address
        #[arg(short, long)]
        email: String,

        /// Password (will be prompted if not provided)
        #[arg(short, long)]
        password: Option<String>,
    },

    /// Logout (clear stored credentials)
    Logout,

    /// Show current authentication status
    Status,

    /// Change password
    ChangePassword {
        /// Current password (will be prompted if not provided)
        #[arg(long)]
        old_password: Option<String>,

        /// New password (will be prompted if not provided)
        #[arg(long)]
        new_password: Option<String>,
    },
}

#[derive(Serialize)]
struct LoginRequest {
    username: String,
    password: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    realm: Option<String>,
}

#[derive(Deserialize)]
struct LoginResponse {
    ticket: String,
    username: String,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    tfa_setup_required: bool,
}

#[derive(Serialize)]
struct RegisterRequest {
    username: String,
    password: String,
    email: String,
}

#[derive(Serialize)]
struct ChangePasswordRequest {
    username: String,
    old_password: String,
    new_password: String,
}

pub async fn handle_auth_command(
    command: AuthCommands,
    api: &ApiClient,
    config: &mut Config,
) -> Result<()> {
    match command {
        AuthCommands::Login {
            username,
            password,
            realm,
            code,
        } => {
            let password = if let Some(pwd) = password {
                pwd
            } else {
                // Prompt for password
                use dialoguer::Password;
                Password::new().with_prompt("Password").interact()?
            };

            let request = LoginRequest {
                username: username.clone(),
                password,
                realm,
            };

            let first: serde_json::Value = api.post("/api/auth/login", &request).await?;
            let first = if first["tfa_required"].as_bool().unwrap_or(false) {
                let methods: Vec<String> =
                    serde_json::from_value(first["methods"].clone()).unwrap_or_default();
                if !methods.iter().any(|m| m == "totp" || m == "recovery") {
                    anyhow::bail!(
                        "this account only has a security key: log in through the web UI"
                    );
                }
                let code = match code {
                    Some(c) => c,
                    None => dialoguer::Input::<String>::new()
                        .with_prompt("Authenticator code (or recovery code)")
                        .interact_text()?,
                };
                let method = if code.contains('-') {
                    "recovery"
                } else {
                    "totp"
                };
                api.post(
                    "/api/auth/tfa",
                    &serde_json::json!({"ticket": first["ticket"], "method": method, "code": code}),
                )
                .await?
            } else {
                first
            };
            let response: LoginResponse = serde_json::from_value(first)?;
            if response.tfa_setup_required {
                output::print_warning(
                    "This account must set up a second factor first: open the web UI (Account Security)",
                );
            }

            // Save token to API client
            api.set_token(response.ticket.clone()).await;

            // Save token to config
            config.token = Some(response.ticket);
            config.username = Some(response.username.clone());
            config.save()?;

            output::print_success("Login successful");
            output::print_info(&format!("Username: {}", response.username));
            output::print_info(&format!("Roles: {}", response.roles.join(", ")));
        }

        AuthCommands::Register {
            username,
            email,
            password,
        } => {
            let password = if let Some(pwd) = password {
                pwd
            } else {
                // Prompt for password with confirmation
                use dialoguer::Password;
                Password::new()
                    .with_prompt("Password")
                    .with_confirmation("Confirm password", "Passwords do not match")
                    .interact()?
            };

            let request = RegisterRequest {
                username,
                password,
                email,
            };

            api.post_empty("/api/auth/register", &request).await?;

            output::print_success("Registration successful");
            output::print_info("You can now login with your credentials");
        }

        AuthCommands::Logout => {
            // Clear token from API client
            api.clear_token().await;

            // Clear token from config
            config.token = None;
            config.username = None;
            config.save()?;

            output::print_success("Logged out successfully");
        }

        AuthCommands::Status => {
            if let Some(token) = &config.token {
                if let Some(username) = &config.username {
                    output::print_success(&format!("Authenticated as: {}", username));
                    output::print_info(&format!("Token: {}...", &token[..20.min(token.len())]));
                } else {
                    output::print_warning("Token present but no username stored");
                }
            } else {
                output::print_warning("Not authenticated");
                output::print_info("Use 'horcrux auth login' to authenticate");
            }
        }

        AuthCommands::ChangePassword {
            old_password,
            new_password,
        } => {
            let username = config
                .username
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Not logged in. Use 'horcrux auth login' first"))?;

            let old_password = if let Some(pwd) = old_password {
                pwd
            } else {
                use dialoguer::Password;
                Password::new().with_prompt("Current password").interact()?
            };

            let new_password = if let Some(pwd) = new_password {
                pwd
            } else {
                use dialoguer::Password;
                Password::new()
                    .with_prompt("New password")
                    .with_confirmation("Confirm new password", "Passwords do not match")
                    .interact()?
            };

            let request = ChangePasswordRequest {
                username: username.clone(),
                old_password,
                new_password,
            };

            api.post_empty("/api/auth/password", &request).await?;

            output::print_success("Password changed successfully");
        }
    }

    Ok(())
}

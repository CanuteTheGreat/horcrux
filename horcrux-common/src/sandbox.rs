//! Shared sandbox API types.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Network {
    Off,
    #[default]
    InternetOnly,
    Full,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    pub memory_mb: Option<u64>,
    pub cpus: Option<u32>,
    pub network: Option<Network>,
    pub clipboard: Option<bool>,
    pub share: Option<String>,
    pub time_limit_secs: Option<u64>,
    pub startup_command: Option<String>,
}

impl Options {
    pub fn overlay(mut self, overrides: Self) -> Self {
        self.memory_mb = overrides.memory_mb.or(self.memory_mb);
        self.cpus = overrides.cpus.or(self.cpus);
        self.network = overrides.network.or(self.network);
        self.clipboard = overrides.clipboard.or(self.clipboard);
        self.share = overrides.share.or(self.share);
        self.time_limit_secs = overrides.time_limit_secs.or(self.time_limit_secs);
        self.startup_command = overrides.startup_command.or(self.startup_command);
        self
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Launch {
    pub preset: Option<String>,
    pub options: Options,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub console_url: String,
    pub started_at: i64,
    pub expires_at: i64,
    pub start_ms: u64,
    pub resumed: bool,
    pub options: Options,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_launch_overrides_keep_other_preset_values() {
        let preset = Options {
            cpus: Some(2),
            clipboard: Some(true),
            network: Some(Network::Full),
            ..Default::default()
        };
        let launch = preset.overlay(Options {
            network: Some(Network::Off),
            clipboard: Some(false),
            ..Default::default()
        });
        assert_eq!(launch.cpus, Some(2));
        assert_eq!(launch.clipboard, Some(false));
        assert_eq!(launch.network, Some(Network::Off));
    }

    #[test]
    fn safe_default_network_is_internet_only() {
        assert_eq!(Network::default(), Network::InternetOnly);
    }
}

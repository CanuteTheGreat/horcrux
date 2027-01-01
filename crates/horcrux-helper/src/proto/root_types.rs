//! Values of the runtime sensor (Falco), the tar bundle operations and the encrypted volume operations: the three things that
//! needed root and had no typed operation before.
use super::{clip, AbsPath, ProtoError, ZfsName};
use serde::{Deserialize, Serialize};

checked_string!(
    /// A Falco rule name (it is written into the generated configuration as a quoted string): one line, no quote, no backslash.
    SensorRule,
    |s| !s.is_empty()
        && s.len() <= 200
        && !s.chars().any(|c| c.is_control() || c == '"' || c == '\\'),
    "a Falco rule name"
);
checked_string!(
    /// An opaque tag the API gives a sensor start (what the settings were): printable ASCII, at most 1024. The helper keeps it and
    /// answers it back, so that a restarted API can tell whether the running sensor has its current settings.
    SensorTag,
    |s| !s.is_empty() && s.len() <= 1024 && s.chars().all(|c| c.is_ascii_graphic() || c == ' '),
    "a sensor settings tag"
);

/// What the helper starts Falco with. The program, the plug-in and the extra rule files are paths the policy must list; the
/// configuration file is rendered by the helper from these fields and nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SensorSettings {
    pub binary: AbsPath,
    pub plugin_dir: AbsPath,
    pub extra_rules_files: Vec<AbsPath>,
    pub disabled_rules: Vec<SensorRule>,
    /// cgroup v2 `cpu.max`, percent of one CPU.
    pub cpu_limit_percent: u32,
    /// cgroup v2 `memory.max`, MiB.
    pub memory_limit_mb: u32,
    /// CPU niceness 0 to 19.
    pub nice: u8,
    pub tag: SensorTag,
    /// Where the sensor's files live. The daemon only accepts none (its policy's `falco_dir`); a root API that calls the operation
    /// itself names the directory of its own settings.
    #[serde(default)]
    pub dir: Option<AbsPath>,
}

impl SensorSettings {
    pub fn check(&self) -> Result<(), ProtoError> {
        if self.extra_rules_files.len() > 16
            || self.disabled_rules.len() > 256
            || !(5..=800).contains(&self.cpu_limit_percent)
            || !(768..=65536).contains(&self.memory_limit_mb)
            || self.nice > 19
        {
            return Err(ProtoError::Refused(
                "sensor settings out of range (at most 16 rule files, 256 disabled rules, CPU 5-800 %, memory 768-65536 MiB, nice 0-19)"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// What `sensor_status` answers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SensorReport {
    pub running: bool,
    pub pid: Option<u32>,
    /// Unix time the running sensor started, and a counter of starts: a change of either means a new output file.
    pub since: Option<i64>,
    pub generation: u64,
    pub tag: Option<String>,
    /// The last exit of a sensor the API did not ask to stop (the text of the status and the end of its standard error).
    pub exited: Option<String>,
    pub stderr_tail: Vec<String>,
    pub limits_applied: bool,
    /// Why the resource limits are missing, if they are.
    pub limits_note: Option<String>,
    /// The file the JSON lines go to; readable by the API group.
    pub output: String,
}

/// An encrypted volume of the node: a LUKS2 volume in a file, or a natively encrypted ZFS dataset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", deny_unknown_fields)]
pub enum CryptVolume {
    Luks { image: AbsPath },
    Zfs { dataset: ZfsName },
}

/// At least 2 GiB, at most 16 TiB.
pub fn crypt_size_ok(n: u64) -> bool {
    (2u64 << 30..=16u64 << 40).contains(&n)
}

pub fn clip_for_msg(s: &str) -> String {
    clip(s)
}

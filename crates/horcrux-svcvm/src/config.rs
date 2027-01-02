//! `/etc/horcrux/occlumency/svcvm.toml`. Absent file or both VMs `enabled = false`: the crate does nothing.

use horcrux_netvm::config::{is_pci_addr, ImageSource, Restart};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// pidfile (in /run/horcrux/occlumency) of the supervisor daemon
pub const SUPERVISOR_PID: &str = "svcvmd.pid";
pub const CONFIG_PATH: &str = "/etc/horcrux/occlumency/svcvm.toml";
/// Fixed vsock CIDs of the service VMs (net VM 10, domains 1000 and up).
pub const USBVM_CID: u32 = 11;
pub const AUDIOVM_CID: u32 = 12;
/// host -> USB VM agent: `list`, `authorize`, `deauthorize`
pub const PORT_USB_AGENT: u32 = 4300;
/// host -> audio VM agent: one connection per domain stream (header line, then raw PCM)
/// host -> a domain's USB agent (the domain only LISTENS here, and only takes a connection from the host): the header line, then the device's data stream
pub const PORT_DOMAIN_USB: u32 = 4322;
pub const PORT_AUDIO_AGENT: u32 = 4310;
/// domain -> host: playback stream of the domain (the host relay listens; identity = the peer's CID)
pub const PORT_AUDIO_PLAY: u32 = 4311;
/// domain -> host: a recording request (the host decides by the `[[mic]]` rules and the owner's answer; identity = the peer's CID)
pub const PORT_AUDIO_CAPTURE: u32 = 4312;
/// host -> audio VM agent: one capture connection (header line, then raw PCM from the sound card's input)
pub const PORT_AUDIO_CAPTURE_VM: u32 = 4313;
/// status ping of the audio VM agent
pub const PORT_AUDIO_PING: u32 = 4319;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Vm {
    #[serde(default)]
    pub enabled: bool,
    /// PCI functions claimed by vfio-pci (M1 devices.list): the xHCI controller(s) / the HDA function(s)
    #[serde(default)]
    pub devices: Vec<String>,
    #[serde(default = "d_mem")]
    pub mem_mb: u32,
    #[serde(default = "d_cpus")]
    pub cpus: u32,
    /// where the image comes from: `package` (the default) = the image `sys-apps/horcrux-usbvm-image` / `horcrux-audiovm-image` installs in `image_dir`,
    /// which the HOST verifies (signature with the pinned release key, hashes, age) before it boots it, at every start; `files` = the `kernel` and
    /// `initrd` below as they are (a lab or hand-made image: nothing checks them)
    #[serde(default = "d_source")]
    pub image_source: ImageSource,
    /// where the package installs the image (empty = `/usr/share/horcrux/usbvm` or `/usr/share/horcrux/audiovm`)
    #[serde(default)]
    pub image_dir: PathBuf,
    /// the host's own copy of the verified images, active + previous (empty = `/var/lib/horcrux/occlumency/usbvm/images` or `.../audiovm/images`)
    #[serde(default)]
    pub image_store: PathBuf,
    /// immutable kernel + initramfs: no disk, nothing persists, a restart is a fresh machine (used with `image_source = "files"` only)
    #[serde(default)]
    pub kernel: PathBuf,
    #[serde(default)]
    pub initrd: PathBuf,
    /// extra kernel command line (no `init=`, `root=`, `console=`, no commas)
    #[serde(default)]
    pub append: String,
    /// `true` lets the VM start as root without the seccomp sandbox when the unprivileged launch is impossible. Default false: fail closed.
    #[serde(default)]
    pub allow_unisolated: bool,
    #[serde(default)]
    pub restart: Restart,
    #[serde(default = "d_hang")]
    pub hang_secs: u64,
    #[serde(default = "d_boot")]
    pub boot_secs: u64,
    /// USB VM only: seconds a prompt (new keyboard, storage without a chosen domain) waits for the owner; then it is DENIED
    #[serde(default = "d_prompt")]
    pub prompt_timeout_secs: u64,
    /// USB VM only: a report with more devices than this is dropped whole (a lying VM)
    #[serde(default = "d_maxdev")]
    pub max_devices: usize,
}
fn d_key() -> PathBuf {
    "/usr/share/openpgp-keys/errantsolutions.asc".into()
}
fn d_source() -> ImageSource {
    ImageSource::Package
}
fn d_prompt() -> u64 {
    120
}
fn d_maxdev() -> usize {
    32
}
fn d_mem() -> u32 {
    256
}
fn d_cpus() -> u32 {
    1
}
fn d_boot() -> u64 {
    120
}
fn d_hang() -> u64 {
    30
}
fn usb_default() -> Vm {
    Vm {
        enabled: false,
        devices: vec![],
        mem_mb: d_mem(),
        cpus: d_cpus(),
        image_source: d_source(),
        image_dir: "/usr/share/horcrux/usbvm".into(),
        image_store: "/var/lib/horcrux/occlumency/usbvm/images".into(),
        kernel: "/var/lib/horcrux/occlumency/usbvm/vmlinuz".into(),
        initrd: "/var/lib/horcrux/occlumency/usbvm/initrd.img".into(),
        append: String::new(),
        allow_unisolated: false,
        restart: Restart::default(),
        hang_secs: d_hang(),
        boot_secs: d_boot(),
        prompt_timeout_secs: d_prompt(),
        max_devices: d_maxdev(),
    }
}
fn audio_default() -> Vm {
    Vm {
        image_dir: "/usr/share/horcrux/audiovm".into(),
        image_store: "/var/lib/horcrux/occlumency/audiovm/images".into(),
        kernel: "/var/lib/horcrux/occlumency/audiovm/vmlinuz".into(),
        initrd: "/var/lib/horcrux/occlumency/audiovm/initrd.img".into(),
        ..usb_default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// the OpenPGP public key(s) a packaged image's manifest must be signed with (the release key; several during a key change). Same file as the net VM's.
    #[serde(default = "d_key")]
    pub trust_key: PathBuf,
    #[serde(default = "usb_default")]
    pub usb: Vm,
    #[serde(default = "audio_default")]
    pub audio: Vm,
}
impl Default for Config {
    fn default() -> Self {
        Config {
            trust_key: d_key(),
            usb: usb_default(),
            audio: audio_default(),
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let mut c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        // an empty path means "the packaged image of that VM"
        for (v, d) in [(&mut c.usb, usb_default()), (&mut c.audio, audio_default())] {
            if v.kernel.as_os_str().is_empty() {
                v.kernel = d.kernel;
            }
            if v.initrd.as_os_str().is_empty() {
                v.initrd = d.initrd;
            }
            if v.image_dir.as_os_str().is_empty() {
                v.image_dir = d.image_dir;
            }
            if v.image_store.as_os_str().is_empty() {
                v.image_store = d.image_store;
            }
        }
        c.validate()?;
        Ok(c)
    }
    /// `Ok(None)` when the file is absent: not an error.
    pub fn load(path: &str) -> Result<Option<Config>, String> {
        match std::fs::read_to_string(path) {
            Ok(t) => Config::parse(&t).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{path}: {e}")),
        }
    }
    pub fn any_enabled(&self) -> bool {
        self.usb.enabled || self.audio.enabled
    }
    pub fn validate(&self) -> Result<(), String> {
        for (name, v) in [("usb", &self.usb), ("audio", &self.audio)] {
            if v.enabled && v.devices.is_empty() {
                return Err(format!(
                    "[{name}] is enabled but names no PCI function (devices = [...])"
                ));
            }
            if let Some(d) = v.devices.iter().find(|d| !is_pci_addr(d)) {
                return Err(format!("[{name}] devices: {d:?} is not a PCI address"));
            }
            if !(64..=4096).contains(&v.mem_mb) || !(1..=4).contains(&v.cpus) {
                return Err(format!("[{name}] mem_mb 64..4096 and cpus 1..4"));
            }
            if v.append
                .split_whitespace()
                .any(|w| w.starts_with("usbcore."))
            {
                return Err(format!(
                    "[{name}] append: usbcore.* is the host's: every USB device starts unauthorized and only the host approves"
                ));
            }
            if v.append.contains(',')
                || v.append.split_whitespace().any(|w| {
                    ["init=", "root=", "console="]
                        .iter()
                        .any(|p| w.starts_with(p))
                })
            {
                return Err(format!(
                    "[{name}] append: no commas, no init=, root= or console="
                ));
            }
            if v.restart.backoff_secs.is_empty() {
                return Err(format!("[{name}] restart.backoff_secs must not be empty"));
            }
            if v.hang_secs < 5 || v.boot_secs < 10 {
                return Err(format!("[{name}] hang_secs >= 5 and boot_secs >= 10"));
            }
        }
        // one function cannot belong to two VMs
        if let Some(d) = self
            .usb
            .devices
            .iter()
            .find(|d| self.audio.devices.contains(d))
        {
            return Err(format!(
                "{d} is listed for both the USB VM and the audio VM"
            ));
        }
        if !(1..=64).contains(&self.usb.max_devices)
            || !(5..=3600).contains(&self.usb.prompt_timeout_secs)
        {
            return Err("usb.max_devices 1..64, usb.prompt_timeout_secs 5..3600".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_all_off() {
        let c = Config::parse("").unwrap();
        assert!(!c.any_enabled());
        assert_eq!(c.usb.max_devices, 32);
    }
    #[test]
    fn the_packaged_image_is_the_default_and_its_places_are_per_vm() {
        let c = Config::parse(
            "[usb]\nenabled = true\ndevices = [\"0000:00:04.0\"]\n[audio]\nimage_dir = \"/x\"\n",
        )
        .unwrap();
        assert_eq!(c.usb.image_source, ImageSource::Package);
        assert_eq!(c.audio.image_source, ImageSource::Package);
        assert_eq!(c.usb.image_dir, PathBuf::from("/usr/share/horcrux/usbvm"));
        assert_eq!(c.audio.image_dir, PathBuf::from("/x"));
        assert_eq!(
            c.audio.image_store,
            PathBuf::from("/var/lib/horcrux/occlumency/audiovm/images")
        );
        assert_eq!(
            c.trust_key,
            PathBuf::from("/usr/share/openpgp-keys/errantsolutions.asc")
        );
        let f = Config::parse("[usb]\nimage_source = \"files\"\n").unwrap();
        assert_eq!(f.usb.image_source, ImageSource::Files);
    }
    #[test]
    fn a_vm_needs_a_device_and_a_real_address() {
        assert!(Config::parse("[usb]\nenabled = true\n").is_err());
        assert!(Config::parse("[usb]\nenabled = true\ndevices = [\"eth0\"]\n").is_err());
        let c = Config::parse("[usb]\nenabled = true\ndevices = [\"0000:00:04.0\"]\n").unwrap();
        assert!(c.usb.enabled && !c.audio.enabled);
    }
    #[test]
    fn unknown_keys_and_unsafe_append_are_refused() {
        assert!(Config::parse("[usb]\nbogus = 1\n").is_err());
        assert!(Config::parse("[audio]\nappend = \"root=/dev/sda\"\n").is_err());
        assert!(Config::parse("[audio]\nappend = \"a,b\"\n").is_err());
        // a later usbcore.authorized_default=1 would undo the lockout of the USB VM's kernel
        assert!(Config::parse("[usb]\nenabled = true\ndevices = [\"0000:00:04.0\"]\nappend = \"usbcore.authorized_default=1\"\n").is_err());
    }
    #[test]
    fn one_function_for_one_vm_only() {
        let t = "[usb]\nenabled = true\ndevices = [\"0000:00:04.0\"]\n[audio]\nenabled = true\ndevices = [\"0000:00:04.0\"]\n";
        assert!(Config::parse(t).unwrap_err().contains("both"));
    }
    #[test]
    fn the_reserved_ports_do_not_collide_with_policy_or_netvm() {
        // policy lane: 4100-4199, net VM: 4040/4041
        for p in [
            PORT_USB_AGENT,
            PORT_AUDIO_AGENT,
            PORT_AUDIO_PLAY,
            PORT_AUDIO_CAPTURE,
            PORT_AUDIO_CAPTURE_VM,
            PORT_AUDIO_PING,
        ] {
            assert!((4300..4400).contains(&p));
        }
    }
}

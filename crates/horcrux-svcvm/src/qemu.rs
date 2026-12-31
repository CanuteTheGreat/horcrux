//! The two service VMs' QEMU command lines. Like the net VM: no disk, no login, no console input, no network device at all; the claimed PCI function
//! by vfio-pci, one vsock device, nothing else (`-nodefaults`). Started through the unprivileged launcher (`horcrux_vm::vm::isolation`).

use crate::config::{Vm, AUDIOVM_CID, USBVM_CID};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Usb,
    Audio,
}
impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Usb => "usbvm",
            Kind::Audio => "audiovm",
        }
    }
    /// QEMU `process=` name; also what the supervisor looks for in /proc/PID/cmdline before it signals a pid
    pub fn process(self) -> &'static str {
        match self {
            Kind::Usb => "hx-usbvm",
            Kind::Audio => "hx-audiovm",
        }
    }
    /// the image this VM boots (horcrux_netvm::image: one check for all three VMs)
    pub fn image(self) -> horcrux_netvm::image::ImageKind {
        match self {
            Kind::Usb => horcrux_netvm::image::USBVM,
            Kind::Audio => horcrux_netvm::image::AUDIOVM,
        }
    }
    /// file in the run directory with what the last image check found
    pub fn image_note(self) -> &'static str {
        match self {
            Kind::Usb => "usbvm-image.json",
            Kind::Audio => "audiovm-image.json",
        }
    }
    pub fn cid(self) -> u32 {
        match self {
            Kind::Usb => USBVM_CID,
            Kind::Audio => AUDIOVM_CID,
        }
    }
}

pub struct Paths {
    pub run: PathBuf,
    pub log: PathBuf,
}
impl Paths {
    pub fn system() -> Paths {
        Paths {
            run: PathBuf::from(horcrux_netvm::status::RUN_DIR),
            log: PathBuf::from("/var/log/horcrux"),
        }
    }
    pub fn pidfile(&self, k: Kind) -> PathBuf {
        self.run.join(format!("{}.pid", k.name()))
    }
    pub fn qmp(&self, k: Kind) -> PathBuf {
        self.run.join(format!("{}.qmp", k.name()))
    }
    pub fn console(&self, k: Kind) -> PathBuf {
        self.log.join(format!("{}-console.log", k.name()))
    }
    pub fn qemu_log(&self, k: Kind) -> PathBuf {
        self.log.join(format!("{}-qemu.log", k.name()))
    }
    pub fn status(&self, k: Kind) -> PathBuf {
        self.run.join(format!("{}-status.json", k.name()))
    }
}

/// The QEMU arguments (without the binary). Pure: unit-tested against what `isolation::scan` must see.
pub fn args(k: Kind, v: &Vm, p: &Paths) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut push = |x: &str| a.push(x.to_string());
    push("-name");
    push(&format!("{},process={}", k.process(), k.process()));
    push("-machine");
    push("q35,accel=kvm");
    push("-cpu");
    push("host");
    push("-m");
    push(&v.mem_mb.to_string());
    push("-smp");
    push(&v.cpus.to_string());
    for f in ["-nodefaults", "-no-user-config", "-no-reboot"] {
        push(f);
    }
    push("-display");
    push("none");
    push("-kernel");
    push(&v.kernel.to_string_lossy());
    push("-initrd");
    push(&v.initrd.to_string_lossy());
    // The USB VM's kernel must not bind a driver to a device nobody approved: every new device starts unauthorized and the host decides.
    let guard = match k {
        Kind::Usb => "usbcore.authorized_default=0",
        Kind::Audio => "",
    };
    let append = format!(
        "console=ttyS0 quiet panic=-1 hx_role={} {} {guard}",
        match k {
            Kind::Usb => "usb",
            Kind::Audio => "audio",
        },
        v.append
    );
    push("-append");
    push(&append.split_whitespace().collect::<Vec<_>>().join(" "));
    // append: every boot of a restarting VM stays in the log (the lab proves nothing was ever authorized in ANY of them)
    push("-chardev");
    push(&format!(
        "file,id=hxcon,path={},append=on",
        p.console(k).display()
    ));
    push("-serial");
    push("chardev:hxcon");
    push("-qmp");
    push(&format!("unix:{},server,nowait", p.qmp(k).display()));
    push("-pidfile");
    push(&p.pidfile(k).to_string_lossy());
    for d in &v.devices {
        push("-device");
        push(&format!("vfio-pci,host={d}"));
    }
    push("-device");
    push(&format!("vhost-vsock-pci,guest-cid={}", k.cid()));
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn p() -> Paths {
        Paths {
            run: "/run/x".into(),
            log: "/var/log/x".into(),
        }
    }
    fn vm(dev: &str) -> Vm {
        let mut c = Config::default();
        c.usb.devices = vec![dev.into()];
        c.usb
    }

    #[test]
    fn the_usb_vm_gets_the_controller_a_vsock_and_starts_every_device_unauthorized() {
        let s = args(Kind::Usb, &vm("0000:00:04.0"), &p()).join(" ");
        assert!(s.contains("-nodefaults") && s.contains("-device vfio-pci,host=0000:00:04.0"));
        assert!(s.contains("vhost-vsock-pci,guest-cid=11"));
        assert!(s.contains("usbcore.authorized_default=0"));
        assert!(s.contains("-name hx-usbvm,process=hx-usbvm"));
    }
    #[test]
    fn the_guard_comes_last_so_no_extra_argument_can_undo_it_and_every_boot_stays_in_the_console_log(
    ) {
        let mut v = vm("0000:00:04.0");
        v.append = "hx_lab=1".into();
        let s = args(Kind::Usb, &v, &p()).join(" ");
        let a = s.find("hx_lab=1").unwrap();
        let g = s.find("usbcore.authorized_default=0").unwrap();
        assert!(g > a, "{s}");
        assert!(s.contains("-chardev file,id=hxcon,path=/var/log/x/usbvm-console.log,append=on -serial chardev:hxcon"), "{s}");
    }
    #[test]
    fn the_audio_vm_has_its_own_cid_and_no_usb_guard() {
        let s = args(Kind::Audio, &vm("0000:00:05.0"), &p()).join(" ");
        assert!(s.contains("guest-cid=12") && s.contains("hx_role=audio"));
        assert!(!s.contains("authorized_default"));
    }
    #[test]
    fn no_disk_no_network_no_display_no_input() {
        for k in [Kind::Usb, Kind::Audio] {
            let s = args(k, &vm("0000:00:04.0"), &p()).join(" ");
            for bad in [
                "-drive",
                "-hda",
                "-cdrom",
                "-netdev",
                "virtio-net",
                "-vnc",
                "-spice",
                "-monitor",
                "-daemonize",
                "-audiodev",
            ] {
                assert!(!s.contains(bad), "{k:?} has {bad}");
            }
            assert!(
                !s.split(' ').any(|t| t == "-usb"),
                "no USB bus of its own either"
            );
            assert!(
                s.contains("-chardev file,id=hxcon,path=") && s.contains("-serial chardev:hxcon"),
                "serial is output-only to a file"
            );
        }
    }
    #[test]
    fn append_cannot_split_the_option() {
        let mut v = vm("0000:00:04.0");
        v.append = "quiet loglevel=8".into();
        let a = args(Kind::Usb, &v, &p());
        let i = a.iter().position(|x| x == "-append").unwrap();
        assert!(!a[i + 1].contains(',') && a[i + 1].contains("loglevel=8"));
    }
    #[cfg(feature = "supervisor")]
    #[test]
    fn the_isolation_scanner_finds_the_vfio_function_and_no_other_blocker() {
        for k in [Kind::Usb, Kind::Audio] {
            let a = args(k, &vm("0000:00:04.0"), &p());
            let needs = horcrux_vm::vm::isolation::scan(&a);
            let real: Vec<_> = needs
                .blockers
                .iter()
                .filter(|b| !b.contains("has no IOMMU group"))
                .collect();
            assert!(real.is_empty(), "{k:?}: {:?}", needs.blockers);
            assert!(needs.taps.is_empty(), "a service VM has no tap");
        }
    }
}

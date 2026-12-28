#![no_main]
//! The helper's check of a QEMU command line, with a policy whose roots do not exist: nothing that names a host file, device or
//! socket may be accepted, whatever the arguments look like, and the check never panics.
use horcrux_helper::ops::{vm::command_line_accepted, Ctx};
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{AbsPath, VmId};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut p = Policy::builtin();
    p.rw_roots = vec!["/nonexistent-hx/vms".into()];
    p.ro_roots = vec!["/nonexistent-hx/iso".into()];
    p.socket_roots = vec!["/nonexistent-hx/vms".into()];
    p.run_dir = "/nonexistent-hx/run".into();
    p.devices = vec![];
    p.qemu_binaries = vec!["/usr/bin/qemu-system-x86_64".into()];
    let ctx = Ctx::new(p);
    let args: Vec<String> = String::from_utf8_lossy(data).split('\n').map(|s| s.to_string()).collect();
    let vm = VmId::new("vm-1").unwrap();
    let bin = AbsPath::new("/usr/bin/qemu-system-x86_64").unwrap();
    if command_line_accepted(&ctx, &vm, &bin, &args) {
        let needs = horcrux_isolate::scan(&args);
        assert!(
            needs.files.is_empty() && needs.devices.is_empty() && needs.binds.is_empty() && needs.chains.is_empty(),
            "accepted a command line that names host files: {args:?}"
        );
        // the runtime files may only be this VM's
        for pre in &needs.precreate {
            assert!(pre.starts_with("/nonexistent-hx/run"), "{pre:?}");
        }
    }
});

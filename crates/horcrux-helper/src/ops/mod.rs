//! The operations. `execute` is the only entry point: it takes a parsed [`Request`] and answers with a [`Reply`]; every refusal is a
//! reply, never a panic. The same code runs in the daemon (checks on, caller by socket credentials) and in-process in a root API
//! (`Ctx::direct`, checks off: today's behaviour, same code path).
pub mod backup;
pub mod btrfs;
pub mod ceph;
pub mod cephadm;
pub mod crypt;
pub mod directory;
pub mod diskguard;
pub mod dnsmasq;
pub mod engine;
pub mod falco;
pub mod fence;
pub mod ifcfg;
pub mod image;
pub mod iscsi;
pub mod keytab;
pub mod libvirt;
pub mod lvm;
pub mod mgmt;
pub mod mounts;
pub mod nas;
pub mod nas_config;
pub mod nasquota;
pub mod nastarget;
pub mod naszfs;
pub mod net;
pub mod ovs;
pub mod own;
pub mod san;
pub mod scan;
pub mod sdn;
pub mod sec;
pub mod services;
pub mod tap;
pub mod tar;
pub mod tarwalk;
pub mod vm;
pub mod vxlan;
pub mod zfs;

use crate::policy::Policy;
use crate::proto::{Code, Op, Reply, Request};
use std::sync::Mutex;

#[derive(Debug)]
pub struct OpError {
    pub code: Code,
    pub msg: String,
}

impl OpError {
    pub fn refused(m: impl Into<String>) -> Self {
        OpError {
            code: Code::Refused,
            msg: m.into(),
        }
    }
    pub fn failed(m: impl Into<String>) -> Self {
        OpError {
            code: Code::Failed,
            msg: m.into(),
        }
    }
    pub fn needs_root(m: impl Into<String>) -> Self {
        OpError {
            code: Code::NeedsRoot,
            msg: m.into(),
        }
    }
}

pub type OpResult = Result<serde_json::Value, OpError>;

pub struct Ctx {
    /// The scan mounts that are held: (mount directory, what to give back). At most [`scan::MAX_SCANS`].
    scan: Mutex<Vec<(std::path::PathBuf, String)>>,
    /// Held while one scan is being attached: another request is answered at once instead of waiting behind it.
    scan_attach: Mutex<()>,
    pub policy: Policy,
    /// Check requests against the policy (daemon). Off in the in-process mode of a root API.
    pub enforce: bool,
    pub net: tap::TapEnv,
    pub store: own::StorageEnv,
    /// A frame must arrive in full within this time (tests shorten it).
    pub frame_timeout: std::time::Duration,
    /// Operations on one VM never run at the same time (a launch racing a stop or a release).
    locks: Mutex<std::collections::HashMap<String, std::sync::Arc<Mutex<()>>>>,
}

impl Ctx {
    pub fn new(policy: Policy) -> Ctx {
        Ctx {
            scan: Mutex::new(Vec::new()),
            scan_attach: Mutex::new(()),
            policy,
            enforce: true,
            net: tap::TapEnv::system(),
            store: own::StorageEnv::system(),
            frame_timeout: crate::server::FRAME_TIMEOUT,
            locks: Mutex::new(Default::default()),
        }
    }
    /// A root API that calls the operations itself: its own node defaults, no policy check.
    pub fn direct() -> Ctx {
        own::inherit_path();
        Ctx {
            enforce: false,
            ..Ctx::new(Policy::builtin())
        }
    }
    fn vm_lock(&self, vm: &str) -> std::sync::Arc<Mutex<()>> {
        let mut m = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        m.entry(vm.to_string()).or_default().clone()
    }
}

pub fn execute(ctx: &Ctx, req: Request) -> Reply {
    let id = req.id;
    let name = req.call.name();
    let lock = req.call.lock_key().map(|k| ctx.vm_lock(&k));
    let _guard = lock
        .as_ref()
        .map(|l| l.lock().unwrap_or_else(|e| e.into_inner()));
    let r = match &req.call {
        Op::LinkMtu { name, mtu } => ifcfg::link_mtu(ctx, name, *mtu),
        Op::AddrFlush { dev } => ifcfg::addr_flush(ctx, dev),
        Op::CephAdminRead { verb } => cephadm::read(ctx, *verb),
        Op::CephAdmin { act } => cephadm::act(ctx, act),
        Op::CephOsdLocal { act } => cephadm::local(ctx, act),
        Op::ServiceControl { unit, verb } => services::control(ctx, *unit, *verb),
        Op::ServiceControlLocal { name, verb } => services::control_local(ctx, name, *verb),
        Op::HostPower { action } => services::power(ctx, *action),
        Op::DirectoryJoin {
            domain,
            admin_user,
            password,
            computer_ou,
            no_dns_updates,
        } => directory::join(
            ctx,
            domain,
            admin_user,
            password,
            computer_ou.as_ref(),
            *no_dns_updates,
        ),
        Op::DirectoryLeave {} => directory::leave(ctx),
        Op::DirectoryMachine { verb } => keytab::machine(ctx, verb),
        Op::KeytabInstall {
            name,
            principal,
            password,
            kvno,
            enctypes,
        } => keytab::install(ctx, name, principal, password, *kvno, enctypes),
        Op::KeytabRemove { name, principal } => keytab::remove(ctx, name, principal),
        Op::KeytabList { name } => keytab::list(ctx, name),
        Op::NasUser { act } => nas::user(ctx, act),
        Op::PathAcl {
            path,
            owner,
            group,
            mode,
            recursive,
            acl,
        } => nas::path_acl(
            ctx,
            path.as_path(),
            owner.as_ref(),
            group.as_ref(),
            *mode,
            *recursive,
            acl.as_ref(),
        ),
        Op::ConfigInstall { target, name, text } => nas_config::install(ctx, *target, name, text),
        Op::ConfigRemove { target, name } => nas_config::remove(ctx, *target, name),
        Op::Engine { engine, call } => engine::run(ctx, *engine, call),
        Op::ClusterQuery { verb } => services::cluster(ctx, *verb),
        Op::KernelLog { lines } => services::kernel_log(ctx, *lines),
        Op::IpmiQuery { verb } => services::ipmi(ctx, *verb),
        Op::FenceAction {
            agent,
            target,
            verb,
            dry_run,
        } => fence::run(ctx, *agent, target, *verb, *dry_run),
        Op::DnsmasqRun { dir, net } => dnsmasq::run(ctx, dir, net),
        Op::DnsmasqStop { dir, id, purge } => dnsmasq::stop(ctx, dir, id, *purge),
        Op::SensorStart { settings } => falco::start(ctx, settings),
        Op::SensorStop {} => falco::stop(ctx),
        Op::SensorStatus {} => falco::status(ctx),
        Op::CryptVolumeQuery { volume } => crypt::query(ctx, volume),
        Op::CryptVolumeCreate {
            volume,
            mountpoint,
            size_bytes,
        } => crypt::create(ctx, volume, mountpoint, *size_bytes),
        Op::CryptVolumeOpen { volume, mountpoint } => crypt::open(ctx, volume, mountpoint),
        Op::TarExtract { archive, stage } => tar::extract(ctx, archive, stage),
        Op::TarCreate { stage, archive } => tar::create(ctx, stage, archive),
        Op::MgmtApply {
            record,
            live,
            timeout_secs,
        } => mgmt::apply(ctx, record, *live, *timeout_secs),
        Op::NetguardTryApply {
            record,
            confirm,
            rollback_secs,
            timeout_secs,
        } => mgmt::try_apply(ctx, record, *confirm, *rollback_secs, *timeout_secs),
        Op::NetguardAnswer { verb } => mgmt::answer(ctx, *verb),
        Op::BondCreate {
            name,
            mode,
            miimon,
            xmit_hash_policy,
        } => net::bond_create(ctx, name, *mode, *miimon, *xmit_hash_policy),
        Op::SecBlock { table, change } => sec::sec_block(ctx, table, change),
        Op::AuditQuery { verb } => sec::audit_query(ctx, *verb),
        Op::AuditDelete { kind } => sec::audit_delete(ctx, *kind),
        Op::AuditLoad { rules, file } => sec::audit_load(ctx, rules, file),
        Op::AuditRemoveFile { file } => sec::audit_remove_file(ctx, file),
        Op::BootEnv { verb } => sec::boot_env(ctx, verb),
        Op::AuditSearch { reset } => sec::audit_search(ctx, *reset),
        Op::IntegrityRun {
            verb,
            params,
            program,
        } => sec::integrity_run(ctx, *verb, params, program.as_ref()),
        Op::HostAdmin { verb } => sec::host_admin(ctx, *verb),
        Op::RoleMigrate { verb } => sec::role_migrate(ctx, verb),
        Op::DiskSmart { device, verb } => sec::disk_smart(ctx, device, verb),
        Op::UpdateEngine { verb, setting } => sec::update_engine(ctx, *verb, setting.as_ref()),
        Op::LibvirtUndefine { domain } => libvirt::undefine(ctx, domain),
        Op::SysGroupMember { group, user, add } => services::membership(ctx, group, user, *add),
        Op::ScanMount { image, ro } => scan::mount(ctx, image, *ro),
        Op::ScanUnmount { mountpoint } => scan::unmount(ctx, mountpoint.as_ref()),
        Op::InterfaceAddress {
            dev,
            addr,
            prefix,
            add,
            nodad,
        } => net::address(ctx, dev, *addr, *prefix, *add, *nodad),
        Op::PortVlans {
            port,
            first,
            last,
            add,
            local,
        } => net::port_vlans(ctx, port, *first, *last, *add, *local),
        Op::ImageCompare { src, dst, format } => image::compare(ctx, src, dst, *format),
        Op::ImageFlatten { src, dst } => image::flatten(ctx, src, dst),
        Op::ImageIngest {
            src,
            dst,
            size_bytes,
            vm_id,
        } => image::ingest(ctx, src, dst, *size_bytes, vm_id.as_ref()),
        Op::LxcInitPid { name, lxc_path } => sdn::lxc_init_pid(ctx, name, lxc_path.as_ref()),
        Op::Ping {} => Ok(serde_json::json!({"pong": true, "enforce": ctx.enforce})),
        Op::VmLaunch {
            vm_id,
            binary,
            args,
        } => vm::launch(ctx, vm_id, binary, args),
        Op::VmStop {
            vm_id,
            term_grace_ms,
            kill_grace_ms,
        } => vm::stop(ctx, vm_id, *term_grace_ms, *kill_grace_ms),
        Op::VmRelease { vm_id } => vm::release(ctx, vm_id),
        Op::VmForget { vm_id } => vm::forget(ctx, vm_id),
        Op::VmGrant {
            vm_id,
            path,
            access,
        } => vm::grant(ctx, vm_id, path, *access),
        Op::VmGrantViaSocket { qmp, path, access } => vm::grant_via_socket(ctx, qmp, path, *access),
        Op::VmGrantUsb {
            vm_id,
            vendor,
            product,
        } => vm::grant_usb(ctx, vm_id, *vendor, *product),
        Op::TapCreate {
            vm_id,
            index,
            bridge,
            vlan,
            rate_mbps,
            queues,
        } => tap::create(ctx, vm_id, *index, bridge, *vlan, *rate_mbps, *queues),
        Op::TapRemoveAll { vm_id } => tap::remove_all(ctx, vm_id),
        Op::BridgeCreate {
            name,
            vlan_filtering,
            up,
        } => net::bridge_create(ctx, name, *vlan_filtering, *up),
        Op::LinkDelete { name } => net::link_delete(ctx, name),
        Op::LinkSetState { name, up } => net::link_set_state(ctx, name, *up),
        Op::BridgePortAdd { bridge, port } => net::bridge_port_add(ctx, bridge, port),
        Op::BridgePortRemove { port } => net::bridge_port_remove(ctx, port),
        Op::BridgeVlanFiltering { bridge, on } => net::bridge_vlan_filtering(ctx, bridge, *on),
        Op::VlanCreate {
            parent,
            id,
            name,
            protocol,
        } => net::vlan_create(ctx, parent, *id, name, *protocol),
        Op::VxlanLink {
            name,
            vni,
            port,
            local,
            bridge,
        } => sdn::vxlan_link(ctx, name, *vni, *port, local.as_ref(), bridge),
        Op::FdbFlood { dev, dst, add } => sdn::fdb_flood(ctx, dev, dst, *add),
        Op::LinkIpv6Off { dev } => sdn::ipv6_off(ctx, dev),
        Op::IpForwardOn {} => sdn::ip_forward_on(ctx),
        Op::RouteDefaultSet { via, dev } => net::route_default_set(ctx, via, dev),
        Op::Nft { cmd } => net::nft(ctx, cmd),
        Op::NftRuleset { script, check_only } => net::nft_ruleset(ctx, script, *check_only),
        Op::ModuleLoad { name } => net::module_load(ctx, name),
        Op::DiskOwnerRelease { path } => vm::disk_owner_release(ctx, path),
        Op::ImageCreate {
            path,
            format,
            size_bytes,
            backing,
            backing_format,
            vm_id,
        } => image::create(
            ctx,
            path,
            *format,
            *size_bytes,
            backing.as_ref(),
            *backing_format,
            vm_id.as_ref(),
        ),
        Op::ImageResize {
            path,
            format,
            size_bytes,
        } => image::resize(ctx, path, *format, *size_bytes),
        Op::ImageConvert {
            src,
            dst,
            format,
            vm_id,
            src_format,
            from_snapshot,
            progress: _,
        } => image::convert(
            ctx,
            src,
            dst,
            *format,
            vm_id.as_ref(),
            *src_format,
            from_snapshot.as_ref(),
        ),
        Op::ImageCopy { src, dst, vm_id } => image::copy(ctx, src, dst, vm_id.as_ref()),
        Op::ImageInfo { path } => image::info(ctx, path),
        Op::ImageDelete { path } => image::delete(ctx, path),
        Op::AnswersIso {
            path,
            file_name,
            content,
            vm_id,
        } => image::answers_iso(ctx, path, file_name, content, vm_id.as_ref()),
        Op::CloudInitIso {
            path,
            user_data,
            meta_data,
            network_config,
            vm_id,
        } => image::cloud_init_iso(
            ctx,
            path,
            user_data,
            meta_data,
            network_config.as_ref(),
            vm_id.as_ref(),
        ),
        Op::ZfsVolumeCreate {
            dataset,
            size_bytes,
            sparse,
            vm_id,
        } => zfs::volume_create(ctx, dataset, *size_bytes, *sparse, vm_id.as_ref()),
        Op::ZfsDestroy { dataset, recursive } => zfs::destroy(ctx, dataset, *recursive),
        Op::ZfsSnapshot { dataset, snap } => zfs::snapshot(ctx, dataset, snap),
        Op::ZfsSnapshotDestroy { dataset, snap } => zfs::snapshot_destroy(ctx, dataset, snap),
        Op::ZfsRollback {
            dataset,
            snap,
            destroy_newer,
        } => zfs::rollback(ctx, dataset, snap, *destroy_newer),
        Op::ZfsClone {
            dataset,
            snap,
            target,
        } => zfs::clone(ctx, dataset, snap, target),
        Op::ZfsCopy {
            dataset,
            snap,
            target,
        } => zfs::copy(ctx, dataset, snap, target),
        Op::ZfsVolumeResize {
            dataset,
            size_bytes,
        } => zfs::resize(ctx, dataset, *size_bytes),
        Op::ZfsSetCompression {
            dataset,
            compression,
        } => zfs::set_compression(ctx, dataset, compression),
        Op::ZfsSendToFile {
            dataset,
            snap,
            from_snap,
            path,
        } => zfs::send_to_file(ctx, dataset, snap, from_snap.as_ref(), path),
        Op::ZfsReceiveFromFile { path, target } => zfs::receive_from_file(ctx, path, target),
        Op::ZpoolScrub { pool, stop } => zfs::scrub(ctx, pool, *stop),
        Op::ZfsQuery { query } => zfs::query(ctx, query),
        Op::ZpoolCreate {
            pool,
            layout,
            devices,
        } => diskguard::zpool_create(ctx, pool, *layout, devices),
        Op::DiskWipe { device } => diskguard::disk_wipe(ctx, device),
        Op::ZfsFsCreate { dataset } => naszfs::fs_create(ctx, dataset),
        Op::ZpoolDestroy { pool } => naszfs::pool_destroy(ctx, pool),
        Op::ZfsSetProp {
            dataset,
            prop,
            value,
        } => naszfs::set_prop(ctx, dataset, *prop, value),
        Op::ZfsSetQuota {
            dataset,
            kind,
            limit,
        } => naszfs::set_quota(ctx, dataset, kind, *limit),
        Op::ZfsHold {
            dataset,
            snap,
            tag,
            release,
        } => naszfs::hold(ctx, dataset, snap, tag, *release),
        Op::ZfsNasRead { read } => naszfs::read(ctx, read),
        Op::ZfsAdopt { step } => zfs::adopt_step(ctx, step),
        Op::Mount { spec, target } => mounts::mount(ctx, spec, target),
        Op::Umount { target } => mounts::umount(ctx, target),
        Op::RbdCreate {
            pool,
            image,
            size_bytes,
        } => ceph::create(ctx, pool, image, *size_bytes),
        Op::RbdRemove { pool, image } => ceph::remove(ctx, pool, image),
        Op::RbdSnapCreate { pool, image, snap } => ceph::snap_create(ctx, pool, image, snap),
        Op::RbdSnapRemove { pool, image, snap } => ceph::snap_remove(ctx, pool, image, snap),
        Op::RbdFlatten { pool, image } => ceph::flatten(ctx, pool, image),
        Op::RbdRename { pool, from, to } => ceph::rename(ctx, pool, from, to),
        Op::RbdSnapProtect { pool, image, snap } => ceph::snap_protect(ctx, pool, image, snap),
        Op::RbdSnapRollback { pool, image, snap } => ceph::snap_rollback(ctx, pool, image, snap),
        Op::RbdClone {
            pool,
            image,
            snap,
            clone,
        } => ceph::clone(ctx, pool, image, snap, clone),
        Op::RbdCopy {
            pool,
            image,
            snap,
            target,
        } => ceph::copy(ctx, pool, image, snap, target),
        Op::ImageToRbd {
            src,
            src_format,
            pool,
            image,
            size_bytes,
        } => ceph::image_to_rbd(ctx, src, *src_format, pool, image, *size_bytes),
        Op::RbdResize {
            pool,
            image,
            size_bytes,
        } => ceph::resize(ctx, pool, image, *size_bytes),
        Op::RbdMap { pool, image } => ceph::map(ctx, pool, image),
        Op::RbdUnmap { device } => ceph::unmap(ctx, device),
        Op::CephQuery { query } => ceph::query(ctx, query),
        Op::ShowMount { server } => mounts::show_mount(ctx, server),
        Op::GlusterQuery { server, what } => mounts::gluster_query(ctx, server, what),
        Op::LvCreate {
            vg,
            lv,
            size_bytes,
            vm_id,
        } => lvm::create(ctx, vg, lv, *size_bytes, vm_id.as_ref()),
        Op::LvRemove { vg, lv } => lvm::remove(ctx, vg, lv),
        Op::LvRename { vg, from, to } => lvm::rename(ctx, vg, from, to),
        Op::LvSnapshot {
            vg,
            origin,
            name,
            size_bytes,
        } => lvm::snapshot(ctx, vg, origin, name, *size_bytes),
        Op::LvMerge { vg, snap } => lvm::merge(ctx, vg, snap),
        Op::LvExtend { vg, lv, size_bytes } => lvm::extend(ctx, vg, lv, *size_bytes),
        Op::LvActivate { vg, lv, mode } => lvm::activate(ctx, vg, lv, *mode),
        Op::LvImage {
            vg,
            lv,
            virtual_bytes,
            backing,
        } => lvm::image(ctx, vg, lv, *virtual_bytes, backing.as_ref()),
        Op::LvRebase { vg, lv, parent } => lvm::rebase(ctx, vg, lv, parent.as_ref()),
        Op::LvCopy { vg, src, dst } => lvm::copy(ctx, vg, src, dst),
        Op::LvmQuery { query } => lvm::query(ctx, query),
        Op::ImageMeasure { size_bytes } => lvm::measure(ctx, *size_bytes),
        Op::BtrfsSubvolCreate { path } => btrfs::create(ctx, path),
        Op::BtrfsSubvolDelete { path } => btrfs::delete(ctx, path),
        Op::BtrfsSnapshot {
            source,
            dest,
            readonly,
        } => btrfs::snapshot(ctx, source, dest, *readonly),
        Op::BtrfsQuery { what } => btrfs::query(ctx, what),
        Op::BtrfsSetCompression { path, algo } => btrfs::set_compression(ctx, path, *algo),
        Op::BtrfsDefrag { path } => btrfs::defrag(ctx, path),
        Op::OvsBridgeCreate {
            name,
            netdev,
            fail_mode,
            protocols,
            controller,
        } => ovs::bridge_create(
            ctx,
            name,
            *netdev,
            *fail_mode,
            protocols,
            controller.as_ref(),
        ),
        Op::OvsBridgeDelete { name } => ovs::bridge_delete(ctx, name),
        Op::OvsPortAdd {
            bridge,
            port,
            kind,
            tag,
            trunks,
        } => ovs::port_add(ctx, bridge, port, kind, *tag, trunks),
        Op::OvsPortDelete { bridge, port } => ovs::port_delete(ctx, bridge, port),
        Op::OvsPortSetTag { port, tag } => ovs::port_set_tag(ctx, port, *tag),
        Op::OvsPortSetTrunks { port, trunks } => ovs::port_set_trunks(ctx, port, trunks),
        Op::OvsFlowAdd {
            bridge,
            table,
            priority,
            matches,
            actions,
        } => ovs::flow_add(ctx, bridge, *table, *priority, matches, actions),
        Op::OvsFlowsDelete { bridge } => ovs::flows_delete(ctx, bridge),
        Op::OvsQuery { query } => ovs::query(ctx, query),
        Op::VxlanCreate {
            vni,
            local,
            group,
            remotes,
            port,
            bridge,
            device,
        } => vxlan::create(
            ctx,
            *vni,
            local,
            group.as_ref(),
            remotes,
            *port,
            bridge,
            device,
        ),
        Op::VxlanDelete { vni } => vxlan::delete(ctx, *vni),
        Op::VxlanRemote { vni, remote, add } => vxlan::remote(ctx, *vni, remote, *add),
        Op::VxlanQuery { query } => vxlan::query(ctx, query),
        Op::BackupScratch { path } => backup::scratch(ctx, path),
        Op::BackupScratchRemove { path } => backup::scratch_remove(ctx, path),
        Op::BackupPack {
            staging,
            names,
            out,
            compression,
            token,
        } => backup::pack(ctx, staging, names, out, *compression, token.as_ref()),
        Op::BackupUnpack {
            archive,
            target,
            compression,
            token,
        } => backup::unpack(ctx, archive, target, *compression, token.as_ref()),
        Op::BackupRestoreTree {
            archive,
            target,
            compression,
            token,
        } => backup::restore_tree(ctx, archive, target, *compression, token.as_ref()),
        Op::BackupSignal { token, stop } => backup::signal(token, *stop),
        Op::BackupDelete { path } => backup::delete(ctx, path),
        Op::DiskExport {
            src,
            dst,
            force_share,
        } => backup::disk_export(ctx, src, dst, *force_share),
        Op::DiskCheck { path } => backup::disk_check(ctx, path),
        Op::IscsiDiscover {
            portal,
            timeout_secs,
        } => iscsi::discover(ctx, portal, *timeout_secs),
        Op::IscsiEnsurePath {
            iqn,
            portal,
            startup_automatic,
            replacement_timeout_secs,
            login_timeout_secs,
            chap,
            timeout_secs,
        } => iscsi::ensure_path(
            ctx,
            iqn,
            portal,
            *startup_automatic,
            *replacement_timeout_secs,
            *login_timeout_secs,
            chap,
            *timeout_secs,
        ),
        Op::IscsiLogin {
            iqn,
            portal,
            timeout_secs,
        } => iscsi::login(ctx, iqn, portal, *timeout_secs),
        Op::IscsiLogout {
            iqn,
            portal,
            timeout_secs,
        } => iscsi::logout(ctx, iqn, portal, *timeout_secs),
        Op::IscsiRemovePath {
            iqn,
            portal,
            timeout_secs,
        } => iscsi::remove_path(ctx, iqn, portal, *timeout_secs),
        Op::IscsiSessions {
            detail,
            timeout_secs,
        } => iscsi::sessions(ctx, *detail, *timeout_secs),
        Op::IscsiSetChap { iqn, portal, chap } => iscsi::set_chap(ctx, iqn, portal, chap),
        Op::TargetLunCreate {
            iqn,
            lun_id,
            size_bytes,
        } => iscsi::lun_create(ctx, iqn, *lun_id, *size_bytes),
        Op::TargetLunDelete { iqn, lun_id } => iscsi::lun_delete(ctx, iqn, *lun_id),
        Op::NasTarget { iqn, verb } => nastarget::target(ctx, iqn, verb),
        Op::NasFsQuota { path, step } => nasquota::run(ctx, path, step),
        Op::NasTargetGlobal { step } => nastarget::global(ctx, *step),
        Op::NvmeLoadTransport { transport } => san::nvme_load_transport(ctx, *transport),
        Op::NvmeEnsureHostnqn {} => san::nvme_ensure_hostnqn(ctx),
        Op::NvmeDiscover {
            transport,
            host,
            port,
            timeout_secs,
        } => san::nvme_discover(ctx, *transport, host, *port, *timeout_secs),
        Op::NvmeConnect {
            transport,
            host,
            port,
            subnqn,
            ctrl_loss_tmo_secs,
            reconnect_delay_secs,
            timeout_secs,
        } => san::nvme_connect(
            ctx,
            *transport,
            host,
            *port,
            subnqn,
            *ctrl_loss_tmo_secs,
            *reconnect_delay_secs,
            *timeout_secs,
        ),
        Op::NvmeDisconnect { ctrl, timeout_secs } => san::nvme_disconnect(ctx, ctrl, *timeout_secs),
        Op::MultipathTool { what, timeout_secs } => san::multipath(ctx, what, *timeout_secs),
        Op::SanConfWrite { conf } => san::conf_write(ctx, conf),
        Op::SanConfRemove { conf } => san::conf_remove(ctx, conf),
        // san-lvm
        Op::LvmVgLockType { vg, timeout_secs } => san::lvm_lock_type(ctx, vg, *timeout_secs),
        Op::LvmVgCreateShared {
            vg,
            device,
            timeout_secs,
        } => san::lvm_vg_create_shared(ctx, vg, device, *timeout_secs),
        Op::LvmLock {
            vg,
            start,
            timeout_secs,
        } => san::lvm_lock(ctx, vg, *start, *timeout_secs),
        Op::LvmActivate {
            vg,
            lv,
            active,
            timeout_secs,
        } => san::lvm_activate(ctx, vg, lv, *active, *timeout_secs),
        Op::LvmScrub {
            vg,
            lv,
            wipe,
            discard,
            timeout_secs,
        } => san::lvm_scrub(ctx, vg, lv, *wipe, *discard, *timeout_secs),
        Op::ImageSnapshot {
            path,
            snap,
            apply,
            delete,
        } => image::snapshot(ctx, path, snap, *apply, *delete),
    };
    match r {
        Ok(data) => {
            tracing::info!(op = name, "ok");
            Reply::ok(id, data)
        }
        Err(e) => {
            tracing::warn!(op = name, code = ?e.code, "{}", e.msg);
            Reply::err(id, e.code, e.msg)
        }
    }
}
